//! Windows platform layer and the single UI message loop.
//!
//! Everything native lives on one thread: the hidden host window, the overlay
//! windows, Direct2D, timers, WinEvent hooks, session notifications and the
//! Settings dialog. The only other thread is the bounded discovery worker, which
//! owns helper *processes* and communicates by value.
//!
//! Window procedures and hook callbacks only record a flag or queue a `Signal`
//! (`events::enqueue`); the loop turns them into `Runtime` inputs after the
//! message returns, so callbacks stay short and cannot re-enter runtime state.
use super::{
    Input, Observation, OverlayLayout, PaintContext, PaintResult, Placed, Platform, Reason,
    Runtime, ShellIdentity, UserAction, overlay_layout,
    overlay_window::{Overlay, OverlayClass, REPAINT_EPOCH},
    shell::{covers_monitor, is_click_through},
};
use crate::bindings::*;
use crate::{
    clock_time,
    events::{self, Notifications, WM_WAKE},
    instance::{HOST_CLASS, InstanceGuard, LaunchMode, WM_SHOW_SETTINGS},
    interaction::{self, CalendarOutcome, Interaction, MenuCommand, ScreenPoint, WM_INTERACTION},
    logging,
    preferences_store::{PreferenceSession, PreferencesStore},
    render::{Fit, PaintOutcome, PaintRequest, PixelSize, RenderError, Renderer, WorstCase},
    sampler,
    settings::{PlatformError, SettingsWindow},
    taskbar::{
        probe::{current_shell, physical_rect, taskbar_handles},
        worker::{DEADLINE, DiscoveryWorker, TEARDOWN_LIMIT, same_executable},
    },
    theme::{self, SystemAppearance},
    tray::{Tray, WM_TRAYICON, interaction_for_message},
    ui_guard,
};
use clock_core::{
    ClockText, PhysicalRect, ShellGeneration, TaskbarKey, TaskbarSnapshot, TextStyle,
    ValidatedPreferences,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use time::OffsetDateTime;
use windows_core::{HSTRING, PCWSTR, PWSTR, w};

const WM_DISCOVERY: u32 = WM_APP as u32 + 3;
const TIMER_CLOCK: usize = 1;
const TIMER_POLL: usize = 2;
const TIMER_UPDATE: usize = 3;

thread_local! {
    static UPDATE_CLICK: Cell<bool> = const { Cell::new(false) };
    static UPDATE_TIMER: Cell<bool> = const { Cell::new(false) };
    static CLOCK_TIMER: Cell<bool> = const { Cell::new(false) };
    static POLL_TIMER: Cell<bool> = const { Cell::new(false) };
    static DISCOVERY_READY: Cell<bool> = const { Cell::new(false) };
    static SHOW_SETTINGS: Cell<bool> = const { Cell::new(false) };
    static EXIT: Cell<bool> = const { Cell::new(false) };
    /// Timers `SetTimer` refused, with the delay they were meant to have. They are
    /// tried again after the next message so a transient failure cannot freeze the
    /// clock or stop recovery polling.
    static UNARMED: RefCell<HashMap<usize, Duration>> = RefCell::new(HashMap::new());
}

/// Ask the loop to quit (Settings "Exit", `WM_CLOSE` on the host; the clock/tray
/// menu's Exit goes through the runtime and ends the same way).
/// Quitting removes every overlay; the native clock was never modified.
pub(crate) fn request_exit() {
    EXIT.set(true);
}

fn render_error(error: RenderError) -> windows_core::Error {
    let code = match error {
        RenderError::Native { code, .. } => code,
        _ => 0x80004005u32 as i32,
    };
    windows_core::Error::new(windows_core::HRESULT(code), error.to_string())
}

fn is_taskbar_class(hwnd: HWND) -> bool {
    let mut class = [0u16; 32];
    // SAFETY: writable buffer of the advertised length; stale handles yield zero.
    let length = unsafe { GetClassNameW(hwnd, PWSTR(class.as_mut_ptr()), class.len() as i32) }
        .max(0) as usize;
    let text = String::from_utf16_lossy(&class[..length]);
    text == "Shell_TrayWnd" || text == "Shell_SecondaryTrayWnd"
}
fn window_rect(hwnd: HWND) -> Option<PhysicalRect> {
    let mut rect = RECT::default();
    // SAFETY: live output buffer; a stale handle fails closed.
    if !unsafe { GetWindowRect(hwnd, &mut rect) }.as_bool() {
        return None;
    }
    physical_rect(rect)
}

/// The taskbar's legacy notification-area child, relative to the taskbar so an
/// auto-hide slide is not a change. One window lookup: no UI Automation.
fn tray_rect(taskbar: HWND, taskbar_rect: PhysicalRect) -> Option<PhysicalRect> {
    // SAFETY: read-only lookup of a direct child of a possibly stale window.
    let tray = unsafe { FindWindowExW(Some(taskbar), None, w!("TrayNotifyWnd"), None) }.valid()?;
    let rect = window_rect(tray)?;
    PhysicalRect::new(
        rect.left() - taskbar_rect.left(),
        rect.top() - taskbar_rect.top(),
        rect.width(),
        rect.height(),
    )
    .ok()
}

/// What is in front: its rectangle, and whether it is exempt from full-screen
/// detection (the desktop, the shell, or a click-through overlay).
fn foreground() -> (Option<PhysicalRect>, bool) {
    // SAFETY: simple queries on a handle that may vanish at any time.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return (None, false);
    }
    let mut class = [0u16; 64];
    let length = unsafe { GetClassNameW(hwnd, PWSTR(class.as_mut_ptr()), class.len() as i32) }
        .max(0) as usize;
    let class = String::from_utf16_lossy(&class[..length]);
    let shell = matches!(
        class.as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    );
    // SAFETY: style query on a possibly stale handle; failure reads as zero.
    let extended = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    (window_rect(hwnd), shell || is_click_through(extended))
}

