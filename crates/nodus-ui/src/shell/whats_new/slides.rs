//! The slides What's new shows (UPD-098), newest version first. Each release
//! adds a slide or two for what it brings: a short title, one line, and a
//! screenshot of the feature in each theme (`assets/whats-new/`, JPEG,
//! 600×376: the card's picture at 2x). Slides for old versions can go once
//! few people would update from before them.

/// One feature, as What's new shows it.
pub struct Slide {
    /// The version the feature came in.
    pub version: &'static str,
    pub title: &'static str,
    /// One sentence, two lines at most. A shortcut goes in braces as a Mac
    /// writes it, `{⌥⌘G}`, and shows as the platform writes it.
    pub text: &'static str,
    pub light: &'static [u8],
    pub dark: &'static [u8],
}

/// Whether this app has what `slide` shows: Settings › Phones' slide only
/// where Settings has Phones (27 MOB-050, MOB-059).
pub fn shown_here(slide: &Slide) -> bool {
    use crate::settings::Section;
    shown_with(slide, Section::shown().contains(&Section::Phones))
}

/// `shown_here` in an app with Settings › Phones or without.
fn shown_with(slide: &Slide, phones: bool) -> bool {
    phones || slide.title != PAIR_A_PHONE.title
}

macro_rules! shot {
    ($name:literal) => {
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/whats-new/", $name, ".jpg"))
    };
}

/// Settings › Phones (27 MOB-059), which only a Mac has (MOB-050), so
/// `shown_here` leaves it out elsewhere.
pub const PAIR_A_PHONE: Slide = Slide {
    version: "1.0.64",
    title: "Nodus on your phone",
    text: "Pair your phone with one scan in Settings › Phones, and see what needs you from it.",
    light: shot!("1.0.64-phones-light"),
    dark: shot!("1.0.64-phones-dark"),
};

