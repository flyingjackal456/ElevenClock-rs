//! A short-lived single-threaded COM apartment around shell calls: `ShellExecuteW`
//! and the common file dialog may hand work to shell extensions that need COM.
use crate::bindings::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};

/// Holds the apartment until dropped. If COM is already initialized another way,
/// the call simply runs in that apartment.
pub(crate) struct Apartment(bool);

impl Apartment {
    pub(crate) fn enter() -> Self {
        let flags = (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32;
        // SAFETY: initializes COM for the calling thread; balanced in `drop`.
        Self(unsafe { CoInitializeEx(None, flags) }.is_ok())
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: pairs the successful initialization above, same thread.
            unsafe { CoUninitialize() };
        }
    }
}
