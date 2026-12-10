//! Safe platform facade. Native resources stay on their owning thread/process.

#[cfg(windows)]
#[doc(hidden)]
#[allow(non_upper_case_globals, non_snake_case)]
pub mod bindings;

#[cfg(windows)]
mod apartment;
#[cfg(windows)]
mod sampler;
#[cfg(windows)]
mod settings;
pub mod taskbar;
#[cfg(windows)]
pub use settings::{PlatformError, SettingsWindow};

pub mod overlay;

#[cfg(windows)]
pub mod inventory_facts;
#[cfg(any(windows, test))]
mod inventory_version;
pub mod logging;
pub mod managed;
pub mod preferences_store;
pub mod report_files;
pub mod settings_model;
pub mod startup;
pub mod summary_output;
pub mod support;
pub mod sweep;
pub mod template_protocol;
pub mod templates;
pub mod update_check;

pub mod render;
pub mod theme;
#[cfg(any(windows, test))]
pub(crate) mod ui_guard;

#[cfg(windows)]
pub(crate) mod accessibility;
pub mod clock_time;
pub mod events;
pub mod instance;
pub mod interaction;
pub mod runtime;
pub mod tray;
