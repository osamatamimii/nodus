//! USAGE-014: every value of every property is one the spec lists. This
//! builds every value of every enum and every range, as events, and fails on
//! any property key or value that isn't on the spec's lists, so no free text
//! can get out.

use std::collections::BTreeSet;

use nodus_usage::{
    Arch, Board, By, Cards, Daily, Event, Feature, Few, HoursOpen, Kind, Machine, Os, Projects, Prompts,
    ServerProjects, Use, Via,
};
use serde_json::Value;

const SPEC: &str = include_str!("../../../docs/specs/29-usage.md");

/// The spec's lists, as it writes them.
const FEATURES: &[&str] = &[
    "session_new",
    "session_fork",
    "model_switch",
    "pane_split",
    "card_expand",
    "session_archive",
    "prompt_queued",
    "send_now",
    "attach",
    "search",
    "agents_open",
    "focus_mode",
    "bar_send",
    "capture_send",
    "voice",
    "speak_here",
    "ring_pick",
    "note_new",
    "shape_add",
    "link_add",
    "picture_add",
    "ink_draw",
    "drawing_edit",
    "frame_new",
    "group",
    "board_change",
    "undo",
    "selection_ask",
    "board_look",
    "view_new",
    "page_show",
    "visual_show",
    "form_ask",
    "doc_new",
    "doc_comment",
    "rail_new",
    "rail_draft",
    "ticket_add",
    "ticket_play",
    "ticket_retry",
    "ticket_mark_done",
    "rail_arrow",
    "rail_setting",
    "coordinator_new",
    "coordinator_message",
    "consultant_new",
    "consultant_ask",
    "consultant_review",
    "goal_new",
    "goal_check_in",
    "automation_new",
    "automation_run",
    "drawer_open",
    "changes_open",
    "whats_new",
    "problem_report",
    "settings_change",
    "project_add",
    "server_connect",
    "call_join",
    "phone_pair",
    "update_install",
];
const VIAS: &[&str] = &[
    "button",
    "shortcut",
    "menu",
    "ring",
    "bar",
    "grid",
    "tool",
    "chat",
    "window",
    "doc",
    "drag",
    "terminal",
    "capture",
    "panel",
    "card",
    "field",
    "selection",
    "dock",
    "edge",
    "paste",
    "picker",
    "drop",
    "lane",
    "arrow",
    "note",
    "session",
    "brain",
    "schedule",
    "auto",
    "title_bar",
];
const KINDS: &[&str] = &[
    "claude",
    "terminal",
    "new_session",
    "into_session",
    "view",
    "note",
    "merge",
    "session",
    "shape",
    "text",
    "frame",
    "mic",
    "group",
    "ungroup",
    "undo",
    "redo",
    "answer",
    "change",
    "into",
    "move",
    "copy",
    "pace",
    "mode",
    "brain",
    "pause",
    "clear",
    "delete",
    "checks",
    "appearance",
    "capture_voice",
    "notifications",
    "updates",
    "servers",
    "privacy",
    "laptop",
    "server",
    "github",
];
const BY: &[&str] = &["you", "claude"];
const BOARD: &[&str] = &["laptop", "server"];
const HOURS_OPEN: &[&str] = &["<1", "1-4", "4-8", "8+"];
const PROMPTS: &[&str] = &["0", "1-10", "11-50", "51-200", "201+"];
const CARDS: &[&str] = &["0", "1-5", "6-20", "21-50", "51+"];
const PROJECTS: &[&str] = &["1", "2-5", "6+"];
const SERVER_PROJECTS: &[&str] = &["0", "1", "2+"];
const FEW: &[&str] = &["0", "1-3", "4+"];
const OS: &[&str] = &["macos", "windows"];
const ARCH: &[&str] = &["arm64", "x86_64"];

