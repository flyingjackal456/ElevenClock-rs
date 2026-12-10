//! Editable Settings drafts and immutable, validated runtime preferences.
use crate::{CompiledFormat, FormatError};
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Monitors {
    Primary,
    All,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Theme {
    System,
    Light,
    Dark,
    /// Sample the composited taskbar and paint its colour (phase 5a).
    TaskbarMatch,
}
/// A user-chosen text color. Components are sRGB bytes; there is no alpha.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FontColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}
impl FontColor {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}
/// Where each line of text sits within the clock's area.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum TextAlignment {
    Left,
    #[default]
    Center,
    Right,
}
/// How the text is set. Emphasis is part of measurement (bold text is wider, so
/// the fit check must see it); alignment only moves the lines.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct TextStyle {
    pub bold: bool,
    pub italic: bool,
    pub alignment: TextAlignment,
}
/// What a left click, or a screen-reader Invoke, on an overlay does.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ClickAction {
    /// Open the Windows calendar (the historical behaviour).
    #[default]
    Calendar,
    /// Launch the user's program or document at this path via the shell.
    Launch(String),
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Preferences {
    pub format: String,
    pub monitors: Monitors,
    pub font_size_pt: u8,
    pub theme: Theme,
    pub update_check_enabled: bool,
    /// `None` follows the theme's text color.
    pub font_color: Option<FontColor>,
    pub text_style: TextStyle,
    /// `None` uses the system message font. Whether the family exists on the
    /// machine is checked by the Windows settings layer, not here.
    pub font_family: Option<String>,
    /// What clicking the overlay does. Structural checks only; whether the path
    /// exists is the shell's answer at click time.
    pub click_action: ClickAction,
    /// Phase 5b: grow the overlay right across the notification area so the
    /// strip reads clean. A click on the covered strip opens the notification
    /// center; Show Desktop is never covered.
    pub cover_notifications: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            format: "%H:%M\n%g%V.%u".into(),
            monitors: Monitors::Primary,
            font_size_pt: 9,
            theme: Theme::System,
            update_check_enabled: false,
            cover_notifications: false,
            font_color: None,
            text_style: TextStyle::default(),
            font_family: None,
            click_action: ClickAction::default(),
        }
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PreferencesError {
    FontSizeOutOfRange(i64),
    Format(FormatError),
    InvalidMonitors(String),
    InvalidTheme(String),
    InvalidAlignment(String),
    InvalidFontFamily,
    InvalidClickPath,
}
impl fmt::Display for PreferencesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FontSizeOutOfRange(_) => f.write_str("Font size must be between 6 and 24 pt."),
            Self::Format(e) => write!(f, "Invalid clock format: {e}"),
            Self::InvalidMonitors(_) => f.write_str("Unrecognized display selection."),
            Self::InvalidTheme(_) => f.write_str("Unrecognized theme."),
            Self::InvalidAlignment(_) => f.write_str("Unrecognized text alignment."),
            Self::InvalidFontFamily => f.write_str("Invalid font family name."),
            Self::InvalidClickPath => f.write_str("Invalid program path."),
        }
    }
}
impl std::error::Error for PreferencesError {}
/// Fields are private so runtime consumers cannot bypass validation.
#[derive(Clone, Debug)]
pub struct ValidatedPreferences {
    draft: Preferences,
    compiled: CompiledFormat,
}
/// A launch path as typed or pasted: trimmed, and without the quotes that
/// Explorer's "Copy as path" puts around it.
pub fn unquoted_path(path: &str) -> &str {
    let path = path.trim();
    path.strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .map_or(path, str::trim)
}
impl Preferences {
    pub fn validate(mut self) -> Result<ValidatedPreferences, PreferencesError> {
        if !(6..=24).contains(&self.font_size_pt) {
            return Err(PreferencesError::FontSizeOutOfRange(i64::from(
                self.font_size_pt,
            )));
        }
        let compiled = CompiledFormat::parse(&self.format).map_err(PreferencesError::Format)?;
        self.format = self.format.replace("\r\n", "\n");
        // Structural check only: existence on the machine is the settings layer's job.
        if let Some(family) = self.font_family.take() {
            let family = family.trim().to_owned();
            if family.is_empty() {
                self.font_family = None;
            } else if family.chars().count() > 128 || family.chars().any(char::is_control) {
                return Err(PreferencesError::InvalidFontFamily);
            } else {
                self.font_family = Some(family);
            }
        }
        // A blank path means the calendar action, like an empty font family.
        self.click_action = match std::mem::replace(&mut self.click_action, ClickAction::Calendar) {
            ClickAction::Launch(path) => {
                let path = unquoted_path(&path);
                if path.is_empty() {
                    ClickAction::Calendar
                } else if path.chars().count() > 1024 || path.chars().any(char::is_control) {
                    return Err(PreferencesError::InvalidClickPath);
                } else {
                    ClickAction::Launch(path.to_owned())
                }
            }
            ClickAction::Calendar => ClickAction::Calendar,
        };
        Ok(ValidatedPreferences {
            draft: self,
            compiled,
        })
    }
}
impl ValidatedPreferences {
    pub fn draft(&self) -> Preferences {
        self.draft.clone()
    }
    pub fn format(&self) -> &CompiledFormat {
        &self.compiled
    }
    pub fn format_source(&self) -> &str {
        &self.draft.format
    }
    pub fn monitors(&self) -> Monitors {
        self.draft.monitors
    }
    pub fn font_size_pt(&self) -> u8 {
        self.draft.font_size_pt
    }
    pub fn update_check_enabled(&self) -> bool {
        self.draft.update_check_enabled
    }
    pub fn theme(&self) -> Theme {
        self.draft.theme
    }
    pub fn font_color(&self) -> Option<FontColor> {
        self.draft.font_color
    }
    pub fn text_style(&self) -> TextStyle {
        self.draft.text_style
    }
    pub fn font_family(&self) -> Option<&str> {
        self.draft.font_family.as_deref()
    }
    pub fn click_action(&self) -> &ClickAction {
        &self.draft.click_action
    }
    pub fn cover_notifications(&self) -> bool {
        self.draft.cover_notifications
    }
}
impl TryFrom<&str> for Monitors {
    type Error = PreferencesError;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "primary" => Ok(Self::Primary),
            "all" => Ok(Self::All),
            _ => Err(PreferencesError::InvalidMonitors(value.into())),
        }
    }
}
impl TryFrom<&str> for TextAlignment {
    type Error = PreferencesError;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "left" => Ok(Self::Left),
            "center" => Ok(Self::Center),
            "right" => Ok(Self::Right),
            _ => Err(PreferencesError::InvalidAlignment(value.into())),
        }
    }
}
impl TryFrom<&str> for Theme {
    type Error = PreferencesError;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "system" => Ok(Self::System),
            "light" => Ok(Self::Light),
            "dark" => Ok(Self::Dark),
            "taskbar" => Ok(Self::TaskbarMatch),
            _ => Err(PreferencesError::InvalidTheme(value.into())),
        }
    }
}

