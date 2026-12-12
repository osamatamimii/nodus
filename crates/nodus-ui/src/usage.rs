//! Counting which features you use (docs/specs/29-usage.md, part B): the
//! one helper every place in the UI records through, as `by: you`, with
//! `board` worked out from the project (USAGE-051). Recording returns at
//! once, and does nothing while counting is off.

use nodus_core::Nodus;
use nodus_core::usage::{Board, By};
pub use nodus_core::usage::{Feature, Kind, Via};

use crate::state::AppState;

/// One use of `feature` by you (USAGE-051), on `project_id`'s board:
/// `server` for a project on a Nodus server (`Project::server`, which the
/// core routes there), `laptop` for one of this app's own, or for no board
/// at all (Settings, the capture panel).
pub fn used(nodus: &Nodus, project_id: Option<&str>, feature: Feature, via: Via, kind: Option<Kind>) {
    let server = project_id.is_some_and(|id| nodus.projects().on_server(id).is_some());
    used_on(nodus, server, feature, via, kind);
}

/// [`used`] where it's known whether the board is a server's: a terminal
/// knows its session, not its project.
pub fn used_on(nodus: &Nodus, server: bool, feature: Feature, via: Via, kind: Option<Kind>) {
    let board = if server { Board::Server } else { Board::Laptop };
    nodus.usage().record(feature, via, kind, By::You, board);
}

