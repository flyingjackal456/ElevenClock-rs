use clock_core::{ClockText, PhysicalRect, TextStyle, Theme};
use clock_windows::bindings::*;
use clock_windows::overlay::{BandAction, band_action, may_show};
use clock_windows::{
    render::{ClockSurface, PaintOutcome, PaintRequest, RenderError, Renderer, WorstCase},
    theme::{AppearanceTracker, Palette, Rgb, is_appearance_message, resolve, system_appearance},
};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender},
    },
    time::{Duration, Instant},
};
use windows_core::{PWSTR, Result, w};

#[derive(Clone, Debug, PartialEq)]
pub struct ExperimentSlot {
    pub clock: PhysicalRect,
    pub taskbar: PhysicalRect,
    pub monitor: PhysicalRect,
    pub dpi: u32,
    pub shell_pid: u32,
    pub shell_started: u64,
    pub primary: bool,
}
pub enum Update {
    Slots(Vec<ExperimentSlot>),
    Failed,
    RemoveBeforeProbe(SyncSender<()>),
    InteractionComplete,
}
struct WindowClass {
    instance: HINSTANCE,
    name: windows_core::PCWSTR,
}
impl Drop for WindowClass {
    fn drop(&mut self) {
        // All owned windows are declared after this guard and drop first.
        unsafe {
            let _ = UnregisterClassW(self.name, Some(self.instance));
        }
    }
}
struct Window {
    // Declared first: the surface releases its Direct2D target before the HWND dies.
    surface: ClockSurface,
    hwnd: HWND,
    taskbar: HWND,
    slot: ExperimentSlot,
}
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Bumped by the window procedure (UI thread only) and observed by the loop, so
/// the callback stores no references to loop state.
static REPAINT_EPOCH: AtomicU64 = AtomicU64::new(0);
static APPEARANCE_EPOCH: AtomicU64 = AtomicU64::new(0);

/// The overlay evidence script verifies coverage by exact black corner pixels, so the
/// harness paints fixed black/white unless `ELEVENCLOCK_RS_THEME` selects a
/// preference (`system`, `light` or `dark`) to exercise live theme/high contrast.
const HARNESS_TEXT: &str = "2642.2";
const HARNESS_FONT_PT: u8 = 9;
fn harness_theme() -> Option<Theme> {
    match std::env::var("ELEVENCLOCK_RS_THEME").ok()?.as_str() {
        "system" => Some(Theme::System),
        "light" => Some(Theme::Light),
        "dark" => Some(Theme::Dark),
        _ => None,
    }
}
fn render_error(error: RenderError) -> windows_core::Error {
    let code = match error {
        RenderError::Native { code, .. } => code,
        _ => 0x80004005u32 as i32,
    };
    windows_core::Error::new(windows_core::HRESULT(code), error.to_string())
}

fn bounds(hwnd: HWND) -> Option<PhysicalRect> {
    let mut r = RECT::default();
    unsafe {
        if !GetWindowRect(hwnd, &mut r).as_bool() {
            return None;
        }
    }
    clock_windows::taskbar::probe::physical_rect(r)
}
fn topmost(hwnd: HWND) -> bool {
    unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_TOPMOST as isize != 0 }
}
fn shell_current(hwnd: HWND, slot: &ExperimentSlot) -> bool {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != slot.shell_pid {
            return false;
        }
        let Some(process) =
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION as u32, false, pid).valid()
        else {
            return false;
        };
        let (mut creation, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let result = GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user);
        let _ = CloseHandle(process);
        result.as_bool()
            && (u64::from(creation.dwHighDateTime) << 32 | u64::from(creation.dwLowDateTime))
                == slot.shell_started
    }
}
fn taskbar(slot: &ExperimentSlot) -> Result<HWND> {
    for name in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
        let mut after = None;
        for _ in 0..128 {
            let Some(hwnd) = (unsafe { FindWindowExW(None, after, name, None) }).valid() else {
                break;
            };
            if bounds(hwnd) == Some(slot.taskbar) && shell_current(hwnd, slot) {
                return Ok(hwnd);
            }
            after = Some(hwnd);
        }
    }
    // No native API failed here: a successful enumeration can simply find no
    // matching shell epoch. LastError may still be zero or belong to an earlier
    // call, so report the validation failure explicitly.
    Err(windows_core::Error::new(
        windows_core::HRESULT(0x80004005u32 as i32),
        "Discovered taskbar is no longer current",
    ))
}

