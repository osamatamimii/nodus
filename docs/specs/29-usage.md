# 29 · Usage

Parts A, C and D are built (T-223, T-225, T-224), and part B: sessions, chat, bar, capture and voice and Claude's tool calls (T-226), the board, views, pages and docs (T-227), and rails, longer work, card extras and the app (T-228). Nodus counts which of its features get used, so we can see what people rely on and what hardly anyone touches, without sending anything anyone typed, said or made. Counts go to PostHog's EU cloud. A PostHog dashboard and a **Feature usage** view on the board read them, and a feature hardly anyone tries becomes an idea ticket.

Counting is on by default. A note in the corner of the board says so the first time, with **Turn off** right there, and nothing leaves the machine before that note has been on screen. Settings › Privacy has the switch, `DO_NOT_TRACK` turns it off, and so does every build that isn't a release.

Only two events are ever sent: `app_daily`, once a day, with a few counts in ranges, and `feature_used`, when someone (the user or Claude) uses a feature. Every value of every property comes from a fixed list in this spec. Nothing is built from a string.

**Words.** **Counting** is recording events and sending them. An **event** is one `app_daily` or `feature_used`, as it's queued and sent. **You** is the person using the app; **Claude** is a session using a board tool. A **laptop board** is the board of a project on this Mac or PC; a **server board** is the board of a project on a Nodus server (18).

