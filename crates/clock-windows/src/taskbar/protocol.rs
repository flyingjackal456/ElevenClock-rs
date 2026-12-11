//! Wire contract between the app and its private discovery helper.
//!
//! The helper owns every HWND-adjacent blocking call and COM interface; only this
//! value-only JSON crosses the process boundary. The parent trusts none of it:
//! the envelope must match the requested generation, sizes are bounded, rectangles
//! are re-validated through `PhysicalRect::new`, and a clock rectangle is only
//! accepted after the same geometric validation as the native discovery.
use super::{candidate, geometry, layout};
use crate::runtime::{DiscoveryFailure, ShellIdentity};
use clock_core::{
    DiscoveryStrategy, MonitorId, PhysicalRect, ShellGeneration, TaskbarId, TaskbarKey,
    TaskbarSnapshot, TaskbarVisibility,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const SCHEMA: u64 = 3;
/// A real report is a few hundred bytes per taskbar. Anything near this bound is
/// a misbehaving helper, not data.
pub const MAX_OUTPUT_BYTES: u64 = 256 * 1024;
pub const MAX_TASKBARS: usize = 16;
pub const MAX_ADJACENT: usize = 64;

/// `[left, top, width, height]` in signed physical pixels.
pub type RectWire = [i64; 4];

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ShellRecord {
    pub pid: u32,
    pub started: u64,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClockRecord {
    pub rect: RectWire,
    /// The Show Desktop button, when present: the cover strip's right bound.
    pub show_desktop: Option<RectWire>,
    pub adjacent: Vec<RectWire>,
    pub exclusions_complete: bool,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskbarRecord {
    pub id: u64,
    /// The helper's window handle, kept only by the UI thread's native layer and
    /// revalidated (class, owning process) before every use.
    pub hwnd: u64,
    pub taskbar: RectWire,
    pub monitor_id: u64,
    pub monitor: RectWire,
    pub dpi: u32,
    pub primary: bool,
    pub visible: bool,
    pub clock: Option<ClockRecord>,
    pub refusal: Option<candidate::Refusal>,
    pub layout: Vec<layout::Element>,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub schema: u64,
    pub generation: u64,
    pub shell: Option<ShellRecord>,
    pub taskbars: Vec<TaskbarRecord>,
}

/// A validated report: snapshots for the reducer, plus the native layer's private
/// handle table (never part of a core event).
#[derive(Debug)]
pub struct Parsed {
    pub shell: Option<ShellIdentity>,
    pub snapshots: Vec<TaskbarSnapshot>,
    pub handles: Vec<(TaskbarKey, u64)>,
    pub refusals: BTreeMap<u64, RefusedClock>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefusedClock {
    pub reason: Refusal,
    pub layout: Vec<layout::Element>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    Selection(candidate::Refusal),
    Geometry(geometry::Rejection),
}

impl Refusal {
    pub fn description(self) -> &'static str {
        match self {
            Self::Selection(reason) => reason.description(),
            Self::Geometry(reason) => reason.description(),
        }
    }
}

pub fn rect_to_wire(rect: PhysicalRect) -> RectWire {
    [
        i64::from(rect.left()),
        i64::from(rect.top()),
        i64::from(rect.width()),
        i64::from(rect.height()),
    ]
}
fn rect_from_wire(wire: RectWire) -> Result<PhysicalRect, DiscoveryFailure> {
    let edge = |value: i64| {
        i32::try_from(value).map_err(|_| rejected("rectangle edge outside the 32-bit range"))
    };
    PhysicalRect::new(
        edge(wire[0])?,
        edge(wire[1])?,
        edge(wire[2])?,
        edge(wire[3])?,
    )
    .map_err(|_| rejected("invalid rectangle"))
}
fn rejected(why: &str) -> DiscoveryFailure {
    DiscoveryFailure::Rejected(why.into())
}

/// Decide a taskbar's clock rectangle: geometric validation of the candidate.
/// The decision is the parent's, not the helper's.
fn clock_rect(
    snapshot: &TaskbarSnapshot,
    generation: ShellGeneration,
    record: &ClockRecord,
) -> Result<Result<PhysicalRect, geometry::Rejection>, DiscoveryFailure> {
    if record.adjacent.len() > MAX_ADJACENT {
        return Err(rejected("too many neighbouring controls"));
    }
    let candidate = rect_from_wire(record.rect)?;
    let adjacent = record
        .adjacent
        .iter()
        .map(|wire| rect_from_wire(*wire))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(geometry::validate_candidate(
        snapshot,
        generation,
        candidate,
        &adjacent,
        record.exclusions_complete,
    )
    .map(|()| candidate))
}

pub fn parse_report(bytes: &[u8], requested: ShellGeneration) -> Result<Parsed, DiscoveryFailure> {
    if bytes.len() as u64 > MAX_OUTPUT_BYTES {
        return Err(rejected("oversized output"));
    }
    let report: Report = serde_json::from_slice(bytes).map_err(|_| rejected("malformed output"))?;
    if report.schema != SCHEMA {
        return Err(rejected("unsupported schema"));
    }
    if report.generation != requested.0 {
        return Err(rejected("generation mismatch"));
    }
    if report.taskbars.len() > MAX_TASKBARS {
        return Err(rejected("too many taskbars"));
    }
    let mut ids = BTreeSet::new();
    let mut snapshots = Vec::with_capacity(report.taskbars.len());
    let mut handles = Vec::with_capacity(report.taskbars.len());
    let mut refusals = BTreeMap::new();
    for record in report.taskbars {
        if !ids.insert(record.id) {
            return Err(rejected("duplicate taskbar id"));
        }
        let key = TaskbarKey {
            generation: requested,
            id: TaskbarId(record.id),
        };
        let mut snapshot = TaskbarSnapshot {
            key,
            taskbar_rect: rect_from_wire(record.taskbar)?,
            clock_rect: None,
            show_desktop: None,
            monitor: MonitorId(record.monitor_id),
            monitor_rect: rect_from_wire(record.monitor)?,
            dpi: record.dpi,
            primary: record.primary,
            visibility: if record.visible {
                TaskbarVisibility::Visible
            } else {
                TaskbarVisibility::Hidden
            },
            strategy: DiscoveryStrategy::UiAutomation,
        };
        if record.layout.len() > layout::MAX_ELEMENTS {
            return Err(rejected("oversized tray layout"));
        }
        for (index, element) in record.layout.iter().enumerate() {
            if element.parent.is_some_and(|parent| parent >= index) {
                return Err(rejected("invalid tray layout parent"));
            }
            if let Some(rect) = element.rect {
                rect_from_wire(rect)?;
            }
        }
        let refusal = match (&record.clock, record.refusal) {
            (Some(clock), None) => match clock_rect(&snapshot, requested, clock)? {
                Ok(rect) => {
                    snapshot.clock_rect = Some(rect);
                    None
                }
                Err(reason) => Some(Refusal::Geometry(reason)),
            },
            (None, Some(reason)) => Some(Refusal::Selection(reason)),
            _ => return Err(rejected("expected a clock candidate or refusal")),
        };
        if let Some(reason) = refusal {
            refusals.insert(
                record.id,
                RefusedClock {
                    reason,
                    layout: record.layout,
                },
            );
        }
        snapshot.show_desktop = record
            .clock
            .as_ref()
            .and_then(|clock| clock.show_desktop)
            .map(rect_from_wire)
            .transpose()
            .map_err(|_| rejected("malformed Show Desktop rectangle"))?;
        snapshots.push(snapshot);
        handles.push((key, record.hwnd));
    }
    Ok(Parsed {
        shell: report.shell.map(|s| ShellIdentity {
            pid: s.pid,
            started: s.started,
        }),
        snapshots,
        handles,
        refusals,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn report(generation: u64) -> serde_json::Value {
        json!({
            "schema": 3, "generation": generation,
            "shell": {"pid": 4242, "started": 133_000_000_000_000_000u64},
            "taskbars": [{
                "id": 1, "hwnd": 65_538, "taskbar": [-1920, 1032, 1920, 48],
                "monitor_id": 1, "monitor": [-1920, 0, 1920, 1080], "dpi": 144,
                "primary": false, "visible": true,
                "layout": [],
                "clock": {
                    "rect": [-120, 1032, 100, 48],
                    "adjacent": [[-20, 1032, 20, 48]],
                    "exclusions_complete": true
                }
            }]
        })
    }
    fn parse(value: &serde_json::Value, generation: u64) -> Result<Parsed, DiscoveryFailure> {
        parse_report(value.to_string().as_bytes(), ShellGeneration(generation))
    }

    #[test]
    fn a_perfect_candidate_yields_a_snapshot_with_its_identity_and_handle() {
        let parsed = parse(&report(7), 7).unwrap();
        assert_eq!(parsed.snapshots.len(), 1);
        assert_eq!(
            parsed.snapshots[0].strategy,
            DiscoveryStrategy::UiAutomation
        );
        assert_eq!(
            parsed.shell,
            Some(ShellIdentity {
                pid: 4242,
                started: 133_000_000_000_000_000
            })
        );
        assert_eq!(parsed.handles, vec![(parsed.snapshots[0].key, 65_538)]);
    }

    #[test]
    fn a_clock_rectangle_still_requires_geometric_validation() {
        let parsed = parse(&report(7), 7).unwrap();
        assert_eq!(
            parsed.snapshots[0].clock_rect,
            Some(PhysicalRect::new(-120, 1032, 100, 48).unwrap())
        );
        // Overlap with a neighbour, an incomplete inventory, or a rectangle
        // outside the taskbar each remove the rectangle rather than guessing.
        for (field, value, reason) in [
            (
                "adjacent",
                json!([[-40, 1032, 40, 48]]),
                geometry::Rejection::AdjacentControlOverlap,
            ),
            (
                "exclusions_complete",
                json!(false),
                geometry::Rejection::IncompleteExclusions,
            ),
            (
                "rect",
                json!([-120, 1000, 100, 48]),
                geometry::Rejection::OutsideTaskbar,
            ),
        ] {
            let mut bad = report(7);
            bad["taskbars"][0]["clock"][field] = value;
            let parsed = parse(&bad, 7).unwrap();
            assert_eq!(parsed.snapshots[0].clock_rect, None, "{field}");
            assert_eq!(parsed.refusals[&1].reason, Refusal::Geometry(reason));
        }
    }

    #[test]
    fn selection_refusal_carries_only_allowlisted_layout_fields() {
        let mut value = report(7);
        let bar = &mut value["taskbars"][0];
        bar["clock"] = json!(null);
        bar["refusal"] = json!("ExtraVisibleContent");
        bar["layout"] = json!([{
            "class": "SystemTray.OmniButtonLeft", "automation_id": "SystemTrayIcon",
            "parent": null, "rect": [-120, 1032, 100, 48], "offscreen": false,
        }]);
        let parsed = parse(&value, 7).unwrap();
        assert_eq!(parsed.snapshots[0].clock_rect, None);
        let refusal = &parsed.refusals[&1];
        assert_eq!(
            refusal.reason,
            Refusal::Selection(candidate::Refusal::ExtraVisibleContent)
        );
        assert_eq!(refusal.layout.len(), 1);
        for (field, invalid) in [
            ("automation_id", json!("Appid: PrivateApp")),
            ("class", json!("Private Window Title")),
            ("name", json!("Private Window Title")),
            ("parent", json!(1)),
        ] {
            let mut bad = value.clone();
            bad["taskbars"][0]["layout"][0][field] = invalid;
            assert!(parse(&bad, 7).is_err(), "{field}");
        }
    }

    #[test]
    fn stale_and_foreign_envelopes_are_rejected() {
        assert!(matches!(
            parse(&report(6), 7),
            Err(DiscoveryFailure::Rejected(_))
        ));
        let mut other_schema = report(7);
        other_schema["schema"] = json!(1);
        assert!(parse(&other_schema, 7).is_err());
        assert!(parse_report(b"", ShellGeneration(7)).is_err());
        assert!(parse_report(b"{not json", ShellGeneration(7)).is_err());
        assert!(
            parse_report(
                &vec![b' '; (MAX_OUTPUT_BYTES + 1) as usize],
                ShellGeneration(7)
            )
            .is_err()
        );
    }

    #[test]
    fn malformed_content_is_rejected_atomically() {
        type Mutation = Box<dyn Fn(&mut serde_json::Value)>;
        let cases: Vec<Mutation> = vec![
            Box::new(|v| v["taskbars"][0]["taskbar"] = json!([0, 0, 0, 10])),
            Box::new(|v| v["taskbars"][0]["taskbar"] = json!([0, 0, 10])),
            Box::new(|v| v["taskbars"][0]["monitor"] = json!([i64::MAX, 0, 10, 10])),
            Box::new(|v| v["taskbars"][0]["dpi"] = json!(-1)),
            Box::new(|v| v["unexpected"] = json!(true)),
            Box::new(|v| {
                let first = v["taskbars"][0].clone();
                v["taskbars"].as_array_mut().unwrap().push(first);
            }),
            Box::new(|v| {
                let first = v["taskbars"][0].clone();
                let list = v["taskbars"].as_array_mut().unwrap();
                for id in 2..=(MAX_TASKBARS as u64 + 1) {
                    let mut next = first.clone();
                    next["id"] = json!(id);
                    list.push(next);
                }
            }),
        ];
        for (index, mutate) in cases.iter().enumerate() {
            let mut value = report(7);
            mutate(&mut value);
            assert!(parse(&value, 7).is_err(), "case {index}");
        }
    }

    #[test]
    fn no_taskbars_and_no_shell_are_representable() {
        let value = json!({"schema": 3, "generation": 3, "shell": null, "taskbars": []});
        let parsed = parse(&value, 3).unwrap();
        assert!(parsed.snapshots.is_empty());
        assert_eq!(parsed.shell, None);
    }
}
