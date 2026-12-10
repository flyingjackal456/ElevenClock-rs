//! One-shot capture of the composited taskbar colours (phase 5a).
//!
//! The screen DC capture includes DWM's acrylic blending; a `GetDC` on Explorer's
//! own window may not. Call it while our overlay is hidden, so the capture sees the
//! shell and not us. Pixels are reduced by *mode* (most frequent exact RGB), never
//! by a single pixel: DWM/acrylic dithering makes one pixel noisy, and the taskbar
//! background is the majority colour in the clock area (the native clock's glyph
//! strokes are the minority).

use crate::bindings::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, HGDIOBJ, ReleaseDC, SRCCOPY,
    SelectObject,
};
use crate::theme::Rgb;
use clock_core::PhysicalRect;
use std::collections::HashMap;

/// `(background, top-edge)` sampled from the screen region, or `None` when the
/// capture fails. The edge is the mode of the region's first screen row: the
/// taskbar's own 1px line, which the overlay must reproduce where it sits.
pub fn sample(region: PhysicalRect) -> Option<(Rgb, Rgb)> {
    let width = region.width();
    let height = region.height();
    if width <= 0 || height <= 0 {
        return None;
    }
    // SAFETY: every GDI object is created and released in this call; the DIB
    // section's bits pointer is valid while the section lives.
    unsafe {
        let screen = GetDC(None);
        if screen.is_null() {
            return None;
        }
        let memory = CreateCompatibleDC(Some(screen));
        if memory.is_null() {
            let _ = ReleaseDC(None, screen);
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
        let section = CreateDIBSection(
            Some(screen),
            core::ptr::from_ref(&info),
            DIB_RGB_COLORS as u32,
            &mut bits,
            None,
            0,
        );
        if section.is_null() || bits.is_null() {
            let _ = DeleteDC(memory);
            let _ = ReleaseDC(None, screen);
            return None;
        }
        let original = SelectObject(memory, section as HGDIOBJ);
        let copied = BitBlt(
            memory,
            0,
            0,
            width,
            height,
            Some(screen),
            region.left(),
            region.top(),
            SRCCOPY,
        );
        let mut result = None;
        // GDI batches drawing: flush before reading the section's memory.
        if copied.as_bool() && GdiFlush().as_bool() {
            let pixels = std::slice::from_raw_parts(bits as *const u32, (width * height) as usize);
            if let (Some(background), Some(edge)) = (mode(pixels), mode(&pixels[..width as usize]))
            {
                result = Some((to_rgb(background), to_rgb(edge)));
            }
        }
        // A bitmap still selected into a DC cannot be deleted.
        SelectObject(memory, original);
        let _ = DeleteObject(section as HGDIOBJ);
        let _ = DeleteDC(memory);
        let _ = ReleaseDC(None, screen);
        result
    }
}

/// The most frequent raw pixel word; ties take the first seen. A 32bpp DIB stores
/// B,G,R order, so the word is counted as-is and unpacked once at the end.
fn mode(pixels: &[u32]) -> Option<u32> {
    let mut counts: HashMap<u32, u32> = HashMap::new();
    let mut best = 0;
    let mut winner = 0;
    for &pixel in pixels {
        let entry = counts.entry(pixel).or_insert(0);
        *entry += 1;
        if *entry > best {
            best = *entry;
            winner = pixel;
        }
    }
    (best > 0).then_some(winner)
}

fn to_rgb(packed: u32) -> Rgb {
    Rgb::new(
        ((packed >> 16) & 0xff) as u8,
        ((packed >> 8) & 0xff) as u8,
        (packed & 0xff) as u8,
    )
}
