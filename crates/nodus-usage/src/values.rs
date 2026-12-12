//! `feature_used`'s values (USAGE-050…USAGE-052), and which `via` and
//! `kind` each feature takes (part B's entries).

values! {
    /// What was used: part B's features, in its order.
    pub enum Feature {
        // Sessions and chat (USAGE-060…USAGE-071).
        SessionNew = "session_new",
        SessionFork = "session_fork",
        ModelSwitch = "model_switch",
        PaneSplit = "pane_split",
        CardExpand = "card_expand",
        SessionArchive = "session_archive",
        PromptQueued = "prompt_queued",
        SendNow = "send_now",
        Attach = "attach",
        Search = "search",
        AgentsOpen = "agents_open",
        FocusMode = "focus_mode",
        // Bar, capture and voice (USAGE-080…USAGE-083).
        BarSend = "bar_send",
        CaptureSend = "capture_send",
        Voice = "voice",
        SpeakHere = "speak_here",
        // Board (USAGE-090…USAGE-102).
        RingPick = "ring_pick",
        NoteNew = "note_new",
        ShapeAdd = "shape_add",
        LinkAdd = "link_add",
        PictureAdd = "picture_add",
        InkDraw = "ink_draw",
        DrawingEdit = "drawing_edit",
        FrameNew = "frame_new",
        Group = "group",
        BoardChange = "board_change",
        Undo = "undo",
        SelectionAsk = "selection_ask",
        BoardLook = "board_look",
        // Views, pages and docs (USAGE-110…USAGE-115).
        ViewNew = "view_new",
        PageShow = "page_show",
        VisualShow = "visual_show",
        FormAsk = "form_ask",
        DocNew = "doc_new",
        DocComment = "doc_comment",
        // Rails and longer work (USAGE-120…USAGE-136).
        RailNew = "rail_new",
        RailDraft = "rail_draft",
        TicketAdd = "ticket_add",
        TicketPlay = "ticket_play",
        TicketRetry = "ticket_retry",
        TicketMarkDone = "ticket_mark_done",
        RailArrow = "rail_arrow",
        RailSetting = "rail_setting",
        CoordinatorNew = "coordinator_new",
        CoordinatorMessage = "coordinator_message",
        ConsultantNew = "consultant_new",
        ConsultantAsk = "consultant_ask",
        ConsultantReview = "consultant_review",
        GoalNew = "goal_new",
        GoalCheckIn = "goal_check_in",
        AutomationNew = "automation_new",
        AutomationRun = "automation_run",
        // Card extras and the app (USAGE-150…USAGE-159).
        DrawerOpen = "drawer_open",
        ChangesOpen = "changes_open",
        WhatsNew = "whats_new",
        ProblemReport = "problem_report",
        SettingsChange = "settings_change",
        ProjectAdd = "project_add",
        ServerConnect = "server_connect",
        CallJoin = "call_join",
        PhonePair = "phone_pair",
        UpdateInstall = "update_install",
    }
}

values! {
    /// Where it was used from (USAGE-052).
    pub enum Via {
        /// A button on the board or in a window.
        Button = "button",
        Shortcut = "shortcut",
        /// A context menu, a card's or rail's menu, or the menu bar.
        Menu = "menu",
        /// The board ring (long press).
        Ring = "ring",
        /// The prompt bar at the bottom of the board.
        Bar = "bar",
        /// The board's New grid.
        Grid = "grid",
        /// A session's tool call.
        Tool = "tool",
        /// A Claude card's chat.
        Chat = "chat",
        /// The session window.
        Window = "window",
        /// A doc card or pane.
        Doc = "doc",
        /// Dragging onto the archive.
        Drag = "drag",
        Terminal = "terminal",
        /// The floating capture panel.
        Capture = "capture",
        /// The capture panel's Send, a Settings pane, or the server dialog.
        Panel = "panel",
        /// A card's own controls.
        Card = "card",
        /// A rail's field.
        Field = "field",
        /// The selection bar.
        Selection = "selection",
        /// The board's dock tools.
        Dock = "dock",
        /// A shape's edge dots, or a rail's port.
        Edge = "edge",
        Paste = "paste",
        /// The file picker.
        Picker = "picker",
        /// Files or folders dropped from the OS.
        Drop = "drop",
        /// A guess picked in an empty rail's lane.
        Lane = "lane",
        /// A rail's right port (`Next after`).
        Arrow = "arrow",
        /// Notes dropped on a rail.
        Note = "note",
        /// A session card dropped on a rail.
        Session = "session",
        /// A rail's brain.
        Brain = "brain",
        /// A schedule that ran in the app's core.
        Schedule = "schedule",
        /// The app by itself.
        Auto = "auto",
        /// The title bar's Changes.
        TitleBar = "title_bar",
    }
}

values! {
    /// What kind of a feature it was, for the features that have kinds.
    pub enum Kind {
        // session_new
        Claude = "claude",
        Terminal = "terminal",
        // bar_send
        NewSession = "new_session",
        IntoSession = "into_session",
        View = "view",
        Note = "note",
        Merge = "merge",
        // ring_pick (and terminal, note above)
        Session = "session",
        Shape = "shape",
        Text = "text",
        Frame = "frame",
        Mic = "mic",
        // group
        Group = "group",
        Ungroup = "ungroup",
        // undo
        Undo = "undo",
        Redo = "redo",
        // selection_ask (and session above)
        Answer = "answer",
        Change = "change",
        Into = "into",
        // rail_arrow
        Move = "move",
        Copy = "copy",
        // rail_setting
        Pace = "pace",
        Mode = "mode",
        Brain = "brain",
        Pause = "pause",
        Clear = "clear",
        Delete = "delete",
        Checks = "checks",
        // settings_change
        Appearance = "appearance",
        CaptureVoice = "capture_voice",
        Notifications = "notifications",
        Updates = "updates",
        Servers = "servers",
        Privacy = "privacy",
        // project_add
        Laptop = "laptop",
        Server = "server",
        Github = "github",
    }
}