#[derive(Clone, Copy)]
struct TaskbarInfo {
    dpi: u32,
    clock_rect: Option<PhysicalRect>,
}
struct PaintState {
    preferences: ValidatedPreferences,
    worst_case: WorstCase,
    appearance: SystemAppearance,
}

pub struct NativePlatform {
    // TEMPORARY probe: keys whose first paint has been footprinted.
    probed: std::collections::HashSet<TaskbarKey>,
    host: HWND,
    started: Instant,
    // Overlays first: windows are destroyed before the class guard unregisters.
    overlays: HashMap<TaskbarKey, Overlay>,
    info: HashMap<TaskbarKey, TaskbarInfo>,
    notifications: Option<Notifications>,
    tray: Option<Tray>,
    worker: DiscoveryWorker,
    renderer: Renderer,
    _class: OverlayClass,
    shell: Option<ShellIdentity>,
    paint_state: Option<PaintState>,
    repaint_epoch: u64,
    overlay_failures: Vec<(TaskbarKey, Reason)>,
    /// Phase 5a: `(background, top-edge)` sampled from the composited taskbar,
    /// and the appearance the sample was taken for.
    sampled: Option<(theme::Rgb, theme::Rgb)>,
    sampled_appearance: Option<SystemAppearance>,
    /// Where each overlay was last put, for its layout and the sample region.
    placements: HashMap<TaskbarKey, Placed>,
}

impl NativePlatform {
    fn taskbar_window(&self, key: TaskbarKey) -> Option<HWND> {
        let hwnd = self.worker.handle_for(key)? as usize as *mut _;
        // The handle came from another process' report: revalidate that it is
        // still a taskbar owned by the current shell before every use.
        let mut pid = 0;
        // SAFETY: read-only queries on a possibly stale handle.
        let valid = unsafe {
            IsWindow(Some(hwnd)).as_bool() && {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                true
            }
        };
        (valid && is_taskbar_class(hwnd) && self.shell.is_some_and(|s| s.pid == pid))
            .then_some(hwnd)
    }

    /// The overlay a click or UIA Invoke named, if it still exists. Window ids are
    /// compared by value: a destroyed overlay's id simply matches nothing.
    fn key_for_window(&self, window: u64) -> Option<TaskbarKey> {
        self.overlays
            .iter()
            .find(|(_, overlay)| overlay.window_id() == window)
            .map(|(key, _)| *key)
    }

    fn remember(&mut self, context: &PaintContext<'_>) {
        let unchanged = self.paint_state.as_ref().is_some_and(|s| {
            s.preferences == *context.preferences
                && s.appearance == context.appearance
                && s.worst_case.fingerprint() == context.worst_case.fingerprint()
        });
        if !unchanged {
            self.paint_state = Some(PaintState {
                preferences: context.preferences.clone(),
                worst_case: context.worst_case.clone(),
                appearance: context.appearance,
            });
        }
    }

    /// Pixels were invalidated by Windows (uncovered, DPI or display change):
    /// redraw every shown overlay from its last text, with no reducer involvement.
    fn repaint_invalidated(&mut self) {
        let epoch = REPAINT_EPOCH.load(Ordering::Relaxed);
        if epoch == self.repaint_epoch {
            return;
        }
        self.repaint_epoch = epoch;
        self.redraw_shown(false);
    }

