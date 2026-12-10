//! Platform-independent value contracts. No native handles or filesystem policy.
#![forbid(unsafe_code)]

pub mod error;
pub mod format;
pub use format::{CompiledFormat, FormatError, FormatErrorKind};
pub mod model;
pub use error::GeometryError;
pub use model::*;

pub mod preferences;
pub mod template;
pub use preferences::{
    ClickAction, FontColor, Monitors, Preferences, PreferencesError, TextAlignment, TextStyle,
    Theme, ValidatedPreferences,
};

pub mod schedule;
pub mod state;
pub use schedule::next_delay;
pub use state::{State, reduce};
