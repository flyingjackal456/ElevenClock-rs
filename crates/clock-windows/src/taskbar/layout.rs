//! Shareable tray inventory. Only fixed shell class and automation ID values
//! can cross the helper protocol. Parent indices refer to this filtered list.
use super::{candidate::CandidateElement, protocol::RectWire};
use serde::{Deserialize, Serialize};

pub const MAX_ELEMENTS: usize = 32;

macro_rules! properties {
    ($name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
        pub enum $name {
            $(#[serde(rename = $text)] $variant),+
        }

        impl $name {
            fn parse(value: &str) -> Option<Self> {
                match value {
                    $($text => Some(Self::$variant),)+
                    _ => None,
                }
            }

            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)+
                }
            }
        }
    };
}

properties!(Class {
    Primary => "Shell_TrayWnd",
    Secondary => "Shell_SecondaryTrayWnd",
    SplitClock => "SystemTray.OmniButtonLeft",
    MergedClock => "SystemTray.OmniButton",
    Bell => "SystemTray.OmniButtonRight",
    ShowDesktop => "SystemTray.ShowDesktopButton",
    TrayButton => "SystemTray.NormalButton",
    Text => "TextBlock",
});

properties!(AutomationId {
    TrayIcon => "SystemTrayIcon",
    ShowDesktop => "ShowDesktop",
    Time => "TimeInnerTextBlock",
    Date => "DateInnerTextBlock",
    Glyph => "InnerTextBlock",
});

impl Class {
    fn is_clock(self) -> bool {
        matches!(self, Self::SplitClock | Self::MergedClock)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Element {
    pub class: Class,
    pub automation_id: Option<AutomationId>,
    pub parent: Option<usize>,
    pub rect: Option<RectWire>,
    pub offscreen: bool,
}

pub fn capture(elements: &[CandidateElement], shell_pid: u32) -> Vec<Element> {
    let mut layout: Vec<Element> = Vec::new();
    let mut indices = vec![None; elements.len()];
    for (index, element) in elements.iter().enumerate() {
        if layout.len() == MAX_ELEMENTS {
            break;
        }
        let Some(class) = Class::parse(&element.class) else {
            continue;
        };
        if u32::try_from(element.process_id) != Ok(shell_pid) {
            continue;
        }
        let parent = element
            .parent
            .and_then(|i| indices.get(i).copied().flatten());
        let id = AutomationId::parse(&element.automation_id);
        let automation_id = match (class, id) {
            (Class::Text, Some(AutomationId::Time | AutomationId::Date | AutomationId::Glyph))
                if parent.is_some_and(|i: usize| layout[i].class.is_clock()) =>
            {
                id
            }
            (Class::Text, _) => continue,
            (Class::ShowDesktop, Some(AutomationId::ShowDesktop | AutomationId::TrayIcon))
            | (
                Class::SplitClock | Class::MergedClock | Class::Bell,
                Some(AutomationId::TrayIcon),
            ) => id,
            _ => None,
        };
        indices[index] = Some(layout.len());
        layout.push(Element {
            class,
            automation_id,
            parent,
            rect: element.rect.map(super::protocol::rect_to_wire),
            offscreen: element.offscreen,
        });
    }
    layout
}