    /// Redraw shown overlays from their last text, with no reducer involvement.
    /// An overlay minimized from outside is restored hidden, repainted and only
    /// then shown again; minimizing also invalidates it, so this runs first.
    /// With `minimized_only`, the others are left alone.
    fn redraw_shown(&mut self, minimized_only: bool) {
        let Some(state) = &self.paint_state else {
            return;
        };
        let keys: Vec<_> = self.overlays.keys().copied().collect();
        for key in keys {
            let layout = self.layout(key);
            let (Some(overlay), Some(info)) = (self.overlays.get_mut(&key), self.info.get(&key))
            else {
                continue;
            };
            let Some(text) = overlay.last_text.clone() else {
                continue;
            };
            if !overlay.is_shown() || (minimized_only && !overlay.is_minimized()) {
                continue;
            }
            let restored = match overlay.restore_if_minimized() {
                Ok(restored) => restored,
                Err(error) => {
                    overlay.hide();
                    self.overlay_failures
                        .push((key, Reason::RenderFailed(format!("restore: {error}"))));
                    continue;
                }
            };
            overlay.surface.mark_dirty();
            let request = paint_request(
                &text,
                &state.worst_case,
                &state.preferences,
                state.appearance,
                info.dpi,
                layout,
                self.sampled,
            );
            let failure = match overlay.paint(&self.renderer, &request) {
                Ok(PaintOutcome::Painted | PaintOutcome::Unchanged) => {
                    if restored {
                        overlay
                            .show_anchored()
                            .err()
                            .map(|error| Reason::RenderFailed(format!("placement: {error}")))
                    } else {
                        None
                    }
                }
                Ok(PaintOutcome::Overflow(overflow)) => Some(Reason::Overflow(overflow)),
                Err(error) => Some(Reason::RenderFailed(error.to_string())),
            };
            if let Some(reason) = failure {
                overlay.hide();
                self.overlay_failures.push((key, reason));
            }
        }
    }
}

fn paint_request<'a>(
    text: &'a ClockText,
    worst_case: &'a WorstCase,
    preferences: &ValidatedPreferences,
    appearance: SystemAppearance,
    dpi: u32,
    layout: OverlayLayout,
    sample: Option<(theme::Rgb, theme::Rgb)>,
) -> PaintRequest<'a> {
    let (palette, edge) = theme::overlay_palette(preferences.theme(), appearance, sample);
    PaintRequest {
        text,
        worst_case,
        dpi,
        font_pt: preferences.font_size_pt(),
        style: preferences.text_style(),
        font_color: preferences.font_color(),
        palette,
        edge,
        text_area: layout.text_area,
        divider_x: layout.divider_x,
    }
}

impl NativePlatform {
    fn layout(&self, key: TaskbarKey) -> OverlayLayout {
        let clock = self.info.get(&key).and_then(|info| info.clock_rect);
        match (clock, self.placements.get(&key)) {
            (Some(clock), Some(&placed)) => overlay_layout(clock, placed),
            _ => OverlayLayout::default(),
        }
    }

    /// Phase 5a: capture the composited taskbar colour once per resolved
    /// appearance change, from the region of the overlay about to be painted. If
    /// that overlay is shown it hides for a frame, so the capture sees the shell
    /// and not us, and then returns; no other overlay changes visibility. Theme
    /// changes are rare, so the brief sleep is not on a hot path.
    fn sample_taskbar(&mut self, key: TaskbarKey, appearance: SystemAppearance) {
        if self.sampled_appearance == Some(appearance) {
            return;
        }
        let Some(&(region, _)) = self.placements.get(&key) else {
            return;
        };
        let Some(overlay) = self.overlays.get_mut(&key) else {
            return;
        };
        let shown = overlay.is_shown();
        if shown {
            overlay.hide();
            std::thread::sleep(Duration::from_millis(24));
        }
        self.sampled = sampler::sample(region);
        self.sampled_appearance = Some(appearance);
        if shown && let Err(error) = overlay.show_anchored() {
            // Let the recovery loop rebuild it at authoritative bounds.
            self.overlay_failures
                .push((key, Reason::PlacementFailed(error.to_string())));
        }
    }
}