impl AppState {
    /// [`used`], on the board on show.
    pub fn used(&self, feature: Feature, via: Via, kind: Option<Kind>) {
        used(&self.nodus, self.route.project_id(), feature, via, kind);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nodus_core::usage::{Recorded, Use};
    use nodus_core::{EnvSource, NodusConfig};

    const HERE: &str = "p-here";
    const THERE: &str = "p-there";

    /// A headless core whose state has a project of its own and one on a
    /// server, and that tells `tap` what it's asked to record. It counts
    /// nothing itself (no setup), which the tap doesn't mind.
    fn core(dir: &std::path::Path, tap: &Recorded) -> Nodus {
        let user_data = dir.join("userData");
        std::fs::create_dir_all(&user_data).unwrap();
        let project = |id: &str, server: Option<&str>| {
            let mut p = serde_json::json!({
                "id": id, "name": id, "repoPath": "", "color": "blue", "createdAt": 1
            });
            if let Some(server) = server {
                p["server"] = server.into();
            }
            p
        };
        let state = serde_json::json!({ "projects": [project(HERE, None), project(THERE, Some("srv-1"))] });
        std::fs::write(user_data.join("state.json"), state.to_string()).unwrap();
        Nodus::start(NodusConfig {
            env: EnvSource::Given(nodus_platform::Env::given(Default::default(), None)),
            home: dir.join("home"),
            usage_tap: Some(tap.clone()),
            ..NodusConfig::new(user_data, tokio::runtime::Handle::current())
        })
        .unwrap()
    }

    fn you(feature: Feature, via: Via, kind: Option<Kind>, board: Board) -> Use {
        Use {
            feature,
            via,
            kind,
            by: By::You,
            board,
        }
    }

    #[tokio::test]
    async fn usage_051_you_on_a_laptop_board_a_server_board_or_none() {
        let dir = tempfile::tempdir().unwrap();
        let tap = Recorded::default();
        let nodus = core(dir.path(), &tap);
        used(&nodus, Some(HERE), Feature::SessionFork, Via::Chat, None);
        used(&nodus, Some(THERE), Feature::SessionFork, Via::Chat, None);
        used(&nodus, None, Feature::CaptureSend, Via::Panel, None);
        used(&nodus, Some("gone"), Feature::Search, Via::Shortcut, None);
        used_on(&nodus, true, Feature::Attach, Via::Terminal, None);
        used_on(&nodus, false, Feature::Attach, Via::Terminal, None);
        assert_eq!(
            tap.take(),
            [
                you(Feature::SessionFork, Via::Chat, None, Board::Laptop),
                you(Feature::SessionFork, Via::Chat, None, Board::Server),
                you(Feature::CaptureSend, Via::Panel, None, Board::Laptop),
                you(Feature::Search, Via::Shortcut, None, Board::Laptop),
                you(Feature::Attach, Via::Terminal, None, Board::Server),
                you(Feature::Attach, Via::Terminal, None, Board::Laptop),
            ]
        );
    }

    /// What each place part B's sessions, chat, bar, capture and voice
    /// entries name records (USAGE-060…USAGE-083), as the code calls
    /// [`used`]: each goes through the core as it is, which drops (and
    /// fails a debug build on) a `via` or `kind` part B doesn't list, and
    /// comes back as you on the project's board.
    #[tokio::test]
    async fn usage_060_to_083_each_place_records_a_use_part_b_lists() {
        use crate::board::bar::Submission;
        use crate::voice::MicVariant;
        use Feature as F;
        use Via as V;
        let claude = Some(Kind::Claude);
        let terminal = Some(Kind::Terminal);
        let submissions = [
            Submission::Session {
                text: "a".into(),
                mentions: Vec::new(),
                attachments: Vec::new(),
            },
            Submission::Into {
                session_id: "s".into(),
                text: "a".into(),
                mentions: Vec::new(),
                attachments: Vec::new(),
            },
            Submission::View { text: "a".into() },
            Submission::Note {
                text: "a".into(),
                color: nodus_domain::FolderColor::Yellow,
            },
        ];
        let mut places: Vec<(F, V, Option<Kind>)> = vec![
            // USAGE-060: each caller of start_session, the bar, the actions rail.
            (F::SessionNew, V::Button, claude),
            (F::SessionNew, V::Grid, terminal),
            (F::SessionNew, V::Shortcut, claude),
            (F::SessionNew, V::Shortcut, terminal),
            (F::SessionNew, V::Menu, claude),
            (F::SessionNew, V::Menu, terminal),
            (F::SessionNew, V::Ring, claude),
            (F::SessionNew, V::Ring, terminal),
            (F::SessionNew, V::Bar, claude),
            // USAGE-061…USAGE-063
            (F::SessionFork, V::Chat, None),
            (F::ModelSwitch, V::Chat, None),
            (F::ModelSwitch, V::Bar, None),
            (F::PaneSplit, V::Window, None),
            (F::PaneSplit, V::Chat, None),
            (F::PaneSplit, V::Doc, None),
            // USAGE-064, USAGE-065
            (F::CardExpand, V::Shortcut, None),
            (F::CardExpand, V::Card, None),
            (F::CardExpand, V::Menu, None),
            (F::SessionArchive, V::Menu, None),
            (F::SessionArchive, V::Shortcut, None),
            (F::SessionArchive, V::Card, None),
            (F::SessionArchive, V::Selection, None),
            (F::SessionArchive, V::Window, None),
            (F::SessionArchive, V::Drag, None),
            // USAGE-066…USAGE-071
            (F::PromptQueued, V::Chat, None),
            (F::SendNow, V::Chat, None),
            (F::Attach, V::Chat, None),
            (F::Attach, V::Bar, None),
            (F::Attach, V::Terminal, None),
            (F::Attach, V::Capture, None),
            (F::Search, V::Shortcut, None),
            (F::Search, V::Menu, None),
            (F::AgentsOpen, V::Menu, None),
            (F::AgentsOpen, V::Card, None),
            (F::FocusMode, V::Menu, None),
            (F::FocusMode, V::Button, None),
            // USAGE-080…USAGE-083
            (F::BarSend, V::Bar, Some(Kind::Merge)),
            (F::CaptureSend, V::Panel, None),
            (F::Voice, V::Bar, None),
            (F::Voice, V::Ring, None),
            (F::Voice, V::Capture, None),
            (F::SpeakHere, V::Ring, None),
        ];
        // USAGE-080: what the bar sent; USAGE-082: each mic's own via.
        places.extend(submissions.iter().map(|s| (F::BarSend, V::Bar, Some(s.kind()))));
        places.extend(
            [
                MicVariant::Composer,
                MicVariant::Card,
                MicVariant::Window,
                MicVariant::Bar,
            ]
            .map(|m| (F::Voice, m.via(), None)),
        );

        records_as_you(&places).await;
    }

    /// Each of `places` through the core as it is, which drops (and fails
    /// a debug build on) a `via` or `kind` part B doesn't list: each comes
    /// back as you on the project's board, a laptop's and a server's.
    async fn records_as_you(places: &[(Feature, Via, Option<Kind>)]) {
        let dir = tempfile::tempdir().unwrap();
        let tap = Recorded::default();
        let nodus = core(dir.path(), &tap);
        for (project, board) in [(HERE, Board::Laptop), (THERE, Board::Server)] {
            for &(feature, via, kind) in places {
                used(&nodus, Some(project), feature, via, kind);
            }
            let want: Vec<Use> = places
                .iter()
                .map(|&(feature, via, kind)| you(feature, via, kind, board))
                .collect();
            assert_eq!(tap.take(), want);
        }
    }

    /// The ink's tool taken up from the dock, and with its key.
    fn ink_vias() -> (Via, Via) {
        let mut by_key = crate::board::overlays::ink::Ink::default();
        by_key.by_key = true;
        (crate::board::overlays::ink::Ink::default().via(), by_key.via())
    }

    /// The selection bar's asks, as each is made of what's picked.
    fn ask_outcomes() -> [crate::board::bar::AskOutcome; 3] {
        use crate::board::bar::AskOutcome;
        let at = nodus_board::geometry::Point { x: 0.0, y: 0.0 };
        [
            AskOutcome::Into {
                session_id: "s".into(),
                text: "a".into(),
            },
            AskOutcome::Pick { text: "a".into(), at },
            AskOutcome::Session { text: "a".into(), at },
        ]
    }

    #[test]
    fn usage_090_each_wedge_counts_as_its_own_kind() {
        use crate::board::overlays::ring::MAKES;
        let kinds: Vec<Kind> = MAKES.iter().map(|&(make, _)| make.kind()).collect();
        assert_eq!(
            kinds,
            Feature::RingPick.kinds(),
            "one kind a wedge, in the ring's order"
        );
    }

    #[test]
    fn usage_092_to_095_the_ink_counts_from_the_dock_or_its_key() {
        assert_eq!(ink_vias(), (Via::Dock, Via::Shortcut));
    }

    #[test]
    fn usage_101_an_ask_counts_by_what_came_of_it() {
        use crate::board::bar::{AskOutcome, ask_kind};
        use nodus_domain::AskKind;
        let sent: Vec<Option<Kind>> = ask_outcomes().iter().map(AskOutcome::kind).collect();
        // Claude's pick is counted once it has picked, as what it picked.
        assert_eq!(sent, [Some(Kind::Into), None, Some(Kind::Session)]);
        assert_eq!(
            [AskKind::Answer, AskKind::Change, AskKind::Session].map(ask_kind),
            [Kind::Answer, Kind::Change, Kind::Session]
        );
    }

    /// What each place part B's board, views, pages and docs entries name
    /// records (USAGE-090…USAGE-115), as the code calls [`used`] (through
    /// `BoardCanvas::used`): the ring by its wedge, the ink by how its tool
    /// was taken up, a selection ask by what came of it, the rest with the
    /// via each caller gives.
    #[tokio::test]
    async fn usage_090_to_115_each_place_records_a_use_part_b_lists() {
        use crate::board::bar::{AskOutcome, ask_kind};
        use crate::board::overlays::ring::MAKES;
        use Feature as F;
        use Via as V;
        use nodus_domain::AskKind;
        let (dock, key) = ink_vias();
        let (group, ungroup) = (Some(Kind::Group), Some(Kind::Ungroup));
        let (undo, redo) = (Some(Kind::Undo), Some(Kind::Redo));
        let mut places: Vec<(F, V, Option<Kind>)> = vec![
            // USAGE-091: the board menu and the pad's, the ring and Speak
            // here, the bar, ⌘V, the pad.
            (F::NoteNew, V::Menu, None),
            (F::NoteNew, V::Ring, None),
            (F::NoteNew, V::Bar, None),
            (F::NoteNew, V::Paste, None),
            (F::NoteNew, V::Dock, None),
            // USAGE-092: the ink's shape gesture and text click, the ring,
            // an edge dot.
            (F::ShapeAdd, dock, None),
            (F::ShapeAdd, key, None),
            (F::ShapeAdd, V::Ring, None),
            (F::ShapeAdd, V::Edge, None),
            // USAGE-093: the Arrow tool, a rail's port or an edge dot.
            (F::LinkAdd, dock, None),
            (F::LinkAdd, key, None),
            (F::LinkAdd, V::Edge, None),
            // USAGE-094, USAGE-095
            (F::PictureAdd, V::Picker, None),
            (F::PictureAdd, V::Drop, None),
            (F::PictureAdd, V::Paste, None),
            (F::InkDraw, dock, None),
            (F::InkDraw, key, None),
            // USAGE-097, USAGE-098
            (F::FrameNew, V::Menu, None),
            (F::FrameNew, V::Ring, None),
            (F::FrameNew, V::Selection, None),
            (F::FrameNew, V::Shortcut, None),
            (F::Group, V::Shortcut, group),
            (F::Group, V::Shortcut, ungroup),
            (F::Group, V::Selection, group),
            (F::Group, V::Selection, ungroup),
            (F::Group, V::Menu, group),
            (F::Group, V::Menu, ungroup),
            // USAGE-100: ⌘Z on the board or a lane's field, and in the
            // selection bar's.
            (F::Undo, V::Shortcut, undo),
            (F::Undo, V::Shortcut, redo),
            (F::Undo, V::Selection, undo),
            (F::Undo, V::Selection, redo),
            // USAGE-110, USAGE-114, USAGE-115
            (F::ViewNew, V::Menu, None),
            (F::ViewNew, V::Grid, None),
            (F::ViewNew, V::Bar, None),
            (F::ViewNew, V::Ring, None),
            (F::DocNew, V::Menu, None),
            (F::DocNew, V::Grid, None),
            (F::DocNew, V::Drop, None),
            (F::DocComment, V::Doc, None),
        ];
        // USAGE-090: each wedge; USAGE-101: each ask, as it's sent or as
        // Claude's pick ran it.
        places.extend(MAKES.iter().map(|&(make, _)| (F::RingPick, V::Ring, Some(make.kind()))));
        places.extend(
            ask_outcomes()
                .iter()
                .filter_map(AskOutcome::kind)
                .map(|kind| (F::SelectionAsk, V::Selection, Some(kind))),
        );
        places.extend(
            [AskKind::Answer, AskKind::Change, AskKind::Session]
                .map(|k| (F::SelectionAsk, V::Selection, Some(ask_kind(k)))),
        );
        records_as_you(&places).await;
    }

    /// What each of a rail's menus changes: a pace, who works its tickets,
    /// its brain, a pause, its checks.
    fn rail_settings() -> [nodus_board::rails::RailPatch; 5] {
        use nodus_board::rails::RailPatch;
        use nodus_domain::{RailMode, RailProcessor};
        [
            RailPatch {
                pace: Some(2.0),
                ..RailPatch::default()
            },
            RailPatch {
                processor: Some(RailProcessor::Session),
                ..RailPatch::default()
            },
            RailPatch {
                mode: Some(RailMode::Brain),
                ..RailPatch::default()
            },
            RailPatch {
                paused: Some(true),
                ..RailPatch::default()
            },
            RailPatch {
                checks: Some(None),
                ..RailPatch::default()
            },
        ]
    }

    #[test]
    fn usage_127_a_rail_setting_counts_as_what_its_menu_changed() {
        use crate::board::rails::setting_kind;
        use nodus_board::rails::RailPatch;
        let kinds: Vec<Option<Kind>> = rail_settings().iter().map(setting_kind).collect();
        assert_eq!(
            kinds,
            [Kind::Pace, Kind::Mode, Kind::Brain, Kind::Pause, Kind::Checks].map(Some)
        );
        // A name, a job, a spot or a size isn't a setting.
        let renamed = RailPatch {
            name: Some("Review".into()),
            job: Some("Reviews".into()),
            x: Some(1.0),
            w: Some(400.0),
            ..RailPatch::default()
        };
        assert_eq!(setting_kind(&renamed), None);
    }

    #[test]
    fn usage_126_an_arrow_counts_as_its_transfer() {
        use crate::board::rails::transfer_kind;
        use nodus_domain::Transfer;
        assert_eq!(
            [Transfer::Move, Transfer::Copy].map(transfer_kind),
            [Kind::Move, Kind::Copy]
        );
    }

    #[test]
    fn usage_135_a_new_automation_counts_where_its_dialog_opened() {
        use crate::board::tiles::automation_via;
        assert_eq!(automation_via(Some((120.0, 80.0))), Via::Menu, "the board menu's spot");
        assert_eq!(automation_via(None), Via::Grid, "the New grid");
    }

    #[test]
    fn usage_154_a_setting_counts_as_its_section() {
        use crate::settings::Section;
        let kinds: Vec<Kind> = Section::ALL.iter().filter_map(|s| s.usage_kind()).collect();
        assert_eq!(
            kinds,
            Feature::SettingsChange.kinds(),
            "one kind a section that changes settings, in the sidebar's order"
        );
        assert_eq!(Section::Phones.usage_kind(), None, "Phones changes no settings");
    }

    /// What each place part B's rails, longer work, card extras and app
    /// entries name records (USAGE-120…USAGE-159), as the code calls
    /// [`used`] (through `BoardCanvas::used`, `AppState::used` or itself):
    /// a rail setting by what changed, an arrow by its transfer, a setting
    /// by its section, a new automation by where its dialog opened, the
    /// rest with the via each caller gives.
    #[tokio::test]
    async fn usage_120_to_159_each_place_records_a_use_part_b_lists() {
        use crate::board::rails::{setting_kind, transfer_kind};
        use crate::board::tiles::automation_via;
        use crate::settings::Section;
        use Feature as F;
        use Via as V;
        use nodus_domain::Transfer;
        let (dock, key) = ink_vias();
        let (moves, copies) = (Some(transfer_kind(Transfer::Move)), Some(transfer_kind(Transfer::Copy)));
        let (laptop, server, github) = (Some(Kind::Laptop), Some(Kind::Server), Some(Kind::Github));
        let mut places: Vec<(F, V, Option<Kind>)> = vec![
            // USAGE-120, USAGE-121: the board menu and the New grid; the
            // lane's guess and field, and `Next after`.
            (F::RailNew, V::Menu, None),
            (F::RailNew, V::Grid, None),
            (F::RailDraft, V::Lane, None),
            (F::RailDraft, V::Field, None),
            (F::RailDraft, V::Arrow, None),
            // USAGE-122…USAGE-125
            (F::TicketAdd, V::Field, None),
            (F::TicketAdd, V::Card, None),
            (F::TicketAdd, V::Note, None),
            (F::TicketAdd, V::Session, None),
            (F::TicketPlay, V::Card, None),
            (F::TicketPlay, V::Menu, None),
            (F::TicketRetry, V::Menu, None),
            (F::TicketMarkDone, V::Menu, None),
            // USAGE-126: drawn from a rail to a rail, as `link_add` takes
            // it, and switched by its chip or a rail's sentence.
            (F::RailArrow, dock, moves),
            (F::RailArrow, key, moves),
            (F::RailArrow, V::Edge, moves),
            (F::RailArrow, V::Button, copies),
            (F::RailArrow, V::Menu, moves),
            // USAGE-127: Clear finished, Delete rail…, and checks asked of
            // Claude.
            (F::RailSetting, V::Menu, Some(Kind::Clear)),
            (F::RailSetting, V::Menu, Some(Kind::Delete)),
            (F::RailSetting, V::Menu, Some(Kind::Checks)),
            // USAGE-128…USAGE-136
            (F::CoordinatorNew, V::Grid, None),
            (F::ConsultantNew, V::Grid, None),
            (F::ConsultantAsk, V::Card, None),
            (F::ConsultantAsk, V::Menu, None),
            (F::ConsultantReview, V::Card, None),
            (F::GoalNew, V::Menu, None),
            (F::GoalNew, V::Grid, None),
            (F::GoalCheckIn, V::Menu, None),
            (F::AutomationRun, V::Menu, None),
            // USAGE-150…USAGE-159
            (F::DrawerOpen, V::Card, None),
            (F::ChangesOpen, V::Card, None),
            (F::ChangesOpen, V::TitleBar, None),
            (F::WhatsNew, V::Auto, None),
            (F::ProblemReport, V::Menu, None),
            (F::ProjectAdd, V::Button, laptop),
            (F::ProjectAdd, V::Menu, laptop),
            (F::ProjectAdd, V::Drop, laptop),
            (F::ProjectAdd, V::Panel, server),
            (F::ProjectAdd, V::Panel, github),
            (F::ServerConnect, V::Panel, None),
            (F::CallJoin, V::Button, None),
            (F::PhonePair, V::Panel, None),
            (F::UpdateInstall, V::Button, None),
        ];
        // USAGE-127: each menu's change, by what it changes.
        places.extend(
            rail_settings()
                .iter()
                .map(|patch| (F::RailSetting, V::Menu, setting_kind(patch))),
        );
        // USAGE-135: from the board menu's spot, or the New grid.
        places.extend([Some((0.0, 0.0)), None].map(|at| (F::AutomationNew, automation_via(at), None)));
        // USAGE-154: each section that changes settings.
        places.extend(
            Section::ALL
                .iter()
                .filter_map(|s| s.usage_kind())
                .map(|kind| (F::SettingsChange, V::Panel, Some(kind))),
        );
        records_as_you(&places).await;
    }

    /// The code outside tests in these crates' `src`: each file up to its
    /// first `#[cfg(test)]`, and no test-only file (`core_tests.rs`).
    fn code_of(crates: &[&str]) -> String {
        fn walk(dir: &std::path::Path, out: &mut String) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if path.is_dir() {
                    walk(&path, out);
                } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    out.push_str(text.split("#[cfg(test)]").next().unwrap_or_default());
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut out = String::new();
        for name in crates {
            walk(&root.join(name).join("src"), &mut out);
        }
        out
    }

    /// Whether `code` names `feature`, as `Feature::Name` or `F::Name`.
    fn names(code: &str, feature: Feature) -> bool {
        let name = format!("{feature:?}");
        ["Feature::", "F::"].iter().any(|prefix| {
            let needle = format!("{prefix}{name}");
            code.match_indices(&needle).any(|(at, _)| {
                let word = |c: char| c.is_alphanumeric() || c == '_';
                !code[..at].ends_with(word) && !code[at + needle.len()..].starts_with(word)
            })
        })
    }

    /// USAGE-050: every feature is recorded somewhere: by you, where the
    /// app's code (nodus-ui, or nodus-core's schedules and quit) names it
    /// outside tests, or, marked here, only by Claude, in nodus-tools'
    /// `counts` (USAGE-170). A new feature fails this until it's wired or
    /// marked.
    #[test]
    fn usage_050_every_feature_is_recorded_somewhere() {
        use Feature as F;
        const ONLY_BY_CLAUDE: [Feature; 7] = [
            F::DrawingEdit,
            F::BoardChange,
            F::BoardLook,
            F::PageShow,
            F::VisualShow,
            F::FormAsk,
            F::CoordinatorMessage,
        ];
        let yours = code_of(&["nodus-ui", "nodus-core"]);
        let claudes = code_of(&["nodus-tools"]);
        for &feature in Feature::ALL {
            let name = feature.as_str();
            if ONLY_BY_CLAUDE.contains(&feature) {
                assert!(
                    !names(&yours, feature),
                    "{name} is marked as Claude's only, but the app records it"
                );
                assert!(
                    names(&claudes, feature),
                    "{name} is marked as Claude's, but no tool records it"
                );
            } else {
                assert!(
                    names(&yours, feature),
                    "nothing in the app records {name}: wire it where part B says, or mark it as only Claude's"
                );
            }
        }
    }
}