/// Windows can enumerate windows from other z-order bands between taskbar
/// entries. Anchoring after a non-topmost predecessor would demote our window.
/// Find the nearest predecessor with the same documented topmost classification.
fn relative_predecessor(root: HWND, topmost: bool) -> Result<Option<HWND>> {
    let mut cursor = root;
    for _ in 0..128 {
        let previous = unsafe { GetWindow(cursor, GW_HWNDPREV as u32) };
        if previous.is_invalid() {
            return Ok(None);
        }
        let same_band =
            (unsafe { GetWindowLongPtrW(previous, GWL_EXSTYLE) } & WS_EX_TOPMOST as isize != 0)
                == topmost;
        if same_band {
            return Ok(Some(previous));
        }
        cursor = previous;
    }
    Err(windows_core::Error::new(
        windows_core::HRESULT(0x80004005u32 as i32),
        "Taskbar predecessor inventory exceeded its bound",
    ))
}

/// Revalidate the native epoch immediately before an interaction, including
/// creation time so PID reuse cannot authorize an old click.
pub(crate) fn check_slot(slot: &ExperimentSlot) -> Result<()> {
    let hwnd = taskbar(slot)?;
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        if GetDpiForWindow(hwnd) != slot.dpi
            || !IsWindowVisible(hwnd).as_bool()
            || !GetMonitorInfoW(
                MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL as u32),
                &mut info,
            )
            .as_bool()
            || clock_windows::taskbar::probe::physical_rect(info.rcMonitor) != Some(slot.monitor)
        {
            return Err(windows_core::Error::new(
                windows_core::HRESULT(0x80004005u32 as i32),
                "Native interaction epoch changed",
            ));
        }
    }
    Ok(())
}