pub const SLIDES: &[Slide] = &[
    PAIR_A_PHONE,
    Slide {
        version: "1.0.64",
        title: "Rails, redrawn",
        text: "Tickets glide into Working, show Claude’s latest step, then fold into the Finished row.",
        light: shot!("1.0.64-rail-at-work-light"),
        dark: shot!("1.0.64-rail-at-work-dark"),
    },
    Slide {
        version: "1.0.64",
        title: "Peek at the work",
        text: "Rest on a working ticket to see Claude’s last steps. What waits on it stays lit.",
        light: shot!("1.0.64-rail-peek-light"),
        dark: shot!("1.0.64-rail-peek-dark"),
    },
    Slide {
        version: "1.0.64",
        title: "Nodus counts what gets used",
        text: "Which features, never what you type, your code or files. Settings › Privacy turns it off.",
        light: shot!("1.0.64-counting-light"),
        dark: shot!("1.0.64-counting-dark"),
    },
    Slide {
        version: "1.0.62",
        title: "Work carries on",
        text: "After a dropped connection, sessions continue on their own. Rail tickets don’t lose a try.",
        light: shot!("1.0.62-carries-on-light"),
        dark: shot!("1.0.62-carries-on-dark"),
    },
    Slide {
        version: "1.0.60",
        title: "Checks before done",
        text: "Rails run your checks and CI before a ticket is done, and send failures back to Claude.",
        light: shot!("1.0.60-checks-light"),
        dark: shot!("1.0.60-checks-dark"),
    },
    Slide {
        version: "1.0.60",
        title: "Claude writes the checks",
        text: "Add checks from a rail’s menu and Claude picks them from your repo. Change them in words.",
        light: shot!("1.0.60-checks-draft-light"),
        dark: shot!("1.0.60-checks-draft-dark"),
    },
    Slide {
        version: "1.0.59",
        title: "Capture to server projects",
        text: "Floating capture sends to server projects, and Claude’s guess and recents know them too.",
        light: shot!("1.0.59-capture-servers-light"),
        dark: shot!("1.0.59-capture-servers-dark"),
    },
    Slide {
        version: "1.0.58",
        title: "Attach pictures and files",
        text: "Drop or paste pictures and files into a chat or the prompt bar to send them to Claude.",
        light: shot!("1.0.58-attach-light"),
        dark: shot!("1.0.58-attach-dark"),
    },
    Slide {
        version: "1.0.57",
        title: "Server rails keep going",
        text: "After a server update, rails keep going. If nodus-host must restart first, they say so.",
        light: shot!("1.0.57-host-restart-light"),
        dark: shot!("1.0.57-host-restart-dark"),
    },
    Slide {
        version: "1.0.56",
        title: "Set up a rail in a line",
        text: "Click one of Claude’s guesses or say what it does. It then explains itself in a sentence.",
        light: shot!("1.0.56-rail-setup-light"),
        dark: shot!("1.0.56-rail-setup-dark"),
    },
    Slide {
        version: "1.0.56",
        title: "Grow the next rail",
        text: "Drag an arrow out of a rail onto empty board and pick what comes next.",
        light: shot!("1.0.56-grow-rail-light"),
        dark: shot!("1.0.56-grow-rail-dark"),
    },
    Slide {
        version: "1.0.55",
        title: "Add tickets faster",
        text: "Click + Add ticket under a rail and say what needs doing. Claude prepares it.",
        light: shot!("1.0.55-add-bar-light"),
        dark: shot!("1.0.55-add-bar-dark"),
    },
    Slide {
        version: "1.0.54",
        title: "Mention a rail",
        text: "Type @ and a rail’s name in a chat or the prompt bar to hand that rail the work.",
        light: shot!("1.0.54-mention-rail-light"),
        dark: shot!("1.0.54-mention-rail-dark"),
    },
    Slide {
        version: "1.0.53",
        title: "Sessions close tickets",
        text: "Any session can mark a ticket done, even after its try ran out. No closing it by hand.",
        light: shot!("1.0.53-close-tickets-light"),
        dark: shot!("1.0.53-close-tickets-dark"),
    },
    Slide {
        version: "1.0.52",
        title: "Server boards open smoothly",
        text: "Opening a server board no longer freezes the app while its views load.",
        light: shot!("1.0.52-views-light"),
        dark: shot!("1.0.52-views-dark"),
    },
    Slide {
        version: "1.0.51",
        title: "Smoother calls",
        text: "Calls on server boards lag less and cut out less when the network is patchy.",
        light: shot!("1.0.51-calls-udp-light"),
        dark: shot!("1.0.51-calls-udp-dark"),
    },
    Slide {
        version: "1.0.50",
        title: "Calls on server boards",
        text: "Click the headphones to talk with your team. The talker’s pointer glows where they point.",
        light: shot!("1.0.50-call-light"),
        dark: shot!("1.0.50-call-dark"),
    },
    Slide {
        version: "1.0.49",
        title: "Claude changes the board",
        text: "Select things and ask Claude to tidy, sort or recolour them. {⌘Z} takes it back.",
        light: shot!("1.0.49-change-light"),
        dark: shot!("1.0.49-change-dark"),
    },
    Slide {
        version: "1.0.48",
        title: "Ask about a selection",
        text: "Select things and ask Claude in the bar above them. A quick answer pops up beside them.",
        light: shot!("1.0.48-ask-light"),
        dark: shot!("1.0.48-ask-dark"),
    },
    Slide {
        version: "1.0.48",
        title: "Undo anything",
        text: "{⌘Z} and {⇧⌘Z} now work for moves, archives, groups, frames, shapes and links.",
        light: shot!("1.0.48-undo-light"),
        dark: shot!("1.0.48-undo-dark"),
    },
    Slide {
        version: "1.0.47",
        title: "Sessions ask consultants",
        text: "Make one in New › Consultant… and write its brain. Sessions ask it instead of guessing.",
        light: shot!("1.0.47-consult-light"),
        dark: shot!("1.0.47-consult-dark"),
    },
    Slide {
        version: "1.0.47",
        title: "Consultants learn",
        text: "Its card shows what to review. Accept or correct each lesson, and later answers use it.",
        light: shot!("1.0.47-consultant-review-light"),
        dark: shot!("1.0.47-consultant-review-dark"),
    },
    Slide {
        version: "1.0.47",
        title: "Coordinators on servers",
        text: "A coordinator works on server boards too, and your whole team’s sessions report to it.",
        light: shot!("1.0.47-server-coordinator-light"),
        dark: shot!("1.0.47-server-coordinator-dark"),
    },
    Slide {
        version: "1.0.46",
        title: "Talk to add a ticket",
        text: "Click the mic in a rail’s Add ticket field and say what needs doing, then send it.",
        light: shot!("1.0.46-talk-ticket-light"),
        dark: shot!("1.0.46-talk-ticket-dark"),
    },
    Slide {
        version: "1.0.46",
        title: "Rails on server boards",
        text: "Rails work on server boards too. Your team adds tickets, and the server runs them.",
        light: shot!("1.0.46-server-rails-light"),
        dark: shot!("1.0.46-server-rails-dark"),
    },
    Slide {
        version: "1.0.45",
        title: "Docs on the board",
        text: "Edit any markdown file in place; it saves to the file. Add one from New › Doc… or drop one in.",
        light: shot!("1.0.45-docs-light"),
        dark: shot!("1.0.45-docs-dark"),
    },
    Slide {
        version: "1.0.45",
        title: "A doc’s own Claude",
        text: "Select words to ask Claude or comment. Mention @Claude and it answers in the thread.",
        light: shot!("1.0.45-doc-claude-light"),
        dark: shot!("1.0.45-doc-claude-dark"),
    },
    Slide {
        version: "1.0.45",
        title: "Tickets on the board",
        text: "Make a ticket anywhere and press ▶ to run it, or drag it onto a rail or out of a view.",
        light: shot!("1.0.45-tickets-light"),
        dark: shot!("1.0.45-tickets-dark"),
    },
    Slide {
        version: "1.0.45",
        title: "New, in one place",
        text: "New session is one click. Everything else is in the grid under its arrow.",
        light: shot!("1.0.45-new-light"),
        dark: shot!("1.0.45-new-dark"),
    },
    Slide {
        version: "1.0.38",
        title: "Shapes from their edges",
        text: "Hover anything for its dots. Click one for a linked shape, drag one to link, or press {⌥→}.",
        light: shot!("1.0.38-edges-light"),
        dark: shot!("1.0.38-edges-dark"),
    },
    Slide {
        version: "1.0.38",
        title: "Style shapes and arrows",
        text: "Select a shape or arrow to change its kind, colour, edge, ends and labels. Shapes fit their words.",
        light: shot!("1.0.38-shape-bar-light"),
        dark: shot!("1.0.38-shape-bar-dark"),
    },
    Slide {
        version: "1.0.38",
        title: "Make things where you are",
        text: "Hold the board and flick to a session, note or shape, or keep holding to speak.",
        light: shot!("1.0.38-ring-light"),
        dark: shot!("1.0.38-ring-dark"),
    },
    Slide {
        version: "1.0.38",
        title: "Rails run your tickets",
        text: "A rail is a work queue: each ticket gets its own session and pull request, in the order it needs.",
        light: shot!("1.0.38-rails-light"),
        dark: shot!("1.0.38-rails-dark"),
    },
    Slide {
        version: "1.0.35",
        title: "Calmer shapes, tidy arrows",
        text: "Shapes have soft colours of their own, and new ones start plain.",
        light: shot!("1.0.35-shapes-light"),
        dark: shot!("1.0.35-shapes-dark"),
    },
    Slide {
        version: "1.0.27",
        title: "A coordinator (beta)",
        text: "One session looks after the others. They report to it when they finish, and it can start its own.",
        light: shot!("1.0.27-coordinator-light"),
        dark: shot!("1.0.27-coordinator-dark"),
    },
    Slide {
        version: "1.0.26",
        title: "Fork from here",
        text: "Hover over a reply to start a new session with the chat up to there. This one carries on.",
        light: shot!("1.0.26-fork-light"),
        dark: shot!("1.0.26-fork-dark"),
    },
    Slide {
        version: "1.0.25",
        title: "Goals that check in",
        text: "Give Claude a goal, like 4% signup conversion. It works on it for days and shows how far along.",
        light: shot!("1.0.25-goals-light"),
        dark: shot!("1.0.25-goals-dark"),
    },
    Slide {
        version: "1.0.24",
        title: "What a session made",
        text: "The PRs a session opened and the servers it started wait in a drawer under its card.",
        light: shot!("1.0.24-drawer-light"),
        dark: shot!("1.0.24-drawer-dark"),
    },
    Slide {
        version: "1.0.24",
        title: "Actions on a schedule",
        text: "Run an action every weekday at 9. Its tile on the board counts down and keeps what it found.",
        light: shot!("1.0.24-schedules-light"),
        dark: shot!("1.0.24-schedules-dark"),
    },
    Slide {
        version: "1.0.24",
        title: "Review one session’s edits",
        text: "Click a card’s file count to review just the files that session changed.",
        light: shot!("1.0.24-changes-light"),
        dark: shot!("1.0.24-changes-dark"),
    },
    Slide {
        version: "1.0.24",
        title: "Answer from your phone",
        text: "Turn it on in Settings › Notifications, then reply to sessions from the Claude app.",
        light: shot!("1.0.24-phone-light"),
        dark: shot!("1.0.24-phone-dark"),
    },
    Slide {
        version: "1.0.22",
        title: "Side by side",
        text: "Open a terminal, a new session or any card beside an open one, up to four, with {⌘T} or {⌘N}.",
        light: shot!("1.0.22-side-by-side-light"),
        dark: shot!("1.0.22-side-by-side-dark"),
    },
    Slide {
        version: "1.0.21",
        title: "Send it now",
        text: "Queued something while Claude works? Send now hands it to Claude at its next step.",
        light: shot!("1.0.21-send-now-light"),
        dark: shot!("1.0.21-send-now-dark"),
    },
    Slide {
        version: "1.0.20",
        title: "Pick the model",
        text: "Choose Claude’s model and how hard it thinks, from the chat or the prompt bar.",
        light: shot!("1.0.20-model-light"),
        dark: shot!("1.0.20-model-dark"),
    },
    Slide {
        version: "1.0.19",
        title: "Claude sees the board",
        text: "Claude looks at your pictures and sketches, then circles, marks and adds to them.",
        light: shot!("1.0.19-see-light"),
        dark: shot!("1.0.19-see-dark"),
    },
    Slide {
        version: "1.0.18",
        title: "Sessions that talk",
        text: "A dotted line joins sessions that message each other, and each message runs along it as a light.",
        light: shot!("1.0.18-talk-light"),
        dark: shot!("1.0.18-talk-dark"),
    },
    Slide {
        version: "1.0.18",
        title: "Watch Claude work",
        text: "Dots wind while Claude works, the line names each step, and replies settle in word by word.",
        light: shot!("1.0.18-working-light"),
        dark: shot!("1.0.18-working-dark"),
    },
    Slide {
        version: "1.0.18",
        title: "Easier to read",
        text: "Code in colour, your messages tinted, and what each edit changed at a glance.",
        light: shot!("1.0.18-colour-light"),
        dark: shot!("1.0.18-colour-dark"),
    },
    Slide {
        version: "1.0.16",
        title: "A smoother chat",
        text: "Replies ease in, tool calls sit on tidy cards, and the box lifts as you type.",
        light: shot!("1.0.16-chat-light"),
        dark: shot!("1.0.16-chat-dark"),
    },
    Slide {
        version: "1.0.16",
        title: "Frame your work",
        text: "Select a few things and press {⌥⌘G}. Claude names the frame, and it all moves together.",
        light: shot!("1.0.16-frames-light"),
        dark: shot!("1.0.16-frames-dark"),
    },
    Slide {
        version: "1.0.16",
        title: "Group anything",
        text: "{⌘G} glues cards, notes and shapes together. Click one to grab them all.",
        light: shot!("1.0.16-groups-light"),
        dark: shot!("1.0.16-groups-dark"),
    },
    Slide {
        version: "1.0.16",
        title: "Talk to Claude",
        text: "The mic now sits in the chat box, right beside Send.",
        light: shot!("1.0.16-mic-light"),
        dark: shot!("1.0.16-mic-dark"),
    },
];