impl Platform for NativePlatform {
    fn monotonic(&mut self) -> Duration {
        self.started.elapsed()
    }
    fn local_now(&mut self) -> OffsetDateTime {
        clock_time::local_now()
    }
    fn system_appearance(&mut self) -> SystemAppearance {
        theme::system_appearance()
    }
    fn refresh_fonts(&mut self) -> bool {
        self.renderer.refresh_system_font()
    }
    fn set_font_family(&mut self, family: Option<&str>) -> bool {
        self.renderer.set_font_family(family)
    }
    fn font_family_exists(&mut self, family: &str) -> bool {
        crate::render::font_family_exists(family)
    }
    fn shell_identity(&mut self) -> Option<ShellIdentity> {
        current_shell().map(|(pid, started)| ShellIdentity { pid, started })
    }
    fn shell_changed(&mut self, shell: Option<ShellIdentity>) {
        self.shell = shell;
        if let Some(notifications) = &mut self.notifications {
            notifications.retarget(shell.map_or(0, |s| s.pid));
        }
    }
    fn request_discovery(&mut self, generation: ShellGeneration) {
        self.worker.request(generation);
    }
    fn note_taskbars(&mut self, snapshots: &[TaskbarSnapshot]) {
        self.info = snapshots
            .iter()
            .map(|s| {
                (
                    s.key,
                    TaskbarInfo {
                        dpi: s.dpi,
                        clock_rect: s.clock_rect,
                    },
                )
            })
            .collect();
    }
    fn taskbar_inventory_changed(&mut self) -> bool {
        let Ok(handles) = taskbar_handles() else {
            return false;
        };
        let mut current: Vec<_> = handles
            .into_iter()
            .filter(|hwnd| {
                let mut pid = 0;
                // SAFETY: read-only query on a potentially stale window.
                unsafe { GetWindowThreadProcessId(*hwnd, Some(&mut pid)) };
                self.shell.is_some_and(|shell| shell.pid == pid)
            })
            .map(|hwnd| hwnd as usize as u64)
            .collect();
        let mut known: Vec<_> = self
            .info
            .keys()
            .filter_map(|key| self.worker.handle_for(*key))
            .collect();
        current.sort_unstable();
        known.sort_unstable();
        current != known
    }
    fn observe(&mut self, taskbar: &TaskbarSnapshot) -> Observation {
        let Some(hwnd) = self.taskbar_window(taskbar.key) else {
            return Observation::GONE;
        };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: read-only queries; the monitor handle is used immediately.
        let (monitor_rect, dpi, visible) = unsafe {
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL as u32);
            let rect = (!monitor.is_invalid() && GetMonitorInfoW(monitor, &mut info).as_bool())
                .then(|| physical_rect(info.rcMonitor))
                .flatten();
            (rect, GetDpiForWindow(hwnd), IsWindowVisible(hwnd).as_bool())
        };
        let (front, front_exempt) = foreground();
        let rect = window_rect(hwnd);
        Observation {
            exists: true,
            visible,
            rect,
            dpi,
            monitor_rect,
            fullscreen: monitor_rect
                .is_some_and(|monitor| covers_monitor(front, front_exempt, monitor)),
            tray: rect.and_then(|taskbar| tray_rect(hwnd, taskbar)),
        }
    }
    fn create_overlay(
        &mut self,
        key: TaskbarKey,
        bounds: PhysicalRect,
        strip: Option<(i32, i32)>,
    ) -> Result<(), String> {
        let taskbar = self
            .taskbar_window(key)
            .ok_or_else(|| "taskbar window is no longer current".to_string())?;
        let overlay =
            Overlay::create(&self.renderer, taskbar, bounds, strip).map_err(|e| e.to_string())?;
        crate::bindings::footprint("overlay create");
        self.placements.insert(key, (bounds, strip));
        self.overlays.insert(key, overlay);
        Ok(())
    }
    fn set_bounds(
        &mut self,
        key: TaskbarKey,
        bounds: PhysicalRect,
        strip: Option<(i32, i32)>,
    ) -> Result<(), String> {
        self.placements.insert(key, (bounds, strip));
        self.overlays
            .get_mut(&key)
            .ok_or_else(|| "no overlay window".to_string())?
            .set_bounds(bounds, strip)
            .map_err(|e| e.to_string())
    }
    fn destroy_overlay(&mut self, key: TaskbarKey) {
        self.overlays.remove(&key);
        self.placements.remove(&key);
    }
    fn paint(&mut self, key: TaskbarKey, context: &PaintContext<'_>) -> PaintResult {
        if self.probed.insert(key) {
            crate::bindings::footprint("first paint");
        }
        let layout = self.layout(key);
        let Some(dpi) = self.info.get(&key).map(|i| i.dpi) else {
            return PaintResult::Failed("taskbar metadata unavailable".into());
        };
        let Some(overlay) = self.overlays.get_mut(&key) else {
            return PaintResult::Failed("no overlay window".into());
        };
        if let Err(error) = overlay.restore_if_minimized() {
            overlay.hide();
            return PaintResult::Failed(format!("restore: {error}"));
        }
        // A restored overlay is still hidden, so a sample taken now sees the shell.
        if context.preferences.theme() != clock_core::Theme::TaskbarMatch {
            // Choosing it again takes a fresh sample.
            self.sampled_appearance = None;
        } else if !matches!(context.appearance, SystemAppearance::HighContrast { .. }) {
            self.sample_taskbar(key, context.appearance);
        }
        let Some(overlay) = self.overlays.get_mut(&key) else {
            return PaintResult::Failed("no overlay window".into());
        };
        let request = paint_request(
            context.text,
            context.worst_case,
            context.preferences,
            context.appearance,
            dpi,
            layout,
            self.sampled,
        );
        let result = match overlay.paint(&self.renderer, &request) {
            Ok(PaintOutcome::Painted | PaintOutcome::Unchanged) => {
                overlay.remember_text(context.text);
                // Expose only after correct pixels exist; re-anchor if needed.
                if !overlay.is_shown() || !overlay.is_anchored() {
                    match overlay.show_anchored() {
                        Ok(()) => PaintResult::Painted,
                        Err(error) => PaintResult::Failed(format!("placement: {error}")),
                    }
                } else {
                    PaintResult::Painted
                }
            }
            Ok(PaintOutcome::Overflow(overflow)) => {
                overlay.hide();
                PaintResult::Overflow(overflow)
            }
            Err(error) => {
                overlay.hide();
                PaintResult::Failed(error.to_string())
            }
        };
        self.remember(context);
        result
    }
    fn hide(&mut self, key: TaskbarKey) {
        if let Some(overlay) = self.overlays.get_mut(&key) {
            overlay.hide();
        }
    }
    fn plan_fit(
        &mut self,
        current: &ClockText,
        worst_case: &WorstCase,
        region: PixelSize,
        dpi: u32,
        font_pt: u8,
        style: TextStyle,
        family: Option<&str>,
    ) -> Option<Result<Fit, RenderError>> {
        Some(
            self.renderer
                .plan_fit_for(family, current, worst_case, region, dpi, font_pt, style),
        )
    }
    fn open_calendar(&mut self, _key: TaskbarKey) -> CalendarOutcome {
        // One keystroke batch on the UI thread, no COM, no retry (hosted-desktop evidence).
        interaction::send_win_n()
    }
    fn launch_program(&mut self, path: &str) -> bool {
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let _com = crate::apartment::Apartment::enter();
        // SAFETY: the owned NUL-terminated buffer lives through the synchronous
        // shell call; `"open"` is a static literal.
        let result = unsafe {
            crate::bindings::ShellExecuteW(
                None,
                windows_core::w!("open"),
                windows_core::PCWSTR(wide.as_ptr()),
                None,
                None,
                crate::bindings::SW_SHOWNORMAL,
            )
        };
        let ok = result as isize > 32;
        if !ok && let Some(tray) = &mut self.tray {
            tray.notify_launch_failed();
        }
        ok
    }
    fn show_menu(&mut self, anchor: Option<ScreenPoint>, paused: bool) -> Option<MenuCommand> {
        interaction::show_menu(self.host, anchor, paused)
    }
    fn open_settings(&mut self) {
        // Handled by the loop after the current input, which owns the window.
        SHOW_SETTINGS.set(true);
    }
    fn restore_tray(&mut self) {
        if let Some(tray) = &mut self.tray {
            tray.restore();
        }
    }
    fn tray_missing(&mut self) -> bool {
        self.tray.as_ref().is_some_and(|tray| !tray.is_registered())
    }
    fn paused_changed(&mut self, paused: bool) {
        if let Some(tray) = &mut self.tray {
            tray.set_paused(paused);
        }
    }
    fn maintain(&mut self) {
        // Re-anchoring cannot bring back a minimized overlay (SWP_SHOWWINDOW does
        // not restore it), and a date-only clock may not repaint for hours.
        if self
            .overlays
            .values()
            .any(|overlay| overlay.is_shown() && overlay.is_minimized())
        {
            self.redraw_shown(true);
        }
        for (&key, overlay) in &mut self.overlays {
            if overlay.is_shown()
                && !overlay.is_anchored()
                && let Err(error) = overlay.show_anchored()
            {
                overlay.hide();
                self.overlay_failures
                    .push((key, Reason::RenderFailed(format!("placement: {error}"))));
            }
            overlay.confirm_exposure();
        }
    }
    fn take_overlay_failures(&mut self) -> Vec<(TaskbarKey, Reason)> {
        std::mem::take(&mut self.overlay_failures)
    }
    fn arm_update_timer(&mut self, delay: Option<Duration>) {
        // SAFETY: removes only this host window's private update timer.
        unsafe {
            let _ = KillTimer(Some(self.host), TIMER_UPDATE);
        }
        if let Some(delay) = delay {
            set_timer(self.host, TIMER_UPDATE, delay);
        }
    }
    fn notify_update(&mut self, version: &str, url: &str) {
        if let Some(tray) = &mut self.tray {
            tray.notify_update(version, url);
        }
    }
    fn arm_timer(&mut self, delay: Duration) {
        set_timer(self.host, TIMER_CLOCK, delay);
    }
    fn arm_poll(&mut self, delay: Duration) {
        set_timer(self.host, TIMER_POLL, delay);
    }
    fn stop(&mut self) {
        // SAFETY: kills this window's own timers.
        unsafe {
            let _ = KillTimer(Some(self.host), TIMER_CLOCK);
            let _ = KillTimer(Some(self.host), TIMER_POLL);
            let _ = KillTimer(Some(self.host), TIMER_UPDATE);
        }
        self.overlays.clear();
        self.tray = None;
        self.notifications = None;
        self.worker.shutdown(TEARDOWN_LIMIT * 2);
    }
}