/// All windows/resources live on this UI thread. Worker channels contain only
/// value geometry and click indices. No blocking discovery or UIA in callbacks.
pub fn run(
    updates: Receiver<Update>,
    clicks: SyncSender<ExperimentSlot>,
    observations: SyncSender<String>,
    duration: Duration,
) -> Result<()> {
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: module,
            lpszClassName: w!("ElevenClock-rs.Evidence.Overlay"),
            hCursor: LoadCursorW(None, windows_core::PCWSTR(IDC_ARROW.0.cast())).ok()?,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(windows_core::Error::from_thread());
        }
        let _class_owner = WindowClass {
            instance: module,
            name: class.lpszClassName,
        };
        let mut renderer = Renderer::new().map_err(render_error)?;
        let theme = harness_theme();
        let mut appearance = AppearanceTracker::new(system_appearance());
        let mut appearance_epoch = APPEARANCE_EPOCH.load(Ordering::Relaxed);
        let mut repaint_epoch = REPAINT_EPOCH.load(Ordering::Relaxed);
        let harness_text = ClockText {
            lines: vec![HARNESS_TEXT.into()],
        };
        let harness_worst_case = WorstCase::from_lines([[HARNESS_TEXT.to_string()]]);
        let started = Instant::now();
        let mut lease = Instant::now();
        let mut windows: Vec<Window> = Vec::new();
        let mut message = MSG::default();
        let mut wait_for_update = false;
        let mut last_observation = String::new();
        while started.elapsed() < duration {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE as u32).as_bool() {
                if message.message == WM_QUIT as u32 {
                    return Ok(());
                }
                if message.message == WM_APP as u32 + 3 && !wait_for_update {
                    let slot = windows
                        .iter()
                        .find(|w| w.hwnd == message.hwnd)
                        .map(|w| w.slot.clone());
                    // Remove coverage before provider interaction. Busy clicks
                    // cannot enqueue repeated actions; no mouse relay.
                    for window in &windows {
                        let _ = ShowWindow(window.hwnd, SW_HIDE);
                    }
                    wait_for_update = true;
                    if let Some(slot) = slot {
                        let _ = clicks.try_send(slot);
                    }
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            while let Ok(update) = updates.try_recv() {
                windows.clear();
                if let Update::RemoveBeforeProbe(ack) = update {
                    let _ = ack.try_send(());
                    continue;
                }
                if matches!(update, Update::InteractionComplete) {
                    wait_for_update = false;
                }
                lease = Instant::now();
                if let Update::Slots(slots) = update {
                    if wait_for_update {
                        continue;
                    }
                    for slot in slots {
                        let bar = match taskbar(&slot) {
                            Ok(bar) => bar,
                            Err(error) => {
                                // Explorer can disappear after the helper took
                                // its snapshot. The old windows are already gone;
                                // reject only this stale slot and let the bounded
                                // discovery loop find the replacement shell.
                                let _ = observations
                                    .try_send(format!("Discarded stale discovery slot: {error}"));
                                continue;
                            }
                        };
                        let r = slot.clock;
                        // Born in the taskbar's band: promotion is ignored
                        // while the desktop is foreground (see band_action).
                        let band = if topmost(bar) { WS_EX_TOPMOST } else { 0 };
                        let hwnd = CreateWindowExW(
                            (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | band) as u32,
                            class.lpszClassName,
                            w!("2642.2"),
                            WS_POPUP,
                            r.left(),
                            r.top(),
                            r.width(),
                            r.height(),
                            None,
                            None,
                            Some(module),
                            None,
                        )
                        .ok()?;
                        windows.push(Window {
                            surface: renderer.create_surface(hwnd),
                            hwnd,
                            taskbar: bar,
                            slot,
                        });
                    }
                }
            }
            // Theme/high-contrast/font changes apply in this process, no restart.
            let epoch = APPEARANCE_EPOCH.load(Ordering::Relaxed);
            if epoch != appearance_epoch {
                appearance_epoch = epoch;
                let font_changed = renderer.refresh_system_font();
                if appearance.observe(system_appearance()).is_some() || font_changed {
                    for window in &mut windows {
                        window.surface.mark_dirty();
                    }
                }
            }
            let epoch = REPAINT_EPOCH.load(Ordering::Relaxed);
            if epoch != repaint_epoch {
                repaint_epoch = epoch;
                for window in &mut windows {
                    window.surface.mark_dirty();
                }
            }
            let palette = match theme {
                Some(preference) => resolve(preference, appearance.current()),
                None => Palette::fixed(Rgb::new(0, 0, 0), Rgb::new(255, 255, 255)),
            };
            let fg = GetForegroundWindow();
            let fg_bounds = bounds(fg);
            let mut fg_class = [0u16; 128];
            let n = GetClassNameW(fg, PWSTR(fg_class.as_mut_ptr()), fg_class.len() as i32);
            let fg_class = String::from_utf16_lossy(&fg_class[..n.max(0) as usize]);
            let shell = matches!(
                fg_class.as_str(),
                "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
            );
            for window in &mut windows {
                let current = (shell || fg_bounds.is_some())
                    && !wait_for_update
                    && lease.elapsed() < Duration::from_secs(8)
                    && shell_current(window.taskbar, &window.slot)
                    && GetDpiForWindow(window.taskbar) == window.slot.dpi;
                let show = bounds(window.taskbar).is_some_and(|r| {
                    may_show(
                        current,
                        IsWindowVisible(window.taskbar).as_bool(),
                        r,
                        window.slot.taskbar,
                        window.slot.monitor,
                        fg_bounds,
                        shell,
                    )
                });
                let state = format!(
                    "root_topmost={}; own_topmost={}; show={show}; current={current}; shell_current={}; taskbar_visible={}; taskbar_dpi={}; expected_dpi={}; foreground={fg_bounds:?}; taskbar={:?}",
                    GetWindowLongPtrW(window.taskbar, GWL_EXSTYLE) & WS_EX_TOPMOST as isize != 0,
                    GetWindowLongPtrW(window.hwnd, GWL_EXSTYLE) & WS_EX_TOPMOST as isize != 0,
                    shell_current(window.taskbar, &window.slot),
                    IsWindowVisible(window.taskbar).as_bool(),
                    GetDpiForWindow(window.taskbar),
                    window.slot.dpi,
                    bounds(window.taskbar)
                );
                if state != last_observation {
                    let _ = observations.try_send(state.clone());
                    last_observation = state;
                }
                let root_topmost = topmost(window.taskbar);
                let band = band_action(show, root_topmost, topmost(window.hwnd));
                if band != BandAction::Preserve {
                    // Hide before band changes: temporary promotion is never
                    // exposed above unrelated topmost windows. Only our HWND
                    // changes; hidden coverage keeps its band.
                    let _ = ShowWindow(window.hwnd, SW_HIDE);
                    let target = if band == BandAction::PromoteToTaskbar {
                        HWND_TOPMOST
                    } else {
                        HWND_NOTOPMOST
                    };
                    if let Err(error) = SetWindowPos(
                        window.hwnd,
                        Some(target),
                        0,
                        0,
                        0,
                        0,
                        (SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) as u32,
                    )
                    .ok()
                    {
                        let _ = observations.try_send(format!(
                            "Taskbar-band placement failed: 0x{:08X}",
                            error.code().0 as u32
                        ));
                        continue;
                    }
                    // SetWindowPos can succeed without changing the band; never
                    // show a window that would sit below the taskbar.
                    if topmost(window.hwnd) != root_topmost {
                        let _ = observations.try_send("Taskbar-band change ignored".into());
                        continue;
                    }
                }
                if !show {
                    let _ = ShowWindow(window.hwnd, SW_HIDE);
                    continue;
                }
                // Measure and paint before exposing the window. Overflow or a
                // renderer failure removes coverage so the native clock is visible.
                let request = PaintRequest {
                    text: &harness_text,
                    worst_case: &harness_worst_case,
                    dpi: window.slot.dpi,
                    font_pt: HARNESS_FONT_PT,
                    style: TextStyle::default(),
                    font_color: None,
                    palette,
                    edge: None,
                    divider_x: None,
                    text_area: None,
                };
                match window.surface.paint(&renderer, &request) {
                    Ok(PaintOutcome::Painted | PaintOutcome::Unchanged) => {}
                    Ok(PaintOutcome::Overflow(overflow)) => {
                        let _ = ShowWindow(window.hwnd, SW_HIDE);
                        let _ = observations.try_send(format!("Text overflow: {overflow:?}"));
                        continue;
                    }
                    Err(error) => {
                        let _ = ShowWindow(window.hwnd, SW_HIDE);
                        let _ = observations.try_send(format!("Render failed: {error}"));
                        continue;
                    }
                }
                // Now insert immediately before the taskbar in its actual band.
                // Do not raise an already adjacent overlay above other apps.
                let preceding = match relative_predecessor(window.taskbar, root_topmost) {
                    Ok(value) => value.unwrap_or(HWND_TOP),
                    Err(error) => {
                        let _ = ShowWindow(window.hwnd, SW_HIDE);
                        let _ = observations.try_send(error.to_string());
                        continue;
                    }
                };
                let adjacent = preceding == window.hwnd;
                let insert = if preceding.is_invalid() || adjacent {
                    HWND_TOP
                } else {
                    preceding
                };
                let preserve_order = if adjacent { SWP_NOZORDER } else { 0 };
                let r = window.slot.clock;
                let positioned = SetWindowPos(
                    window.hwnd,
                    Some(insert),
                    r.left(),
                    r.top(),
                    r.width(),
                    r.height(),
                    (SWP_NOACTIVATE | SWP_SHOWWINDOW | preserve_order) as u32,
                )
                .ok();
                if let Err(error) = positioned {
                    let _ =
                        observations.try_send(format!("SetWindowPos failed: {}", error.code().0));
                    let _ = ShowWindow(window.hwnd, SW_HIDE);
                } else if !IsWindowVisible(window.hwnd).as_bool() {
                    let _ = observations
                        .try_send("SetWindowPos succeeded but window is not visible".into());
                }
            }
            if lease.elapsed() >= Duration::from_secs(8) {
                windows.clear();
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        // windows drop before class registration is released.
        windows.clear();
    }
    Ok(())
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if is_appearance_message(message, lp) {
        APPEARANCE_EPOCH.fetch_add(1, Ordering::Relaxed);
    }
    unsafe {
        match message as i32 {
            WM_MOUSEACTIVATE => MA_NOACTIVATE as isize,
            WM_LBUTTONDOWN => {
                // GWLP_USERDATA is an owned scalar press flag, never a pointer
                // to borrowed state. Capture keeps the release on this window.
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 1);
                SetCapture(hwnd);
                0
            }
            WM_LBUTTONUP => {
                let pressed = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) == 1;
                if GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
                let mut point = POINT::default();
                let mut rect = RECT::default();
                if pressed
                    && IsWindowVisible(hwnd).as_bool()
                    && GetCursorPos(&mut point).as_bool()
                    && GetWindowRect(hwnd, &mut rect).as_bool()
                    && point.x >= rect.left
                    && point.x < rect.right
                    && point.y >= rect.top
                    && point.y < rect.bottom
                {
                    let _ = PostMessageW(Some(hwnd), WM_APP as u32 + 3, 0, 0);
                }
                0
            }
            WM_CANCELMODE | WM_CAPTURECHANGED => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                if message == WM_CANCELMODE as u32 && GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
                0
            }
            WM_CLOSE => {
                PostQuitMessage(0);
                0
            }
            WM_DPICHANGED | WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
                REPAINT_EPOCH.fetch_add(1, Ordering::Relaxed);
                let _ = ShowWindow(hwnd, SW_HIDE);
                0
            }
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                // Drawing happens in the UI loop, which owns the surface; the
                // callback only records that the pixels were invalidated.
                REPAINT_EPOCH.fetch_add(1, Ordering::Relaxed);
                let _ = ValidateRect(Some(hwnd), None);
                0
            }
            _ => DefWindowProcW(hwnd, message, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn stale_discovery_does_not_terminate_the_overlay_loop() {
        let (updates, receiver) = mpsc::sync_channel(2);
        let (clicks, _click_receiver) = mpsc::sync_channel(1);
        let (observations, observation_receiver) = mpsc::sync_channel(8);
        let stale = ExperimentSlot {
            clock: PhysicalRect::new(10, 10, 70, 48).unwrap(),
            taskbar: PhysicalRect::new(0, 0, 100, 48).unwrap(),
            monitor: PhysicalRect::new(0, 0, 100, 100).unwrap(),
            dpi: 96,
            shell_pid: 0,
            shell_started: 0,
            primary: true,
        };
        // A queued result can become stale before the UI thread consumes it.
        // The subsequent removal handshake must still be serviced, proving the
        // loop survived rejection rather than merely returning success early.
        updates.send(Update::Slots(vec![stale])).unwrap();
        let (ack, acknowledged) = mpsc::sync_channel(1);
        updates.send(Update::RemoveBeforeProbe(ack)).unwrap();
        run(receiver, clicks, observations, Duration::from_millis(50)).unwrap();
        acknowledged.try_recv().unwrap();
        let messages: Vec<_> = observation_receiver.try_iter().collect();
        assert!(
            messages
                .iter()
                .any(|message| message.contains("Discarded stale discovery slot")
                    && message.contains("Discovered taskbar is no longer current"))
        );
    }
}
