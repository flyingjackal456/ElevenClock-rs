//! Win32 bindings. `generated.rs` comes from `clock-bindgen` (run `cargo run -p clock-bindgen`
//! after editing `bindings.txt`); this file only adds what the default metadata lacks.

#[allow(
    non_snake_case,
    non_upper_case_globals,
    non_camel_case_types,
    dead_code,
    clippy::all
)]
#[rustfmt::skip]
mod generated;

pub use generated::*;
// TEMPORARY memory-composition probe (option 2): the generated wrapper takes
// PROCESS_MEMORY_COUNTERS (no PrivateUsage); an EX-shaped buffer satisfies it.
#[repr(C)]
pub struct MemoryCountsEx {
    pub cb: u32,
    pub page_fault_count: u32,
    pub working_set_size: usize,
    pub peak_working_set_size: usize,
    pub quota_paged_pool_usage: usize,
    pub quota_non_paged_pool_usage: usize,
    pub pagefile_usage: usize,
    pub peak_pagefile_usage: usize,
    pub private_usage: usize,
}

/// `(private_usage, working_set_size)` of this process, for the probe.
pub fn memory_counts_ex() -> Result<(usize, usize), Vec<String>> {
    let mut errs = Vec::new();
    // A generous buffer: cb cannot be "too small" for a 512-byte area, so a
    // failure here indicts the call, not the size. PrivateUsage sits at offset 56.
    let mut buf = [0u64; 64];
    buf[0] = 512;
    let ok = unsafe {
        GetProcessMemoryInfo(GetCurrentProcess(), buf.as_mut_ptr().cast(), buf[0] as u32)
    };
    if ok.as_bool() {
        return Ok((buf[7] as usize, buf[1] as usize));
    }
    errs.push(format!("cb512=gle{}", unsafe { GetLastError() } as i32));
    // Independent cross-check: working set only, no size argument anywhere.
    let mut min = 0usize;
    let mut max = 0usize;
    let ws = unsafe { GetProcessWorkingSetSizeEx(GetCurrentProcess(), &mut min, &mut max) };
    if ws.as_bool() {
        errs.push(format!("ws=ok min={min} max={max}"));
    } else {
        errs.push(format!("ws=gle{}", unsafe { GetLastError() } as i32));
    }
    Err(errs)
}

#[link(name = "Psapi")]
unsafe extern "system" {
    fn GetProcessWorkingSetSizeEx(
        process: HANDLE,
        quantized_limits: *mut usize,
        peak_limits: *mut usize,
    ) -> windows_core::BOOL;
}

/// TEMPORARY probe: `GetLastError` for the counts call, when it fails.
pub fn last_error() -> i32 {
    unsafe { GetLastError() as i32 }
}

/// TEMPORARY probe line: private/working bytes of this process. Written both to
/// the rotating log and, bypassing it, straight to `<app data>\footprint.txt`, so a
/// logging-init surprise cannot hide the measurement.
pub fn footprint(tag: &str) {
    {
        let line = match memory_counts_ex() {
            Ok((private, working)) => {
                format!("footprint: {tag} private={private} working={working}")
            }
            Err(errs) => format!("footprint: {tag} counts-unavailable {}", errs.join(" ")),
        };
        crate::logging::log(&line);
        if let Ok(dir) = crate::preferences_store::app_data_dir() {
            use std::io::Write;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(dir.join("footprint.txt"))
            {
                let _ = writeln!(file, "{line}");
            }
        }
    }
}

// The default metadata has no `UIAutomationCore.dll` exports or UIA id constants
// (UIAutomationClient.h/UIAutomationCoreApi.h), and no KnownFolders.h GUIDs.

pub const UIA_E_ELEMENTNOTAVAILABLE: u32 = 0x8004_0201;
pub const UiaRootObjectId: i32 = -25;

pub const UIA_InvokePatternId: PATTERNID = 10000;
pub const UIA_ValuePatternId: PATTERNID = 10002;
pub const UIA_TogglePatternId: PATTERNID = 10015;