fn set_timer(host: HWND, id: usize, delay: Duration) {
    // USER timers are 1 ms..~24 days; the minimum also bounds how tight a loop a
    // boundary-aligned wait can become.
    let millis = delay.as_millis().clamp(1, 0x7FFF_FFFF) as u32;
    // SAFETY: replaces this window's timer with the same id.
    let armed = unsafe { SetTimer(Some(host), id, millis, None) } != 0;
    if armed {
        UNARMED.with_borrow_mut(|unarmed| unarmed.remove(&id));
        return;
    }
    // Without a timer no `Tick` or poll arrives: the clock would freeze unnoticed.
    let error = windows_core::Error::from_thread();
    let first = UNARMED.with_borrow_mut(|unarmed| unarmed.insert(id, delay).is_none());
    if first {
        logging::log(&format!(
            "timer {id} could not be set ({:#010x}); trying again after the next message",
            error.code().0
        ));
    }
}

/// Try the timers that `SetTimer` refused earlier. Called once per message.
fn retry_unarmed_timers(host: HWND) {
    let pending: Vec<_> =
        UNARMED.with_borrow(|unarmed| unarmed.iter().map(|(&id, &d)| (id, d)).collect());
    for (id, delay) in pending {
        set_timer(host, id, delay);
        if UNARMED.with_borrow(|unarmed| !unarmed.contains_key(&id)) {
            logging::log(&format!("timer {id} set after an earlier failure"));
        }
    }
}

