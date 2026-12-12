//! App-wide preferences.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::session::{SessionEffort, SessionModel};

string_enum! {
    /// The app's appearance.
    pub enum ThemePreference {
        /// Follows the system appearance.
        System = "system",
        Light = "light",
        Dark = "dark",
    }
}

/// App-wide preferences, persisted with the rest of the state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub theme: ThemePreference,
    /// Download new versions in the background and install them when the app quits.
    pub auto_update: bool,
    /// While the app is in the background, notify when a session needs the user or finishes.
    pub notify: bool,
    /// Count the sessions waiting on the user on the Dock icon.
    pub dock_badge: bool,
    /// Keep the project rail out beside the board, instead of sliding it in from the window's left edge.
    pub pin_project_rail: bool,
    /// Once offered focus mode. Focus is always offered now (UI-299), so
    /// this is read nowhere, only written back as it was read.
    pub focus_feature: bool,
    /// The title bar's Focus switch: show only the projects in focus, in the grid and the rail.
    pub focus_mode: bool,
    /// Double-tapping Shift in any app opens the floating capture panel.
    pub capture: bool,
    /// Once made a mouse's wheel zoom the board (added after 1.0.7). The
    /// wheel always pans now (BOARD-179), so this is read nowhere. Written
    /// only when off, so a file that never turned it off is written back as
    /// it was read.
    #[serde(default = "on", skip_serializing_if = "is_on")]
    pub wheel_zoom: bool,
    /// Start Claude sessions with Claude Code's Remote Control, so the user
    /// can answer them from the Claude app (SESS-216). Added after 1.0.22
    /// and written only when on.
    #[serde(default, skip_serializing_if = "is_off")]
    pub remote_control: bool,
    /// Building main on this Mac and offering it as an update (30
    /// EDGE-002). Added after 1.0.61 and written only once it's set.
    #[serde(default, skip_serializing_if = "EdgeBuilds::is_unset")]
    pub edge_builds: EdgeBuilds,
    /// Count which features get used (29 USAGE-002). Added after 1.0.63
    /// and written only when off, as `wheelZoom` is.
    #[serde(default = "on", skip_serializing_if = "is_on")]
    pub count_usage: bool,
    /// Settings this version doesn't know, written back as they were read.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for AppSettings {
    /// What a fresh install starts with.
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            auto_update: true,
            notify: true,
            dock_badge: true,
            pin_project_rail: false,
            focus_feature: false,
            focus_mode: false,
            capture: true,
            wheel_zoom: true,
            remote_control: false,
            edge_builds: EdgeBuilds::default(),
            count_usage: true,
            extra: Map::new(),
        }
    }
}

impl AppSettings {
    /// The model the prompt bar starts sessions on (MODEL-020): a
    /// [`SessionModel`] alias in `sessionModel`, kept with the settings this
    /// version doesn't know, as a card's model is. None is Claude Code's default.
    pub fn session_model(&self) -> Option<SessionModel> {
        self.extra
            .get(SESSION_MODEL)
            .and_then(Value::as_str)
            .and_then(SessionModel::parse)
    }

    /// The effort the prompt bar starts sessions on, in `sessionEffort`.
    pub fn session_effort(&self) -> Option<SessionEffort> {
        self.extra
            .get(SESSION_EFFORT)
            .and_then(Value::as_str)
            .and_then(SessionEffort::parse)
    }

    /// A patch's model and effort for new sessions, set here as the core
    /// keeps them: an empty string is none.
    pub fn merge_session_choice(&mut self, patch: &SettingsPatch) {
        for (key, value) in [
            (SESSION_MODEL, &patch.session_model),
            (SESSION_EFFORT, &patch.session_effort),
        ] {
            if let Some(value) = value {
                self.extra.insert(key.into(), Value::from(value.as_str()));
            }
        }
    }
}

/// `edgeBuilds` (30 EDGE-002): off by default. `project` is the Nodus
/// checkout's project id, set only once there are several to choose from.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EdgeBuilds {
    pub on: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

impl EdgeBuilds {
    /// Never set: off, with no project.
    pub fn is_unset(&self) -> bool {
        *self == Self::default()
    }
}

/// Where [`AppSettings::session_model`] and [`AppSettings::session_effort`] are kept.
const SESSION_MODEL: &str = "sessionModel";
const SESSION_EFFORT: &str = "sessionEffort";

/// A switch that starts on, when the file doesn't have it.
fn on() -> bool {
    true
}

/// A switch left on, which isn't written.
fn is_on(value: &bool) -> bool {
    *value
}

/// A switch left off, which isn't written.
fn is_off(value: &bool) -> bool {
    !*value
}

/// The settings `settings.update` changes; the rest stay as they are.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<ThemePreference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_update: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dock_badge: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pin_project_rail: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_feature: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_mode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wheel_zoom: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_control: Option<bool>,
    /// Edge builds, whole (30 EDGE-002).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge_builds: Option<EdgeBuilds>,
    /// USAGE-002: turning it off deletes the queue and the install id
    /// (USAGE-009).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count_usage: Option<bool>,
    /// The prompt bar's model for new sessions, a [`SessionModel`] alias;
    /// an empty string is Claude Code's default (MODEL-020).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_model: Option<String>,
    /// Its effort, a [`SessionEffort`] level; an empty string is the model's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_effort: Option<String>,
}