The spec has five parts, one or more build tickets each, in this order: **(A)** the core: rules, the install id, the queue, the sender and `app_daily` (T-223); **(B)** `feature_used` (T-226 sessions, bar, voice and Claude's tools; T-227 the board, views, pages and docs; T-228 rails, longer work, card extras and the app); **(C)** the note and Settings › Privacy (T-225); **(D)** the docs (T-224, before the note, so no release shows the note while the README still says nothing leaves the machine). A What's new slide (T-229) says it shipped. Setting up PostHog itself (the EU project, "Discard client IP data", the billing limit, the repository variable, the dashboard and the board view) isn't code and isn't in this spec.

Sources, as planned (new files marked so):
- `crates/nodus-usage` (L2, no UI, so `nodus-tools` can name its values): the enums `Feature`, `Via`, `Kind`, `By` and `Board`, which `via` and `kind` each feature takes, and the `app_daily` ranges (`values.rs`, `daily.rs`); an event's JSON and the `Machine` it names (`event.rs`); the once-a-minute rule (`minute.rs`); the queue (`queue.rs`); the sender (`send.rs`, `Outbox`); the key, the host and the process's rules (`setup.rs`, `Setup`). Its tests: every value against this spec (`tests/values.rs`, USAGE-014), and against the docs (`tests/docs.rs`, USAGE-212).
- `crates/nodus-core` `usage.rs`: `UsageApi` on `Nodus` (`record`, `notice_seen`, `prompted`, `state`, USAGE-020), the off rules, the install id, `app_daily`'s counts, and the day's open time and prompts. `tests/usage.rs` runs a core against a stub of `/batch/`. `ClaudeUses` records Claude's tool calls, and `Recorded` is what tests read through `NodusConfig::usage_tap` (T-226).
- `crates/nodus-platform` `app.rs`: `os_major_version` (USAGE-013).
- `crates/nodus-domain/src/settings.rs`: `AppSettings.count_usage` and `SettingsPatch`'s. `crates/nodus-store/src/state.rs`: `State.usage`.
- `crates/nodus-ui`: the helper that records with `by: you` and works out `board` (`usage.rs`, new, USAGE-051), every place in part B, `settings/mod.rs` (the Privacy section) and the note (new, part C).
- `crates/nodus-tools/src/server.rs`: Claude's side, all in `McpServer::call_tool` (USAGE-170), with each tool's feature in `usage.rs` (new) and a `ToolUse` the core gives (`McpServer::counting`).
- `.github/workflows/release.yml`: the key, for the app's build steps only (USAGE-004).
- `docs/usage.md` (new), `README.md`, `docs/how-it-works.md` (part D).

Paths in part B are relative to `crates/nodus-ui/src` unless they name a crate. They were checked against main on 2026-12-11.

## Part A · The core

### When nothing is counted

- **USAGE-001** Counting is on only while every rule below allows it: the switch (USAGE-002), `DO_NOT_TRACK` (USAGE-003), the key (USAGE-004), automation and CI (USAGE-005), and the server (USAGE-006). While any rule turns it off, nothing is recorded, queued or sent, no install id is made, and the note (USAGE-190) doesn't show. Recording is a cheap call that returns at once when counting is off.
- **USAGE-002** **The switch.** `AppSettings` gains `countUsage`, `true` by default. It's written only when `false`, as `wheelZoom` is written only when off, so a file that never turned it off is written back as it was read. `SettingsPatch` takes it. The note's **Turn off** (USAGE-192) and Settings › Privacy (USAGE-200) change it. Turning it off is USAGE-009; turning it on makes a new install id (USAGE-008).
- **USAGE-003** **`DO_NOT_TRACK`.** Set means set to anything but `""` or `0` (trimmed), in the app's own environment or in the login shell's (01 PLAT-097…PLAT-105; on Windows only the app's own, PLAT-098).
  - Until the login shell's environment has been read (PLAT-128's wait), events are held in memory, and nothing is written or sent. Once it's read they go to the queue, or are dropped when it's set.
  - While it's set, counting is off as USAGE-009 turns it off: the queue and the install id are deleted. `countUsage` is left as it is, so unsetting it brings counting back as the switch says.
  - Settings › Privacy shows why (USAGE-201).
- **USAGE-004** **The key.** PostHog's project key is compiled in: `option_env!("NODUS_POSTHOG_KEY")`, as `NODUS_PACKAGED` is (`nodus-platform` `app.rs`). Only `release.yml`'s steps that build the app get it, from the repository's Actions variable `POSTHOG_PROJECT_KEY`; `nodus-server`'s build never does. A build with no key, or an empty one (every dev build, every fork, any release before the variable exists), never counts. The host is compiled in too: `https://eu.i.posthog.com`.
- **USAGE-005** **Automation and CI.** With `NODUS_AUTOMATION` (decision D11's test driver) or `CI` set to anything but `""`, counting is off: the e2e harness, the release smoke test and CI never send. Tests turn it back on only with `NODUS_USAGE_URL`, a stub server's address: events then go to `<NODUS_USAGE_URL>/batch/` with `NODUS_USAGE_KEY` as the key (or the compiled one), and this rule and USAGE-004 don't apply. The switch, `DO_NOT_TRACK` and the note still do.
- **USAGE-006** **Servers.** A core counts only when it's given a `Setup` (`NodusConfig::usage`): the app gives its own process's (`Setup::from_process`, in `nodus-ui` `app.rs`), and a core with none counts nothing, as `nodus serve`'s and tests' don't give one. A server's core never counts even with one (`hosting` set). So `nodus serve` (18) never counts. The app counts what its own user does on a server board, as `board: server` (USAGE-051). Claude's tool calls on a server board run on the server, so they aren't counted, and neither are schedules that run there.
- **USAGE-007** **The note first.** Events recorded before the note has been on screen wait in the queue, and the sender sends nothing until `usage.noticeSeenAt` is set (USAGE-191). A note turned off deletes them (USAGE-009).

### The install id

- **USAGE-008** The install id is a random UUID v4 (lowercase, with hyphens), kept as `usage.installId` (USAGE-015). It's made the first time an event is recorded with none, and it's every event's `distinct_id`. It's made from nothing about the machine, the user or their accounts. There's no separate Reset: turning counting off deletes it, and turning it on again starts a new one.
- **USAGE-009** **Turning off**, by the switch or the note's **Turn off**: `countUsage` becomes `false`; the queue file is deleted and the events held in memory are dropped; `usage.installId` and `usage.day` are deleted; the once-a-minute memory is cleared. `noticeSeenAt`, `noteClosedAt` and `lastDaily` stay. Nothing is sent to say it was turned off.

### The queue and the sender

- **USAGE-010** **The queue** is `<userData>/usage/queue.jsonl`: one event a line, as it will be sent (USAGE-013), appended as it's recorded, its folder made as needed. It holds at most 2,000 events, dropping the oldest first: past 2,000 it's cut to the newest 1,950, so it isn't written again whole for every event after. Sent events are taken out by their `uuid`, and a line that isn't an event (cut short by a crash) is skipped and dropped. It outlives a quit and a crash, so what was recorded offline or just before quitting is sent later. It holds nothing but events.
- **USAGE-011** **The sender** POSTs `{ "api_key": <key>, "batch": [<events>] }` to `<host>/batch/`, written through `nodus_domain::json`, with the workspace's `reqwest` (as `nodus-feedback`'s `send.rs` does) and a 10 s timeout. No cookies, and no headers but `Content-Type: application/json`.
  - A batch is the oldest 50 events at most. It goes every 60 s while there are events, or as soon as 50 are queued, and once more as the app quits, given at most 2 s.
  - Any 2xx takes the batch's events out of the queue.
  - No connection, a timeout, a 5xx or a 429 keeps them, and the sender backs off: the next try is after 1 minute, then 2, 4 and so on up to 60, and back to normal after a batch goes through.
  - Any other 4xx drops the batch, which would never be taken, and logs `[usage] batch refused: <status>` to `app.log` (PLAT-142), with no event in it.
  - It sends nothing while counting is off (USAGE-001) or before the note (USAGE-007).
- **USAGE-012** **Once a minute.** A `feature_used` with the same `feature`, `via`, `kind`, `by` and `board` as one recorded less than 60 s before isn't recorded. That keeps ink strokes, undo and voice from flooding the queue. It's kept in memory, so it starts afresh each launch. `app_daily` isn't affected.

### What an event holds

- **USAGE-013** An event is `{ "event", "distinct_id", "timestamp", "uuid", "properties" }`: `event` is `app_daily` or `feature_used`, `distinct_id` the install id, `timestamp` when it was recorded (ISO 8601, UTC, milliseconds), `uuid` a random UUID v4 so a batch sent twice counts once. Every event's `properties` hold, besides its own:
  - `app_version`: the app's version, as `1.0.52`;
  - `os`: `macos` or `windows`;
  - `os_version`: the major number only, as a string: macOS's (`15`, `26`), or `10` or `11` on Windows (11 from build 22000 on);
  - `arch`: `arm64` or `x86_64`;
  - `$geoip_disable`: `true`.
  Nothing else: no `$ip`, no person properties, no device name, no locale, no screen size. Off macOS and Windows, or on another chip, nothing is counted. PostHog's project discards the client's IP too ("Discard client IP data", set in PostHog).
- **USAGE-014** **Fixed values only.** Every property's value is one listed in this spec, written from a Rust enum's own name (`snake_case`, as listed), or a number range from a fixed list, never from `Debug`, an error's words, or anything a person or Claude wrote. A test builds every value of every enum and every range and fails on any property key or value this spec doesn't list (T-223).

### state.json

- **USAGE-015** State gains a top-level `usage`, left out while it's empty: `{ installId?, noticeSeenAt?, noteClosedAt?, lastDaily?, day? }`.
  - `installId`: USAGE-008.
  - `noticeSeenAt`: when the note was first on screen (ms), USAGE-191.
  - `noteClosedAt`: when the note was answered with **OK** or **Turn off** (ms), USAGE-192.
  - `lastDaily`: the local date `app_daily` was last recorded for, `YYYY-MM-DD`.
  - `day`: `{ date, openMs, prompts }`: the local date the app was last open, how long it's been open that day (ms) and how many prompts were sent that day (USAGE-031, USAGE-032). Saved at most once a minute and as the app quits.
- **USAGE-016** **Both ways.** `settings.countUsage` and `usage` are both optional. Rust versions from 1.0.0 keep them, untouched, through `extra` (`AppSettings.extra`, `State.extra`). 0.9.4 drops both (PLAT-063 normalizes settings, and it drops top-level fields it doesn't know), so after a trip back to it, counting is on again with a new id and the note shows once more. A test loads a 0.9.4-shaped `state.json`, writes it back with no new keys, then sets both and reads them back.

### The core's API

- **USAGE-020** `UsageApi` on `Nodus` (`nodus.usage()`):
  - `record(feature, via, kind?, by, board)`: one `feature_used` (part B), subject to USAGE-001, USAGE-007 and USAGE-012. A `via` or `kind` part B doesn't list for the feature isn't recorded (and fails a debug build);
  - `notice_seen()`: the note has been on screen (USAGE-191);
  - `note_closed()`: the note was answered, **OK** or **Turn off** (USAGE-192);
  - `prompted()`: a prompt the core doesn't send itself, for USAGE-032;
  - `state()`, what the UI reads (`UsageState`): `on`; `do_not_track`; and `note_due` (USAGE-190). It waits for the login shell's environment.
  Turning the switch goes through settings (USAGE-002), and the core does USAGE-008 or USAGE-009 as `countUsage` changes.

## Part A · `app_daily`

- **USAGE-030** `app_daily` is recorded once a day: at launch, at a wake, or while the app runs, the first time the local date isn't `lastDaily` (checked at launch, at each wake, and once a minute). `lastDaily` then becomes today. It tells of the last day the app was open (`usage.day`) and of the app as it is now. With no earlier day recorded (a new install, or the first day after counting was turned on), `hours_open` and `prompts` are left out.
- **USAGE-031** `hours_open`: how long the app was open on the last day it was open, counted while it runs and the machine is awake: `<1` (under an hour), `1-4` (1 hour up to 4), `4-8` (4 up to 8), `8+`.
- **USAGE-032** `prompts`: how many messages you sent into sessions that day, from a chat's composer (Return, ⌘Return, `Send now`, and a queued message when it's queued) and from the bar (into a session or a new one): `0`, `1-10`, `11-50`, `51-200`, `201+`. Keys typed into a terminal, captures and Claude's own messages aren't prompts. Prompts aren't counted one by one anywhere else.
  - The core counts every message `SessionsApi::send` and `SessionsApi::deliver` take (the chat, the bar into a session, a selection's answer bubble), once each, when it's sent or queued. The app's own messages (`Continue.`, a rail's and a coordinator's prompts) go through `send_from_app` and `deliver_from_app`, which don't count.
  - A new session started on words you typed (the bar's, a bubble's, a selection's ask's) goes through `SessionsApi::create`, which other callers share, so `board/bar.rs` `start_bar_card` calls `UsageApi::prompted` once it has started (T-226).
- **USAGE-033** `cards`: the session cards, Claude's and terminals, on every laptop board, archived ones left out: `0`, `1-5`, `6-20`, `21-50`, `51+`.
- **USAGE-034** `projects`: laptop projects: `1` (one, or none yet on a new install), `2-5`, `6+`.
- **USAGE-035** `server_projects`: projects on Nodus servers this app has: `0`, `1`, `2+`.
- **USAGE-036** `rails`: rails on every laptop board: `0`, `1-3`, `4+`.
- **USAGE-037** `views`: views on every laptop board, `show_page`'s pages among them: `0`, `1-3`, `4+`.

## Part B · `feature_used`

### Its properties

- **USAGE-050** `feature_used` is recorded when you or Claude use a feature. Its properties, besides USAGE-013's: `feature` (one of the values below), `via` (USAGE-052), `by`, `board` and, for some features, `kind`. A feature without a `kind` leaves it out.
- **USAGE-051** `by` is `you` for everything the app's UI does and for the user's own schedules (`via: schedule`), and `claude` for a session's tool call (USAGE-170). `board` is `server` when the action is on a server project's board (its project has a `server`, `Project::server`, so the core routes it there), and `laptop` otherwise, including actions on no board (Settings, the capture panel). In `nodus-ui` one helper, `usage.rs` `used`, records with `by: you` and works `board` out from the project (`AppState::used` from the board on show); a terminal, which knows its session and not its project, asks whether the session runs on a server (`SessionsApi::on_server`) and records through `used_on`.
- **USAGE-052** `via` says where it was used from:
  - `button`: a button on the board or in a window (`New session`, the call's `Join`, an arrow's `moves` chip, Restart to Update);
  - `shortcut`: a keyboard shortcut, or a double-click on the empty board;
  - `menu`: a context menu, a card's or rail's menu, or the app's menu bar, its keys too (⌘N, ⌘T, ⇧⌘F reach the app the same way a click on the menu does, so they can't be told apart);
  - `ring`: the board ring (long press);
  - `bar`: the prompt bar at the bottom of the board;
  - `grid`: the board's New grid (BOARD-147, `board/mod.rs` `Make`);
  - `tool`: a session's tool call;
  - `chat`: a Claude card's chat;
  - `window`: the session window;
  - `doc`: a doc card or pane;
  - `drag`: dragging onto the archive;
  - `terminal`: a terminal;
  - `capture`: the floating capture panel;
  - `panel`: the capture panel's Send, a Settings pane, or the server dialog;
  - `card`: a card's own controls (an expanded card's header, a ticket's chip or card, a tile, a session card's buttons);
  - `field`: a rail's field (the add bar under a rail, or the empty lane's field);
  - `selection`: the selection bar;
  - `dock`: the board's dock: its drawing tools (INKUI-001), and the note pad (BOARD-069);
  - `edge`: a shape's edge dots, or a rail's port;
  - `paste`: pasting onto the board;
  - `picker`: the file picker;
  - `drop`: files or folders dropped from the OS;
  - `lane`: a guess picked in an empty rail's lane;
  - `arrow`: a rail's right port (`Next after`);
  - `note`: notes dropped on a rail;
  - `session`: a session card dropped on a rail;
  - `brain`: a rail's brain;
  - `schedule`: a schedule that ran in the app's core (`nodus-core` `schedules.rs` `run_due_goals`, `run_due_schedules`);
  - `auto`: the app by itself (What's new at launch, an update installed as the app quits);
  - `title_bar`: the title bar's Changes.
- **USAGE-053** Never in `BoardApi::save_*` (`nodus-core` `board.rs`): drags, edits and undo call those too. Each event fires where the user's action is decided, as the entries below say, once per action. A feature that only succeeds later (a problem report sent, a server connected, a phone paired) is recorded once it has.

### Sessions and chat

- **USAGE-060** `session_new`, kind `claude` or `terminal`, via `button`, `shortcut`, `menu`, `ring`, `bar`, `grid` or `tool`. You: `board/commands.rs` `start_session`, once the session has started, which `create_session`, `create_session_centred` and `create_session_beside` all reach, each caller giving the via: the New session button (`board/mod.rs`, `button`), the New grid's terminal (`grid`), the N and T keys and a double-click on the empty board (`board/input.rs`, `shortcut`), the board's and a frame's menus, the session window's split menu and the app menu's New Session and New Terminal (`menu`), and the ring (`ring`); the bar's new session (`board/bar.rs` `submit_ready`, `bar`); and the actions rail (`actions/mod.rs` `run`, `button`), as its button is pressed: the board starts the run (`board/commands.rs` `run_action`, which a tile's run reaches too). Claude: `create_session`, and a coordinator's `start_session`, as `claude`.
- **USAGE-061** `session_fork`, via `chat`: `chat/view.rs` `fork_at`.
- **USAGE-062** `model_switch`, via `chat` or `bar`: `model_menu.rs` `switch`, once the session has switched, the via from its caller: `chat/view.rs` `switch_model` (`chat`) or the bar's chip switching the session it sends into (`board/overlays/bar/mod.rs` `bar_pick_model`, `bar`). The chip with no session to send into changes the settings for new sessions, which isn't this.
- **USAGE-063** `pane_split`, via `window`, `chat` or `doc`: `board/store.rs` `split`, when what its caller opens adds a pane to the session window that was already up: the session window's split menu, a card or a doc (`terminal/session_window.rs`, `window`), a session a chat's card names (`chat/entries.rs`, `chat`), and a doc's Claude beside its doc (`board/docs.rs` `show_doc_claude`, `doc`). A new session or a fork that opens beside isn't a split: it's `session_new` or `session_fork`.
- **USAGE-064** `card_expand`, via `shortcut`, `card` or `menu`: `board/commands.rs` `expand_cards`, when it expands, the via from its caller: E (`board/input.rs`, `shortcut`), a card's Expand button (`board/nodes.rs`, `card`), a card's menu (`menu`).
- **USAGE-065** `session_archive`, via `menu`, `shortcut`, `card`, `selection`, `window`, `drag` or `tool`. You: `board/commands.rs` `archive_cards`, when there's one to archive and any question is answered yes, the via from its caller: a card's or a frame's menu (`menu`), ⌫ (`shortcut`), a card's Archive button (`board/nodes.rs`, `card`), the selection bar's Archive (`selection`); the session window's Archive (`terminal/session_window.rs` `archive`, `window`); and cards dropped on the archive (`board/input.rs`, after `confirm_archive_drop` when one asks, `drag`). Claude: `archive_self`, `archive_sessions`.
- **USAGE-066** `prompt_queued`, via `chat`: `chat/view.rs` `deliver`, when the core's `Delivery` is `Queued`.
- **USAGE-067** `send_now`, via `chat`: `chat/view.rs` `send_queued_now` (`Send now`), and `deliver` with `now` while Claude works (⌘Return), once each.
- **USAGE-068** `attach`, via `chat`, `bar`, `terminal` or `capture`: `chat/attach.rs` `attach_dropped` and `paste_attachments`; the bar's `bar_attach_dropped` and `bar_paste_attachments` (`board/overlays/bar/mod.rs`); a terminal's drop (`terminal/host.rs` `on_drop`, its board from its session); `capture/panel.rs` `attach`. Each when it attached something, a terminal when it took a path.
- **USAGE-069** `search`, via `shortcut` or `menu`: `board/bar.rs` `open_search`, the via from its caller: ⌘K (`board/input.rs`, `shortcut`) or the app menu's Search Sessions… (`board/input.rs` `on_menu`, `menu`).
- **USAGE-070** `agents_open`, via `menu` or `card`: `board/store.rs` `open_agents`, the via from its caller: a card's menu (`board/menus.rs`, `menu`), a session card's agents button and the agent deck (`board/cards/install.rs`, `card`). Picking another agent in the open viewer (`terminal/agents.rs`) isn't opening it.
- **USAGE-071** `focus_mode`, via `menu`, `shortcut` or `button`: `state.rs` `toggle_focus_mode`, from the app menu's Focus Mode and ⇧⌘F (`menu`, as USAGE-052 says), and the title bar's Focus switch (`shell/title_bar.rs`, `button`).

### Bar, capture and voice

- **USAGE-080** `bar_send`, via `bar`, kind `new_session`, `into_session`, `view`, `note` or `merge`: `board/overlays/bar/mod.rs` `bar_submit` (by what it sent, `Submission::kind`), and `board/bar.rs` `start_merge` (`merge`), when the merge dialog opens with sessions to merge.
- **USAGE-081** `capture_send`, via `panel`: `capture/panel.rs` `send`, once the capture has gone.
- **USAGE-082** `voice`, via `bar`, `capture`, `chat`, `card`, `window`, `field` or `ring`: `voice/mod.rs` `Mic::record`, the via from its `MicVariant` (`MicVariant::via`: `Composer` is `chat`, `Card`, `Window`, and `Bar`, a rail's add bar, is `field`) or its caller (`board/overlays/bar/voice.rs` is `bar`, `board/overlays/spot` is `ring`); the capture panel records on its own, in `capture/panel.rs` `press_mic` (`capture`). Each when it starts listening.
- **USAGE-083** `speak_here`, via `ring`: `board/bar.rs` `submit_from_bubble`.

### Board

- **USAGE-090** `ring_pick`, via `ring`, kind `session`, `terminal`, `note`, `shape`, `text`, `frame` or `mic`: `board/overlays/ring.rs` `ring_pick`, by its `Make` (`Make::kind`), when it makes something or listens (the Frame wedge inside a frame makes nothing). What it makes counts too, via `ring`: `session_new`, `note_new`, `shape_add` (Shape and Text) and `frame_new`.
- **USAGE-091** `note_new`, via `menu`, `ring`, `bar`, `paste`, `dock` or `tool`. You: `board/commands.rs` `add_note`, the via from its caller: `create_note_at` (the board menu's New note here, `menu`; the ring, `ring`), `note_beside_pad` (a click on the note pad, `dock`; the pad's menu, `menu`) and `peel_note` (the pad's top sheet dragged off, `dock`); `board/bar.rs` `put_note` (the bar's note, `bar`; Speak here's note, `ring`); `board/clipboard.rs` `paste_notes`, once per paste (`paste`). Claude: `create_note`.
- **USAGE-092** `shape_add`, via `dock`, `shortcut`, `ring`, `edge` or `tool`. You: `board/shapes.rs` `add_shape`, its callers giving the via: `board/overlays/ink/input.rs`'s shape gesture and text click (`dock`, or `shortcut` when the Shape tool was taken up with its key, R; `InkState::via`), `ring.rs` (`ring`); and `board/overlays/ink/edges.rs` `add_linked_shape` (`edge`). A picture goes up through `put_shape`, which isn't counted: it's `picture_add`. Claude: `draw_on_board` with a shape.
- **USAGE-093** `link_add`, via `dock`, `shortcut`, `edge` or `tool`. You: a link made where `board/overlays/ink/input.rs` `ink_mouse_up` ends a link gesture: the Arrow tool's (`dock`, or `shortcut` when it was taken up with its key, A), a rail's port's (`ink_link_from_port`, `edge`) and a thing's edge dot's (`edge`). Claude: `draw_on_board` with a link.
- **USAGE-094** `picture_add`, via `picker`, `drop`, `paste` or `tool`. You: `board/images.rs` `add_images`, once its first picture is up, the via from its caller: `pick_images` (`picker`) or files dropped (`board/docs.rs` `drop_files`, `drop`); `paste_image` once it's up (`paste`). Claude: `draw_on_board` with a picture.
- **USAGE-095** `ink_draw`, via `dock` or `shortcut` (the Pen taken up from the dock or with its key, P), or `tool`. You: a pen stroke ending in `board/overlays/ink/input.rs` `ink_mouse_up` (its draw gesture), not `ink/ops.rs` `ink_commit`, which erasing, moving, recolouring and clearing call too. Each stroke is recorded; the once-a-minute rule (USAGE-012) keeps one. Claude: `draw_on_board` with a stroke.
- **USAGE-096** `drawing_edit`, via `tool`: Claude's `update_drawing` and `erase_from_board`.
- **USAGE-097** `frame_new`, via `menu`, `ring`, `selection`, `shortcut` or `tool`. You: `board/commands.rs` `create_section_at` (the board menu's New frame here, `menu`; the ring, `ring`) and `frame_things` (a thing's menu, `menu`; the selection bar, `selection`; ⌥⌘G, `shortcut`), when there's a frame. Claude: `create_frame`.
- **USAGE-098** `group`, via `shortcut`, `selection`, `menu` or `tool`, kind `group` or `ungroup`. You: `board/frames.rs` `group_things`, `ungroup_things`, when they glued or took apart something, the via from the caller: ⌘G and ⇧⌘G (`shortcut`), the selection bar (`selection`), a thing's menu (`menu`). Claude: `change_board` when it groups or ungroups.
- **USAGE-099** `board_change`, via `tool`: Claude's `change_board`, every call that changed something.
- **USAGE-100** `undo`, via `shortcut` or `selection`, kind `undo` or `redo`: `board/history.rs` `undo`, `redo`, when they took a step back or forward (not a doc's own undo), the via from the caller: ⌘Z and ⇧⌘Z on the board or in an empty rail lane's field (`shortcut`), and in the selection bar's empty field (`selection`). Each step is recorded; the once-a-minute rule keeps one.
- **USAGE-101** `selection_ask`, via `selection`, kind `answer`, `change`, `session` or `into`: an ask from `board/overlays/selection.rs` `ask_submit`, by what `board/bar.rs` `ask_outcome` makes of it: `into` and `session` as it's sent (`submit_ask`); Claude's pick once it has picked (`board/answer.rs` `picked_ask`), or as the chip is clicked while it picks (`ask_switch`), as `answer`, `change` or `session`. Switching an ask that ran already isn't another ask.
- **USAGE-102** `board_look`, via `tool`: Claude's `look_at_board`.

### Views, pages and docs

- **USAGE-110** `view_new`, via `menu`, `grid`, `bar`, `ring` or `tool`. You: `board/commands.rs` `create_view`, `create_view_at`, once the view is made, the via from the caller: the New view dialog (`views/dialog.rs`), opened from the board menu (`menu`) or the New grid (`grid`); the bar (`board/bar.rs` `submit_ready`, `bar`); Speak here's view (`submit_from_bubble`, `ring`). Claude: `create_view`.
- **USAGE-111** `page_show`, via `tool`: Claude's `show_page`.
- **USAGE-112** `visual_show`, via `tool`: Claude's `show_visual`.
- **USAGE-113** `form_ask`, via `tool`: Claude's `ask`.
- **USAGE-114** `doc_new`, via `menu`, `grid`, `drop` or `tool`. You: `board/docs.rs` `create_doc` once it's made, from the New doc dialog (`board/doc_dialog.rs`) opened from the board menu (`menu`) or the New grid (`grid`); `add_docs` when it put up a new card (files dropped from the OS or from the Changes window, `drop`). Claude: `create_doc`, `open_doc`.
- **USAGE-115** `doc_comment`, via `doc` or `tool`. You: `doc_editor/comments.rs` `post_draft`, `post_reply`, once posted. Claude: `reply_to_comment`.

### Rails and longer work

- **USAGE-120** `rail_new`, via `menu`, `grid` or `tool`. You: `board/rails.rs` `new_rail`, once the rail is made, the via from its caller: the board menu's New rail here (`board/menus.rs`, `menu`) or the New grid's Rail (`board/mod.rs` `Make`, `grid`). Claude: `create_rail`.
- **USAGE-121** `rail_draft`, via `lane`, `arrow` or `field`: `board/rail_lane.rs` `set_rail_up`, as Claude starts setting the rail up, the via from its caller: `pick_guess` (`lane`), the lane's field (`field`), `board/rail_grow.rs` `rail_grown` after the `Next after` menu's guess or `Describe it…` (`arrow`). `Empty rail` drafts nothing.
- **USAGE-122** `ticket_add`, via `field`, `card`, `note`, `session`, `tool` or `brain`. You: `board/rails.rs`, once each is on the board: `draft_ticket` (the add bar, `field`), `add_drafted_ticket` (a ticket card's `Add ticket`, after a draft that couldn't go on or from `New ticket here…`, `card`), `notes_to_rail` (`note`, once a drop), `put_on_rail` (`session`). Claude: `add_tickets` and `create_ticket` (`tool`, or `brain` from a rail's brain), and the brain's `split_ticket` (`brain`).
- **USAGE-123** `ticket_play`, via `card` or `menu`: `board/rails.rs` `start_ticket_here`, once its session has started, the via from its caller: a loose ticket's ▶ (`board/cards/ticket.rs`, `card`) or its menu's `Start session` (`menu`).
- **USAGE-124** `ticket_retry`, via `menu` or `tool`. You: `board/rails.rs` `retry_ticket`, from a ticket's menu (`Retry`, and `Retry with a note…`'s dialog), once the core has it. Claude: a brain's `retry_ticket`.
- **USAGE-125** `ticket_mark_done`, via `menu` or `tool`. You: `board/rails.rs` `mark_ticket_done`, from a ticket's menu, once the core has it. Claude: `mark_ticket_done`.
- **USAGE-126** `rail_arrow`, via `dock`, `shortcut`, `edge`, `button` or `menu`, kind `move` or `copy`. A new arrow from a rail to a rail, where `board/overlays/ink/input.rs` `ink_mouse_up` ends its link gesture, as `move` (the transfer a new one gets, RAIL-102), with the via `link_add` takes for it (the Arrow tool's `dock`, or `shortcut` when it was taken up with its key, A; a rail's port's `edge`); it's a `link_add` too. A transfer switched, as the kind it now is, in `board/rails.rs` `set_transfer`: an arrow's chip (`switch_transfer`, `button`) and `Moves` or `Copies` in a rail's sentence (`board/rail_sentence.rs` `arrow_items`, `menu`).
- **USAGE-127** `rail_setting`, via `menu`, kind `pace`, `mode`, `brain`, `pause`, `clear`, `delete` or `checks`: `board/rails.rs`'s menus, by what changed (`setting_kind`): a pace (`pace_items`, `pace`); who works its tickets (`pace_items`, `mode`); `Give it a brain` and `Make it simple` (`set_rail_mode`, `brain`); `Pause` and `Go on` (`pause_rail`, `pause`); `Clear finished` (`clear_rail`, `clear`); `Delete rail…` once it's answered yes (`delete_rail`, `delete`); and its checks, ticked, allowed or taken away (`board/rail_checks.rs` `set_checks`), or asked of Claude (`run_checks_work`, as it starts), as `checks`. Renaming it, `What it does…` and `Open its brain` aren't settings.
- **USAGE-128** `coordinator_new`, via `grid`: `board/coordinator.rs` `create_coordinator`, once it has started, from the New grid's `Coordinator…`.
- **USAGE-129** `coordinator_message`, via `tool`: a coordinator's `message_session`.
- **USAGE-130** `consultant_new`, via `grid`: `board/consultants.rs` `create_consultant`, once it's made, from the New grid's `Consultant…`.
- **USAGE-131** `consultant_ask`, via `card` or `menu`: `board/consultants.rs` `ask_consultant`, once its chat has started, the via from its caller: the card's Ask (`board/nodes.rs`, `card`) or its menu's `Ask …` (`menu`).
- **USAGE-132** `consultant_review`, via `card`: `board/consultants.rs` `review_consultant_line`, once the core has the review.
- **USAGE-133** `goal_new`, via `menu` or `grid`: `board/goals.rs` `create_goal`, once it's made, the via its New goal dialog was opened with (`GoalAsk::via`): the board menu's New goal here and a card's `Make this a goal…` (`menu`), and the New grid's Goal… (`grid`).
- **USAGE-134** `goal_check_in`, via `menu` or `schedule`: `board/goals.rs` `check_in_goal`, from a goal's menu (`Check in now`, `menu`), once the core has checked in; and `nodus-core` `schedules.rs` `run_due_goals`, for each check-in that went (not one that paused the goal after its most check-ins).
- **USAGE-135** `automation_new`, via `menu` or `grid`: once the action dialog saves a new automation (`actions/dialog.rs` `submit`), opened by `board/tiles.rs` `new_automation` from the board menu's New automation here (`menu`, its tile at the spot) or the New grid's Automation… (`grid`).
- **USAGE-136** `automation_run`, via `menu` or `schedule`: `board/commands.rs` `run_action`, once the run has started, from a tile's `Run now` (`board/tiles.rs`, `menu`); and `nodus-core` `schedules.rs` `run_due_schedules`, for each run that started. The actions rail's buttons run actions too, which is `session_new` (USAGE-060), not this.

### Card extras and the app

- **USAGE-150** `drawer_open`, via `card`: a card's drawer pinned open with a click on its lip (`board/cards/drawer.rs`, DRAWER-037), not opened by the pointer passing over it.
- **USAGE-151** `changes_open`, via `card` or `title_bar`: `git/mod.rs` `open_diff_for`, the via from its caller: a session card's files button (`board/cards/install.rs` `open_changes`, `card`) or the title bar's Changes (`open_diff`, `title_bar`).
- **USAGE-152** `whats_new`, via `auto`: `shell/whats_new/mod.rs` `show_whats_new`, when it has slides to show, from `ask_whats_new` at launch. Nothing else opens it.
- **USAGE-153** `problem_report`, via `menu`: `feedback/mod.rs` `sent`, once the report has been sent, from the dialog the app menu's Report a Problem… opens.
- **USAGE-154** `settings_change`, via `panel`, kind `appearance`, `capture_voice`, `notifications`, `updates`, `servers` or `privacy` (the Settings section it was changed in, `Section::usage_kind`): `settings/mod.rs` → `state.rs` `change_settings`, once the core has the change. Turning counting off sends nothing (USAGE-009), so `privacy` is only ever turning it on. Phones changes no settings, and settings changed elsewhere (the title bar's Focus switch, the bar's model chip, the note's Turn off) go through `update_settings`, which isn't counted.
- **USAGE-155** `project_add`, via `button`, `menu`, `drop`, `panel` or `tool`, kind `laptop`, `server` or `github`. You: `state.rs` `add_project` once it's added (`laptop`), the via from its caller: the title bar's New Project, the projects' Choose Folder… and the project rail's + (`button`), the app menu's New Project (`menu`), and folders dropped on the projects (`drop`); and in the server dialog (`panel`), once each is done, `servers/mod.rs` `toggle` linking a project to a server (`server`) and `add_repo` (`github`). Claude: `create_project` (`laptop`).
- **USAGE-156** `server_connect`, via `panel`: once a server has been added, in `servers/mod.rs` `connect`, or signed in to, in `servers/connect.rs` `signed_in`.
- **USAGE-157** `call_join`, via `button`: `board/presence.rs` `join_call`, once the call is joined.
- **USAGE-158** `phone_pair`, via `panel`: the Mac's side, once a phone has paired: `settings/phones.rs` `refresh`, when a phone it didn't know shows up while its code is up.
- **USAGE-159** `update_install`, via `button` or `auto`: `shell/core_shell.rs` `install_update` → `UpdatesApi::install`, as Restart to Update is pressed in the title bar or Settings › Updates (`button`); and `nodus-core` `nodus.rs` `shutdown`, when the app quits into an update it downloaded by itself, not after Restart to Update (`Updater::installs_on_quit`, `auto`).

### Claude's tool calls

- **USAGE-170** Claude's side is all in one place: `nodus-tools` `McpServer::call_tool` (`server.rs`), with `by: claude` and `via: tool` (`brain` as USAGE-122 says), once per call that succeeded, for the tool's board (`laptop`, as a server's calls run there, USAGE-006). It's one exhaustive match on the tool's name (`nodus-tools` `usage.rs` `counts`), so a new tool fails a test until someone decides: the test walks every tool any session is given (schema.rs) and fails on one the match doesn't name. The server tells a `ToolUse` (`McpServer::counting`), which the core gives (`usage.rs` `ClaudeUses`); a call that failed, or a tool the session doesn't have, tells it nothing.
- **USAGE-171** The tools and their features: `create_session`, `start_session` → `session_new` (kind `claude`); `archive_self`, `archive_sessions` → `session_archive`; `create_note` → `note_new`; `draw_on_board` → `shape_add`, `link_add`, `picture_add` and `ink_draw`, one for each kind of thing it drew; `update_drawing`, `erase_from_board` → `drawing_edit`; `create_frame` → `frame_new`; `change_board` → `board_change` when it changed, archived, deleted or grouped anything, and `group` (kind `group` or `ungroup`) when it grouped or ungrouped; `look_at_board` → `board_look`; `create_view` → `view_new`; `show_page` → `page_show`; `show_visual` → `visual_show`; `ask` → `form_ask`; `create_doc`, `open_doc` → `doc_new`; `reply_to_comment` → `doc_comment`; `create_rail` → `rail_new`; `add_tickets`, `create_ticket`, `split_ticket` → `ticket_add`; `retry_ticket` → `ticket_retry`; `mark_ticket_done` → `ticket_mark_done`; `message_session` → `coordinator_message`; `create_project` → `project_add` (kind `laptop`).
- **USAGE-172** Not counted: the tools that only read (`list_board`, `list_notes`, `list_projects`, `list_rails`, `list_sessions`, `list_views`, `get_view`), and `update_note`, `update_view`, `delete_ticket`, `finish_ticket`, a goal's `goal_update` and `goal_finish`, and a brain's `set_needs`, `let_through` and `set_pace`.

## Part C · What the user sees

### The note

- **USAGE-190** The note is due when counting is on (USAGE-001) and it hasn't been answered (`usage.noteClosedAt` isn't set): on a new install, on the first launch of the update that brings counting, and when counting is turned on before it was answered. The UI asks at launch and again once the switch has changed. It waits for the What's new card (06 UPD-096) to close, its exit too, and hides at once while the switch is off. It sits at the bottom right of the window, 16 px in; on a board, 12 px above the minimap, which keeps it clear of the bottom bar at any width. It rises in as What's new does (8 px and a fade, `--dur-med`) and sinks back once answered (15 MOTION-011): a small card on `--bg-elevated` saying `Nodus counts which features get used, never what you type, your code or your files.`, with **What's counted**, **Turn off** and **OK**. It stays until **Turn off** or **OK**, across launches.
- **USAGE-191** Once it has been drawn in a window the OS says is visible (not minimized, covered or on a sleeping display), the UI calls `notice_seen()`: `noticeSeenAt` is set, and sending can start (USAGE-007). A note seen but not answered is due again at the next launch.
- **USAGE-192** **What's counted** (an accent link) opens `https://github.com/saleem-hadad/nodus/blob/main/docs/usage.md` and leaves the note up. **Turn off** turns counting off (USAGE-009) through the settings, as the switch does, and closes it. **OK** closes it. **Turn off** and **OK** are plain buttons of the same weight, and both call `note_closed()`, so neither brings it back, even when counting is turned on again.

### Settings › Privacy

- **USAGE-200** Settings gains a section, **Privacy**, after Servers and before Phones (`Section::ALL`), so it's the seventh in the sidebar. It holds one switch row, **Count which features get used**, with the hint `Which features, the app version and OS. Never what you type, your code, files or names.` and a **What's counted** link that opens `docs/usage.md` as USAGE-192 does. The switch is `countUsage`.
- **USAGE-201** With `DO_NOT_TRACK` set (USAGE-003), the switch shows off and greyed out, and the hint is `Off because DO_NOT_TRACK is set.` A build that can't count (USAGE-004, USAGE-005) shows the switch as it's set.

## Part D · The docs

- **USAGE-210** `README.md`'s "🔒 Private by design" says that your boards, chats and code stay on your machine; that Nodus counts which features get used (never what you type, your code or files) so we know what to improve; and that it turns off in Settings › Privacy or with `DO_NOT_TRACK=1`. It links `docs/usage.md`. The section's other facts (servers, xAI, capture, Remote Control) stay.
- **USAGE-211** `docs/how-it-works.md`'s "Your data" gets a short paragraph: what's counted, where it goes (PostHog's EU cloud, the IP discarded), the random install id (deleted when counting is turned off), and how to turn it off.
- **USAGE-212** `docs/usage.md`, **What Nodus counts**, is the page every **What's counted** opens. It lists both events with every property and every value, what's never sent (USAGE-213), when nothing is counted (part A's rules), and where it goes. A test in `nodus-usage` reads it (`include_str!`) and fails when a `Feature`, `Via` or `Kind` value or an `app_daily` range isn't on it.
- **USAGE-213** **Never sent:** prompts, chats, transcripts, code, file names, paths, the titles of projects, cards, tickets, rails, views and frames, server names, branch names, error messages, anything typed or said, and the IP address.

## What changes in other specs

These entries change as the parts land, each in the commit that changes the code:
- 01: `countUsage` in the settings, and `usage` at the top of `state.json` (both kept through `extra`, USAGE-016).
- 06: `release.yml` passes `NODUS_POSTHOG_KEY` to the app's build steps only (USAGE-004).
- 08: Settings has a Privacy section (USAGE-200, UI-350).

## Where this spec differs from the plan

The plan's paths and names were checked against main on 2026-12-11. What moved or didn't match:
- `ticket_add`'s via: the plan's `sentence` and `lane` aren't used, as on main no rail sentence or empty lane adds a ticket (the lane drafts the rail itself, which is `rail_draft`). Notes dropped on a rail are `note` and a session card dropped on one is `session`. `take_session` and `add_ticket` are the core's (`RailsApi`); the UI's are `put_on_rail`, `draft_ticket` and `add_drafted_ticket`.
- `agents_open` also has `card` (a session card's agents button and the agent deck), and no `shortcut`, as no key opens it.
- Found wiring T-226 (2026-12-12): `card_expand` from a card's own button is `card`, not `button`, as USAGE-052 defines them. `session_archive` also comes from a card's Archive button (`card`), the selection bar (`selection`) and the session window (`window`). `search` also comes from the app menu (`menu`), and `focus_mode` from the title bar's switch (`button`). A double-click on the empty board starts a session too, and counts as `shortcut`. The app menu's keys can't be told from its clicks, so they're `menu`. `nodus-usage` sits in L2, below `nodus-tools`, which names its values.
- The chat's queue is in `chat/view.rs` (`deliver`, `send_queued_now`), not `chat/composer.rs`; `start_merge` and `ask_outcome` are in `board/bar.rs`; ink is under `board/overlays/ink/`; `paste_notes` is in `board/clipboard.rs`.
- `ink_draw` fires where a pen stroke ends, not in `ink_commit`, which erasing, moving and recolouring call too. `link_add` fires where the link gesture ends.
- The capture panel's voice is `capture/panel.rs` `press_mic`, not `Mic::record`.
- Found wiring T-227 (2026-12-12): the note pad (a click on its top sheet, or one dragged off) makes notes too, and counts as `dock`, as BOARD-069 makes the pad part of the dock. The Shape and Arrow tools have keys (R, A) as the Pen does (P), so `shape_add` and `link_add` take `shortcut` as `ink_draw` does, by how the tool was taken up. A link gesture starts with the Arrow tool or at a rail's port or an edge dot, not in `link_press`, which only takes a link's end elsewhere. A thing's menu groups and ungroups (`menu`), the New grid opens New doc (`grid`), and Speak here's bubble can make a view (`ring`). A selection ask's `answer` and `change` are only known once Claude has picked (`picked_ask`), so it's counted then. `add_shape` counts and `put_shape`, which pictures go up through, doesn't.
- Found wiring T-228 (2026-12-13): a ticket's `Start session`, `Retry` and `Mark done` are in its menu, so `ticket_play` takes `menu` besides ▶'s `card`, and `ticket_retry` and `ticket_mark_done` take `menu` instead of `card`; a goal's `Check in now` and a tile's `Run now` are menu rows too (`menu`, not `card`), and nothing makes a goal from a card's own button (a card's `Make this a goal…` is its menu's). A consultant is asked from its menu as well as its button. Arrows between rails are drawn mostly from a rail's port (`edge`) or with the Arrow tool by its key (`shortcut`), and an arrow's chip is a `button`. `rail_setting`'s `mode` is who works the tickets and `brain` is `Give it a brain` and `Make it simple` (`set_rail_mode` sets a rail's `mode`, Simple or Brain). What's new has no menu row, so it's only `auto`; Settings has no Board section since T-261, so `settings_change` has no `board` kind. Projects are added from buttons and dropped folders as well as the app menu, and from the server dialog (`panel`). `automation_new` counts once the new automation is saved, not as its dialog opens.
- Settings already has seven sections (Phones is the seventh, when shown), so Privacy goes after Servers and before Phones.
- `app_daily`'s day counts need `usage.day`, besides the plan's `installId`, `noticeSeenAt` and `lastDaily`.
- The note keeps its answer, `usage.noteClosedAt` (T-225), so one seen but not answered shows again at the next launch, as "It stays until Turn off or OK, across launches" says; `noticeSeenAt` only lets sending start.
- On a board the note sits above the minimap rather than covering it, which keeps it clear of the bar at any window width.

## Not covered yet

- Claude's tool calls on server boards, and schedules that run on servers: they run on the server, which sends nothing (USAGE-006).
- Anyone who turns counting off or sets `DO_NOT_TRACK`, and every dev build. The numbers are lower bounds.
- Crashes, errors and timings: none are sent.
- The size of server boards in `app_daily`: `cards`, `rails` and `views` count laptop boards only.
- Prompts one by one: they're only `app_daily`'s range.
- Reading the numbers back in the app. PostHog's dashboard and the board's Feature usage view, with its idea tickets, are set up by hand through PostHog's tools, not by this spec.