fn guard(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        m if m == WM_COPYDATA as u32 => {
            // SAFETY: WM_COPYDATA is a synchronous system-marshalled message.
            // Windows supplies the structure/payload during this callback only.
            // Bound before copying; only an owned validated template is queued.
            let accepted = unsafe {
                if lparam == 0 {
                    false
                } else {
                    let data = &*(lparam as *const COPYDATASTRUCT);
                    if data.dwData != crate::instance::TEMPLATE_MESSAGE_TAG
                        || data.lpData.is_null()
                        || data.cbData as usize > clock_core::template::MAX_LINK_BYTES
                        || data.cbData == 0
                    {
                        false
                    } else {
                        let bytes = std::slice::from_raw_parts(
                            data.lpData.cast::<u8>(),
                            data.cbData as usize,
                        );
                        std::str::from_utf8(bytes)
                            .ok()
                            .and_then(|link| {
                                clock_core::template::ClockTemplate::from_link(link).ok()
                            })
                            .is_some_and(|template| {
                                if !crate::templates::try_receive(template) {
                                    return false;
                                }
                                SHOW_SETTINGS.set(true);
                                // A synchronous sent message does not itself make
                                // GetMessage return. Wake the ordinary pump even
                                // if the earlier focus signal was already consumed.
                                let _ = PostMessageW(Some(hwnd), WM_SHOW_SETTINGS, 0, 0);
                                true
                            })
                    }
                }
            };
            isize::from(accepted)
        }
        m if m == WM_TIMER as u32 => {
            // One-shot semantics on top of the periodic USER timer.
            // SAFETY: kills this window's own timer.
            unsafe {
                let _ = KillTimer(Some(hwnd), wparam);
            }
            match wparam {
                TIMER_UPDATE => UPDATE_TIMER.set(true),
                TIMER_CLOCK => CLOCK_TIMER.set(true),
                TIMER_POLL => POLL_TIMER.set(true),
                _ => {}
            }
            0
        }
        WM_DISCOVERY => {
            DISCOVERY_READY.set(true);
            0
        }
        WM_SHOW_SETTINGS => {
            SHOW_SETTINGS.set(true);
            0
        }
        WM_WAKE | WM_INTERACTION => 0,
        // Notification-area icon (version 4 callback): mouse selection, keyboard
        // selection and the context-menu key all queue the same fixed menu.
        WM_TRAYICON => {
            if crate::tray::notification_clicked(lparam) {
                UPDATE_CLICK.set(true);
            }
            if let Some(menu) = interaction_for_message(wparam, lparam) {
                interaction::post_interaction(menu);
            }
            0
        }
        m if m == WM_QUERYENDSESSION as u32 => 1,
        // A polite external close (taskkill without /f) is an Exit request.
        m if m == WM_CLOSE as u32 => {
            request_exit();
            0
        }
        _ => {
            if events::handle_window_message(message, wparam, lparam) {
                0
            } else {
                // SAFETY: default handling for our own window.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
        }
    }
}