impl PartialEq for ValidatedPreferences {
    fn eq(&self, other: &Self) -> bool {
        self.draft == other.draft
    }
}
impl Eq for ValidatedPreferences {}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_launch_path_loses_the_quotes_copy_as_path_adds() {
        assert_eq!(unquoted_path(r#" "C:\Apps\a b.exe" "#), r"C:\Apps\a b.exe");
        assert_eq!(unquoted_path(r#""unbalanced"#), r#""unbalanced"#);
        assert_eq!(unquoted_path(r#""""#), "");
    }
    #[test]
    fn defaults_and_bounds() {
        let p = Preferences::default().validate().unwrap();
        assert_eq!(p.font_size_pt(), 9);
        assert_eq!(p.monitors(), Monitors::Primary);
        assert_eq!(p.theme(), Theme::System);
        for size in [0, 5, 25, 255] {
            assert_eq!(
                Preferences {
                    font_size_pt: size,
                    ..Preferences::default()
                }
                .validate()
                .unwrap_err(),
                PreferencesError::FontSizeOutOfRange(i64::from(size))
            );
        }
        for size in [6, 24] {
            assert!(
                Preferences {
                    font_size_pt: size,
                    ..Preferences::default()
                }
                .validate()
                .is_ok()
            );
        }
    }
    #[test]
    fn formats_and_enums() {
        assert!(matches!(
            Preferences {
                format: "%n".into(),
                ..Preferences::default()
            }
            .validate(),
            Err(PreferencesError::Format(_))
        ));
        let p = Preferences {
            format: "%H\r\n%M".into(),
            ..Preferences::default()
        }
        .validate()
        .unwrap();
        assert_eq!(p.format_source(), "%H\n%M");
        assert_eq!(
            Theme::try_from("unknown"),
            Err(PreferencesError::InvalidTheme("unknown".into()))
        );
        assert_eq!(Theme::try_from("taskbar"), Ok(Theme::TaskbarMatch));
        assert_eq!(TextAlignment::try_from("right"), Ok(TextAlignment::Right));
        assert_eq!(
            TextAlignment::try_from("justify"),
            Err(PreferencesError::InvalidAlignment("justify".into()))
        );
        assert_eq!(
            Monitors::try_from("secondary"),
            Err(PreferencesError::InvalidMonitors("secondary".into()))
        );
    }
}
