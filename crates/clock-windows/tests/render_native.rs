//! Real DirectWrite/Direct2D checks against a hidden window. These run on Windows
//! CI; they do not replace the interactive DPI/theme screenshot matrix.
#![cfg(windows)]

use clock_core::{ClockText, FontColor, Preferences, TextAlignment, TextStyle};
use clock_windows::bindings::{
    CheckHandle, CreateWindowExW, DestroyWindow, GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess,
    GetGuiResources, GetProcessHandleCount, HWND, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use clock_windows::{
    render::{ClockSurface, Fit, PaintOutcome, PaintRequest, PixelSize, Renderer, WorstCase},
    theme::Palette,
};
use time::{Date, Month, OffsetDateTime, Time};
use windows_core::w;

/// A hidden, never-shown window of exact physical size standing in for an overlay.
struct Host(HWND);
impl Host {
    fn new(width: i32, height: i32) -> Self {
        // SAFETY: STATIC is a system class; the window is destroyed on drop.
        let hwnd = unsafe {
            CreateWindowExW(
                (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) as u32,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                width,
                height,
                None,
                None,
                None,
                None,
            )
        }
        .ok()
        .expect("create host window");
        Self(hwnd)
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        // SAFETY: owned by this thread.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

struct Case {
    text: ClockText,
    worst_case: WorstCase,
}
fn utc(year: i32, month: Month, day: u8, hour: u8, minute: u8) -> OffsetDateTime {
    Date::from_calendar_date(year, month, day)
        .unwrap()
        .with_time(Time::from_hms(hour, minute, 0).unwrap())
        .assume_utc()
}
fn case(format: &str) -> Case {
    let prefs = Preferences {
        format: format.into(),
        ..Preferences::default()
    }
    .validate()
    .unwrap();
    let wall = utc(2026, Month::September, 30, 14, 35);
    Case {
        text: prefs.format().render(wall).unwrap(),
        worst_case: WorstCase::for_format(prefs.format()),
    }
}
fn request<'a>(case: &'a Case, dpi: u32, font_pt: u8) -> PaintRequest<'a> {
    PaintRequest {
        text: &case.text,
        worst_case: &case.worst_case,
        dpi,
        font_pt,
        style: TextStyle::default(),
        font_color: None,
        palette: Palette::DARK,
        edge: None,
        divider_x: None,
        text_area: None,
    }
}
/// Typical Windows 11 clock-only region: 74 x 48 at 96 DPI (hosted-desktop evidence).
fn region(dpi: u32) -> (i32, i32) {
    (
        clock_windows::render::scale_dip(74, dpi),
        clock_windows::render::scale_dip(48, dpi),
    )
}

#[test]
fn default_format_paints_at_every_supported_scale() {
    let renderer = Renderer::new().expect("renderer");
    let case = case(&Preferences::default().format);
    for dpi in [96, 120, 144, 192] {
        let (width, height) = region(dpi);
        let host = Host::new(width, height);
        let mut surface = renderer.create_surface(host.0);
        let outcome = surface.paint(&renderer, &request(&case, dpi, 9)).unwrap();
        assert_eq!(outcome, PaintOutcome::Painted, "{dpi} DPI");
    }
}
#[test]
fn identical_inputs_do_not_repaint_and_a_new_theme_does() {
    let renderer = Renderer::new().unwrap();
    let case = case("%H:%M");
    let (width, height) = region(96);
    let host = Host::new(width, height);
    let mut surface = renderer.create_surface(host.0);
    assert_eq!(
        surface.paint(&renderer, &request(&case, 96, 9)).unwrap(),
        PaintOutcome::Painted
    );
    assert_eq!(
        surface.paint(&renderer, &request(&case, 96, 9)).unwrap(),
        PaintOutcome::Unchanged
    );
    let light = PaintRequest {
        palette: Palette::LIGHT,
        ..request(&case, 96, 9)
    };
    assert_eq!(
        surface.paint(&renderer, &light).unwrap(),
        PaintOutcome::Painted
    );
    surface.mark_dirty();
    assert_eq!(
        surface.paint(&renderer, &light).unwrap(),
        PaintOutcome::Painted
    );
}
#[test]
fn style_and_color_changes_force_a_new_frame() {
    let renderer = Renderer::new().unwrap();
    let case = case("%H:%M");
    let (width, height) = region(96);
    let host = Host::new(width, height);
    let mut surface = renderer.create_surface(host.0);
    assert_eq!(
        surface.paint(&renderer, &request(&case, 96, 9)).unwrap(),
        PaintOutcome::Painted
    );
    let styled = PaintRequest {
        style: TextStyle {
            bold: true,
            italic: true,
            ..TextStyle::default()
        },
        font_color: Some(FontColor::new(255, 0, 0)),
        ..request(&case, 96, 9)
    };
    assert_eq!(
        surface.paint(&renderer, &styled).unwrap(),
        PaintOutcome::Painted
    );
    assert_eq!(
        surface.paint(&renderer, &styled).unwrap(),
        PaintOutcome::Unchanged
    );
}
#[test]
fn each_alignment_paints_a_new_frame() {
    let renderer = Renderer::new().unwrap();
    let case = case("%H:%M");
    let (width, height) = region(96);
    let host = Host::new(width, height);
    let mut surface = renderer.create_surface(host.0);
    for alignment in [
        TextAlignment::Center,
        TextAlignment::Left,
        TextAlignment::Right,
    ] {
        let aligned = PaintRequest {
            style: TextStyle {
                alignment,
                ..TextStyle::default()
            },
            ..request(&case, 96, 9)
        };
        assert_eq!(
            surface.paint(&renderer, &aligned).unwrap(),
            PaintOutcome::Painted
        );
    }
}
#[test]
fn text_is_fitted_to_the_clock_area_inside_a_covering_window() {
    let renderer = Renderer::new().unwrap();
    let case = case("%A %d %B %Y");
    let (width, height) = region(96);
    // Wide enough for the long date, with the text held to the clock's own slot.
    let host = Host::new(width * 8, height);
    let mut surface = renderer.create_surface(host.0);
    let covering = PaintRequest {
        text_area: Some((3, width)),
        divider_x: Some(3 + width),
        ..request(&case, 96, 9)
    };
    assert!(matches!(
        surface.paint(&renderer, &covering).unwrap(),
        PaintOutcome::Overflow(_)
    ));
    assert_eq!(
        surface.paint(&renderer, &request(&case, 96, 9)).unwrap(),
        PaintOutcome::Painted
    );
}
#[test]
fn long_format_reports_width_overflow_instead_of_truncating() {
    let renderer = Renderer::new().unwrap();
    let case = case("%A %d %B %Y");
    for dpi in [96, 192] {
        let (width, height) = region(dpi);
        let host = Host::new(width, height);
        let mut surface = renderer.create_surface(host.0);
        match surface.paint(&renderer, &request(&case, dpi, 9)).unwrap() {
            PaintOutcome::Overflow(overflow) => {
                assert!(overflow.width_exceeded(), "{dpi} DPI: {overflow:?}");
                assert_eq!(overflow.available, PixelSize { width, height });
            }
            other => panic!("{dpi} DPI: expected overflow, got {other:?}"),
        }
    }
}
#[test]
fn iso_week_apply_and_transient_region_overflow_recover_on_the_same_surface() {
    use clock_windows::bindings::{SWP_NOMOVE, SWP_NOZORDER, SetWindowPos};
    let renderer = Renderer::new().unwrap();
    let default = case(&Preferences::default().format);
    let iso = case("%g%V.%u");
    for dpi in [96, 120, 144, 192] {
        let (width, height) = region(dpi);
        let host = Host::new(width, height);
        let mut surface = renderer.create_surface(host.0);
        assert_eq!(
            surface
                .paint(&renderer, &request(&default, dpi, 9))
                .unwrap(),
            PaintOutcome::Painted
        );
        assert_eq!(
            surface.paint(&renderer, &request(&iso, dpi, 9)).unwrap(),
            PaintOutcome::Painted
        );
        // Cache a real worst-case overflow, then restore the region without
        // replacing the surface or changing preferences.
        // SAFETY: resizes the hidden window owned by this test thread.
        unsafe {
            SetWindowPos(
                host.0,
                None,
                0,
                0,
                1,
                height,
                (SWP_NOMOVE | SWP_NOZORDER) as u32,
            )
        }
        .unwrap();
        assert!(matches!(
            surface.paint(&renderer, &request(&iso, dpi, 9)).unwrap(),
            PaintOutcome::Overflow(_)
        ));
        // SAFETY: restores that same owned window's original size.
        unsafe {
            SetWindowPos(
                host.0,
                None,
                0,
                0,
                width,
                height,
                (SWP_NOMOVE | SWP_NOZORDER) as u32,
            )
        }
        .unwrap();
        assert_eq!(
            surface.paint(&renderer, &request(&iso, dpi, 9)).unwrap(),
            PaintOutcome::Painted
        );
        // A genuine long-format overflow must not stick to the short format.
        let long = case("%A %d %B %Y");
        assert!(matches!(
            surface.paint(&renderer, &request(&long, dpi, 9)).unwrap(),
            PaintOutcome::Overflow(_)
        ));
        assert_eq!(
            surface.paint(&renderer, &request(&iso, dpi, 9)).unwrap(),
            PaintOutcome::Painted
        );
    }
}

#[test]
fn iso_week_fit_is_a_subset_of_the_default_fit_for_all_supported_fonts_and_dpis() {
    let renderer = Renderer::new().unwrap();
    let default = case(&Preferences::default().format);
    let iso = case("%g%V.%u");
    let roomy = PixelSize {
        width: 1000,
        height: 1000,
    };
    for dpi in [96, 120, 144, 192] {
        for font_pt in 6..=24 {
            let Fit::Fits(default_layout) = renderer
                .plan_fit(
                    &default.text,
                    &default.worst_case,
                    roomy,
                    dpi,
                    font_pt,
                    TextStyle::default(),
                )
                .unwrap()
            else {
                panic!("default must fit roomy slot");
            };
            let Fit::Fits(iso_layout) = renderer
                .plan_fit(
                    &iso.text,
                    &iso.worst_case,
                    roomy,
                    dpi,
                    font_pt,
                    TextStyle::default(),
                )
                .unwrap()
            else {
                panic!("ISO must fit roomy slot");
            };
            assert!(iso_layout.required.width <= default_layout.required.width);
            assert!(iso_layout.required.height <= default_layout.required.height);
            // Paint in the smallest integer-pixel region that preflight accepts
            // for the default, exercising the final exact-layout guard as well.
            let host = Host::new(
                default_layout.required.width,
                default_layout.required.height,
            );
            let mut surface = renderer.create_surface(host.0);
            assert_eq!(
                surface
                    .paint(&renderer, &request(&default, dpi, font_pt))
                    .unwrap(),
                PaintOutcome::Painted,
                "default at {dpi} DPI, {font_pt}pt"
            );
            assert_eq!(
                surface
                    .paint(&renderer, &request(&iso, dpi, font_pt))
                    .unwrap(),
                PaintOutcome::Painted,
                "ISO at {dpi} DPI, {font_pt}pt"
            );
        }
    }
}

#[test]
fn future_month_names_overflow_even_when_today_fits() {
    let renderer = Renderer::new().unwrap();
    let prefs = Preferences {
        format: "%B".into(),
        ..Preferences::default()
    }
    .validate()
    .unwrap();
    let may = utc(2026, Month::May, 4, 9, 0);
    let text = prefs.format().render(may).unwrap();
    let today_only = Case {
        text: text.clone(),
        worst_case: WorstCase::from_lines([text.lines.clone()]),
    };
    let all_months = Case {
        text,
        worst_case: WorstCase::for_format(prefs.format()),
    };
    // Find (independent of the installed font) the narrowest region in which
    // "May" paints, then require the all-months verdict to refuse it.
    let mut found = false;
    for width in 20..200 {
        let host = Host::new(width, 48);
        let mut surface = renderer.create_surface(host.0);
        if surface
            .paint(&renderer, &request(&today_only, 96, 9))
            .unwrap()
            == PaintOutcome::Painted
        {
            assert!(
                matches!(
                    surface
                        .paint(&renderer, &request(&all_months, 96, 9))
                        .unwrap(),
                    PaintOutcome::Overflow(_)
                ),
                "{width}px fits May but the worst case must not"
            );
            found = true;
            break;
        }
    }
    assert!(found, "no region up to 200 px fit \"May\"");
}
#[test]
fn two_large_lines_shrink_to_fit_the_height() {
    let renderer = Renderer::new().unwrap();
    let case = case("%H:%M\n%G-W%V");
    let (width, height) = region(96);
    let host = Host::new(width * 4, height);
    let mut surface = renderer.create_surface(host.0);
    assert_eq!(
        surface.paint(&renderer, &request(&case, 96, 24)).unwrap(),
        PaintOutcome::Painted
    );
}
#[test]
fn invalid_scale_is_an_error() {
    let renderer = Renderer::new().unwrap();
    let case = case("%H:%M");
    let host = Host::new(74, 48);
    let mut surface = renderer.create_surface(host.0);
    assert!(surface.paint(&renderer, &request(&case, 0, 9)).is_err());
}
#[test]
fn resizing_the_host_repaints_for_the_new_region() {
    use clock_windows::bindings::{SWP_NOMOVE, SWP_NOZORDER, SetWindowPos};
    let renderer = Renderer::new().unwrap();
    let case = case("%H:%M");
    let host = Host::new(74, 48);
    let mut surface = renderer.create_surface(host.0);
    assert_eq!(
        surface.paint(&renderer, &request(&case, 96, 9)).unwrap(),
        PaintOutcome::Painted
    );
    // SAFETY: resizes our own window.
    unsafe {
        SetWindowPos(
            host.0,
            None,
            0,
            0,
            92,
            48,
            (SWP_NOMOVE | SWP_NOZORDER) as u32,
        )
    }
    .unwrap();
    assert_eq!(
        surface.paint(&renderer, &request(&case, 96, 9)).unwrap(),
        PaintOutcome::Painted
    );
}

fn counts() -> (u32, u32, u32) {
    let mut handles = 0;
    // SAFETY: pseudo-handle for the current process and a writable counter.
    unsafe {
        let process = GetCurrentProcess();
        GetProcessHandleCount(process, &mut handles).unwrap();
        (
            handles,
            GetGuiResources(process, GR_GDIOBJECTS as u32),
            GetGuiResources(process, GR_USEROBJECTS as u32),
        )
    }
}
fn cycle(renderer: &Renderer, surface: &mut ClockSurface, case: &Case) {
    surface.invalidate_device();
    assert_eq!(
        surface.paint(renderer, &request(case, 96, 9)).unwrap(),
        PaintOutcome::Painted
    );
}
fn churn(renderer: &Renderer, surface: &mut ClockSurface, case: &Case, host: &Host, n: usize) {
    for _ in 0..n {
        cycle(renderer, surface, case);
        let mut transient = renderer.create_surface(host.0);
        assert_eq!(
            transient.paint(renderer, &request(case, 96, 9)).unwrap(),
            PaintOutcome::Painted
        );
    }
}
#[test]
fn device_loss_recreation_and_surface_churn_do_not_leak_handles() {
    let renderer = Renderer::new().unwrap();
    let case = case("%H:%M\n%g%V.%u");
    let (width, height) = region(96);
    let host = Host::new(width, height);
    let mut surface = renderer.create_surface(host.0);
    // Warm one-time driver, font and shared-section allocations.
    churn(&renderer, &mut surface, &case, &host, 20);
    // Lazy pools may still grow once; a leak grows with every cycle. Compare two
    // equal steady-state phases so a leak of even one object per cycle (150+)
    // exceeds the tolerance while one-time growth does not.
    churn(&renderer, &mut surface, &case, &host, 150);
    let before = counts();
    churn(&renderer, &mut surface, &case, &host, 150);
    let after = counts();
    assert!(
        after.0 <= before.0 + 16 && after.1 <= before.1 + 8 && after.2 <= before.2 + 8,
        "handles/GDI/USER grew: {before:?} -> {after:?}"
    );
}
#[test]
fn fit_is_exposed_for_layout_planning() {
    // The pure planner is public so the runtime can size decisions without painting.
    let fit = Fit::Overflow(clock_windows::render::Overflow {
        required: PixelSize {
            width: 10,
            height: 10,
        },
        available: PixelSize {
            width: 5,
            height: 5,
        },
    });
    assert!(matches!(fit, Fit::Overflow(o) if o.width_exceeded() && o.height_exceeded()));
}

#[test]
fn multiline_large_font_shrinks_and_paints_at_all_scales() {
    let renderer = Renderer::new().unwrap();
    let case = case("%H:%M\n%a\n%g%V.%u");
    for dpi in [96, 120, 144, 192] {
        let (width, height) = region(dpi);
        let fit = renderer
            .plan_fit(
                &case.text,
                &case.worst_case,
                clock_windows::render::PixelSize { width, height },
                dpi,
                24,
                TextStyle::default(),
            )
            .unwrap();
        let clock_windows::render::Fit::Fits(layout) = fit else {
            panic!("must shrink to fit")
        };
        assert!(layout.font_px < clock_windows::render::font_size_px(24, dpi).unwrap());
        assert!(layout.font_px >= clock_windows::render::font_size_px(6, dpi).unwrap());
        let host = Host::new(width, height);
        let mut surface = renderer.create_surface(host.0);
        assert_eq!(
            surface.paint(&renderer, &request(&case, dpi, 24)).unwrap(),
            PaintOutcome::Painted
        );
        assert_eq!(
            surface.paint(&renderer, &request(&case, dpi, 24)).unwrap(),
            PaintOutcome::Unchanged
        );
    }
}
