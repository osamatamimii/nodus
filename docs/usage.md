# What Nodus counts

Nodus counts which of its features get used, so we know what to improve. It never sends what you type, your code or your files. This page lists everything it sends, and every value it can hold.

Turn it off in **Settings › Privacy**, or set `DO_NOT_TRACK=1`. Every behavior is in [spec 29](specs/29-usage.md).

## Where it goes

Straight to PostHog's EU cloud (`eu.i.posthog.com`), in batches of up to 50, about once a minute. PostHog discards the IP address it comes from, and every event asks it not to look up where that is. While you're offline, events wait in `usage/queue.jsonl` in the app's data folder, which keeps the newest 2,000.

Each install has a random id, made from nothing about you or your machine. It's how PostHog tells one install from another. Turning counting off deletes it, along with anything still waiting to be sent, and turning it back on starts a new one.

## What's never sent

Prompts, chats, transcripts, code, file names, paths, the titles of projects, cards, tickets, rails, views and frames, server names, branch names, error messages, anything typed or said, and the IP address.

## When nothing is counted

- **The switch is off**, in Settings › Privacy or with the note's **Turn off**.
- **`DO_NOT_TRACK` is set** to anything but empty or `0`, in the app's environment or your login shell's (on Windows, the app's own).
- **The build isn't a release.** Only release builds have PostHog's key, so a build from source or a fork never sends.
- **`NODUS_AUTOMATION` or `CI` is set**: test runs and CI.
- **On a Nodus server.** `nodus serve` sends nothing. The app counts what you do on a server board, as `board: server`, but Claude's tool calls and schedules there run on the server, so they aren't counted.
- **Before the note.** Nothing is sent until the note in the corner of the board has been on screen. **Turn off** there deletes what was waiting.

## The events

There are two: `app_daily`, once a day, and `feature_used`, when you or Claude use a feature. Every value comes from the fixed lists below. Nothing is built from text.

### On every event

| Property | Values |
| --- | --- |
| `app_version` | The app's version, as `1.0.52` |
| `os` | `macos`, `windows` |
| `os_version` | The major number only: macOS's, as `15` or `26`, or `10` or `11` on Windows |
| `arch` | `arm64`, `x86_64` |
| `$geoip_disable` | `true`, so PostHog doesn't look up where it came from |

Besides those, an event holds its name, the install id, when it happened, and a random id of its own, so a batch sent twice counts once.

### `app_daily`

Once a day, the first time the app is open on a new day. It tells of the last day the app was open, and of the app as it is now. On a new install, or the first day after counting is turned back on, `hours_open` and `prompts` are left out.

| Property | What it counts | Values |
| --- | --- | --- |
| `hours_open` | How long the app was open on the last day it was open | `<1`, `1-4`, `4-8`, `8+` |
| `prompts` | Messages you sent into sessions that day, from a chat or the bar | `0`, `1-10`, `11-50`, `51-200`, `201+` |
| `cards` | Session cards on this machine's boards, archived ones left out | `0`, `1-5`, `6-20`, `21-50`, `51+` |
| `projects` | Projects on this machine | `1`, `2-5`, `6+` |
| `server_projects` | Projects on Nodus servers | `0`, `1`, `2+` |
| `rails` | Rails on this machine's boards | `0`, `1-3`, `4+` |
| `views` | Views and pages on this machine's boards | `0`, `1-3`, `4+` |

Keys typed into a terminal, captures and Claude's own messages aren't prompts. Prompts are only ever counted as this range.

### `feature_used`

When you or Claude use a feature. The same values are counted at most once a minute, so drawing, undoing or talking doesn't send an event each time.

| Property | Values |
| --- | --- |
| `feature` | What was used: one of the [features](#features) |
| `via` | Where it was used from: one of the [places](#where-from) its feature lists |
| `kind` | Which kind, for the features that list kinds, and left out for the rest |
| `by` | `you` (the app, and your own schedules) or `claude` (a session's board tool) |
| `board` | `laptop` (a project on this machine, or no board, such as Settings) or `server` (a project on a Nodus server) |

### Features

**Sessions and chat**

| `feature` | What | `via` | `kind` |
| --- | --- | --- | --- |
| `session_new` | A new session card | `button`, `shortcut`, `menu`, `ring`, `bar`, `grid`, `tool` | `claude`, `terminal` |
| `session_fork` | A chat forked at a turn | `chat` | |
| `model_switch` | The model or effort changed | `chat`, `bar` | |
| `pane_split` | Something opened beside a session, in a second pane | `window`, `chat`, `doc` | |
| `card_expand` | A card expanded | `shortcut`, `card`, `menu` | |
| `session_archive` | A session archived | `menu`, `shortcut`, `card`, `selection`, `window`, `drag`, `tool` | |
| `prompt_queued` | A message queued while Claude works | `chat` | |
| `send_now` | A queued message sent at once | `chat` | |
| `attach` | A file or picture attached | `chat`, `bar`, `terminal`, `capture` | |
| `search` | Search opened | `shortcut`, `menu` | |
| `agents_open` | A session's agents opened | `menu`, `card` | |
| `focus_mode` | Focus mode turned on or off | `menu`, `shortcut`, `button` | |

**Bar, capture and voice**

| `feature` | What | `via` | `kind` |
| --- | --- | --- | --- |
| `bar_send` | Something sent from the bar, by what it made or where it went | `bar` | `new_session`, `into_session`, `view`, `note`, `merge` |
| `capture_send` | A capture sent from the floating panel | `panel` | |
| `voice` | A spoken prompt | `bar`, `capture`, `chat`, `card`, `window`, `field`, `ring` | |
| `speak_here` | **Speak here** on the board ring | `ring` | |

**Board**

| `feature` | What | `via` | `kind` |
| --- | --- | --- | --- |
| `ring_pick` | Something picked on the board ring | `ring` | `session`, `terminal`, `note`, `shape`, `text`, `frame`, `mic` |
| `note_new` | A sticky note | `menu`, `ring`, `bar`, `paste`, `dock`, `tool` | |
| `shape_add` | A shape or text | `dock`, `shortcut`, `ring`, `edge`, `tool` | |
| `link_add` | A link between two things | `dock`, `shortcut`, `edge`, `tool` | |
| `picture_add` | A picture | `picker`, `drop`, `paste`, `tool` | |
| `ink_draw` | A pen stroke | `dock`, `shortcut`, `tool` | |
| `drawing_edit` | Claude changed or erased a drawing | `tool` | |
| `frame_new` | A frame | `menu`, `ring`, `selection`, `shortcut`, `tool` | |
| `group` | Things grouped or ungrouped | `shortcut`, `selection`, `menu`, `tool` | `group`, `ungroup` |
| `board_change` | Claude moved, lined up, coloured, linked or removed things | `tool` | |
| `undo` | A step undone or redone on the board | `shortcut`, `selection` | `undo`, `redo` |
| `selection_ask` | A question about a selection, by what came of it | `selection` | `answer`, `change`, `session`, `into` |
| `board_look` | Claude looked at the board | `tool` | |

**Views, pages and docs**

| `feature` | What | `via` |
| --- | --- | --- |
| `view_new` | A view | `menu`, `grid`, `bar`, `ring`, `tool` |
| `page_show` | Claude showed a page beside its card | `tool` |
| `visual_show` | Claude showed a chart, table or stats in its chat | `tool` |
| `form_ask` | Claude asked you questions in a form | `tool` |
| `doc_new` | A doc card | `menu`, `grid`, `drop`, `tool` |
| `doc_comment` | A comment on a doc | `doc`, `tool` |

**Rails and longer work**

| `feature` | What | `via` | `kind` |
| --- | --- | --- | --- |
| `rail_new` | A rail | `menu`, `grid`, `tool` | |
| `rail_draft` | A rail drafted from what it does | `lane`, `arrow`, `field` | |
| `ticket_add` | A ticket added to a rail | `field`, `card`, `note`, `session`, `tool`, `brain` | |
| `ticket_play` | A ticket started with ▶ or its menu | `card`, `menu` | |
| `ticket_retry` | A ticket tried again | `menu`, `tool` | |
| `ticket_mark_done` | A ticket marked done | `menu`, `tool` | |
| `rail_arrow` | An arrow between rails, or its transfer switched | `dock`, `shortcut`, `edge`, `button`, `menu` | `move`, `copy` |
| `rail_setting` | A rail's setting changed | `menu` | `pace`, `mode`, `brain`, `pause`, `clear`, `delete`, `checks` |
| `coordinator_new` | A coordinator | `grid` | |
| `coordinator_message` | A coordinator messaged a session | `tool` | |
| `consultant_new` | A consultant | `grid` | |
| `consultant_ask` | A consultant asked something | `card`, `menu` | |
| `consultant_review` | A consultant's answer accepted, corrected or skipped | `card` | |
| `goal_new` | A goal | `menu`, `grid` | |
| `goal_check_in` | A goal checked in on | `menu`, `schedule` | |
| `automation_new` | A scheduled action | `menu`, `grid` | |
| `automation_run` | A scheduled action run | `menu`, `schedule` | |

**Card extras and the app**

| `feature` | What | `via` | `kind` |
| --- | --- | --- | --- |
| `drawer_open` | A card's drawer pinned open | `card` | |
| `changes_open` | A session's changes opened | `card`, `title_bar` | |
| `whats_new` | What's new shown after an update | `auto` | |
| `problem_report` | A problem reported, once it's sent | `menu` | |
| `settings_change` | A setting changed, by its section in Settings | `panel` | `appearance`, `capture_voice`, `notifications`, `updates`, `servers`, `privacy` |
| `project_add` | A project added: on this machine, on a server, or from GitHub | `button`, `menu`, `drop`, `panel`, `tool` | `laptop`, `server`, `github` |
| `server_connect` | A Nodus server added or signed in to | `panel` | |
| `call_join` | A board call joined | `button` | |
| `phone_pair` | A phone paired | `panel` | |
| `update_install` | An update installed | `button`, `auto` | |

Turning counting off sends nothing, so `settings_change` with `privacy` is only ever turning it on.

### Where from

`via` is one of these:

- `button`: a button on the board or in a window, such as an arrow's chip or Restart to Update
- `shortcut`: a keyboard shortcut, or a double-click on the empty board
- `menu`: a context menu, a card's or rail's menu, or the app's menu (its shortcuts, such as ⌘N, too)
- `ring`: the board ring (a long press)
- `bar`: the prompt bar at the bottom of the board
- `grid`: the board's New grid
- `tool`: a session's tool call
- `chat`: a Claude card's chat
- `window`: the session window
- `doc`: a doc card or pane
- `drag`: dragging onto the archive
- `terminal`: a terminal
- `capture`: the floating capture panel
- `panel`: the capture panel's Send, a Settings pane, or the server dialog
- `card`: a card's own controls, such as a ticket's or a tile's
- `field`: a rail's field, such as the add bar under it
- `selection`: the selection bar
- `dock`: the board's dock: its drawing tools, and the note pad
- `edge`: a shape's edge dots, or a rail's port
- `paste`: pasting onto the board
- `picker`: the file picker
- `drop`: files or folders dropped from Finder or Explorer
- `lane`: a guess picked in an empty rail's lane
- `arrow`: a rail's right port (**Next after**)
- `note`: notes dropped on a rail
- `session`: a session card dropped on a rail
- `brain`: a rail's brain
- `schedule`: a schedule that ran in the app
- `auto`: the app by itself, such as What's new at launch
- `title_bar`: the title bar's Changes