fn set(values: &[&'static str]) -> BTreeSet<&'static str> {
    values.iter().copied().collect()
}

fn strs<T: Copy>(all: &[T], as_str: fn(T) -> &'static str) -> Vec<&'static str> {
    all.iter().map(|v| as_str(*v)).collect()
}

/// Each listed value, as the spec writes it: in backticks.
fn in_spec(list: &str, values: &[&str]) {
    for value in values {
        assert!(
            SPEC.contains(&format!("`{value}`")),
            "{list} `{value}` isn't in the spec"
        );
    }
}

#[test]
fn usage_014_the_enums_hold_the_specs_values_and_only_those() {
    let lists: [(&str, Vec<&str>, &[&str]); 13] = [
        ("feature", strs(Feature::ALL, Feature::as_str), FEATURES),
        ("via", strs(Via::ALL, Via::as_str), VIAS),
        ("kind", strs(Kind::ALL, Kind::as_str), KINDS),
        ("by", strs(By::ALL, By::as_str), BY),
        ("board", strs(Board::ALL, Board::as_str), BOARD),
        ("hours_open", strs(HoursOpen::ALL, HoursOpen::as_str), HOURS_OPEN),
        ("prompts", strs(Prompts::ALL, Prompts::as_str), PROMPTS),
        ("cards", strs(Cards::ALL, Cards::as_str), CARDS),
        ("projects", strs(Projects::ALL, Projects::as_str), PROJECTS),
        (
            "server_projects",
            strs(ServerProjects::ALL, ServerProjects::as_str),
            SERVER_PROJECTS,
        ),
        ("rails and views", strs(Few::ALL, Few::as_str), FEW),
        ("os", strs(Os::ALL, Os::as_str), OS),
        ("arch", strs(Arch::ALL, Arch::as_str), ARCH),
    ];
    for (name, ours, spec) in lists {
        assert_eq!(ours, spec, "{name}: the values, in the spec's order");
        in_spec(name, spec);
    }
}

/// Part B's entry for a feature: its bullet, `- **USAGE-NNN** `feature``.
fn entry(feature: &str) -> &'static str {
    SPEC.lines()
        .find(|line| line.starts_with("- **USAGE-") && line.contains(&format!("** `{feature}`")))
        .unwrap_or_else(|| panic!("no entry for `{feature}` in part B"))
}

/// The spec's values in an entry's clause, from `word` to where the clause ends.
fn clause<'a>(entry: &str, word: &str, from: &'a [&'a str]) -> BTreeSet<&'a str> {
    let Some(start) = entry.find(&format!(" {word} `")) else {
        return BTreeSet::new();
    };
    let rest = &entry[start + word.len() + 1..];
    let end = [", via", ", kind", ":", ". "]
        .iter()
        .filter_map(|stop| rest.find(stop))
        .min()
        .unwrap_or(rest.len());
    let clause = &rest[..end];
    from.iter()
        .copied()
        .filter(|value| clause.contains(&format!("`{value}`")))
        .collect()
}

#[test]
fn usage_050_each_feature_takes_the_vias_and_kinds_its_entry_lists() {
    let mut vias = BTreeSet::new();
    let mut kinds = BTreeSet::new();
    for feature in Feature::ALL {
        let entry = entry(feature.as_str());
        let ours: BTreeSet<&str> = feature.vias().iter().map(|v| v.as_str()).collect();
        assert_eq!(ours, clause(entry, "via", VIAS), "{}'s vias", feature.as_str());
        let ours: BTreeSet<&str> = feature.kinds().iter().map(|k| k.as_str()).collect();
        assert_eq!(ours, clause(entry, "kind", KINDS), "{}'s kinds", feature.as_str());
        vias.extend(feature.vias().iter().map(|v| v.as_str()));
        kinds.extend(feature.kinds().iter().map(|k| k.as_str()));
    }
    assert_eq!(vias, set(VIAS), "every via is some feature's");
    assert_eq!(kinds, set(KINDS), "every kind is some feature's");
    // A feature with kinds always has one, and one without never does.
    assert!(Feature::SessionNew.allows(Via::Bar, Some(Kind::Claude)));
    assert!(!Feature::SessionNew.allows(Via::Bar, None));
    assert!(!Feature::SessionNew.allows(Via::Chat, Some(Kind::Claude)));
    assert!(!Feature::NoteNew.allows(Via::Menu, Some(Kind::Note)));
    assert!(Feature::NoteNew.allows(Via::Menu, None));
}

/// Fails on any key or value an event holds that the spec doesn't list.
fn check(json: &Value, distinct_id: &str) {
    let event = json.as_object().unwrap();
    let keys: BTreeSet<&str> = event.keys().map(String::as_str).collect();
    assert_eq!(keys, set(&["event", "distinct_id", "timestamp", "uuid", "properties"]));
    assert_eq!(json["distinct_id"], distinct_id);
    let timestamp = json["timestamp"].as_str().unwrap();
    assert!(
        timestamp.len() == 24 && timestamp.ends_with('Z') && timestamp.as_bytes()[19] == b'.',
        "{timestamp}"
    );
    assert!(uuid::Uuid::parse_str(json["uuid"].as_str().unwrap()).is_ok());
    let properties = json["properties"].as_object().unwrap();
    let own: &[(&str, &[&str])] = match json["event"].as_str().unwrap() {
        "feature_used" => &[
            ("feature", FEATURES),
            ("via", VIAS),
            ("kind", KINDS),
            ("by", BY),
            ("board", BOARD),
        ],
        "app_daily" => &[
            ("hours_open", HOURS_OPEN),
            ("prompts", PROMPTS),
            ("cards", CARDS),
            ("projects", PROJECTS),
            ("server_projects", SERVER_PROJECTS),
            ("rails", FEW),
            ("views", FEW),
        ],
        other => panic!("an event the spec doesn't list: {other}"),
    };
    for (key, value) in properties {
        let key = key.as_str();
        match key {
            "app_version" => {
                let version = value.as_str().unwrap();
                assert!(
                    version.split('.').count() == 3 && version.split('.').all(|n| n.parse::<u32>().is_ok()),
                    "{version}"
                );
            }
            "os" => assert!(OS.contains(&value.as_str().unwrap())),
            "os_version" => assert!(value.as_str().unwrap().parse::<u32>().is_ok(), "{value}"),
            "arch" => assert!(ARCH.contains(&value.as_str().unwrap())),
            "$geoip_disable" => assert_eq!(value, &Value::Bool(true)),
            _ => {
                let (_, values) = own
                    .iter()
                    .find(|(name, _)| *name == key)
                    .unwrap_or_else(|| panic!("a property the spec doesn't list: {key}"));
                let value = value
                    .as_str()
                    .unwrap_or_else(|| panic!("{key} isn't one of its values"));
                assert!(values.contains(&value), "{key}: {value} isn't one of its values");
            }
        }
    }
    for always in ["app_version", "os", "os_version", "arch", "$geoip_disable"] {
        assert!(properties.contains_key(always), "{always}");
    }
    assert!(!properties.contains_key("$ip"));
}

#[test]
fn usage_014_no_event_holds_a_key_or_value_the_spec_doesnt_list() {
    let id = uuid::Uuid::new_v4().to_string();
    // Both OSes wherever this runs, and this machine where the app counts.
    let machines = [
        Some(Machine {
            app_version: "1.0.63",
            os: Os::Macos,
            os_version: 26,
            arch: Arch::Arm64,
        }),
        Some(Machine {
            app_version: "1.0.63",
            os: Os::Windows,
            os_version: 11,
            arch: Arch::X86_64,
        }),
        Machine::current("1.0.63"),
    ];
    let mut checked = 0;
    for machine in machines.iter().flatten() {
        for &feature in Feature::ALL {
            let kinds: Vec<Option<Kind>> = match feature.kinds() {
                [] => vec![None],
                kinds => kinds.iter().copied().map(Some).collect(),
            };
            for &via in feature.vias() {
                for &kind in &kinds {
                    for &by in By::ALL {
                        for &board in Board::ALL {
                            let used = Use {
                                feature,
                                via,
                                kind,
                                by,
                                board,
                            };
                            let uuid = uuid::Uuid::new_v4().to_string();
                            let json = Event::FeatureUsed(used).to_json(&id, machine, 1.8e12, &uuid);
                            check(&json, &id);
                            checked += 1;
                        }
                    }
                }
            }
        }
        // Every value of each range, the rest as they were.
        let base = Daily {
            hours_open: None,
            prompts: None,
            cards: Cards::Zero,
            projects: Projects::One,
            server_projects: ServerProjects::Zero,
            rails: Few::Zero,
            views: Few::Zero,
        };
        let mut days = vec![base];
        days.extend(
            HoursOpen::ALL
                .iter()
                .zip(Prompts::ALL.iter().cycle())
                .map(|(&h, &p)| Daily {
                    hours_open: Some(h),
                    prompts: Some(p),
                    ..base
                }),
        );
        days.extend(Prompts::ALL.iter().map(|&p| Daily {
            hours_open: Some(HoursOpen::UnderOne),
            prompts: Some(p),
            ..base
        }));
        days.extend(Cards::ALL.iter().map(|&cards| Daily { cards, ..base }));
        days.extend(Projects::ALL.iter().map(|&projects| Daily { projects, ..base }));
        days.extend(ServerProjects::ALL.iter().map(|&server_projects| Daily {
            server_projects,
            ..base
        }));
        days.extend(Few::ALL.iter().map(|&rails| Daily { rails, ..base }));
        days.extend(Few::ALL.iter().map(|&views| Daily { views, ..base }));
        for daily in days {
            let uuid = uuid::Uuid::new_v4().to_string();
            check(&Event::AppDaily(daily).to_json(&id, machine, 1.8e12, &uuid), &id);
            checked += 1;
        }
    }
    // Every feature, by each of you and Claude, on each board, on both OSes.
    let floor = 2 * Feature::ALL.len() * By::ALL.len() * Board::ALL.len();
    assert!(checked >= floor, "{checked} < {floor}");
}
