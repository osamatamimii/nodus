# 24 · Doc cards

Added after 1.0.39. A **doc card** is a markdown file in the project, shown on the board and kept in step with the file: edits made in an editor or by a session show up on the card as they land. Its **role** (`intent`, `spec`, `plan`, `rules`, or plain `doc`) comes from the file's name or a line at its top, and its face says what's in it. A click opens it **in place** on the board, as a session card expands (spec 10 XCARD), in a slim editor that renders markdown as you type. ⤢ takes it into the session window, where it can sit in a pane beside sessions (spec 12 SPLIT). It saves itself into the file in the user's checkout, on whatever branch is checked out, and never commits.

Each doc has **its own Claude**, a session that remembers what was asked and can read the repo, as a view has a brain (spec 04). The user asks it by selecting words, with `/` on an empty line, or in a comment that mentions `@Claude`. It edits the text directly, not as suggestions: the lines it changed glow, a line says what it did, and ⌘Z takes it back. Comments belong to the board, never to the file. Sessions get board tools to write docs and put them up, which is how specs and plans are made for now: the user asks a session to write one from an intent.

The spec has four parts, one build ticket each. Part 1 (the card and its editor) comes first. Parts 2 (New doc and dropping files), 3 (the doc's Claude and comments) and 4 (tools for sessions) each build on part 1 and not on each other. The one exception is `BOARD_TOOL_RULES`, where parts 3 and 4 each add tools (DOC-136).

Sources (new files marked so):
- `crates/nodus-domain/src/doc.rs` (new): `BoardDoc`, `DocComment`, `DocAnchor`, `DocReply`, `DocRole`, a node's `docOf`; a doc's role, title, preview and summary read from its text (DOC-010…DOC-014); its Claude's playbook and the texts of the asks (DOC-082, DOC-093, in `doc/claude.rs`); comments, their anchors and `@Claude` (DOC-110…DOC-114, in `doc/comments.rs`). Also `board.rs` (`BoardSnapshot.docs`, a link end's `doc` kind) and `rail.rs` (`BoardNode::off_board`).
- `crates/nodus-store/src/state.rs`: `docs`.
- `crates/nodus-board/src/docs.rs` (new): the `Board` methods (adding, moving, removing, comments, where a doc goes). Also `notes.rs` (`active_cards`, `obstacles`), `geometry.rs` (`find_free_spot`, `find_spot_beside`), `shapes.rs` (`item_rect`, link ends), `frames.rs`, `coordinator.rs` (`is_member`), `handlers.rs`.
- `crates/nodus-core/src/docs/` (new): `mod.rs` (`window.api.docs`), `files.rs` (reading, saving, watching with `notify`, merging), `claude.rs` (its Claude: starting it, asks, replies, its changes), `tools.rs` (`CoreDocTools`). Also `nodus.rs` (`spawn_session`), `views.rs` (a brain's launch and idle timer, which its Claude reuses), `prompts.rs` (`deliver`), `git.rs` (status, for `not committed`).
- `crates/nodus-transcripts/src/watch.rs`: how a folder is watched with `notify`, which `files.rs` follows.
- `crates/nodus-tools/src/schema.rs`, `server.rs`, `handlers.rs` (`DocTools`), `tests/fixtures/generate.mjs`, `tools.json`.
- `crates/nodus-ui/src/doc_editor/` (new): the editor (`mod.rs`), line styles (`lines.rs`), keys (`keys.rs`), its history (`history.rs`), the selection bar and ask box (`asks.rs`), the comment margin (`comments.rs`).
- `crates/nodus-ui/src/board/docs.rs` (new: the canvas's side: opening, collapsing, drops, the menu), `doc_dialog.rs` (new: New doc), `cards/doc.rs` (new: the face and the open doc), `scene.rs` (`NodeKind::Doc`), `nodes.rs`, `cards/install.rs`, `render.rs` (the drop layer), `input.rs`, `menus.rs`, `mod.rs` (`new_button`), `canvas.rs`, `moments.rs`, `overlays/ink/links.rs`, `components/icon.rs` (`FileText`, lucide `file-text`), `shell/whats_new/slides.rs`.
- `crates/nodus-domain/src/markdown.rs`: a doc's lines and their inline marks as the editor draws them (`md_lines`, `md_inline`, DOC-040, DOC-041).
- `crates/nodus-ui/src/terminal/panes.rs` (`doc:<id>`), `pane_window.rs`, `doc_pane.rs` (new: a doc's pane), `session_window.rs` (the pane buttons and Split's menu both kinds of pane share), `git/diff_modal.rs` (dragging a file out of Changes), `chat/entries.rs` (asks drawn short in its Claude's chat).

## Part 1 · The card and its editor

### Data

- **DOC-001** A board's `docs` sit in `state.json` after `lastTicket`, keyed by id: a lenient record map (SHAPE-030), left out while empty. `BoardDoc { id, path, x, y, expanded?, w?, h?, sessionId?, from?, comments?, createdAt }`.
  - `id` is a lowercase v4 UUID.
  - `path` is the file, relative to the project's folder (DOC-005), up to 1000 UTF-16 units. A board holds a file once: two docs never share a `path`.
  - `x`, `y` are the card's top left in board units, rounded.
  - `expanded` is `true` while the doc is open in place (DOC-030); left out otherwise.
  - `w`, `h` are the size of the open doc's text once resized (DOC-031), rounded, `w` kept within 420…2400 and `h` within 320…1800.
  - `sessionId` is its Claude's session (DOC-080), once it has one.
  - `from` is the session that put it up with `create_doc` or `open_doc` (DOC-130, DOC-132).
  - `comments` are its comment threads, oldest first, at most 200 (DOC-110).
  - A board keeps at most 200 docs.
- **DOC-002** Its Claude's node says whose it is with `docOf: <doc id>`, kept with the fields this version doesn't know, as `rail` is (RAIL-003). The node is `{ sessionId, x: doc.x, y: doc.y, archived: false, title: "<last two parts of the path>’s Claude", createdByApp: true, docOf, autoMode: true, createdAt }`, as a view's brain's is (VIEW-088). It's kept in the board's cards but not drawn (DOC-083).
- **DOC-003** `BoardSnapshot` gains `docs`, oldest first, left out while empty. The core also holds each doc's file as last read, in memory only: `{ text, mtime, exists, tooLarge?, notText? }` (DOC-050).
- **DOC-004** `window.api.docs`, each with the project's id first. A failure's text is shown as ACT-083 has it, with the command's channel:
  - `docs:read { docId }` → the file as DOC-003 holds it. `docs:save { docId, text, base }` → `{ mtime }` (DOC-052), `base` being the text the edit started from. When the file isn't `base` any more (changed on disk, gone, or no longer text), nothing is written and it answers `changed`; `ev:doc-file` brings the file as it is, for the editor to merge and save again (DOC-054). `docs:uncommitted { docId }` → whether git lists the file as changed or untracked (DOC-052).
  - `docs:change { docId, patch: { x?, y?, w?, h?, expanded? } }` → the doc. `docs:remove { docId }` (DOC-027). `docs:restore { docs }` → the docs back (DOC-139).
  - `docs:put { path, at: { x, y }, from? }` → `{ doc, card: new | existing }`: the step every way in shares. The file at `path` (DOC-005) goes up with its card's top left at `at`, moved to the nearest spot clear of NOTE-005's obstacles and the dock. When the file has a card already, that card comes back as `existing`, and the window selects it and brings it into view. The file needn't be there (DOC-056).
  - `docs:create { kind: intent|blank, name, at?: { x, y } }` → the doc (DOC-062). `docs:add { paths, at?: { x, y } }` → the docs (DOC-070).
  - `docs:ask { docId, ask, text }` → `{ sessionId, queued }` (DOC-090…DOC-093), `ask` being `{ kind: selection, start, end, text }` (`start` and `end` UTF-16 offsets in the text), `{ kind: write, line, text }` or `{ kind: comment, commentId }`, and `text` the doc's text as the editor has it, which line numbers and the nearest heading are read from. `queued` says the ask waits for the turn under way to end (DOC-081). `docs:claude { docId }` → its Claude's session id, starting it idle when it has none (DOC-081).
  - `docs:comment { docId, anchor, text }` → the thread. `docs:reply { docId, commentId, text }` → the thread. `docs:resolve { docId, commentId }` (DOC-110…DOC-115).
  - Events: `ev:doc-file { projectId, docId, text, mtime, exists, by }` whenever a doc's file is read and has changed (DOC-053), `by` being `nodus`, `claude`, a session's id, or `editor`. `ev:doc-shown { projectId, docId }` when a session's `create_doc` or `open_doc` finds the file's card there already, for the window on that board to move to it and flash it (DOC-130, DOC-132).
  - Errors: `That doc is gone`, `That comment is gone`, and the ones each item names.
- **DOC-005** A doc's path is relative to the project's folder (the folder sessions start in, SESS-119), with `/` between its parts on every OS. It ends in `.md` or `.markdown` (case aside), else `<path> isn’t a markdown file (.md)`. Resolved, `..` and symbolic links included, it stays inside the folder, else `<path> is outside this project`, checked as GIT-015 checks a diff's path. An absolute path inside the folder is taken as its relative path, and so is one inside a session's own worktree (SESS-217), so a session in a worktree writes and opens docs in the user's checkout.
- **DOC-006** Docs aren't on a server's board yet: every `docs:*` command fails there with `Docs aren’t on server boards yet`, its New grid has no `Doc…`, and dropped markdown files are left out (pictures still go up, SHAPE-008).

### What a doc is

Each of these is read from the file's text, again whenever it changes. Code fences (```` ``` ```` and `~~~` blocks) and a YAML front matter block (a first line `---` up to the next `---`) are skipped by all of them.

- **DOC-010** Its role, first that applies:
  - The first non-blank line is `<!-- role: <role> -->` (spaces and case aside), `<role>` being `intent`, `spec`, `plan`, `rules` or `doc`.
  - The file name (case aside) is `CLAUDE.md` or `CLAUDE.local.md`: `rules`.
  - It's `intent.md`, or ends `-intent.md` or `.intent.md`: `intent`.
  - It's `spec.md`, ends `-spec.md` or `.spec.md`, or sits under a folder named `specs` (at any depth) and isn't `README.md`: `spec`. So this repo's `docs/specs/23-rails.md` is a spec.
  - It's `plan.md`, ends `-plan.md` or `.plan.md`, or sits under a folder named `plans` and isn't `README.md`: `plan`.
  - Otherwise `doc`.
- **DOC-011** Its title is its first heading of level 1 (`# ` and words), through `stripMarkdown` (CARD-027) and trimmed. Without one it's the file name without its extension.
- **DOC-012** Its preview is its first paragraph. That starts at the first non-blank line that isn't a heading, a list item (`- `, `* `, `+ `, `1. `), a quote, a table row (`|`), a rule (`---`, `***`), an HTML comment or a fence. It runs on until a blank line or one of those, its lines joined with spaces, through `stripMarkdown`. A doc without one has `No text yet`.
- **DOC-013** Its summary, by role. A list item nested in another (indented 2 or more) is part of it and isn't counted on its own.
  - `spec`: `1 criterion` / `N criteria`, counting the list items under the first heading whose words include `criteria` or `criterion` (case aside), up to the next heading of its level or above. Without such a heading, the list items that start with a bold ID such as `**RAIL-001**`, as this repo's specs do. With neither, or none counted, `No criteria yet`.
  - `plan`: `1 slice` / `N slices`, counting the numbered items under the first heading whose words include `slice` or `slices`, else every numbered item at the left edge. With none, `No slices yet`.
  - `rules`: `1 command` / `N commands`, counting the list items that start with a code span (`` - `cargo test` ``) and the non-blank lines of fences marked `sh`, `bash`, `zsh`, `shell` or `console`. With none, `No commands yet`.
  - `intent`: its level-2 headings, in order, lowercased, joined with ` · ` (`desired outcome · success · out of scope`). With none, no summary.
  - `doc`: `1 word` / `N words`, the text split on whitespace, marks on their own (`#`, `-`, `|`) left out.
- **DOC-014** Its short path is the path's last two parts (`team-billing/intent.md`), or the file name for a file at the folder's root (`CLAUDE.md`).

### On the board

- **DOC-020** A doc card is a scene node at z 0, with cards, notes and views, 214×160 board units. Its surface is `bg_elevated` with corners of 6 (a page, not a session card's 14) and a 1-unit `border` edge. Hovered, the edge is `border_strong` and the shadow `shadow_md`; selected, a 2-unit accent ring (CARD-005). Padding 11 top and bottom and 12 at the sides, lines 5 apart.
- **DOC-021** Its face, top to bottom:
  - The short path (11, mono, `text_secondary`, one line cut with `…`), and at the right the role chip: the role's word (10, `text_secondary`) on `bg_hover`, radius 8, padding 1×6.
  - The title (14/18, semibold, `text_primary`, one line cut with `…`).
  - The preview (11.5, line height 1.4, `text_secondary`, at most 2 lines cut with `…`); `No text yet` in `text_tertiary`.
  - The summary (11, `text_secondary`, one line).
  - At the bottom, the status line (11, `text_tertiary`, one line): what DOC-022 says, then, when it has comments, ` · `, a `MessageSquare` (11) and their count.
- **DOC-022** The status line, first that applies:
  - Its Claude is working: the sparkle twinkling and `Claude is writing…` with the light passing through it, as MOTION-034 has it.
  - Its Claude is waiting for the user: `Claude needs you`, in `status_waiting`.
  - The file isn't there: `File not found`, and the face's words at 55% (DOC-056). A file just deleted says so at once.
  - Within 4 s of the file changing on disk (DOC-053): `Changed in your editor · up to date`, `Changed by “<session title>” · up to date`, or `Changed by its Claude · up to date`. A session no longer on the board reads as the editor. Nodus's own save (`by: nodus`) says nothing (DOC-055).
  - Otherwise `edited <time>`, the file's modified time as CARD-041 words it (`edited just now`, `edited 5m ago`, `edited 2d ago`, `edited Oct 3`), recomputed whenever the card is drawn again and at least every 30 s.
- **DOC-023** A doc card is a thing on the board like a note: it's selected by a press or a marquee (BOARD-186, BOARD-187), dragged with the selection and saved where it lands, rounded (`docs:change`), and dropped on the dock it goes back. Frames hold it by its middle (FRAME), groups take it (GROUP), and links hold it as a box (LINK-010), so the user can draw `intent → spec → plan`. It's an obstacle for notes, views and drawings placed from then on (NOTE-005).
- **DOC-024** A click on the card, or ↩ or `E` with it the one thing selected, opens it (DOC-030).
- **DOC-025** Its menu: `Open` (hint `↩`), `Open in the session window`, `Its Claude` (Part 3), a separator, `Show in Finder` (`Show in Explorer` off a Mac; off while the file isn't there), `Copy path` (the path as DOC-001 keeps it), a separator, then `Remove from board` (red, hint `⌫`). A read-only board has `Open` and `Copy path` only.
- **DOC-026** A doc put up by a session (`from`) is put down as a note is (MOTION-023); any other pops in (MOTION-010).
- **DOC-027** `Remove from board` (or ⌫ with docs among the selection) takes the card off and leaves the file as it is. Its comments go with it, and its Claude is stopped and its node removed; the transcript stays, as a view's brain's does when its view goes. A doc with comments asks first: `Remove “<title>” from the board?`, `Its 1 comment goes with it. The file stays.` / `Its N comments go with it. The file stays.`, with `Cancel` and a danger `Remove`. Several docs, any with comments, ask `Remove N docs from the board?`, `Their 1 comment goes with them. The files stay.` / `Their N comments go with them. The files stay.` ⌘Z brings them back, comments and all (DOC-139).
- **DOC-140** (added after 1.0.63) ⌘-click opens only a link whose scheme is `http`, `https` or `mailto`, in any case (`nodus_platform::shell::is_web_or_mail_link`). Any other, such as a `file:` URL to an app or an app's own scheme (`vscode:`, `x-apple.systempreferences:`), could start an app from words in a file, so it isn't opened, and the click is a click in the text.
- **DOC-139** ⌘Z after a removal (09 BOARD-194, added after 1.0.46) puts the cards back as they were (`docs:restore` with the docs as they were): where they were, with their comments, and with their Claudes, whose nodes come back (their transcripts out of `hidden`, the session stopped until it's asked). One whose card is on the board again meanwhile, or whose file has a card again, stays off, as do those past DOC-001's 200. Their files are followed again (DOC-050).

### Opening it

- **DOC-030** Opening the doc expands it in place: `expanded` is set and the card grows from its own box to the open doc's over 300 ms (`ease_out`), its top left staying where the card's is, then the board pans just enough to show it whole, as BOARD-103 does. It stacks above compact cards (XCARD-032), and the editor takes the keyboard with the caret at the end of the text. An open doc stays open across launches, as an expanded card does, without taking the keyboard (XCARD-026).
- **DOC-031** The open doc is `w`×`h`, 620×560 until resized, plus 250 units at its right while the comment margin shows (DOC-111) and 300 more while its Claude shows (DOC-084). It's resized from its edges and corners as XCARD-029 says, down to 420×320 for its text; on release `w` and `h` are saved as the text's size.
- **DOC-032** Its title bar is 40 units tall, with a hairline under it, and is the doc's drag handle (XCARD-017). Left to right:
  - The path (12, mono, `text_secondary`, cut with `…`) and the role chip (DOC-021).
  - Then, pushed right, the save state (11.5, `text_tertiary`, DOC-052) or, while its Claude works or waits, DOC-022's first two lines.
  - Then 26×26 buttons (radius 6, `text_secondary`; hovered, `bg_hover` and `text_primary`; on, `bg_selected`):
    - `M↓` (12, medium), tooltip `Show the markdown`, on while the raw markdown shows (DOC-047);
    - `Its Claude` (`Sparkles`, tooltip `Its Claude`, Part 3), on while it shows;
    - `Open in the session window` (`Maximize2`, the ⤢, tooltip `Open in the session window`);
    - `Collapse` (`X`, tooltip `Collapse (Esc)`).
- **DOC-033** Under the title bar, the text scrolls in its own column (DOC-040). Under that, the doc's message line: 30 units with a hairline above it, at 12 in `text_secondary`, empty until something is said (DOC-053, DOC-054, DOC-064, DOC-101, DOC-102). A message stays 6 s.
- **DOC-034** `Collapse`, Esc in the editor with nothing floating over it (the selection bar, the ask box, a comment field), or `E` with the doc selected and the editor not holding the keyboard, folds it back: any pending save is written (DOC-052), and it shrinks to its card over 300 ms. A press elsewhere on the board takes the keyboard away from the editor but leaves the doc open.
- **DOC-035** `Open in the session window` opens the doc in the session window as a pane (SPLIT-004): beside the panes on show when the window is open and has room, else the window on the doc alone. While a doc is in a pane, its card on the board is drawn compact; closing its pane or the window leaves it open on the board (BOARD-103), and the board pans to it (SPLIT-022). Opening a doc from the board while it's in a pane focuses its pane.
- **DOC-036** A doc's pane is the window as MODAL describes it, with a doc's own header:
  - `FileText` (14, `text_secondary`), the title (MODAL-014's place and type), and under it the path (mono, as MODAL-015 shows a folder);
  - the save state;
  - `M↓` and `Its Claude`, then the pane's buttons (SPLIT-006, SPLIT-013).

  Its body is the editor, the margin and the message line as on the board, with the text's column centred. MODAL-003 holds: Esc never closes the window. The panes' lists (SPLIT-020) keep a doc as `doc:<id>`, so a doc opens again beside the sessions it was with; a copy of Nodus from before docs drops those, as it drops any id that isn't a card on the board (SPLIT-021). Split's menu (SPLIT-003) lists the board's docs among its cards, with `FileText`, titled by their titles.

### The editor

- **DOC-040** The editor holds the file's text as plain markdown and draws it as it will read: each line is styled by what it is (DOC-041), and the marks that make it so (`#`, `- `, `* `, `> `, `**`, `*`, `_`, `` ` ``, `~~`, `[`, `](url)`) show, in `text_tertiary`, only on the lines the caret or selection is on. Elsewhere they're hidden, and the line reads as formatted text. The text is 15 with a line height of 1.7 in a column at most 640 wide, centred, with 26 above, 30 at the sides and 60 below. The caret is the accent.
- **DOC-041** How lines are drawn:
  - Headings: level 1 at 26/1.3, weight 650; level 2 at 18/1.4, semibold, 8 above; levels 3 to 6 at 16, semibold, 6 above.
  - A list item: a `•` (`text_secondary`) 7 units in, the text 22 in, and 22 more for each 2 spaces of indent.
  - A task (`- [ ] `, `- [x] `): a 13-unit box with a 1.5-unit `border_strong` edge, corners 3; done, the box is filled with the accent and holds a white tick, and the text is `text_tertiary` and struck through.
  - A numbered item keeps its number, in `text_secondary`, on every line.
  - A quote: a 2-unit `border_strong` bar at its left, the text 14 in, in `text_secondary`.
  - A fence and the lines in it: mono 13 on `bg_sunken`; the fence lines stay, in `text_tertiary`.
  - A rule (`---`, `***`) off the caret's line: a hairline.
  - An HTML comment on a line of its own (DOC-010's role line among them): mono 12 in `text_tertiary`.
  - Inline: `**bold**` at 650, `*italic*` and `_italic_`, `` `code` `` in mono at 0.86 on `bg_sunken` with corners of 4, `~~struck~~`, and `[words](url)` with the words in the accent and the url hidden off the caret's line. ⌘-click (Ctrl-click) on a link opens it (`open_url`), if it's a web or mail link (DOC-140).
  - Tables, pictures and other HTML are drawn as their text, table rows in mono.
- **DOC-042** Blank lines are compact: a blank line off the caret's line is 0.55 of a line tall. On the caret's line, and in the raw markdown (DOC-047), it's a whole line.
- **DOC-043** Return continues a list: after `- ` (`* `, `+ `) the next line starts with the same mark; after a task, with `- [ ] `; after `3. `, with `4. `; each at the item's indent. Return on an empty item (its mark and nothing else) ends the list: the mark goes and the line stays, empty. In a fence, Return keeps the line's indent. ⇧Return starts a plain line. Tab and ⇧Tab on a list item indent and outdent it by 2 spaces (every item the selection is on); elsewhere Tab puts in 2 spaces.
- **DOC-044** A press on a task's box, on a line the caret isn't on, ticks or unticks it (`[ ]` ↔ `[x]`) without moving the caret. On the caret's line the box's marks show as text, to be edited as text.
- **DOC-045** ⌘B and ⌘I (Ctrl elsewhere) wrap the selection in `**` or `*`; a selection already wrapped so is unwrapped. With no selection they put the pair in with the caret between. ⌘A selects the whole text; copy, cut and paste carry plain text (pasted rich text comes in as its plain text, `\r` taken out).
- **DOC-046** ⌘Z and ⇧⌘Z (Ctrl+Z and Ctrl+Shift+Z or Ctrl+Y elsewhere) undo and redo the doc's text. The history is the doc's own, 100 steps, kept in memory while the app runs, so it survives collapsing and reopening. Typing with less than 900 ms between keys is one step, and so is each other edit, a change read from the file (DOC-053), and everything its Claude changed in one turn (DOC-101). Undo and redo are edits, saved like any other.
- **DOC-047** `M↓` shows the raw markdown: every line in mono 13.5 at a line height of 1.7, marks shown, no sizes, boxes or bullets, blank lines whole. It's remembered per doc while the app runs; collapsed and reopened, a doc shows as it did.
- **DOC-048** While the editor holds the keyboard, the board's shortcuts don't fire (as CARD-048's field), ⌘Z is the editor's, not the board's (BOARD-159), and ⌘W closes what MODAL-005 says. A read-only board's doc can be read, selected and copied, but not edited.
- **DOC-049** A file over 2 MB, or one that isn't UTF-8, opens in the raw markdown (DOC-047), not editable, with one line above the text in `text_tertiary`: `This file is too large to edit here (over 2 MB).` or `This file isn’t UTF-8 text, so it can’t be edited here.` (`tooLarge`, `notText`, DOC-003). Its face shows the role and short path, with the title from its name and no preview or summary.

### Saving and following the file

- **DOC-050** The core reads each doc's file when the board loads, and again when it changes (DOC-053). It watches the file's folder, not recursively, with `notify`, as `nodus-transcripts` watches the transcripts' folder, so a file replaced by an editor's atomic save is still seen. Events are gathered for 100 ms before the file is read. It also reads every doc's file again when the window gains focus, and when git status (GIT-023) shows another branch, in case an event was missed.
- **DOC-051** The editor saves itself 600 ms after the last change to the text, and at once when the doc collapses, its pane closes, the board closes or the app quits.
- **DOC-052** Saving (`docs:save`) writes the editor's text into the file in place, keeping its permissions, with the line endings it had (CRLF when its first line break was) and a final newline as it had one (a new file ends with one). It never stages, commits or changes branch. The save state reads:
  - `Saving…` while a save waits or runs;
  - `Saved · not committed` while git status lists the file as changed or untracked;
  - `Saved` when it doesn't (committed or ignored, or the project isn't a repository);
  - `Couldn’t save: <why>` in `status_waiting` when the write fails. A failed save is tried again at the next change and every 5 s.
- **DOC-053** A file read that differs from what Nodus last read or wrote changed on disk. Who changed it, first that applies:
  - Its Claude was working (DOC-100): `claude`.
  - A session on the board was working and has the file among its `editedFiles` (SESS-079): that session.
  - Otherwise: `editor`.

  The card follows at once (DOC-022). An open doc takes the new text as one step (DOC-046), the caret kept on its line and column, moved by the lines added or removed above it. The lines that changed glow for 2.2 s: in Claude's colour for its Claude's (DOC-101), otherwise in the accent at 10%. For a change that isn't its Claude's, the message line says `<file name> changed in your editor · updated` or `Changed by “<session title>” · updated`.
- **DOC-054** A change on disk while the editor has unsaved edits is merged by lines, three ways: the base is the text last read or saved, ours the editor's, theirs the file's. Lines only one side changed take that side. Where both changed the same lines, the editor's are kept and the message line says `Kept your edit where <file name> changed on disk too`. The merged text is saved as any edit is, and ⌘Z steps back through it.
- **DOC-055** A file read the same as the last one Nodus wrote is its own save: nothing shows.
- **DOC-056** A file that's gone (deleted, moved, or not on the branch checked out) leaves its card on the board with `File not found` (DOC-022). Open, the doc shows, instead of its text, `<path> isn’t there any more. It may have been moved or deleted, or be on another branch.` (13, `text_secondary`, centred) and a `Remove from board` button (DOC-027). When the file comes back, so does its text.

### Elsewhere in the app

- **DOC-058** ⌘K search, look_at_board's picture and ⌘C of the board leave docs out (Not covered yet). `list_board` lists them (DOC-134).
- **DOC-059** What's new (06 UPD-098) gets a slide for the release doc cards come in, once all four parts are in: title `Docs on the board`, text `Any markdown file in your repo as a card: write in a slim editor, comment, and ask the doc’s own Claude.`, pictures `<version>-docs-{light,dark}.jpg` of an intent, a spec and a plan linked on a board, the spec open with a comment.

## Part 2 · New doc and dropping files

### New doc

- **DOC-060** The board's New grid (09 BOARD-147) has a `Doc…` tile (`FileText`, lucide `file-text`; `An intent or a blank page`) first in its Work group, before `Rail` (23 RAIL-010). It opens the New doc dialog (DOC-062) for a card in the middle of the view (DOC-064). The Work group is now `Doc…`, `Rail`, `Goal…` (RAIL-146). A server's or read-only board has none (DOC-006).
- **DOC-061** The board's menu has `New doc here…` after `New rail here`, off over the dock and on a read-only board.
- **DOC-062** The New doc dialog, a modal 340 wide:
  - Its title is `New doc`.
  - A two-way switch: `Intent` (picked) and `Blank`.
  - `Name`, a field (placeholder `For example: Saved searches`), focused.
  - `File`, under it the path the doc will have (11.5, mono, `text_tertiary`), following the name and the switch as they change: `docs/work/<slug>/intent.md` for an intent, `docs/work/<slug>/notes.md` for a blank page.
  - A line in `text_tertiary`: `Specs and plans aren’t started by hand: Claude writes them from an intent.`
  - `Cancel` and `Create` (off while the name is empty; `Creating…` while it's made).
  - Return creates it (with a name) and Esc closes the dialog. A failure shows as `Couldn’t create it: <why>`.
- **DOC-063** The slug is the name lowercased, each run of characters other than `a`–`z` and `0`–`9` made one `-`, `-` trimmed from its ends, cut to 60 units (and a `-` the cut leaves at its end trimmed too); empty, it's `untitled`. When the file is already there, or a card on the board holds that path, the slug gets `-2`, `-3`… until it isn't, and the `File` line shows that path.
- **DOC-064** `docs:create` writes the file, making its folders, and doesn't commit it. An intent's text is `# <Name>\n\n\n\n## Desired outcome\n\n\n\n## Success\n\n- \n\n## Out of scope\n\n`, and a blank page's is `# <Name>\n\n`, `<Name>` being the name trimmed, as typed. Its card goes with its top left at `at` (the board menu's spot) or, from the New grid's `Doc…`, its middle at the view's middle, moved to the nearest free spot when that isn't clear (`find_free_spot`, NOTE-005's obstacles and the dock). It pops in (MOTION-010), the board pans to it, and it opens (DOC-030) with the caret at the start of its third line. Its message line says `Created <path> · not committed`.

### Dropping files

- **DOC-070** Markdown files (DOC-005) dropped on the board from Finder (or Explorer), over cards and notes too, become doc cards where they're dropped: the first with its middle at the drop point, each next one 32 units down and right of the one before, each moved to the nearest free spot. The new cards are selected, and the board pans just enough to show the first (BOARD-103). Pictures in the same drop still go up as pictures (SHAPE-008), and other files are left out.
- **DOC-071** A dropped file already on the board as a card adds nothing: the board moves to its card and flashes it, as ⌘K's jump does. A markdown file outside the project is left out, and so is a file that's neither markdown nor a picture; a drop that leaves any out says so once, in the board's toast: `Only markdown files in this project can be docs`.
- **DOC-072** In the Changes window (spec 05 GIT-036), a row of a markdown file that isn't deleted can be dragged out:
  - Past 4 px (BOARD-186), a chip follows the pointer: `FileText` and the file name (11, mono) on `bg_elevated`, radius 6, with a 1-unit `border_strong` edge, at 90%.
  - The window and its backdrop fade out over 120 ms, so the board is under the pointer.
  - Dropped on the board, the file becomes a doc card there (DOC-070, DOC-071), and the window stays closed.
  - Esc, or a drop off the board, brings the window back as it was.
  - The same holds in the window filtered to a session's files (GIT-057).
- **DOC-073** A doc made by New doc or a drop has no `from`.

## Part 3 · The doc's Claude and comments

### Its Claude

- **DOC-080** A doc's Claude is a Claude session of its own, one per doc, that it keeps: `sessionId` on the doc, `docOf` on the node (DOC-002). It remembers what was asked, since each ask resumes it, and it runs in the project's folder, so it can read the repo. It runs in auto mode, as sessions started on the board (BOARD-101) and the views' brains the user makes (VIEW-155) do.
- **DOC-081** It starts on the first ask (DOC-090…DOC-093), with that ask as its prompt, or idle, with no prompt, when the user opens it with `Its Claude` before asking anything (`docs:claude`, as VIEW-092 starts a brain). It's started, resumed and asked as a view's brain is (VIEW-089, VIEW-093…VIEW-097): a fresh session first, resumed after (`resume` = its transcript exists), an ask typed in when it's idle and queued while it works or waits (a session's own queue, 16 QUEUE-013, each ask a turn of its own), and its process stopped after 5 minutes idle, to resume when next asked. If it can't start, the ask fails with `Couldn’t start its Claude: <why>`, shown on the message line.
- **DOC-082** Its playbook goes after `--append-system-prompt` every time it starts, resumes, is opened or is sent a prompt, as `brainArgs` does (VIEW-090), built from the doc as it is then. It says:
  - It's the Claude of one doc on the user's Nodus board: `<path>`, in this project's folder.
  - The user asks it from the doc. Asks arrive as messages starting `[Nodus]`, saying what was selected or where, and what's wanted.
  - It changes the file directly with its edit tools, not as suggestions, and only what's asked. It keeps the doc's voice and markdown, and makes no other file unless the user asks in its chat.
  - It never stages, commits, pushes or changes branch: the file is the user's draft.
  - It may read the repo to answer or to get things right.
  - It answers a comment with `reply_to_comment` (DOC-115).
  - It ends each turn with one short sentence saying what it did.
- **DOC-083** Its node isn't drawn, as a view's brain isn't (VIEW-099): `BoardNode::off_board()` is true for a node with `docOf`, so it's left out of the canvas's cards, the active cards (note placement, `list_board`, `look_at_board`, obstacles), ⌘K search, notifications, capture's targets, `list_sessions` and Split's menu. It isn't one of the coordinator's members (COORD-003). It can't be archived: `archive_self` answers `A doc’s Claude stays with its doc; removing the doc stops it`, and `archive_sessions` skips it with `it is a doc’s Claude, which goes with its doc`. The title bar's running count includes it.
- **DOC-084** `Its Claude` shows it beside the doc:
  - On the board, a column 300 wide at the open doc's right (DOC-031), on `bg_sunken` with a hairline at its left. At its top, 38 units tall with a hairline under it, the sparkle and `<short path>’s Claude` (12.5, semibold). Under that, its chat (spec 16), with the composer's placeholder `Message it…`. Before it has said anything, the chat's empty state is `This doc’s own Claude session. It remembers what you asked, and can read the repo.` (11.5, `text_tertiary`).
  - In the session window, it opens in a pane beside the doc's (SPLIT-004), or, with the window full, in the doc's pane as on the board.
  - Pressed again, it hides.
- **DOC-085** In its chat, an ask (DOC-093) is drawn as the user's message, short, its `[Nodus]` text left out (as CHAT-005 leaves out tooling noise):
  - a selection's: `<ask>: “<the selected words, first 60 units…>”`;
  - a write's: `Write: <ask>`;
  - a comment's: `Comment: <text>`.

### Asking it

- **DOC-090** Selecting words in the editor (a selection with more than whitespace in it, made with the mouse or the keys) shows the selection bar 40 units above the selection, or under it with no room: a frosted row of two 26-unit buttons, radius 9.
  - `Ask Claude…`: the sparkle, `text_primary`, medium.
  - `Comment`: `MessageSquare`, `text_secondary`.

  Typing, Esc or the selection going hides it. A read-only board doesn't show it.
- **DOC-091** `Ask Claude…` opens the ask box over the selection (above its words, so they stay in sight, or under them with no room), the words staying selected: 360 wide, radius 10, on `bg_elevated` with `shadow_md`. While it's open the keys are its field's, not the text's.
  - A row: the sparkle, a field (placeholder `Ask Claude to change this…`, focused) and `Ask` (primary).
  - Under it, chips (11.5, radius 10, a 1-unit `border` edge): `Shorter`, `Clearer`, `Fix`.
  - Return or `Ask` sends what's typed (nothing when it's empty), and a chip sends at once.
  - Esc closes it with the selection kept, and a press outside closes it.
- **DOC-092** `/` typed on an empty line, so the line holds only `/`, opens the ask box under that line, with the placeholder `What should Claude write here?` and the chips `Open questions`, `Risks` and `Out of scope`. Typing anything else on the line closes it (it was a slash), and Esc closes it and leaves the `/`. The `/` stays while Claude writes, and Claude replaces it.
- **DOC-093** An ask sends its Claude, through `docs:ask`, one of these messages:
  - A selection's:

    ```
    [Nodus] The user asks about <path>, line <a> (or lines <a>–<b>), where they selected:

    > <the selection, each line quoted, up to 2000 units>

    <ask>
    ```

  - A write's:

    ```
    [Nodus] The user asks you to write in <path>, at line <n>, which holds only “/” (under the heading “<the nearest heading above>”, or at the top):

    <ask>

    Replace that line with what you write.
    ```

  - A comment's (DOC-113): `[Nodus] A comment on <path>, id <comment id>, on “<anchor text>” (line <n>):`, a blank line, the thread so far, one message to a line, oldest first, each as `You: <text>` or `Claude: <text>`, then a blank line and `Answer it with reply_to_comment. Change the doc only if it asks you to.`

  A chip's ask is a sentence:
  - `Shorter`: `Make it shorter; keep what it says.`
  - `Clearer`: `Make it clearer.`
  - `Fix`: `Fix its spelling, grammar and punctuation, and nothing else.`
  - `Open questions`: `Write a short section of the questions this doc leaves open.`
  - `Risks`: `Write a short section on the risks.`
  - `Out of scope`: `Write a short section on what’s out of scope.`

  Line numbers count from 1 in the text as the editor has it when the ask is sent; any pending save is written first, so the file matches.
- **DOC-094** While its Claude works on an ask, a flag sits at the start of the line the ask is about: `✦ Claude` (10/14, white on Claude's colour, `#bf5af2`, corners 3 but the bottom left), with a 2-unit bar of the same colour down the line, as a second caret. The status shows `Claude is writing…` (DOC-022, DOC-032). The user can go on writing meanwhile.

### Its changes

- **DOC-100** A change to the file read while its Claude is working (DOC-053) is its Claude's.
- **DOC-101** Its Claude's changes are made as it writes them: the text takes each, and the lines it changed glow in Claude's colour at 15% for 2.2 s, fading out. Everything it changed in one turn is one step (DOC-046), so one ⌘Z takes back that turn's work. The message line says what the turn has done so far, from a line diff of the text before the turn and now, then ` · ⌘Z to undo`, after the sparkle:
  - `Claude wrote a section` when the lines it added include a heading;
  - `Claude added 1 line` / `Claude added N lines` when it only added;
  - `Claude removed 1 line` / `Claude removed N lines` when it only removed;
  - otherwise `Claude changed 1 line` / `Claude changed N lines`, counting the lines changed, added and removed.
- **DOC-102** A turn on a selection's or a write's ask that ends with the file unchanged says, on the message line, `Claude didn’t change it: <its last words, as COORD-020 takes them, cut to 120 units>`, with `Its Claude` as a link that shows it (DOC-084).
- **DOC-103** A collapsed doc whose Claude changes it shows `Changed by its Claude · up to date` (DOC-022); the glow and the message aren't kept for when it's next opened.

### Comments

- **DOC-110** A comment thread is `DocComment { id, anchor, text, at, replies? }`, `id` a lowercase v4 UUID and `at` when it was made (ms):
  - `anchor` is `DocAnchor { text, before, after, line }`: the words selected (trimmed, up to 300 UTF-16 units), up to 40 units of the text before them and after the words kept, and the line they start on (from 1). A selection is never cut in the middle of a character.
  - `text` is the comment, written by the user: trimmed, and cut to 4000 units when it's longer.
  - `replies` are `DocReply { by: you|claude, text, at }`, at most 50, each trimmed and cut to 4000 units. A comment or a reply of nothing fails with `Say something in text`.
  - A doc keeps at most 200 threads: `This doc already has 200 comments`, and `This thread already has 50 replies`.
  - Comments live with the board in `state.json`, in the doc's `comments` (DOC-001), and are never written into the file. A thread that can't be read, or a reply, is left out, not the doc.
- **DOC-111** The comment margin shows at the open doc's right, 250 wide (DOC-031), while it has a thread or a comment being written:
  - It sits under the title bar, between the text and its Claude's column (DOC-084), with a hairline at its left. The title bar and the message line run over the text and the margin. In a pane (DOC-036) it's beside the editor as on the board.
  - When it opens beside an open doc, the board pans just enough to show the doc whole, as opening it does (DOC-030).
  - At its top, `Comments · kept in Nodus, not in the file` (11, `text_tertiary`).
  - Then the threads, in the order of their anchors in the text, threads whose words are gone (DOC-114) last, oldest first among those. The list scrolls on its own, as the text does (XCARD-027). Each is a card, radius 8, with a 1-unit `border` edge:
    - its anchor's words, one line cut with `…`, 11 in `text_tertiary` with a 2-unit bar in the yellow notes tone at its left;
    - `You` (11, semibold, `text_secondary`) and the comment (12/1.45), with `@Claude` in the accent, medium;
    - each reply under a hairline: `You`, or the sparkle and `Claude`, then its words;
    - a `Reply…` field, and `Resolve` (`Check`, tooltip `Resolve: remove this thread`). A read-only board's threads have neither.
  - In the text, a thread's words have a background in the yellow notes tone at 28%. A click on them scrolls the margin to the thread and rings it in the accent for 1.6 s (the caret goes there as any click puts it); a click on a thread selects its words and gives the text the keyboard.
- **DOC-112** `Comment` in the selection bar (DOC-090) opens a new thread in the margin, at its place among the others: the anchor's words, a field (placeholder `Comment, or @Claude to ask it`, focused), and `Cancel` and `Comment` (primary). Return in the field is a new line; ⌘Return (Ctrl+Return off a Mac) or `Comment` posts it (nothing when it's empty, `docs:comment`). Esc or `Cancel` drops it, and never folds the doc (DOC-034). Posted or dropped, the text has the keyboard again. In a `Reply…` field, Return posts the reply (`docs:reply`) and ⇧Return starts a new line; Esc gives the text the keyboard. A post that fails says why on the message line (DOC-033). After the bar is put away (Esc, an ask, a comment), selecting the same words again brings it back.
- **DOC-113** A comment or a reply that mentions `@Claude` (case aside, as a word: not in `claude@example.com` or `@Claudette`) sends its thread to its Claude (`docs:ask` with `{ kind: comment, commentId }`, DOC-093), its line being where its words start in the text as the editor has it (its kept `line` when they're gone). It's an ask as the text's are: any pending save is written first, the flag sits on its words' line while its Claude works (none when they're gone), and its changes are one step with the glow and the message line (DOC-101). A comment's turn that changes nothing says nothing on the message line (DOC-102 is the text's asks'). Under the thread, a reply from Claude shows at once, `Reading the doc and the code…`, with the light passing through it (MOTION-034), until its Claude replies (DOC-115) or its turn is over. If that turn ends without a reply in the thread, its last words (as COORD-020 takes them) become the reply, `by: claude`. When several comments' asks were queued one after another (DOC-081), a turn's last words go to the last of them; the core keeps what waits in memory only, so after the app restarts a thread waits without `Reading…` and its reply shows when it comes.
- **DOC-114** A thread's anchor is found again whenever the text changes: its words with the same text before and after, nearest its line; else its words alone, nearest its line. Found, the core updates its `line` when the doc is saved (and keeps it there). When its words are deleted, or changed so they're no longer in the text, the thread isn't: it stays, last in the margin, its anchor struck through, with `The words it was on are gone` (11, `text_tertiary`) under it, keeping the `line` it last had; nothing is tinted in the text and a click on it selects nothing. Nothing moves it onto other words. If the words come back (⌘Z, or typed again), it finds them and takes its place again. `Resolve` is how it goes.
- **DOC-115** A doc's Claude gets one more board tool, `reply_to_comment { comment_id, text }`, at the end of its `tools/list` and allowed like the others. It adds `text` to the thread as a reply `by: claude` (`docs:reply`'s rules) and answers `{ ok: true }`. Errors: `reply_to_comment is only for a doc’s Claude` from any other session, `There’s no comment <id> on this doc`, and `Say something in text`. The description: `Replies in a comment thread on the doc you look after, on the user's Nodus board. Use it to answer a comment that mentions @Claude; Nodus sends you the thread and its id. Keep it short: what you found, or what you changed in the doc.`
- **DOC-116** `Resolve` removes the thread (`docs:resolve`; `That comment is gone` when it already went). The face's count is the number of threads (DOC-021).

## Part 4 · Tools for sessions

- **DOC-130** Every session's board tools gain `create_doc { path, markdown, replace? }`. It writes `markdown` into the file at `path` (DOC-005), making its folders, and doesn't commit it. Then:
  - When the file has no card on the board, its card goes up beside the caller's card (DOC-133), put down as a note is (DOC-026), with `from` the caller.
  - When it has one, nothing new goes up: the board moves to that card and flashes it, as ⌘K's jump does.

  An open doc of that file takes the text as a change from that session (DOC-053). It answers `{ doc_id, path, card: "new" | "existing" }`.

  Errors: `path is required: a markdown file in this project, such as docs/work/billing/spec.md`, DOC-005's, `markdown is required`, `<path> already exists. Pass replace: true to write it anew, or use open_doc to put it on the board as it is`, `Couldn’t write <path>: <why>`, `This board already has 200 docs`.

  The description: `Writes a markdown file in this project, not committed, and puts it on the user's Nodus board as a doc card beside your card. There the user reads it, edits it, comments on it and asks its own Claude about it. Use it for a doc the user should read and shape, such as a spec or a plan written from an intent. path is relative to the project's folder. A file that's already there is replaced only with replace: true. If the file is on the board already, the board shows its card instead of adding another.`
- **DOC-131** `markdown` is a string of up to 1,000,000 UTF-16 units (longer fails with `markdown is too long: at most 1,000,000 characters`). It's written as given, with a final newline added when it has none.
- **DOC-132** `open_doc { path }` puts an existing markdown file on the board as a doc card beside the caller's card (DOC-133), with `from` the caller; when the file has a card already, the board moves to it and flashes it instead. It answers `{ doc_id, path, card: "new" | "existing" }`. Errors: `path is required`, DOC-005's, `There’s no file <path> in this project`, `This board already has 200 docs`. The description: `Puts a markdown file from this project on the user's Nodus board as a doc card beside your card, where the user can read, edit and comment on it, or shows its card if it's there already. path is relative to the project's folder.`
- **DOC-133** Where a session's doc goes: under the newest doc whose `from` is the caller (at its `x`, its `y` + 160 + 32), else beside the caller's active card (`find_spot_beside` its box, 214×160, gap 32, SESS-202), else right of the rightmost active card, else right of the dock, as NOTE-006 (3)…(5) say; then the nearest free spot clear of NOTE-005's obstacles and the dock. A run, a brain, a doc's Claude, an inside session and a rail's session have no card, so theirs go beside the rightmost card.
- **DOC-134** `list_board` (TOOL-102) lists `docs` when there are any, oldest first: `{ id, path, title, role, x, y, w, h, comments, yours?: true }`, the box as drawn (open or not), `comments` the number of threads, and `yours` when the caller put it up. A link's end on a doc is `{ id, kind: "doc", name }`, `name` being its title, and `linked_to_this_session` words it `→ doc “<title>”`. `draw_on_board`'s links take a doc's id as an end (TOOL-105), and `update_drawing` moves a doc by its `x` and `y` as it moves a view (TOOL-107: `“<id>” is a doc, which update_drawing only moves, so it takes x and y but not <key>`).
- **DOC-135** On a server's board, `create_doc` and `open_doc` fail with `Docs aren’t on server boards yet` (DOC-006), and `list_board` has no `docs`.
- **DOC-136** `tools/list` (TOOL-019) gives every session `create_doc` and `open_doc` after `add_tickets`, and a doc's Claude `reply_to_comment` at the end (DOC-115). `BOARD_TOOL_RULES` grows from 32 to 35: `mcp__nodus__create_doc` and `mcp__nodus__open_doc` after `mcp__nodus__add_tickets`, and `mcp__nodus__reply_to_comment` after `mcp__nodus__retry_ticket`. Part 3 adds its one and part 4 its two, whichever is built first.
- **DOC-137** The board tools' instructions (TOOL-017) change in five places, which keeps them within Claude Code's 2048 (2037 units, from 2013):
  - `shapes (boxes, ellipses, diamonds, words) and links (arrows between cards, notes, views and shapes)` becomes `shapes and links (arrows between things on it)`.
  - `Pass another project to the note tools for its board; list_projects lists the projects.` becomes `Pass another project (list_projects) to the note tools for its board.`
  - `with the pictures and ink sketches words can’t describe` becomes `with the pictures and sketches words can’t describe`.
  - The last sentence becomes ` Rails are work queues: list_rails shows them, add_tickets adds work. To write a spec, plan or doc, call create_doc instead of replying with it; it goes on the board. open_doc puts up a file.`

  The docs sentence says what to do, as the chat's sentences do (`To show a chart…, call show_visual`). Built (T-13), a real session (Sonnet, Claude Code 2.1.281) asked `Write a short spec for adding saved searches to this storefront.` answered in its reply with `Docs are markdown files on the board: create_doc writes one, open_doc puts one up.`, and with two other wordings that weren't put as a step (`… goes on the board with create_doc, not in your reply`). With this sentence it loaded `create_doc` and wrote `docs/specs/saved-searches.md` beside its card.
- **DOC-138** A session is told nothing more about docs: no button writes a spec or a plan yet. The user asks a session, and it writes the doc with `create_doc` (often from an intent it reads first, and linked to it with `draw_on_board`).

## Not covered yet

- A button that writes a spec or a plan from an intent. For now a session writes them with `create_doc` when asked (DOC-138).
- Turning a plan into rail tickets. A session can already do it with `add_tickets` (RAIL-132) when asked.
- Docs on a Nodus server's board (spec 18): comments from several people, whose doc it is, and where its file is saved.
- Following a file that's renamed or moved: its card says `File not found` (DOC-056), and the new path can be dropped on the board as a new card.
- Docs in ⌘K search, `look_at_board`'s picture, ⌘C of the board, and the archive.
- Tables, pictures and HTML drawn as what they are, and find and replace in the editor.
- Its Claude's suggestions shown as changes to accept or reject: it edits the text directly, and ⌘Z takes a turn back (DOC-101).
- More than one ask at a time with their own flags: asks made while its Claude works are queued (DOC-081) and the flag shows the one under way.
- Committing a doc from the board. It's saved, not committed (DOC-052), and the Changes window lists it.