values! {
    /// Who used it (USAGE-051).
    pub enum By {
        /// The person using the app, through its UI or their own schedules.
        You = "you",
        /// A session, through a board tool.
        Claude = "claude",
    }
}

values! {
    /// Which board it was used on (USAGE-051).
    pub enum Board {
        /// A project on this machine, or no board at all.
        Laptop = "laptop",
        /// A project on a Nodus server.
        Server = "server",
    }
}

impl Feature {
    /// Where part B says it's used from.
    pub fn vias(self) -> &'static [Via] {
        use Via::*;
        match self {
            Self::SessionNew => &[Button, Shortcut, Menu, Ring, Bar, Grid, Tool],
            Self::SessionFork | Self::PromptQueued | Self::SendNow => &[Chat],
            Self::ModelSwitch => &[Chat, Bar],
            Self::PaneSplit => &[Window, Chat, Doc],
            Self::CardExpand => &[Shortcut, Card, Menu],
            Self::SessionArchive => &[Menu, Shortcut, Card, Selection, Window, Drag, Tool],
            Self::Attach => &[Chat, Bar, Terminal, Capture],
            Self::Search => &[Shortcut, Menu],
            Self::AgentsOpen => &[Menu, Card],
            Self::FocusMode => &[Menu, Shortcut, Button],
            Self::BarSend => &[Bar],
            Self::CaptureSend => &[Panel],
            Self::Voice => &[Bar, Capture, Chat, Card, Window, Field, Ring],
            Self::SpeakHere | Self::RingPick => &[Ring],
            Self::NoteNew => &[Menu, Ring, Bar, Paste, Dock, Tool],
            Self::ShapeAdd => &[Dock, Shortcut, Ring, Edge, Tool],
            Self::LinkAdd => &[Dock, Shortcut, Edge, Tool],
            Self::PictureAdd => &[Picker, Drop, Paste, Tool],
            Self::InkDraw => &[Dock, Shortcut, Tool],
            Self::FrameNew => &[Menu, Ring, Selection, Shortcut, Tool],
            Self::Group => &[Shortcut, Selection, Menu, Tool],
            Self::Undo => &[Shortcut, Selection],
            Self::SelectionAsk => &[Selection],
            Self::DrawingEdit
            | Self::BoardChange
            | Self::BoardLook
            | Self::PageShow
            | Self::VisualShow
            | Self::FormAsk
            | Self::CoordinatorMessage => &[Tool],
            Self::ViewNew => &[Menu, Grid, Bar, Ring, Tool],
            Self::DocNew => &[Menu, Grid, Drop, Tool],
            Self::DocComment => &[Doc, Tool],
            Self::RailNew => &[Menu, Grid, Tool],
            Self::RailDraft => &[Lane, Arrow, Field],
            Self::TicketAdd => &[Field, Card, Note, Session, Tool, Brain],
            Self::TicketPlay | Self::ConsultantAsk => &[Card, Menu],
            Self::ConsultantReview | Self::DrawerOpen => &[Card],
            Self::TicketRetry | Self::TicketMarkDone => &[Menu, Tool],
            Self::RailArrow => &[Dock, Shortcut, Edge, Button, Menu],
            Self::RailSetting | Self::ProblemReport => &[Menu],
            Self::CoordinatorNew | Self::ConsultantNew => &[Grid],
            Self::GoalNew | Self::AutomationNew => &[Menu, Grid],
            Self::GoalCheckIn | Self::AutomationRun => &[Menu, Schedule],
            Self::ChangesOpen => &[Card, TitleBar],
            Self::WhatsNew => &[Auto],
            Self::SettingsChange | Self::ServerConnect | Self::PhonePair => &[Panel],
            Self::ProjectAdd => &[Button, Menu, Drop, Panel, Tool],
            Self::CallJoin => &[Button],
            Self::UpdateInstall => &[Button, Auto],
        }
    }

    /// Its kinds; none for a feature that has no `kind`.
    pub fn kinds(self) -> &'static [Kind] {
        use Kind::*;
        match self {
            Self::SessionNew => &[Claude, Terminal],
            Self::BarSend => &[NewSession, IntoSession, View, Note, Merge],
            Self::RingPick => &[Session, Terminal, Note, Shape, Text, Frame, Mic],
            Self::Group => &[Group, Ungroup],
            Self::Undo => &[Undo, Redo],
            Self::SelectionAsk => &[Answer, Change, Session, Into],
            Self::RailArrow => &[Move, Copy],
            Self::RailSetting => &[Pace, Mode, Brain, Pause, Clear, Delete, Checks],
            Self::SettingsChange => &[Appearance, CaptureVoice, Notifications, Updates, Servers, Privacy],
            Self::ProjectAdd => &[Laptop, Server, Github],
            _ => &[],
        }
    }

    /// Whether part B lists this `via` and `kind` for it: a feature with
    /// kinds always has one of them, and one without never has one.
    pub fn allows(self, via: Via, kind: Option<Kind>) -> bool {
        let kinds = self.kinds();
        let kind_fits = match kind {
            None => kinds.is_empty(),
            Some(kind) => kinds.contains(&kind),
        };
        kind_fits && self.vias().contains(&via)
    }
}