#[cfg(test)]
mod tests {
    use super::{PAIR_A_PHONE, SLIDES, shown_here, shown_with};
    use crate::settings::Section;

    fn version(v: &str) -> [u32; 3] {
        let parts: Vec<u32> = v.split('.').map(|p| p.parse().unwrap()).collect();
        [parts[0], parts[1], parts[2]]
    }

    /// A JPEG's width and height, from its first start-of-frame marker.
    fn jpeg_size(bytes: &[u8]) -> Option<(u16, u16)> {
        if !bytes.starts_with(&[0xff, 0xd8]) {
            return None;
        }
        let mut at = 2;
        while at + 9 < bytes.len() {
            let (marker, len) = (
                bytes[at + 1],
                u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]) as usize,
            );
            if matches!(marker, 0xc0..=0xc2) {
                let h = u16::from_be_bytes([bytes[at + 5], bytes[at + 6]]);
                let w = u16::from_be_bytes([bytes[at + 7], bytes[at + 8]]);
                return Some((w, h));
            }
            at += 2 + len;
        }
        None
    }

    #[test]
    fn slides_are_newest_first_short_and_have_a_screenshot_per_theme() {
        assert!(
            SLIDES
                .windows(2)
                .all(|w| version(w[0].version) >= version(w[1].version))
        );
        for slide in SLIDES {
            assert!(slide.title.chars().count() <= 28, "{}", slide.title);
            assert!(slide.text.chars().count() <= 100, "{}", slide.text);
            assert_eq!(jpeg_size(slide.light), Some((600, 376)), "{} light", slide.title);
            assert_eq!(jpeg_size(slide.dark), Some((600, 376)), "{} dark", slide.title);
        }
    }

    /// 27 MOB-059: the phones slide shows only where Settings has Phones
    /// (MOB-050): every Mac build, never Windows.
    #[test]
    fn mob_059_the_phones_slide_shows_only_where_settings_has_phones() {
        assert!(SLIDES.iter().any(|slide| slide.title == PAIR_A_PHONE.title));
        assert!(shown_with(&PAIR_A_PHONE, true));
        assert!(!shown_with(&PAIR_A_PHONE, false));
        for slide in SLIDES.iter().filter(|slide| slide.title != PAIR_A_PHONE.title) {
            assert!(shown_with(slide, false), "{}", slide.title);
        }
        assert_eq!(shown_here(&PAIR_A_PHONE), Section::shown().contains(&Section::Phones));
        #[cfg(not(target_os = "macos"))]
        assert!(!shown_here(&PAIR_A_PHONE));
    }
}