unsafe extern "system" fn host_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Never unwind through the system's frames: a panic becomes a clean shutdown.
    ui_guard::run(0, || guard(hwnd, message, wparam, lparam))
}

struct HostWindow {
    hwnd: HWND,
    instance: crate::bindings::HINSTANCE,
}
impl HostWindow {
    fn create(title: &str) -> windows_core::Result<Self> {
        // SAFETY: registers a class and creates a hidden top-level (not
        // message-only) window, so broadcast messages reach it. Never shown.
        unsafe {
            let instance: crate::bindings::HINSTANCE = GetModuleHandleW(None).ok()?;
            // The class name must outlive RegisterClassW, so bind it first.
            let class_name = HSTRING::from(HOST_CLASS);
            let class = WNDCLASSW {
                lpfnWndProc: Some(host_proc),
                hInstance: instance,
                lpszClassName: windows_core::PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(windows_core::Error::from_thread());
            }
            let hwnd = CreateWindowExW(
                (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) as u32,
                &HSTRING::from(HOST_CLASS),
                &HSTRING::from(title),
                WS_OVERLAPPED as u32,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            );
            match hwnd.ok() {
                Ok(hwnd) => Ok(Self { hwnd, instance }),
                Err(error) => {
                    let _ = UnregisterClassW(&HSTRING::from(HOST_CLASS), Some(instance));
                    Err(error)
                }
            }
        }
    }
}
impl Drop for HostWindow {
    fn drop(&mut self) {
        // SAFETY: destroys our window, then releases its class registration.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            let _ = UnregisterClassW(&HSTRING::from(HOST_CLASS), Some(self.instance));
        }
    }
}

/// The application icon at notification-area size; shared, so nothing to free.
fn tray_icon() -> HICON {
    // SAFETY: resource 102 is the app icon compiled into this executable (the same
    // id Settings uses); LR_SHARED icons are owned by the system. Failure falls
    // back to the stock application icon, which is also shared.
    unsafe {
        let loaded = GetModuleHandleW(None).valid().and_then(|module| {
            LoadImageW(
                Some(module),
                PCWSTR(102_usize as *const u16),
                IMAGE_ICON as u32,
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
                LR_SHARED as u32,
            )
            .valid()
        });
        match loaded {
            Some(handle) => handle.cast(),
            None => LoadIconW(None, windows_core::PCWSTR(IDI_APPLICATION.0.cast())),
        }
    }
}

fn start_error(error: windows_core::Error) -> PlatformError {
    PlatformError::new("ElevenClock-rs could not start its clock", error)
}