pub const UIA_ControlTypePropertyId: PROPERTYID = 30003;
pub const UIA_NamePropertyId: PROPERTYID = 30005;
pub const UIA_HasKeyboardFocusPropertyId: PROPERTYID = 30008;
pub const UIA_IsKeyboardFocusablePropertyId: PROPERTYID = 30009;
pub const UIA_IsEnabledPropertyId: PROPERTYID = 30010;
pub const UIA_AutomationIdPropertyId: PROPERTYID = 30011;
pub const UIA_HelpTextPropertyId: PROPERTYID = 30013;
pub const UIA_IsControlElementPropertyId: PROPERTYID = 30016;
pub const UIA_IsContentElementPropertyId: PROPERTYID = 30017;

pub const UIA_ButtonControlTypeId: CONTROLTYPEID = 50000;

pub const FOLDERID_LocalAppData: windows_core::GUID =
    windows_core::GUID::from_u128(0xf1b32785_6fba_4fcf_9d55_7b8e7f157091);

#[inline]
pub unsafe fn UiaHostProviderFromHwnd(
    hwnd: HWND,
) -> windows_core::Result<IRawElementProviderSimple> {
    windows_core::link!("uiautomationcore.dll" "system" fn UiaHostProviderFromHwnd(hwnd: HWND, ppprovider: *mut *mut core::ffi::c_void) -> windows_core::HRESULT);
    unsafe {
        let mut result = core::ptr::null_mut();
        UiaHostProviderFromHwnd(hwnd, &mut result)
            .map(|| <IRawElementProviderSimple as windows_core::Interface>::from_raw(result))
    }
}

#[inline]
pub unsafe fn UiaReturnRawElementProvider<P3>(
    hwnd: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
    el: P3,
) -> LRESULT
where
    P3: windows_core::Param<IRawElementProviderSimple>,
{
    windows_core::link!("uiautomationcore.dll" "system" fn UiaReturnRawElementProvider(hwnd: HWND, wparam: WPARAM, lparam: LPARAM, el: *mut core::ffi::c_void) -> LRESULT);
    unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, el.param().abi()) }
}

#[inline]
pub unsafe fn UiaDisconnectProvider<P0>(pprovider: P0) -> windows_core::Result<()>
where
    P0: windows_core::Param<IRawElementProviderSimple>,
{
    windows_core::link!("uiautomationcore.dll" "system" fn UiaDisconnectProvider(pprovider: *mut core::ffi::c_void) -> windows_core::HRESULT);
    unsafe { UiaDisconnectProvider(pprovider.param().abi()).ok() }
}

/// Handle-returning APIs that report failure as null (or `INVALID_HANDLE_VALUE`) and set the
/// thread's last error. The bindings return the raw handle; `.ok()` restores the
/// `Result` the call sites used to get from the `windows` crate.
pub trait CheckHandle: Copy {
    fn is_invalid(&self) -> bool;

    fn ok(self) -> windows_core::Result<Self> {
        if self.is_invalid() {
            Err(windows_core::Error::from_thread())
        } else {
            Ok(self)
        }
    }
    /// For callers that only need to know whether a handle came back.
    fn valid(self) -> Option<Self> {
        (!self.is_invalid()).then_some(self)
    }
}

macro_rules! null_handles {
    ($($handle:ty),*) => {$(
        impl CheckHandle for $handle {
            fn is_invalid(&self) -> bool {
                self.is_null()
            }
        }
    )*};
}

null_handles!(HWND, HINSTANCE, HMENU, HICON, HWINEVENTHOOK, HMONITOR);

impl CheckHandle for HANDLE {
    fn is_invalid(&self) -> bool {
        self.is_null() || *self as isize == -1
    }
}

/// Registry calls return the Win32 error code directly rather than setting it.
pub trait CheckStatus {
    fn ok(self) -> windows_core::Result<()>;
}

impl CheckStatus for LSTATUS {
    fn ok(self) -> windows_core::Result<()> {
        windows_core::WIN32_ERROR(self as u32).ok()
    }
}
