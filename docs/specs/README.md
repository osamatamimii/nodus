# Behavior specs

Every behavior of Nodus, one file per domain, each with an ID (`SESS-042`, `UI-105`). They were written from the TypeScript of 0.9.4, the Electron app, before Nodus was rebuilt in Rust, and every one was ported and checked off before 1.0.0. Comments and test names cite the IDs where a behavior is implemented (`// SESS-042`).

When you change a behavior, change its entry in the same commit, and say what 0.9.4 did if it differs (as UI-105 does).

| File | Covers |
| --- | --- |
| `01-platform-shell.md` | app lifecycle, menu, environment, store, settings |
| `02-session-host-status.md` | session host and its protocol, terminals, the status machine, agents, usage, notifications |
| `03-sessions-transcripts.md` | creating, opening and stopping sessions, claude's arguments, transcripts, search, summaries, naming |
| `04-board-tools-views.md` | the board tools' MCP server, where notes go, views, ink storage |
| `05-actions-voice-git.md` | the actions rail, voice prompts, git status, diff and log |
| `06-updater-release.md` | updates, packaging, signing, CI, releases, the smoke test, the 0.9.4 handoff |
| `07-capture.md` | floating capture: the panel, the double tap, screen context, the guess, submitting |
| `08-projects-shell-ui.md` | title bar, settings, projects grid, project rail, theme tokens, menus, modals |
| `09-board-canvas.md` | pan and zoom, selection, dragging, shortcuts, context menus, sections (now frames, 17), archive, layout |
| `10-board-cards-notes.md` | session cards, expanded cards, the agent deck, the archive stack, notes and the pad |
| `11-board-overlays.md` | the prompt bar, ⌘K search, the merge dialog, ink, the selection bar |
| `12-terminal-ui.md` | terminals, the terminal modal, transcript preview, the agent viewer |
| `13-feedback.md` | Help › Report a Problem…: the dialog, screenshots, the issue it becomes, the feedback server |
| `14-board-shapes-links.md` | Shapes, pictures and links on the board, and the dock tools that make them |
| `15-motion.md` | things arriving and leaving, status changes, and Claude's signature: drawing, working, finishing, building a view, guessing |
| `16-rich-sessions.md` | Claude cards as a chat: the transcript drawn as messages, charts, forms and pages from Claude, and the prompt queue the Stop hook hands over |
| `17-frames-groups.md` | frames (what sections became) that hold whatever lies in them and keep their size, Claude naming them, and groups that glue things together |
| `18-hosted.md` | hosted Nodus: the Linux server, its install, the wire, members and sign-in, GitHub, Claude accounts, worktrees, working together, updates, the security model |
| `19-card-drawer.md` | a card's drawer: the pull requests its session opened (kept, looked up on GitHub through `gh`) and the servers it started (found by their environment), a lip that slides open, Stop |
| `20-scheduled-actions.md` | actions that run on a schedule, their tiles on the board, and views' schedules on show |
| `21-goals.md` | goals: one session pursued over days or weeks, its check-ins, how far along it is, and its tile |
| `22-coordinators.md` | coordinators: one session per board that the others report to without polling, the sessions it starts inside it, its playbook and ask rules, its mark and members' dots |
| `23-rails.md` | rails: work queues on the board that run tickets, their dependency diagram and the order tickets run in, the session per ticket in its own worktree with stacked branches, failures and the usage limit, arrows that move or copy tickets on, a rail's brain, and Claude's rail tools |
| `24-doc-cards.md` | doc cards: markdown files in the repo as cards that follow the file, their roles and faces, opening in place or in a pane, a slim editor that renders as you type and saves without committing, New doc and dropped files, each doc's own Claude, comments kept in Nodus, and the tools sessions write docs with |
| [`25-consultants.md`](25-consultants.md) | consultants: experts on one topic that a project's people write, kept in Nodus's data folder and never in the repo, run as a read-only Claude Code agent in the project's own copy of Nodus's plugin, which any session consults mid-work instead of guessing; how a copy answers and its closing block; its card; its owner's review of the lessons and assumptions it proposes |
| [`26-selection-asks.md`](26-selection-asks.md) | selection asks: picking things on the board and asking about them, answered in a bubble, changed by Claude or taken to a session; what a session reads of what was picked, each thing with its id |
| [`27-mobile.md`](27-mobile.md) | Nodus on iPhone and iPad: pairing by one QR with the Mac and its servers, the Mac's listener for paired phones, Settings → Phones, what needs you, reading and answering a session, Claude's dialogs, one line to start something, rails, the board (changed on iPad by finger and by Pencil), the board's call; not built yet |
| [`27-mobile-plan.md`](27-mobile-plan.md) | how spec 27 gets built: the decisions, the facts they rest on, the risks, and slices S1…S21 with a check for each step, which every slice's session resumes from |
| [`28-checks.md`](28-checks.md) | checks: before a ticket on a rail counts as done, Nodus runs the rail's own checks itself (commands in the ticket's worktree after its Before line, agent checks a small Claude run judges, and CI on its pull request) instead of taking Claude's word; the `checking` status, a check that couldn't run versus one that failed, the second try with the failing output, Claude choosing and fixing a rail's checks, how the board shows them, and the user allowing the commands Claude wrote before they first run; all six parts built |
| [`29-usage.md`](29-usage.md) | usage: which features get used, counted on PostHog's EU cloud without anything anyone typed or made; when nothing is counted (the switch, `DO_NOT_TRACK`, dev builds, automation and CI, servers, before the note), the install id, the queue and sender, the once-a-minute rule, `app_daily`'s ranges, `feature_used` for every feature with where it fires for you and for Claude, the note, Settings › Privacy and `docs/usage.md`; the core, the docs, the note and Settings › Privacy are built (T-223…T-225), and `feature_used` for sessions, the bar, voice, Claude's tools, the board, views and docs (T-226, T-227); rails and the app's own features aren't yet |
| [`30-edge-builds.md`](30-edge-builds.md) | edge builds: for the person building Nodus, main built on their Mac a few minutes after each change and offered as `Restart · N changes`; who sees it, the checkout and its own target, signing with their Developer ID, staging through the updater, failed builds, and the Settings section |