/// Run the application until Exit. Returns after every overlay, hook, timer,
/// helper and window has been released; the native clock is untouched throughout.
pub fn run<S: PreferencesStore>(
    session: PreferenceSession<S>,
    launch: LaunchMode,
    instance: &InstanceGuard,
) -> Result<(), PlatformError> {
    // The runtime starts from the saved value; Settings keeps the session so that
    // Apply persists through it.
    let initial = session.active().clone();
    let mut settings = SettingsWindow::new(session)?;
    let host = HostWindow::create(&instance.names().window_title).map_err(start_error)?;
    let renderer = Renderer::new().map_err(|e| start_error(render_error(e)))?;
    let class = OverlayClass::register().map_err(start_error)?;
    let notifications = Notifications::install(host.hwnd).map_err(start_error)?;
    let target = host.hwnd as usize;
    let factory = same_executable().map_err(|e| start_error(e.into()))?;
    let worker = DiscoveryWorker::spawn(
        factory,
        DEADLINE,
        Box::new(move || {
            // SAFETY: posting to the host window from the worker thread is the
            // documented thread-safe way to wake a UI thread; failure only delays
            // delivery until the next poll.
            unsafe {
                let _ = PostMessageW(Some(target as *mut _), WM_DISCOVERY, 0, 0);
            }
        }),
    )
    .map_err(|e| start_error(e.into()))?;
    interaction::set_host(host.hwnd);
    let tray = Tray::new(host.hwnd, tray_icon());
    let platform = NativePlatform {
        host: host.hwnd,
        started: Instant::now(),
        overlays: HashMap::new(),
        info: HashMap::new(),
        notifications: Some(notifications),
        tray: Some(tray),
        worker,
        renderer,
        _class: class,
        shell: None,
        paint_state: None,
        overlay_failures: Vec::new(),
        sampled: None,
        sampled_appearance: None,
        probed: std::collections::HashSet::new(),
        placements: HashMap::new(),
        repaint_epoch: REPAINT_EPOCH.load(Ordering::Relaxed),
    };
    crate::bindings::footprint("startup");
    let mut runtime = Runtime::new(platform, initial);
    runtime.start();
    settings.service_updates(&mut runtime);
    if launch == LaunchMode::Interactive {
        settings.show_or_focus(&mut runtime)?;
    }
    if let Some(template) = crate::templates::take_incoming() {
        settings.receive_template(&mut runtime, &template)?;
    }

    let mut message = MSG::default();
    let result = loop {
        // SAFETY: standard loop on the thread that owns every window.
        let status = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if status.0 == -1 {
            // An error, not WM_QUIT: report it as a failure rather than a normal stop.
            let error = windows_core::Error::from_thread();
            logging::log(&format!("message loop failed ({:#010x})", error.code().0));
            break Err(PlatformError::new(
                "ElevenClock-rs's message loop failed",
                error,
            ));
        }
        if status.0 == 0 {
            break Ok(());
        }
        if !settings.handle_message(&mut message) {
            // SAFETY: dispatches to our window procedures on this thread.
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        retry_unarmed_timers(host.hwnd);
        if let Err(error) = pump(&mut runtime, &mut settings) {
            break Err(error);
        }
        if runtime.is_finished() {
            break Ok(());
        }
    };

    // Teardown order matters: overlays and hooks go before their window/class,
    // and the helper is reaped. This runs on every exit path.
    runtime.handle(Input::Quit);
    settings.close();
    drop(runtime);
    interaction::clear_host();
    drop(host);
    result
}

/// Convert recorded flags and queued signals into runtime inputs, outside any
/// callback. Returns an error only for an internal fault (a panic in a callback).
fn pump<S: PreferencesStore>(
    runtime: &mut Runtime<NativePlatform>,
    settings: &mut SettingsWindow<S>,
) -> Result<(), PlatformError> {
    if ui_guard::take_panic() {
        // Fail closed: the clock overlay is removed, the native clock remains.
        request_exit();
        return Err(start_error(windows_core::Error::new(
            windows_core::HRESULT(0x80004005u32 as i32),
            "An internal error occurred; ElevenClock-rs stopped and the Windows clock is shown.",
        )));
    }
    // Settings first: its Exit button sets the flag handled just below.
    settings.service(runtime)?;
    if EXIT.take() {
        runtime.handle(Input::Quit);
        return Ok(());
    }
    if DISCOVERY_READY.take() {
        for report in runtime.platform().worker.take_reports() {
            runtime.handle(Input::Discovery(report));
        }
    }
    if CLOCK_TIMER.take() {
        runtime.handle(Input::Timer);
    }
    if POLL_TIMER.take() {
        runtime.handle(Input::Poll);
    }
    for signal in events::drain() {
        runtime.handle(Input::Signal(signal));
    }
    // Clicks, Invoke requests and menu requests queued by window procedures and
    // the UIA provider. They run here, never inside a callback: the menu is modal
    // and the calendar action sends input.
    for interaction in interaction::take_interactions() {
        match interaction {
            Interaction::Activate { window } => {
                if let Some(key) = runtime.platform().key_for_window(window) {
                    runtime.handle(Input::Action(UserAction::Activate(key)));
                }
            }
            Interaction::Notifications { window } => {
                if let Some(key) = runtime.platform().key_for_window(window) {
                    runtime.handle(Input::Action(UserAction::Notifications(key)));
                }
            }
            Interaction::Menu { anchor } => {
                runtime.handle(Input::Action(UserAction::ShowMenu(anchor)));
            }
        }
    }
    if runtime.is_finished() {
        return Ok(());
    }
    if UPDATE_TIMER.take() {
        settings.update_timer_fired();
    }
    settings.service_updates(runtime);
    if UPDATE_CLICK.take()
        && let Some(tray) = &runtime.platform().tray
    {
        tray.open_update();
    }
    runtime.platform_mut().repaint_invalidated();
    runtime.sync_overlay_failures();
    if SHOW_SETTINGS.take() {
        if let Some(template) = crate::templates::take_incoming() {
            settings.receive_template(runtime, &template)?;
        } else {
            settings.show_or_focus(runtime)?;
        }
    }
    // Last, so the Support page shows what the work above just changed.
    settings.refresh_support(runtime);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{events::WM_WAKE, instance::WM_SHOW_SETTINGS};

    /// Every private message the host window understands must be distinct, or one
    /// feature would silently be handled as another.
    #[test]
    fn host_window_messages_are_distinct_application_messages() {
        let all = [
            WM_WAKE,
            WM_SHOW_SETTINGS,
            WM_DISCOVERY,
            WM_INTERACTION,
            WM_TRAYICON,
        ];
        for (i, a) in all.iter().enumerate() {
            assert!(*a >= WM_APP as u32, "{a:#x}");
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }
}