## Compatibility with 0.9.4

Installed copies of 0.9.4 update straight to the latest release, so every release keeps:

- **Its data.** The same userData folder (`~/Library/Application Support/Nodus`, `%APPDATA%\Nodus`), the same `state.json` schema (read and write), the same `views/` and `captures/` layout, the same `NODUS_USER_DATA` override, bundle id `dev.saleem.nodus` and release asset names.
- **Its session host's wire format.** The Rust host speaks 0.9.4's messages byte for byte, with `PROTOCOL` 2 where 0.9.4 says 1 (U1 below).

## JavaScript semantics to keep

0.9.4's TypeScript ran on V8, so some of its behavior came from JavaScript itself. The Rust code reproduces these, not Rust's defaults:

- **String lengths are UTF-16 code units.** Every truncation, clip, window and highlight range (`slice`, `length`, `substring`) counts UTF-16 units, not bytes or chars. Use the helpers in `nodus-domain`.
- **Numbers are f64.** Times and coordinates can be fractional (file mtimes become `createdAt`), so they're `f64`, and they serialize like `JSON.stringify`: `1700000000000`, not `1700000000000.0`. **Write every JSON through `nodus_domain::json`**, never `serde_json::to_string` directly.
- **`delete` is `shift_remove`.** With `preserve_order`, serde_json's `Map::remove` swaps the last key into the hole; use `shift_remove` (on `IndexMap` too) so the order stays as JavaScript leaves it.
- **`Math.round` rounds .5 up**, toward +∞ (`Math.round(-2.5) === -2`); Rust's `f64::round` rounds away from zero.
- **Objects keep insertion order.** serde_json uses `preserve_order`; maps keyed by id are `IndexMap`. Sorts are stable.
- **Regexes:** JS `\s` includes U+FEFF and other Unicode spaces; JS `\w`, `\d` and `\b` without the `u` flag are ASCII-only. Check every ported regex.
- **Paths:** Node's `realpath` keeps the case it's given and never adds `\\?\` on Windows; Rust's `canonicalize` may do both. The transcript folder name depends on this.
- **Dates:** `Date.parse` is lenient; match what the code actually feeds it.

## Layers

A crate depends only on crates in lower layers. When a crate needs something from a crate in its own layer or above (views starting a brain session, the board asking a session's status), it declares a small trait for it, and `nodus-core` implements that trait by calling the other crate. That keeps every domain testable on its own and lets a headless server wire them differently.

| Layer | Crates |
| --- | --- |
| L0 | `nodus-domain` (types, events, JSON as JavaScript writes it, UTF-16 helpers) |
| L1 | `nodus-store`, `nodus-platform`, `nodus-host-proto`, `nodus-terminal`, `nodus-wire` |
| L2 | `nodus-transcripts`, `nodus-git`, `nodus-host`, `nodus-usage` |
| L3 | `nodus-sessions`, `nodus-board` |
| L4 | `nodus-views`, `nodus-tools`, `nodus-actions`, `nodus-voice`, `nodus-capture`, `nodus-updater`, `nodus-feedback`, `nodus-remote` |
| L5 | `nodus-core` |
| L6 | `nodus-ui` |
| L7 | `nodus` (the app's binary), `nodus-server` (the server's binary) |

## What replaced Chromium

Chromium gave 0.9.4 things a native app has no direct equivalent for. What the Rust app does instead:

| Spec | In 0.9.4 | In the Rust app |
| --- | --- | --- |
| 01 | View menu: Reload, Force Reload, Toggle Developer Tools. | Force Reload and Toggle Developer Tools are gone. Reload is only in debug builds. |
| 01 | Page zoom (⌘+ / ⌘- / ⌘0), saved in Chromium's `Preferences`. | The same shortcuts scale the whole UI. The saved zoom is read once, on first launch, and kept in `state.json` after. |
| 01, 07, 11 | `localStorage` keys in Chromium's LevelDB: the capture draft, its attachments, sent-text history, the "clipboard already offered" marker, the ink colour. | Read once from `Local Storage/leveldb` on first launch and moved into `state.json`. |
| 01 | Spellcheck underlines in text fields. | The OS's own spellchecker where it has one (NSSpellChecker on macOS). |
| 12 | Terminals on a zoomed board are a scaled bitmap, so their text goes soft. | The same: drawn at 1× and scaled, with the same columns and rows. |

## Decisions

What the Rust app was built on. Comments cite them by number (`decision D3`).

| # | Decision |
| --- | --- |
| D1 | **UI: GPUI through `gpui-kit =0.9.0`** (`gpui-pre =0.3.11`, a weekly snapshot of Zed's GPUI, plus `gpui-component 0.9.0`), with `runtime_shaders`. Native Metal / DirectX rendering, no webview for the app's own UI. Steps 1–6 of S1 pass on stock crates. |
| D2 | **Terminal: `alacritty_terminal =0.26.0`** (Apache-2.0) for VT parsing and the grid, wrapped GPUI-free in `nodus-terminal` and drawn by our own GPUI element in `nodus-ui`. Zed's `terminal_view` is GPL, so nothing is copied from it. |
| D3 | **Views' pages: the system webview through upstream `wry =0.57.1`** (WKWebView on macOS, WebView2 on Windows), embedded in the board. A native view always draws above GPUI, so whenever anything overlaps a view, it's dragged, or an ink tool is out, the board shows a snapshot of it instead (2–16 ms). Views are HTML that Claude writes; everything else is native. |
| D5 | **One binary.** `Nodus` runs the app; `Nodus host …` runs the session host (no Dock icon, outlives the app), as the Electron app runs its own binary as Node for `host.js`. |
| D6 | **Secrets:** read the 0.9.4 `safeStorage` ciphertext so a saved xAI key survives the upgrade. macOS: Chromium OSCrypt, password in the Keychain item service `Nodus Safe Storage`, account `Nodus Key`; the Rust app is signed with the same Team ID and bundle id so the Keychain doesn't prompt. Windows: AES-256-GCM with a key kept in `Local State` and protected by DPAPI. Exact parameters per spec 01. |
| D8 | **No visible difference for someone moving from 0.9.4.** Same layout, colours, type, motion, shortcuts, gestures, copy and flows. Golden screenshots of 0.9.4 for every screen and state, light and dark, from a synthetic seeded world, come from `crates/nodus-ui/parity/harness/`; the Rust app renders the same scenes and was compared with them side by side (with a perceptual diff as an aid). Same fonts (system UI font, SF Mono / Cascadia) and metrics. |
| D9 | **Windows installer: electron-builder's NSIS templates (MIT), built with `makensis`.** Every installed copy since 0.9.0 runs `Nodus-Setup-<arch>.exe --updated /S --force-run`, and expects the same registry id, the same `%LOCALAPPDATA%\Programs\nodus` folder, the old uninstaller run with data and shortcuts kept, and the app started again. cargo-packager's installer does none of that. |
| D10 | **Same Developer ID certificate (`CSC_LINK`), bundle id, macOS 13.0 minimum, arm64 and x64 on both OSes.** Copies since 0.8.1 reject an app signed by another team, and another identity loses the macOS permission grants and the Keychain item. Intel copies on Apple silicon and x64 copies on Windows on Arm download the arm64 asset. |
| D11 | **A test driver built into the app, off unless `NODUS_AUTOMATION` names a socket.** It runs core commands, sends input, and takes screenshots of scenes. It replaces 0.9.4's DevTools-protocol smoke test (`scripts/smoke.mjs`) and renders the Rust side of the golden screenshots. |
| D12 | **Handoff gates in the release workflow.** Before upload, CI replays 0.9.4's exact updater checks on each DMG, and installs a real 0.9.4 and updates it to the new build on Windows. `releases/latest` is the first place 0.9.4 sees a release, so there's no rehearsal after that. |
| D13 | **We own a patched GPUI.** Stock GPUI can't blur behind an element (the prompt bar, menus, toasts, modals and archive panel all do) or rotate boxes and text (dragged notes, stickers, the pad, the agent fan), and fades elements primitive by primitive rather than as a group. The patch set: the effect-layers PR stack (zed#63773–#63780, backdrop blur on Metal, wgpu and DirectX 11) with a real fix for the two shaders Apple's Metal compiler crashes on, transforms on offscreen layers, and group opacity. The patched `gpui-pre*` crates are vendored under `third_party/gpui/`, keeping their package names and version, and swapped in with `[patch.crates-io]`. |

**U1 · Sessions running in a 0.9.4 session host at the update.** A running 0.9.4 host starts every new session through node-pty's `spawn-helper` inside the installed bundle, so once the Rust app replaces the bundle, new sessions on that host would fail. The first Rust release is therefore a protocol change: `PROTOCOL` is 2 (0.9.4 says 1), and an updated app that finds a 0.9.4 host asks to stop its sessions through the existing flow, and they resume from their cards. Windows is unaffected, since 0.9.4 stops its sessions before an update.

## History

The rewrite's plan, status log, per-track notes and UI-stack spike (S1) were removed after 1.0.0. They're in git at 85fc86a: `git show 85fc86a:migration/plan.md`, and `git ls-tree -r --name-only 85fc86a migration/` for the rest.
