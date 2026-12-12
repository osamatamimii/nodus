# 18 · Hosted Nodus: a server the app connects to

Added after 1.0.12; 0.9.4 had none of this. `nodus-server` runs the whole core (projects, boards, sessions, views, git, actions) on a Linux machine with no window. The desktop app connects to it over one WebSocket and shows the server projects each person picks beside their local ones. Every call about a server project goes to its server; everything else stays local. With no server added, none of this runs. Setting one up is in [`docs/server.md`](../server.md).

Sources:
- `crates/nodus-server/src/`: `serve.rs` (starting up, the core's config), `net.rs` (where it listens, the `Host` allowlist), `http.rs` (the routes), `socket.rs` (the WebSocket), `dispatch.rs`, `calls.rs` (answering calls), `auth.rs`, `setup.rs`, `store.rs`, `audit.rs` (members, devices, tokens, the setup code, the audit log), `manifest.rs`, `github.rs`, `app_key.rs` (the GitHub App), `hosting.rs`, `credential.rs` (sessions' tokens, installation tokens, git's credential helper, the `gh` shim), `pool.rs` (Claude accounts), `files.rs` (uploads, attachments and files), `presence.rs`, `terminals.rs` (working together), `call.rs` (board calls), `update.rs` (updating itself), `data.rs` (the data folder, the sessions' environment)
- `crates/nodus-wire/src/` (`PROTOCOL`, the routes, frames and calls, presence frames, `call_socket.rs` for board calls; `client.rs`, the client under the app's)
- `crates/nodus-remote/src/lib.rs` (the app's connection to one server)
- `crates/nodus-core/src/hosting.rs` (what a server's core does differently), `routing.rs` (local core or server), `servers.rs`, `servers/` (the app's servers), `pool.rs` (checking a Claude token), `prompts.rs` (who sent a prompt)
- `crates/nodus-host` (`host --socket`, `exec`, `trust`; 02)
- `crates/nodus-ui/src/servers/` (connecting, the wizard), `settings/servers.rs`, `board/presence.rs`
- `packaging/server/` (`install-server.sh`, `package.sh`, `sign.sh`, `signing-key.pub.pem`), `scripts/server-signing-key.sh`

## Summary

```
 Mac / Windows app                        Linux server
┌──────────────────────────┐  Tailscale  ┌─ user nodus ──────────────────────────┐
│ UI (GPUI)                │  WebSocket  │ nodus serve          (nodus.service)  │
│  ├─ local core ── host   │◄───────────►│  ├─ core (projects, boards, views)    │
│  └─ remote client ───────┼─────────────┤  ├─ members, devices, Claude accounts │
│      (one per server)    │ HTTP :7420  │  └─ GitHub App key                    │
└──────────────────────────┘             ├─ user nodus-run ──────────────────────┤
                                         │ nodus host      (nodus-host.service)  │
                                         │  ├─ claude × N (a worktree per card)  │
                                         │  └─ git, claude -p, view commands     │
                                         │ rootless Docker (project envs)        │
                                         └───────────────────────────────────────┘
```

The server reuses what the app already has: `nodus-core`'s headless config (`NodusConfig`, `EnvSource::Given`), the session host and its protocol, hooks, the board tools' MCP server and the view runtime. They run on the server as on a Mac, because core and host sit on the same machine. What the server adds is the network side, a `Hosting` that gives the core sessions' tokens, GitHub and the Claude accounts, and a `Runner` that sends every child process to the host, which runs as a second user.

## 1 · The server binary

- **SRV-001** The crate `crates/nodus-server` builds the Linux binary `nodus-server`, with no GPUI or wry. The install script puts it on a server as `/opt/nodus/bin/nodus`, so it's `nodus` below. Commands:
  - `nodus serve [--bind <address>] [--host-socket <path>] [--run-home <folder>] [--dev-token <token>]`: the server.
    - `--host-socket` connects to a session host the system runs (SRV-004). Without it, `serve` starts its own as the app does, for development and tests on one user.
    - `--run-home` is the sessions' home (`/home/nodus-run`), where Claude Code keeps transcripts.
    - `--dev-token` lets one fixed token in as no member, for development and tests. `serve` refuses to start with it unless it listens on loopback.
  - `nodus host --socket <path>`: the session host as `nodus-host.service` runs it (HOST-022). `nodus host <socket> <key>`, as the app launches it, still works.
  - `nodus setup-code`: prints a fresh setup code while the server has no member (SRV-060), and refuses once it has one.
  - `nodus git-credential <get|store|erase|gh>`: git's credential helper in sessions (SRV-084).
  - Run under the name `gh` (the link `/opt/nodus/bin/shims/gh`), it's the `gh` shim (SRV-083).
  - Anything else prints the usage and exits 2.
- **SRV-002** `nodus serve` builds the core with the server's own environment (`EnvSource::Given`, SRV-141), the host and runner of SRV-004, the server's `Hosting`, no secret store, and the app's updater off (a server updates as SRV-200 says). It shows no notifications: a session's status reaches the apps as events, and each app tells only the card's starter (SRV-185). Capture, voice and the folder picker have nothing to do there. It holds `<data>/serve.lock`, so a second `serve` can't share the data folder. SIGTERM or SIGINT stops it, saving state and leaving sessions running in the host.
- **SRV-003** **Where data lives.**
  - **The server's data** is in `NODUS_USER_DATA`, else `$XDG_CONFIG_HOME/Nodus`, else `~/.config/Nodus`: `/home/nodus/.config/Nodus` on an installed server, inside `/home/nodus` (0700). The folder is 0700. `state.json` has the app's schema (01). Beside it, readable by `nodus` alone (files 0600):
    - `server.json`: the name, the wizard's steps, the GitHub App's ids and secrets;
    - `members.json`, `devices.json` (SHA-256 hashes of device tokens only);
    - `github-app.pem`, the App's private key;
    - `setup.json` (hashes of the setup code and setup tokens), with `setup.lock`;
    - `session-key`, which sessions' tokens are made with (SRV-143);
    - `claude-accounts.json` and `claude-waiting.json` (SRV-100, SRV-104);
    - `audit.jsonl`, appended to and never rewritten (SRV-210);
    - `env`, the sessions' environment, which a person writes (SRV-141);
    - `board-images/` and `views/` as on a Mac, and `uploads/` when `serve` isn't given `--uploads` (one user, development and tests).
  - **Uploads** go in `serve --uploads <folder>`, which the installer sets to `/srv/nodus/uploads` (2750, `nodus:nodus-run`), so sessions can read them and write nothing there. Each is written 0640 (SRV-163). A message's pictures and files are kept there too, as `attachments/<uuid>/<name>` (SRV-250).
  - **The sessions' data** is in `/home/nodus-run` (0750, group `nodus-run`): `projects/<slug>/main` (the clone), `projects/<slug>/worktrees/`, `projects/<slug>/saved/` and `projects/<slug>/setup-logs/` (SESS-206…SESS-212), and Claude Code's own `.claude/` and `.claude.json`, transcripts included.
- **SRV-004** **The session host** runs as `nodus-run`, under its own unit, `nodus-host.service` (SRV-013); `serve` never starts it. `serve --host-socket /run/nodus/host.sock` connects to it (the folder 0750 and the socket 0660, both group `nodus-run`, which `nodus` belongs to) and retries every second until it's up.
  - Restarting or updating `serve` leaves sessions running, and the next `serve` adopts them.
  - When a `serve` connects with another host protocol, the host stops its sessions and exits (HOST-022, HOST-064), and systemd starts it again from the new binary. Each card resumes on open or on send, as it does locally after the host goes (SESS-136, SESS-145).
  - A host of another version, as updating `serve` leaves it, is started again from the new binary too, so the update reaches the host. The welcome says the version the host runs (one before 1.0.30 says none). Running nothing, it's asked to stop when `serve` connects. Running sessions, it keeps them and is used until the last one ends and nothing else is under way, then it's asked to stop, and what comes next waits for the new host. Used means for everything, the rails' new tickets too (SRV-227). `serve` does this once per run, so a host that still says another version afterwards is kept.
  - A reboot stops sessions too, and they resume the same way.
- **SRV-005** **Two users.** `nodus` holds everything that has to be trusted. `nodus-run` runs everything that touches repo content.
  - **No child process of the core runs as `nodus`.** Every process the core starts goes through the host as `nodus-run`: sessions and terminals, and also `git`, the background `claude -p` jobs (names, summaries, action drafts, forks, the Claude token check), view commands, `.nodus/setup` and clones. The host's `exec` message runs a process outside any terminal and answers its exit code and output (02, `exec`, `exec-cancel`). The core reaches it through one `Runner`, which on a Mac spawns locally as before. `serve` itself runs only `tailscale`, to find its address and who a device is: not even `claude --version`, since the `claude` it would find is `nodus-run`'s, which a session can replace. `nodus.service` couldn't run it anyway (SRV-013).
    - This matters because repo config runs code: `core.fsmonitor`, `.git/hooks`, the hooks in `.claude/settings.json`.
  - **`nodus` only reads `nodus-run`'s files.** `nodus` is in the `nodus-run` group, and `nodus-host.service` sets `UMask=0027`, so worktrees are group-readable. Reading a transcript is parsing data, not running it.
    - Claude Code writes its transcripts 0600 and their folders 0700 whatever the umask, so after 1.0.28 the host gives the group read access itself. As it starts, it goes over `~/.claude/projects` (`$CLAUDE_CONFIG_DIR/projects` when set): folders get g+rx, transcripts (`*.jsonl`, subagents' too) and subagents' `.meta.json` g+r, and `~/.claude` g+x. On each hook, it does the same for that session's transcript, its folder and its subagents'. Claude Code writes a new session's transcript just after the hook for its first prompt, so a transcript a hook names that isn't there yet is looked for every 100 ms for 30 s and shared once it is, without holding the hook. It changes only what `nodus-run` owns, never through a link, and only adds bits. Only `host --socket` does this, and only on Linux: on a Mac a user's group (`staff`) is every user's.
    - Before 1.0.28 `serve` could read no transcript, so server cards had no titles, previews or search, and archiving a card removed it as a session nothing was said in (SESS-091), its worktree with it (what wasn't pushed kept in `saved/`, SRV-124). Now a transcript that can't be read is never taken for an empty one.
    - Updating keeps the host running (SRV-200), so a server updated in place shares its transcripts once the host next starts: a reboot, a new host protocol, or `systemctl restart nodus-host` (which stops its sessions; they resume on open).
  - **`nodus` makes nothing where a session says.** A session's board tools are answered by `serve`, as `nodus`, so `create_project` makes no folder and no project on a server (SRV-146).
  - **`nodus-run` reads nothing of `nodus`'s.** `/home/nodus` is 0700, and `/opt/nodus/bin` belongs to `nodus` (0755), so `nodus-run` can run the binary but not change it.
  - **Everything from the host is untrusted.** `serve` checks each hook, status line, board tools request and credential request against that session's own token (SRV-143). It gives the host only what a session needs: its Claude token, its git identity, its environment.
  - **Pre-trusting a folder** for Claude Code is the host's `trust` message (SRV-126), since `.claude.json` is `nodus-run`'s.

## 2 · Install

- **SRV-010** One script, run as root on Ubuntu 22.04+ or Debian 12+ (x64 or arm64, kernel 5.11+, systemd):
  ```
  curl -fsSL https://github.com/saleem-hadad/nodus/releases/latest/download/install-server.sh | sudo bash -s -- [--tailscale]
  ```
  - Options: `--tailscale` (SRV-029); `--version <X.Y.Z>`, that release instead of the latest; `--uninstall` and `--purge` (SRV-012); `--local-binary <path>`, an unsigned binary, for testing only.
  - `NODUS_RELEASE_URL` downloads from a mirror, and the signature is checked all the same. `TS_AUTHKEY` joins Tailscale with that key instead of a login link.
  - The whole script is read before any of it runs, so `curl | bash` can't run half a download. Its log is `/var/log/nodus-install.log` (0600).
- **SRV-011** It does, in order, stopping at the first failure with the step's name and the log's last lines:
  1. Checks systemd, the OS and its version, the architecture and the kernel.
  2. Creates the users and folders:
     - `nodus-run` (home `/home/nodus-run`, 0750) and `nodus` (home `/home/nodus`, 0700), each with its own group, `/bin/bash` as its shell (terminal cards start the user's shell) and subordinate id ranges for rootless Docker;
     - `nodus` added to the `nodus-run` group;
     - `/srv/nodus/uploads`, 2750 `nodus:nodus-run`;
     - `/opt/nodus/bin` and `/opt/nodus/bin/shims`, owned by `nodus`, 0755.
  3. Installs `ca-certificates`, `curl`, `gnupg`, `openssl`, `git`, `uidmap`, `dbus-user-session`, `nftables`, and `gh` from GitHub's apt repository. After 1.0.17, also `fonts-dejavu-core`, for the words in the board pictures `look_at_board` draws (TOOL-111). After 1.0.27, also `python3`, for step 4.
  4. Installs Claude Code for `nodus-run` with Anthropic's installer, unless it's there. It updates itself.
     - After 1.0.27, it also marks Claude Code's onboarding done (`hasCompletedOnboarding` in `/home/nodus-run/.claude.json`). Otherwise every session stops at its first-run theme picker, which nobody answers.
  5. Installs rootless Docker for `nodus-run` from Docker's apt repository (`dockerd-rootless-setuptool.sh install`, `loginctl enable-linger nodus-run`).
     - The system-wide daemon is turned off, since ports it publishes skip the firewall's input chain. One that was running already is left on, with a warning.
     - Where AppArmor restricts user namespaces (Ubuntu 23.10+), a profile lets `rootlesskit` make one.
  6. Downloads the release's `nodus-server-linux-<arch>.tar.gz` with its `.sha256` and `.sig`, checks the checksum and then the ed25519 signature against the public key written into the script (SRV-201), and installs `nodus` from it as `/opt/nodus/bin/nodus` (written beside it, then renamed over it). It links `shims/gh` to it. A script whose key is still the placeholder refuses to download, and checking needs OpenSSL 3.0+.
  7. **Firewall**: `/etc/nodus/nftables.nft`, its own table `inet nodus` (IPv4 and IPv6), loaded at boot by `nodus-firewall.service`, so `/etc/nftables.conf` stays the admin's.
     - Incoming traffic is dropped by default, except on `lo`, on `tailscale0`, for SSH (22, and any other port `sshd` listens on), for replies to connections the machine opened, and for IPv6 neighbour discovery and DHCPv6 replies.
     - Traffic from `nodus` and `nodus-run` to the cloud metadata addresses (`169.254.169.254`, `fd00:ec2::254`) is dropped, so sessions can't read the instance's credentials.
     - Rootless Docker's published ports are ordinary listeners owned by `nodus-run`, so these rules cover them too: dev servers and `docker compose` ports bound to `0.0.0.0` stay off the internet.
  8. Writes, enables and starts `nodus-host.service` and `nodus.service` (SRV-013), and waits up to 30 s for the host's socket and port 7420.
  9. With `--tailscale`, installs Tailscale, prints the policy to add (SRV-029) and runs `tailscale up --advertise-tags=tag:nodus`. Then it restarts `nodus.service`, so it listens on the Tailscale address.
  10. Prints the address and a setup code, `In Nodus: Connect to server… → http://<name>:7420 → code K7QM-4RXD`, the SSH tunnel to use while it listens on loopback only, where the logs are, and `Give this VM no cloud instance role, and add your provider's firewall if it has one.`
- **SRV-012** Running it again upgrades in place and keeps the data. A new binary restarts `nodus.service` only, so sessions keep running in the host (SRV-004); a changed host unit restarts the host, and its sessions stop. `--uninstall` stops and removes both services and the binary, and kills the host's leftover sessions. It keeps the data, the users, `nodus-run`'s Docker and the firewall, so nothing left running is exposed. `--uninstall --purge` removes those too. The packages stay.
- **SRV-013** **The units.** Paths are absolute, because in a system unit `%h` is root's home whatever `User=` says.
  - `nodus.service`: `User=nodus`, `SupplementaryGroups=nodus-run`, `ExecStart=/opt/nodus/bin/nodus serve --host-socket /run/nodus/host.sock --run-home /home/nodus-run --uploads /srv/nodus/uploads`, `UMask=0027`, `Restart=always`, `RestartSec=1`, after `nodus-host.service` and `tailscaled.service`.
    - `NoExecPaths=/home/nodus-run /srv/nodus /tmp /var/tmp /dev/shm`, `PrivateTmp=yes` and `NoNewPrivileges=yes`: `nodus` runs nothing `nodus-run` could have written (SRV-005).
      - After 1.0.27, `serve` finds `claude` by an execute bit in its mode rather than by asking the kernel whether it may run it: on a noexec mount the kernel says no, so from 1.0.17 to 1.0.27 every server session failed with "Claude Code CLI not found". The session host, as `nodus-run`, is what runs it.
    - `StartLimitIntervalSec=0`, so it never stops restarting: a session holding port 7420 for a while delays the server, and can't learn a token from the apps meanwhile (SRV-030).
  - `nodus-host.service`:
    - `User=nodus-run`, `ExecStart=/opt/nodus/bin/nodus host --socket /run/nodus/host.sock`;
    - `RuntimeDirectory=nodus`, `RuntimeDirectoryMode=0750`, `RuntimeDirectoryPreserve=yes`;
    - `UMask=0027`, `Environment=DOCKER_HOST=unix:///run/user/<uid>/docker.sock`;
    - `Restart=always`, `RestartSec=1`, `KillMode=process`, so restarting the host's own process leaves its sessions running.

## 3 · Network

- **SRV-020** `serve` listens on port 7420 of the machine's Tailscale IPv4 address when Tailscale is up (`tailscale ip -4`), else of `127.0.0.1`, for an SSH tunnel. `--bind <ip>` or `--bind <ip>:<port>` picks another, but only loopback or the Tailscale address, since there's no TLS: never `0.0.0.0`. A server that started on loopback because Tailscale wasn't up yet, as at boot, looks again every 5 s, and once Tailscale has an address it listens there too, without a restart.
- **SRV-021** Plain HTTP. Tailscale's WireGuard encrypts the traffic, and an SSH tunnel encrypts its own.
  - A request whose `Host` (with or without a port) isn't `localhost`, `127.0.0.1`, the address it listens on, or the machine's Tailscale address or MagicDNS names (full and short) gets 403. That blocks DNS rebinding.
- **SRV-022** Endpoints:

| Route | Auth | What |
|---|---|---|
| `GET /api/hello` | none | `{ name, version, protocol, needsSetup, features, calls }` (SRV-222, SRV-187) |
| `GET /api/prove?nonce=…&hint=…` | none | `{ proof }`: that the server keeps a token's hash (SRV-030) |
| `POST /api/setup/claim` | the setup code | `{ token }`: a setup token (SRV-060) |
| `POST /api/auth/device`, `POST /api/auth/device/poll` | none, or a setup token in the wizard | GitHub device sign-in (SRV-041). The poll names a random handle the server gave, never the user code. |
| `GET /api/ws` | device or setup token | the WebSocket (SRV-023) |
| `GET /api/call` | device token | a board's call socket (SRV-188) |
| `POST /api/github/setup/nonce` | setup or device token | a single-use nonce, good for 10 minutes |
| `GET /github/setup/start?nonce=…&owner=…`, `GET /github/setup/callback` | an unused nonce, then GitHub's code with that nonce as `state` | creating the GitHub App (SRV-062) |
| `PUT /api/uploads?name=…`, `GET /api/files/<id>` | device token | uploads, board pictures and views' pages (SRV-163). Only ids the server issued are looked up. |
| `PUT /api/attachments?name=…` | device token | a message's picture or file, kept for its session's Claude to read (SRV-251); never served back |
| `POST /api/pair/code` | a member's device token | a single-use code that pairs a phone, good for 10 minutes (27 MOB-021) |
| `POST /api/pair/redeem` | a pairing code | a device token for the phone (27 MOB-022) |

  - Tokens travel only in the `Authorization: Bearer` header, never in a query string or a cookie. That also stops a web page in someone's browser from opening the WebSocket as them.
  - A request body is at most 64 KB, uploads and attachments aside.
- **SRV-023** **The WebSocket.** JSON text frames, written as JavaScript writes them (`nodus_domain::json`). A frame over 4 MB closes the connection. There are three kinds:
  - Call, from the app: `{ "id": 7, "call": "board:load", "args": {…} }`. The answer is `{ "id": 7, "ok": … }` or `{ "id": 7, "err": { "channel", "message" } }`.
  - Event, from the server: `{ "ev": "pty-data", "p": {…} }`, named after the core's `ev:*` channels, plus the server's own: `server-notice` (SRV-042, SRV-103), `accounts-changed`, `presence` (SRV-180), `pty-size` (SRV-144), `server-update` (SRV-200) and `call` (SRV-192).
  - Presence, from the app: `{ "presence": {…} }` (SRV-180).
  Calls start in the order they came, each up to its first wait at once, so keys typed reach a session in order.
- **SRV-024** Call names are the core's channel names, the ones `CommandError` carries (`board:load`, `session:create`, `views:call`, `git:status`, …). Arguments are an object named as the app's API names them (`{ "projectId", "sessionId" }`), and answers are the serde forms the domain types already have. `Event` serializes to the wire's form. Besides the core's calls, a connection makes `watch` and `session:close` (SRV-026), an app reads a card's chat and queue with `session:chat`, `session:queue`, `session:set-queue` and `session:enqueue` (SRV-166, SRV-167), and after 1.0.59 cancels its wait to continue with `session:cancel-continue` (16 QUEUE-018), and the server answers its own:
  - setup: `setup:status`, `setup:name`, `setup:done`;
  - people: `members:list`, `members:invite`, `members:remove`, `devices:list`, `devices:revoke`, `audit:list`;
  - the server: `server:info`, `server:update`;
  - GitHub: `github:installations`, `github:repos`, `github:replace-key`, `projects:add-github`;
  - Claude accounts: `accounts:list`, `accounts:add`, `accounts:rename`, `accounts:remove`.
  A setup token may make only `setup:status`, `setup:name` and `github:installations`; every other call needs a device token. Every member may make every call (SRV-040).
- **SRV-025** **What the server answers:** everything about its projects, which is projects, groups, board, sessions, views, git, actions, goals, rails (SRV-221) and the coordinator (SRV-241). What stays on the app: settings, zoom, local storage, capture, voice, the app's own updates, menus, Report a Problem and revealing a folder. A call the server doesn't answer fails with `Not available on a server`.
- **SRV-026** **Who gets which events.** A connection gets a project's events only after `watch { projects: [ids] }`, and each `watch` replaces the last. It gets a session's `pty-data` only between `session:open` and `session:close`, or until it disconnects. Status, agents, usage, `queue`, `board-changed`, `call`, after 1.0.46 `board-tool-change` (09 BOARD-196) and, after 1.0.59, `continuing` (16 QUEUE-018) go to every connection watching the project, and `call` also as a connection starts watching it (SRV-192); `projects-changed`, `accounts-changed` and `server-update` go to every connection. `watch`, `session:open` and `session:close` take effect at exactly their place in the stream of events.
- **SRV-027** `protocol` is an integer, `PROTOCOL` in `nodus-wire`: 2 (1 until presence, `pty-size` and ink by the stroke came; SRV-144). It isn't the session host's protocol (02). The app reads the hello first and doesn't talk to a server of another protocol. Its status then says `This server runs Nodus <v>. Update it in Settings → Servers.`, or `This server runs a newer Nodus. Update the app.` for a newer one (UI-309, UI-315). `server:update` is the one call it makes across protocols (UPD-095).
- **SRV-028** **Dropped connection.** The app keeps showing the last board, read-only, under a `Reconnecting…` pill (UI-313, UI-314), from the snapshot it keeps in `server-boards/<projectId>.json` (01). Calls fail at once meanwhile with `Not connected to the server`. It tries again after 1, 2, 4… seconds, at most every 30. Once back it sends `watch` before anything else, reloads the boards it shows, and opens the terminals that were open again, which replay from the host's buffer (TERM-111).
- **SRV-029** **Tailscale access rules.** A tailnet isn't always just the team, and the server runs Claude in auto mode. With `--tailscale`, the installer prints this policy before it joins, and `docs/server.md` gives it too:
  ```
  "tagOwners": {
    "tag:nodus": ["autogroup:admin"]
  },
  "grants": [
    // Members' devices reach the server: SSH, Nodus, and the previews.
    { "src": ["autogroup:member"], "dst": ["tag:nodus"], "ip": ["tcp:22", "tcp:7420", "tcp:8100-8999"] },
    // Each member reaches their own devices, not each other's. This
    // replaces the default rule that lets everything reach everything:
    // tag:nodus is in no "src", so the server, which runs Claude in auto
    // mode, reaches nothing.
    { "src": ["autogroup:member"], "dst": ["autogroup:self"], "ip": ["*"] }
  ]
  ```
  - Tailscale refuses a tag nobody owns yet. When it refuses `tag:nodus`, the installer joins untagged and says to add the policy and run `sudo tailscale up --advertise-tags=tag:nodus`.
  - Settings → Servers warns while the server isn't tagged, or Tailscale isn't running on it (UI-327).
- **SRV-030** **A server proves it keeps a token before it gets one.** The wire is plain HTTP, and anything can answer at a server's address: another machine where its name resolves while Tailscale is off, or, while `serve` restarts, a session on the server that took port 7420. Neither may be handed a token.
  - The server keeps each device token's and setup token's SHA-256 (SRV-042, SRV-060). Before a request that carries one, the app asks on the same connection `GET /api/prove?nonce=<32 random bytes, hex>&hint=<the first 16 hex of the SHA-256 of the token's hash>`, and the server answers `{ proof }`, an HMAC-SHA256 of `nodus-server-proof\n<nonce>` under that hash. Only then does the request with the token go, on that connection. Only a server that keeps the hash can answer, the hint gives nothing away, and each nonce is fresh.
  - What can't prove it gets nothing, and the app says `What answered at this address couldn’t prove it’s this server, so nothing secret was sent to it. Check that Tailscale is on, and the address.` A server that keeps no such token (a revoked device's, a setup token past its hour) answers 404, which the app takes as the request being refused: 401.
  - It covers the WebSocket, uploads and files, the nonce and a sign-in with a setup token, and so whatever goes over the WebSocket afterwards: a Claude token being added, a new App key.
  - The setup code goes without it: a server that proved it keeps the code's hash would answer guesses past its 10 tries an hour (SRV-060). So the first claim is the one secret sent on trust: claim it with Tailscale on, or through the tunnel.

## 4 · People

- **SRV-040** A member is `{ githubId, login, name, avatarUrl, addedBy, addedAt }`. **Members are matched by `githubId`.** `login` is only for display and is refreshed at each sign-in, because GitHub logins can be renamed and then claimed by someone else.
  - All members are equal: anyone can invite and remove members, manage Claude accounts and the GitHub App, approve view commands and update the server. There are no per-call checks, because a member can type into any terminal and so is in effect a user on the server (§13). The last member can't remove themselves.
  - **Removing a member** revokes their devices, whose sockets close. With `removeAccounts`, which the app offers ticked, the Claude accounts they added go too (UI-332).
- **SRV-041** **Sign-in** uses GitHub's device flow with the server's GitHub App client id:
  1. The app asks the server to start, sending the computer's name. The server gives it the user code and a random poll handle. The app shows the code with a button that opens GitHub's page (UI-320).
  2. The server polls GitHub, gets the person's numeric id and login, and checks the id against the members.
  3. A member gets a device token. Anyone else gets `<login> isn't a member of this server. Ask a member to invite you.`, and the refusal is audited.
  - The App must have **Enable Device Flow** ticked on GitHub; without it the server can't start a sign-in (502).
  - In the wizard, the holder of a live setup token who signs in first becomes the first member (SRV-060).
- **SRV-042** **Device tokens.** 32 random bytes, sent as a Bearer token.
  - The server keeps only its SHA-256, with the member, the device's name, its Tailscale identity (`tailscale whois` of the address it signed in from), and when it was made and last seen.
  - The app seals the token with the platform's secret store (Keychain or DPAPI), as the voice key is (PLAT-115), in `servers` in its `state.json` (01 `ServerRecord`).
  - Settings → Servers → Devices lists every device with **Revoke** (UI-324). Revoking closes that device's live WebSocket at once.
  - A device signing in tells every member `<name> signed in on <device>` (UI-328). Device codes can be phished, and this is how you'd notice.
- **SRV-043** The GitHub user token from sign-in is dropped once the id and login are known. Members never give the server a GitHub token that pushes. The App pushes (§6).
- **SRV-044** **Inviting** means typing a GitHub login. The server resolves it to its numeric id (`GET /users/<login>`) and stores both. Nobody is emailed: the invited person connects with the server's address and signs in.
- **SRV-045** Avatars load only from `avatars.githubusercontent.com`. The app fetches each once and keeps it.

## 5 · Onboarding (in the app)

- **SRV-060** **Connect to Server…** sits in the projects grid's add menu (UI-308) and in Settings → Servers (UI-315). It asks for an address (`nodus-box`, `100.101.102.103` or a URL; port 7420 when none is given) and asks `/api/hello` (UI-316).
  - A server that's set up goes to sign-in (SRV-041), then to the project picker (SRV-161).
  - A server that needs setup asks for the setup code, claims it and runs the wizard (UI-317).
  - **The setup code** is 8 letters and digits with no look-alikes, shown as `K7QM-4RXD`. It's single-use, and a server takes 10 tries an hour at it, right or wrong. Only its hash is kept.
  - **The setup token** the claim gives:
    - works only for wizard steps 1 and 2 (SRV-024's three calls, the nonce, signing in);
    - expires after an hour unused, and a route that refuses it doesn't keep it alive;
    - stops working once the first member exists. Sockets that came in with one then close with `Setup is done; sign in to carry on`, and steps 3–5 use that member's device token.
  - `nodus setup-code` makes a new code, and cancels every earlier code, every setup token and the tries so far.
- **SRV-061** The wizard has five steps (UI-318). Each is saved on the server as it finishes (`setup:status`), so closing the app resumes where it stopped.
  1. **Name** (UI-318): the machine's name at first.
  2. **GitHub**: create the App (SRV-062), install it on repositories, then sign in (UI-319, UI-320). The person who signs in is the first member.
  3. **Members**: invite GitHub logins (UI-321). Can be skipped.
  4. **Claude accounts**: add at least one (SRV-100, UI-333). Can be skipped; sessions can't start until there's one.
  5. **First project**: pick a repository to clone (SRV-120, UI-335). Can be skipped.
- **SRV-062** **Creating the GitHub App** uses GitHub's manifest flow (UI-319).
  1. The app asks the server for a nonce (SRV-022), then opens `/github/setup/start?nonce=…&owner=<organization or empty>` in the browser.
  2. That page posts a manifest to GitHub with the nonce as `state`. The manifest asks for:
     - a private App named `Nodus · <server name>`;
     - permissions: contents, pull requests and issues (write); checks, actions and metadata (read);
     - no webhook and no events, and `redirect_url` `http://<the address the browser used>/github/setup/callback`.
  3. **Workflows (write)** is left out unless the wizard's checkbox "Let sessions change GitHub Actions workflows" is ticked, which it isn't at first. A session holding that permission could push a branch whose workflow sends the repo's secrets out. Without it, GitHub refuses pushes that touch `.github/workflows/`.
  4. The wizard tells you to tick **Enable Device Flow** on GitHub's page, because the manifest can't set it.
  5. GitHub sends the browser back to the callback, which it can reach because the browser is on your tailnet (or tunnel). The callback is refused unless its `state` is a nonce the server gave and nobody has used; it's used up first. Without that check, anyone who can reach port 7420 could hand the server an App they own.
  6. The server exchanges the code for the App's id, slug, client id and secrets and its private key, and keeps them (SRV-003). The key never goes to an app.
  7. The wizard then shows **Install on Repositories**, which opens the App's `installations/new`, and waits until the server sees an installation. It says: pick only repositories you'd trust every session with, never ones that take outside contributions (SRV-085).
- **SRV-063** **Replace App Key…** in Settings → Servers → GitHub (UI-325) takes a `.pem` made on the App's page, checks it against GitHub before it replaces the old key, and then says to delete the old key on GitHub.

## 6 · GitHub

- **SRV-080** The App is the only git credential on the server.
  - The server mints each installation token for one repository, with only the permissions the job needs (the token API takes `permissions`):
    - git: `contents: write`;
    - the `gh` shim: contents, pull requests and issues, write;
    - naming a pull request's driver, from `serve` (SRV-083): pull requests and issues, write.
  - Tokens are cached per installation, repository and use for 50 minutes, then minted again.
  - That narrows what a leaked token can do. Sessions can't mint their own, because `github-app.pem` is `nodus`'s (SRV-005).
- **SRV-081** Cloning, fetching and pushing go through the credential helper (SESS-209). Tokens are never written into `.git/config`, remote URLs or a session's environment.
- **SRV-082** Commits are authored as the session's driver (SRV-249), who for a card a member started is that member: `GIT_AUTHOR_NAME` is their name (else login), and `GIT_AUTHOR_EMAIL` is `<githubId>+<login>@users.noreply.github.com`. The committer is the App's bot. GitHub shows the person's avatar on each commit, and pushes come from the App (SESS-209). A session with no driver commits as the bot alone.
- **SRV-249** **A session's driver** (added after 1.0.52) is the member whose work a server session's commits and pull requests are, though the App makes, pushes and opens them (SRV-080):
  - a card a member started: its starter (`createdBy`, SRV-183);
  - a ticket's own session, and ▶'s (RAIL-060, TICKET-036): the ticket's maker (`BoardTicket.createdBy`, SRV-228);
  - a session the coordinator starts (`start_session`, `create_session`, SRV-243): the member whose message it was answering when it started it, which is the sender SRV-142 recorded for its latest prompt.

  The coordinator's own session (SRV-242), a rail's one session (RAIL-068) and its brain (RAIL-121) have none. The last two work many tickets in one process, whose environment is fixed when it starts. A ticket nobody made, and a card a development token started, have none either. Their commits are the bot's alone, as are Nodus's own merges when it stacks a ticket's worktree (SRV-223).
  - It's fixed as the session's card joins the board, before its process starts, and kept on the card's node as `drivenBy: <login>`, apart from `createdBy`. So such a card still has no `Started by` (CARD-054), "Needs attention" still notifies nobody (SRV-185), and who may do what doesn't change (SRV-229). No call sets it, since members' node patches carry only their own fields. `state.json` reads anything but a login there as none, and a local board never has it.
  - `State::session_driver` gives a session's driver now: its starter, else `drivenBy`, else, for a rail's one session, the maker of the ticket it's on now. It's for what a session does after it starts: a pull request it opens names the driver then, as its assignee and in a last line `Driven by @<login> on Nodus` (SRV-083). So a rail's one session, whose commits are the bot's, still opens each ticket's pull request for that ticket's maker.
- **SRV-083** `gh` works in sessions through a shim placed first on `PATH`: `/opt/nodus/bin/shims/gh`, a link to the server binary. It asks for the repository's token the way the credential helper does, sets `GH_TOKEN`, then runs the real `gh`. Pull requests open as the App's bot. After 1.0.52, one a session opens with `gh pr create` (or `gh pr new`) names the session's driver (SRV-249):
  - The shim runs that `gh` as a child with its output read, passes the output on as it comes, and exits with its code. When it exits 0 having printed a pull request's address (the last `<github>/<owner>/<repo>/pull/<n>` in its output), the shim asks the host's port, as the credential helper does (SRV-084), with `{ kind: "gh-pr", url }`.
  - `serve` takes that only for a pull request on the session's own repository. It works out the session's driver then, with `State::session_driver`. With one, it mints a token for that repository with only `pull_requests: write` and `issues: write` (SRV-080), adds `Driven by @<login> on Nodus` as the last line of the description, after a blank line, unless that line is there already, and, apart, adds the driver as an assignee. With no driver it adds nothing.
  - Naming never fails the pull request. GitHub refusing either change (it won't assign someone without access to the repository), or the server not answering, leaves `gh`'s output and exit code as they were, and the shim adds nothing to them. `serve` logs the failure.
  - On a terminal, `gh pr create` asks its questions, which it can't do with its output read, so there the shim runs it like any other command and names nobody. Claude Code runs commands without a terminal.
  - Teams see who drove a pull request by its assignee, that line, and its commits' authors (SRV-082).
- **SRV-084** `nodus git-credential` runs as `nodus-run` and holds no secret. It asks the host's local port (`NODUS_PORT`) with the session's own token and id (`NODUS_TOKEN`, `NODUS_SESSION`). The host relays the request to `serve`, which checks the token (SRV-143) and mints the token itself, since the App key never leaves `nodus`. It answers only for the repository of the requesting session's project, and only for `github.com` (or the GitHub a test points it at).
- **SRV-085** **What `docs/server.md` tells teams.** Nodus enforces none of this:
  - protect the default branch with a ruleset, so the App can't push to it directly;
  - keep deploy secrets in GitHub environments restricted to the default branch, so a workflow on a session's branch can't read them;
  - install the App only on repos you'd trust every session with, never on repos taking outside contributions. Anyone who can merge into an installed repo can change its `.nodus/setup` (SRV-123), which runs, pre-trusted (SRV-126), next to everyone's credentials.

## 7 · Claude accounts

Sessions on a server run on Claude accounts its members add, from `claude setup-token`. Consumer Claude plans are for individual use under Anthropic's consumer terms; each team decides whether pooling fits the plans its members have.

- **SRV-100** An account is `{ id, label, addedBy, token, addedAt, state: ok|limited|failed, resetsAt?, fiveHour?, sevenDay?, lastUsedAt? }`, kept in `claude-accounts.json` (0600).
  - A member adds one by running `claude setup-token` on their own computer and pasting the result with a label (UI-331).
  - The server tries a new token with one `claude -p "Reply OK" --output-format json --max-turns 1` run, in the host as `nodus-run`, with any API key left out of its environment. It takes the token only when that exits 0 and says `is_error: false`. Otherwise: `Claude turned that token down: …`. A token already there: `That token is in the pool already, as <label>`. A label is 1 to 64 characters.
  - Tokens never go back to an app. Apps see the label, who added it, its state, usage and last use.
- **SRV-101** **Picking an account** (SESS-213). A session start, and every background `claude -p` (names, summaries, action drafts, forks, views' brains), takes the account that:
  - has state `ok`;
  - has the lowest `fiveHour` (unknown counts as 0);
  - and, on a tie, was used least recently.
  The process gets it as `CLAUDE_CODE_OAUTH_TOKEN`, and the card records `account` and `accountLabel` (CARD-058). With none to take, the start fails with `No Claude accounts yet. Add one in Settings → Servers.`, `Every Claude account is at its limit until <time>.` or `Every Claude account has stopped working. Add one in Settings → Servers.` A `CLAUDE_CODE_OAUTH_TOKEN` in the server's `env` file is ignored, with a warning in the log, so it can't put everything on one account.
- **SRV-102** **Usage.** The status line reports each session's `rate_limits.five_hour` and `rate_limits.seven_day` (`used_percentage`, `resets_at`), which become its account's usage, only with the session's own token (HOST-226, SRV-143).
- **SRV-103** **Limits.** A server's sessions, like every session, have a `StopFailure` hook (HOST-226).
  - With `rate_limit`, the account becomes `limited` until `resetsAt`, or for an hour when that's unknown.
  - With `authentication_failed`, `account_on_hold` or `billing_error`, it becomes `failed`, and every member is told `<label>'s Claude account stopped working.`
  - A limited account goes back to `ok` by itself at `resetsAt`.
- **SRV-104** **Moving a session** (SESS-214). When a turn fails with `rate_limit`, or its account fails, and another account is `ok`, the server stops the process and resumes it with `--resume <id>` on that account, sending `Continue.` to the one whose turn failed. Transcripts carry over, since every session runs as `nodus-run` in one home. The card shows `Moved to <label>` (CARD-059). With no account free, the card shows `Waiting for a Claude account until <time>`, and resumes the same way once one is `ok`, oldest first. Who's waiting is kept in `claude-waiting.json`, so a restart of `serve` still resumes them.
- **SRV-105** Settings → Servers → Claude accounts lists the accounts with their usage and reset times, plus **Add**, **Rename** and **Remove** (UI-330). Any member can remove any account.
  - Removing an account moves the sessions using it, as SRV-104 does.
  - Removing it from Nodus doesn't revoke the token: the dialog says it works until it expires or its owner revokes it in their Claude account.
- **SRV-106** **What a session reports is doubted.** A session's status line and `StopFailure` come from a process that repo content or a web page may steer, and every account it moves to puts that account's token in its environment.
  - A session takes an account it hasn't run on at most once in 30 minutes; its first doesn't count. Until then a move, or a start, takes only an account it has run on, and with none free it waits (SRV-104) and goes on once one is free or the half hour is up: `This session moved to another Claude account less than 30 minutes ago, and the ones it has run on are at their limit. It can go on once one is free, or in half an hour.` Background `claude -p` runs and other sessions pick as SRV-101 says.
  - No window is taken to reset more than a week ahead, Claude's longest, so a report can't keep an account `limited` past that.

## 8 · Projects, worktrees, environments

- **SRV-120** **Adding a project.** **Add from GitHub on <server>…** (UI-329) lists the repositories the App's installations reach (`github:repos`), with a link to install it on more. Picking one clones it to `projects/<slug>/main`, named and coloured from the repository, and links it into the grid. Any member can add one. Two members adding the same repository at once get one project. `projects:add` with a folder already on the server still works, for development and tests.
- **SRV-121** **The main checkout is never edited.** The server fetches into it and nothing more.
- **SRV-122** **A worktree per card** (SESS-206). Each new card, Claude or terminal, on a project from GitHub gets its own worktree, `projects/<slug>/worktrees/<cardId-8>`, on a branch `nodus/<title-slug>-<cardId-4>` cut from `origin/<default>` after a fetch. Its process starts there, not in the project's folder.
- **SRV-123** **Setting up a worktree** (SESS-208). If the repo has an executable `.nodus/setup`, it runs in the new worktree before the session starts, and the card shows `Setting up…` with the script's last line. The session starts even when the script fails or takes over 30 minutes, and the card shows why. A session can write the script when it's asked to set the project's environment up, so every later card starts ready.
  - `serve` reads the log for that line as `nodus`, from a folder a session can change, so it takes only a regular file `nodus-run` owns, opened without following a link or waiting on a pipe, and only its last 4 KB. A link to one of the server's own files, a device or a pipe in the log's place shows nothing.
- **SRV-124** **Removing a card** removes its worktree (SESS-212). Uncommitted changes or unpushed commits are saved first to `saved/<cardId>-<time>/`, as a patch and a `git bundle`, and kept for 30 days. Archived cards keep their worktrees.
- **SRV-125** **Transcripts** are found under the card's own folder, its worktree (SESS-211), and so is what ⌘K searches (SESS-215). `serve` reads them through the host's group (SRV-005). Importing sessions from disk (SESS-073) looks only at the main checkout.
- **SRV-126** **Trust** (SESS-207). Before a session first starts in a new worktree, the host marks the folder trusted in `/home/nodus-run/.claude.json` (`trust`, 02), as accepting Claude Code's trust dialog would. Otherwise every new card would stop at that dialog.
- **SRV-127** **Preview port.** Each card gets a free port from 8100–8999, as `PORT` and `NODUS_PREVIEW_PORT`. While something listens on it, the card shows **Open preview**, which opens `http://<server>:<port>` in the browser (CARD-056). Dev servers and `docker compose` ports usually bind `0.0.0.0`; the firewall keeps them on the tailnet (SRV-011 step 7).
- **SRV-128** **Git panels** follow the selected card's worktree, and the main checkout with no card selected (GIT-056).
- **SRV-129** **Environments** are the project's own business. Sessions run Docker as `nodus-run` against its rootless daemon (`DOCKER_HOST`, SESS-209), so nobody needs `sudo`.

## 9 · Sessions on the server

- **SRV-140** Sessions start as they do locally (SESS-121, HOST-129): the real `claude`, unchanged, with the same hooks, status line and board tools.
- **SRV-141** **The environment** comes from `<data>/env` (`KEY=VALUE` lines; a line that isn't one stops `serve` from starting) instead of a login shell, read when `serve` starts (SESS-209). On top of it, Nodus sets:
  - `HOME=/home/nodus-run`; a `PATH` (`/usr/local/bin:/usr/bin:/bin` when the file gives none) with `/opt/nodus/bin/shims` first and Claude Code's own folders; `DOCKER_HOST`, unless the file sets it;
  - for each session: `CLAUDE_CODE_OAUTH_TOKEN` (SRV-101), `GIT_AUTHOR_*`, `GIT_COMMITTER_*`, `GIT_CONFIG_*` for the credential helper, `NODUS_SESSION`, `NODUS_PORT`, `NODUS_TOKEN` (SRV-143), and `PORT` and `NODUS_PREVIEW_PORT` (SRV-127).
  Nothing else from the service's environment passes through.
- **SRV-142** **Anyone can type into any session.** Each prompt records who sent it: the member whose app last wrote to the session before Claude's `UserPromptSubmit` hook, else the card's starter. A card keeps the last 200 (`prompts: [{ at, by }]`). The session's preview shows the sender's avatar and login beside each of their turns (TRANS-025).
- **SRV-143** **One token per session** (SESS-210). A session's `NODUS_TOKEN` is an HMAC-SHA256 of its id under the server's `session-key`, which `serve` makes once (0600). So it holds across restarts of `serve`, and nobody without the key can work one out. `serve` gives it to the host with the spawn.
  - It covers everything a session sends back to Nodus: hooks (`StopFailure` among them), the status line, the board tools' MCP calls and the credential helper.
  - A request is taken only for the session its token belongs to, by the host and again by `serve`. There's no shared-token fallback. Otherwise one session could fake another's usage or failures, and mark other members' Claude accounts limited or failed.
  - Local Nodus keeps its one shared token.
- **SRV-144** **Terminal size** follows whoever typed last (TERM-114, XCARD-033). A connection that opens a session without a size, as a phone does, has none of its own, so its typing leaves the size as it is (27 MOB-075).
  - Each app says its terminal's size when it opens a session and when it resizes. The session's terminal takes the size of the app it follows: whoever typed into it last, else the first to open it. Typing from an app whose size differs resizes the terminal to that size first.
  - Every app with the session open gets `ev:pty-size { sessionId, cols, rows }`, first when it opens, before the replay, and its terminal takes that size rather than its container's. Other viewers' terminals reflow.
  - The wire's `PROTOCOL` went from 1 to 2 with this, so servers and apps update together (SRV-027).
- **SRV-145** **View commands** run through the host as `nodus-run` in the main checkout, with SRV-141's environment and no Claude token. Any member can allow or turn down one, the view records who allowed it (`approvedBy`), and the audit log gets a line either way (SRV-210).
- **SRV-146** **The board tools on a server** are answered by `serve` as `nodus`. `create_project` makes no folder and no project there: it answers `Projects on a Nodus server come from GitHub: ask a member to add the repository with Add from GitHub`.
- **SRV-254** **What sessions write is read as theirs** (after 1.0.63). `serve` reads transcripts, subagents' transcripts and meta files, and Claude Code's `~/.claude/sessions` registry from `nodus-run`'s home, which any session can change. It opens each one as SRV-123 opens a setup log: only a regular file the home's owner owns, without following a link at its end or waiting on a pipe. So a session that puts a link to one of `nodus`'s files (the App key, `claude-accounts.json`) where its transcript goes gets nothing back through `session:chat`, `session:transcript`, search, the card or a fork. That reads as no transcript, or as one that can't be opened. Every call that puts a session or agent id in a path refuses one that isn't safe there (03 SESS-008): `session:chat`, `session:transcript` and `session:agent-transcript` with `That session is no longer on the board` or `Not an agent of this session`, `session:agents` with no agents, and `session:summarize` with `This session has no conversation yet`. A Mac reads its own transcripts the same way, as its user's.

## 10 · The app's side

- **SRV-160** The app keeps one `Remote` (`nodus-remote`) per server, which keeps itself connected. Each API in `nodus-core` that takes a project or a session asks first whether it's a server's: if it is, the call goes to that server through its `Remote`, and the answer comes back as the type the local call gives; if not, it runs locally as before (`routing.rs`). A session resolves to its project through the board snapshot. Calls about every project, such as the title bar's running list (`projects:stats`), ask the local core and every connected server, and merge the answers. The UI's call sites didn't change.
- **SRV-161** **Linking a project.** The app keeps its servers in `state.json` (`servers`, 01 `ServerRecord`: `id`, `url`, `name`, the sealed `token`, and the `login` and `githubId` it signed in as). Each server project shown in the grid gets an entry in the app's own `projects` with `server: <id>` and an empty `repoPath`. That entry holds only per-person fields (group, focus, order, when it was opened); name, colour and actions come from the server.
  - **Show Server Projects…** (the add menu, Settings → Servers) lists each server's projects with a checkbox (UI-310).
  - Projects other members add aren't shown until you tick them.
- **SRV-162** **In the grid,** server projects mix with local ones: the same groups, ordering, focus and rail. A server badge sits on the tile, its tooltip naming the server (UI-311), and a smaller one on the project's rail item, whose hint names the server (UI-340). While the server can't be reached, the badge dims and the tile opens the last board read-only (SRV-028).
- **SRV-163** **Local paths don't cross.**
  - Reveal in Finder (Show in File Explorer) and the folder picker are hidden for server projects (UI-312).
  - Files dropped on a server session's terminal and pictures added to a server board are uploaded first (`PUT /api/uploads`), and the server's path or name is typed or kept (TERM-112, SHAPE-041). A message's pictures and files go their own way (`PUT /api/attachments`, SRV-250…SRV-253).
    - The server picks the stored name, a UUID with the original's extension; the original name is kept only as a label.
    - It keeps them in the `--uploads` folder (SRV-003), written 0640 so the session's user can read them through the group. Each is a new file, never one already there or a link in its place.
    - It gives back only regular files it wrote itself, opened without following a link: sessions can't write in that folder, and anything else found there is never served.
    - An upload over 50 MB is refused before anything is sent: `Files over 50 MB can’t go to a server`.
  - Board pictures and views' pages load through `GET /api/files/<id>`, and pictures are kept in `server-files/<server>/` (01).
  - A server view's page and its bridge calls go only to that server, never to the local core (VIEW-020).
  - Local sessions' board tools don't see server projects (TOOL-033), and floating capture doesn't offer them as targets (CAP-149).
- **SRV-164** **Per-person board state stays in the app.** The viewport and which cards are expanded are kept for server boards in the app's own `state.json` (`serverBoards`, 01), never sent, and put into every snapshot the server gives. Everything else on the board is shared.
- **SRV-165** **Settings → Servers** shows, for each server (UI-315):
  - its address, version and status, and who this device signed in as;
  - Members, invite and remove (UI-323);
  - Devices, revoke (UI-324);
  - Claude accounts (SRV-105, UI-330);
  - GitHub: the App, its installations, Install on more repositories, Replace App Key… (UI-325);
  - Recent activity, the audit log (UI-326);
  - Update server, while the server is older than the app (SRV-200);
  - Disconnect, which forgets the server and its projects on this device and changes nothing on the server.
  A notice from the server asks every list again (UI-323).
- **SRV-166** **A server card's chat** (CHAT-029). Claude cards on a server board show their chat, read from the transcript on the server: `session:chat { projectId, sessionId, file, offset }` answers `ChatChunk { file, restart?, text, offset, more? }`, what the transcript gained since `offset`.
  - `serve` reads it as `session:transcript` does, under the card's folder in the sessions' home (SRV-125). An unknown project, or a session id that isn't safe in a path, is refused.
  - `text` is raw JSONL, whole lines only, at most 512 KiB of the file, so even escaped it stays under a frame (SRV-023). A line longer than that comes in pieces, cut between characters, and the app joins them. `more` says to ask again at once. The app parses the lines (CHAT-004…CHAT-017), as it does a local transcript.
  - `file` names the file read (`<dev>:<inode>`; `""` at first). A first read of a long transcript starts at its last 16 MiB, at its first whole line (CHAT-002). Another file under the name, or one that shrank, is read again from 0, and the answer says `restart` (CHAT-003).
  - The chat asks every 250 ms while the session runs, every 2 s while it doesn't (CHAT-018), and again later while the server can't be reached, keeping what it has.
  - A server older than the call answers `Not available on a server` (SRV-025). Its cards keep their terminals, from the next frame, until it runs another version.
- **SRV-167** **A server card's queue** (QUEUE-013) is the server's host's, which hands it over at `Stop` (QUEUE-005). `session:queue { sessionId }` gives it, `session:set-queue { sessionId, items }` replaces it and `session:enqueue { sessionId, text }` adds to it; each change comes back as a `queue` event (SRV-026). The app keeps each server session's queue from those events, asking for it the first time it's looked at and again after a reconnect. It queues what's sent while the card, as its status events last had it, works or waits on the user. The member who queues a prompt is its writer (SRV-142).
- **SRV-248** **Join steps in app.log** (PLAT-142; added after 1.0.51). Each step of reaching a server's board is one line, with how long it took in milliseconds, so a report shows where a join stopped. `<url>` is the server's address; none holds a token, a setup or sign-in code.
  - The wizard: `[remote] <url>: hello (<ms> ms): Nodus <version>, protocol <n>` or `no hello (<ms> ms): <why>`; `sign-in started (<ms> ms)` or `sign-in didn't start …`; `signed in as <login>`, `sign-in ended: <message>` or `sign-in didn't answer: <why>`; `added as server <id>` or `not added: <why>`; `[remote] server <id>: project <id> linked` or `not linked: <why>`. A token that can't be read at launch: `server <id>: not connecting: <why>`.
  - Each attempt to connect: `[remote] <url>: connecting` (`connecting, try <n>` after a failure), the hello as above (`, waiting to be set up` when it is; `the app speaks protocol <n>, so it won't connect` for another protocol), then the socket's steps from the wire, `[wire] <host:port><path>: connected`, `signed in` (SRV-030's proof) and `socket open`, each `(<ms> ms)` or failed with why (`couldn't connect`, `sign-in failed`, `socket refused`). A socket not open within 10 s: `[remote] <url>: no socket (<ms> ms): …`, after the last step that ended. Then `watch failed (<ms> ms): <why>` or `connected (<ms> ms); projects watched: <n>`.
  - The socket's end: `socket closed after <s> s[, code <code>][: <reason>]` when the server or the network ends it, `closing the socket` when the app does (Disconnect, quitting).
  - A board: `[remote] board <projectId>: first state (<ms> ms): <n> cards, <n> views`, once per connection (not on every reload), or `no state (<ms> ms): <why>`, with `; showing its last one, read-only` when it opens from its snapshot (SRV-028).
  - Each view page served from the server (SRV-163, VIEW-182): `[remote] view <viewId>: page (<ms> ms): <n> bytes`, or `no page (<ms> ms): <why>; showing the last page` (or `a 503`), where `<why>` is the server's status, the error, or `The server didn't answer in time` after 3 s.

### A message's pictures and files

Added after 1.0.57. A session's composer and the board's bottom bar take pictures and files (16 CHAT-063…CHAT-072, 11 BAR-046…BAR-049). On a local board Claude reads them by their path on the Mac; a server's session runs on the server, which can't, so they go there when the message is sent.

- **SRV-250** **Where they go.** In the uploads folder (SRV-003: `/srv/nodus/uploads` on an installed server, `<data>/uploads` without `--uploads`), as `attachments/<uuid>/<name>`: a new folder for each, so a file keeps its own name and two of the same name don't meet.
  - Sessions can read them and write nothing there: `attachments/` and each `<uuid>/` take the uploads folder's group through its setgid bit and are at least 0750, each file is 0640 (SRV-163's mode).
  - `serve` writes `attachments/` only as a folder it made itself, never through a link, each `<uuid>/` and file new, a file written beside itself and renamed into place as an upload is.
  - Not the session's worktree: `nodus` writes nothing of `nodus-run`'s (SRV-005), and a file there would be in the session's git status, for Claude to commit. The uploads folder holds them for every session on every board.
  - They're kept as uploads are, never served back (`GET /api/files` looks up flat ids only) and never cleared.
- **SRV-251** **`PUT /api/attachments?name=<name>`** (SRV-022), with a device token proved first (SRV-030): the body is the file, the name percent-encoded. It answers `Upload { id, path, name, size }`: `id` the folder's UUID, `path` the file's path on the server, which is what Claude is given, `name` the name it's kept under.
  - The name is the last part of the name given (after any `/` or `\`), with backticks, which would end the path in the message's block (16 CHAT-067), and control characters as `_`, spaces at its ends and dots at its start taken off, cut to 120 bytes between characters keeping an extension of up to 10, and `attachment` when nothing's left (`nodus_wire::files::attachment_name`).
  - Over 50 MB (`MAX_UPLOAD`, as SRV-163's) it's refused with 413 and `{ "message": "Files over 50 MB can’t go to a server" }`, by its `Content-Length` when it says, else as soon as the body passes it. A body that breaks off is 400 `The file didn’t all arrive`, a file it couldn't keep 500 `The server couldn’t keep the file`. Without a token it's 401, with a setup token 403, and nothing is kept.
- **SRV-252** **Which servers take them.** The hello's `features` says `attachments` (SRV-222). The app uploads only to a server that says it. For a server that doesn't, as one from before, nothing is tried: `Remote::attach` refuses with `This server can’t take attachments yet. Update it in Settings → Servers, or send the words alone.` before it connects, and with `Not connected to the server` for a server that hasn't said hello since the app started. The composer and the bar then take no attachments and say so where a drop or a paste would have gone (16 CHAT-072, 11 BAR-049); the words go as ever.
- **SRV-253** **On send** (CHAT-067, BAR-047, and a floating capture's, 07 CAP-179), before the message goes, `SessionsApi::upload_attachments` takes what it carries for a session on a server's board, in order, one at a time: a picture from its copy in `captures/`, a file from its path, each read on this computer and sent with SRV-251's call under its own file name. The message is then written with the paths the server answered in place of the ones here; a local board's go as they are.
  - A path already on a server, `/…/attachments/<uuid>/<name>` (`is_attachment_path`), as a message given back from the queue has (CHAT-070), goes as it is, not read or sent again.
  - What can't go is left out when it's attached, not when it's sent: a folder (`Folders can’t go to a server, so <name> was left out.`) and a file over 50 MB (`<name> is over 50 MB, too big to send to a server.`), named as 16 CHAT-072 says (`nodus_capture::screen::for_server`). An upload over 50 MB is refused before anything is sent too, with `Files over 50 MB can’t go to a server`.
  - The first upload that fails stops it, and nothing is sent: the composer gets its words and chips back, the bar keeps them, and each says `Couldn’t send the attachments: <why>`, the server's words or the app's (`Not connected to the server`, `The server turned down this device's token`, `The server didn't answer in time` after 120 s).
  - The app remembers, while it runs, which copy here each picture sent to a server came from, so the sent message's chip shows its thumbnail (CHAT-069).

## 11 · Working together on a board

- **SRV-180** **Presence** (BOARD-182). While a server board is open, the app sends `{ "presence": { project, cursor, viewport } }` whenever its pointer or view changed, at most every 50 ms, and repeats its last frame every 4 s so someone reading quietly doesn't drop out. Opening another board, or leaving them all (`project: null`), takes it off this one at once.
  - `cursor` is the pointer on the board in flow units, null while it's off the canvas.
  - `viewport` is the board point at the centre of the sender's canvas, plus their zoom, not their canvas transform. People with different window sizes then follow the same spot.
  - The server relays `ev:presence { project, peers: [{ login, device, color, cursor, viewport }] }` to the other connections on that board, at most 20 times a second per board, keeping only each peer's newest frame. Each connection's outgoing presence holds only the newest, so a slow app never queues stale cursors.
  - A peer drops out 10 s after its last frame, or at once when it leaves the board or disconnects.
  - Who a peer is comes only from its connection's token; a `login` in the frame is ignored. A dev-token connection shows as `dev`, and a setup token is never on a board.
  - A read-only board and a local board send nothing.
- **SRV-181** The title bar shows the others on the board, each person once, as avatars ringed in their colour (UI-334). Their pointers are drawn on the canvas with their login, gliding between updates (BOARD-180). A person's colour is worked out from their login, so it's the same on every device.
- **SRV-182** **Follow mode** (BOARD-181). Clicking an avatar follows that person: your view flies to theirs at each update until you pan, zoom, move the view any other way or press Esc, or they leave. A frame and a `Following @<login>` pill in their colour show it.
- **SRV-183** **Who made what.** Cards, notes, views, shapes, links, sections, ink strokes, rails and tickets made on a server board record `createdBy: <login>` (SRV-228). What a session makes with board tools records the session's starter. A card's menu and tooltip show `Started by <login>` (CARD-054), and a note's hover `Written by <login>` (NOTEUI-050).
- **SRV-184** **Concurrent edits.** Saves are per-object patches (`board:save-nodes`, `board:save-note`, `board:save-shapes`, …), so the last write to each thing wins. Ink, which a local board saves as one whole list, goes a stroke at a time on a server board: `board:add-ink { projectId, strokes }` and `board:remove-ink { projectId, ids }` (INK-013, INKUI-028). Two people drawing at once keep both drawings. Undo on a server board takes back only that step's own strokes, on top of the ink as it is now.
- **SRV-185** **Notifications.** "Needs attention" notifies only the card's starter: the app whose signed-in login is the card's `createdBy`. Terminals and views' brains never notify (HOST-207). Everyone still sees the status on the board.
- **SRV-186** **Board changes are announced.** After every board edit a member makes through the server (cards moved, archived or removed, sections, notes, ink, shapes, links), every card started, and every view saved or removed, the server sends `board-changed` to everyone watching that project, and each app loads the board again (BOARD-183).

### Calls

Built after 1.0.45 (T-94), for saleem-hadad/nodus-feedback#26: the server's side. The call's audio is 05 VOICE-046…VOICE-060 (T-95), and the app's side (joining from the title bar, the call socket kept open, Mute and Leave) is 08 UI-343…UI-347 (T-96). The design follows the throwaway spike T-93 (draft PR #130), which measured TCP through the server.

- **SRV-187** **A call per board.** Each server board has one live audio call that the members can join. The server only forwards audio: each app records, encodes, mixes and plays it.
  - The hello says `calls: true`. A server from before leaves it out, which reads as false, and an app offers Join only where it's true.
  - `PROTOCOL` stays 2 (SRV-027): an app from before still connects, and ignores `ev:call` as it ignores any event it doesn't know.
- **SRV-188** **The call socket.** `GET /api/call`, upgraded to a WebSocket of its own beside `/api/ws`.
  - It takes a device's token as `/api/ws` does, and the dev token. A setup token gets 403; no token, or one the server doesn't keep, 401.
  - It has a writer of its own, apart from the main socket's single outbox, so board traffic never sits in front of audio.
  - A frame over 4 KB closes it (1009).
  - The server sends each frame at once (`TCP_NODELAY`) and keeps the socket's send buffer to 32 KB. A stalled listener's backlog then waits in the queue that drops the oldest (SRV-191), not in the kernel.
  - Revoking its device, or removing its member, closes it, as it closes the main socket (SRV-042).
- **SRV-189** **Joining and leaving.** Control frames are JSON text:

| From | Frame | |
|---|---|---|
| app | `{ "join": { "project" } }` | into the project's call, out of any other |
| app | `{ "leave": {} }` | out of the call |
| app | `{ "prompting": { "on" } }` | a voice prompt started (`true`) or stopped recording: the roster says it (SRV-192). Added after 1.0.49 (T-97, UI-348); no answer |
| server | `{ "joined": { "project", "slot" } }` | in, sending and heard as `slot` |
| server | `{ "left": { "project", "otherDevice" } }` | out: it left, or joined another call. With `otherDevice: true`, its member joined from another device. |
| server | `{ "refused": { "project", "message" } }` | `This call is full: 8 people are in it`, or `Unknown project <id>` |

  - A socket is in one call at a time, named by its token as presence names connections (SRV-180). It stays in until it leaves or disconnects, whatever board its app's main socket is on.
  - A member is in a call on one device. When another of their devices joins a call, any call, the earlier one comes out with `left` and `otherDevice: true`. A dev token's sockets are each their own, as on a board.
  - Joining the call it's in answers `joined` again and changes nothing. Joining another answers `left`, then `joined`.
  - Control frames the server doesn't know are ignored.
  - `prompting` belongs to the socket: said before it joins, it's kept for when it does, and a socket opened again starts without it, so the app says it again after each `joined`. Saying the same again changes nothing.
- **SRV-190** **Audio frames** are binary: one 20 ms Opus packet each, after a 15-byte header, big-endian.

| Bytes | |
|---|---|
| 0 | the version, 1 |
| 1 | the sender's slot, `0`…`7` |
| 2 | flags: 1 for a talk spurt's first frame, 2 for its last |
| 3–6 | the sequence number: the sender's count of its frames, wrapping |
| 7–14 | the send time, once the frame's last sample was in: µs since the Unix epoch, by the sender's clock |
| 15… | the Opus packet, 1 to 1,275 bytes |

  - The server forwards each frame to everyone else in the sender's call as it came, without decoding it. All it changes is byte 1: it writes the sender's slot there, whatever the sender put. Who's talking travels there, and never in a server message.
  - Every version starts with the version and the slot, so a server forwards versions it doesn't know, and an app skips them.
  - A frame from a socket in no call, or shorter than two bytes, goes nowhere.
  - A socket gets the lowest free slot when it joins, and keeps it until it's out.
- **SRV-191** **Limits.**
  - A call holds at most 8 people (`CALL_LIMIT`), and the ninth is refused. A member's device taking over from their other one doesn't count twice.
  - Each socket's outgoing audio waits in a queue of 50 frames, about a second of one person talking. When it's full, the oldest frame goes. So a slow listener holds up nobody else and nothing on the server, and hears the newest audio once it reads again.
  - Replies are never dropped. A socket that leaves 32 of them unread is closed (1013), for its app to reconnect.
- **SRV-192** **Who's in the call.** `ev:call { project, people: [{ login, device, slot, board, prompting }] }` goes on the main socket (SRV-023):
  - to every connection watching the project (SRV-026) whenever its call changes: someone joins, leaves, disconnects or moves to another device, someone in it opens another board, or none, or someone's voice prompt starts or stops;
  - to a connection as it starts watching a project, for each project new to its `watch`, before the watch is answered, even when nobody's in the call.
  - `people` is in the order they joined.
  - `board` is the project whose board that member's app has open on the same device, from its presence (SRV-180); null on none. The others can then show them dimmed while they're elsewhere. A dev token's call socket is never matched to a board.
  - `prompting` is true while that person's app says a voice prompt records (SRV-189), so the others can show they're talking to Claude (UI-348). A roster that leaves it out, from a server built before it, reads as false.
  - It says nothing about audio.
- **SRV-193** **Tests** go in `crates/nodus-server/tests/call.rs`:
  - two, then three, people in a call hearing only each other, each frame carrying its sender's slot;
  - a listener that stops reading losing its oldest frames while another hears every frame in time;
  - leaving, disconnecting, a second device taking over, eight in a call and the ninth refused, an unknown project, and a revoked device's call socket closing;
  - the roster on each change, with boards, and on watch;
  - a voice prompt in one app's call showing in another's roster, and going (UI-348);
  - setup tokens refused;
  - the hello's `calls`;
  - the audio over UDP (SRV-194…SRV-199), with a UDP test client: probes answered, a `try` leaving the app on its call socket and an `on` moving it, at its latest address; two on UDP hearing each other with their slots; a call mixing UDP and call sockets, both ways; datagrams with an unknown ticket, too big or too short dropped; leaving, disconnecting, another device and a revoked device each ending the ticket; an app from before joining and hearing on its call socket; and a new app's `CallClient` reading a server from before as no UDP.

  `src/call.rs` tests the queue and the calls on their own, and on the test's own clock, an app hearing over UDP until it goes quiet.

#### Audio over UDP

Built after 1.0.50: the server and the wire in T-126, the app's side (SRV-199) in T-127. Over TCP one lost packet holds up everything behind it for 300–570 ms, and the app's jitter buffer never gets to use Opus's in-band FEC, since nothing is ever missing, only late (T-93). Over UDP a lost packet is let go. The server stays in the middle; joining, leaving and the roster stay on the call socket.

- **SRV-194** **Offered.** The server listens for UDP at each address it listens on, on the same port number as its HTTP: 7420, or the port a test server got. When it can't, it logs `no call audio over UDP` and calls stay on their call sockets.
  - `joined` gains `udp: { port, ticket }` (SRV-189) while the server listens for UDP. `ticket` is 16 bytes as 32 lowercase hex digits. The app sends to the address its call socket reached, on `port` (`CallClient::udp_address`).
  - The field is optional either way. An app from before ignores it, as serde ignores fields it doesn't know, and hears everyone on its call socket. A server from before leaves it out, which a new app reads as no UDP, and so does an offer it can't read: `joined` is never lost over it.
  - `PROTOCOL` stays 2 and the hello's `calls` is unchanged: no new flag says the server offers UDP, `joined` does.
  - The tailnet policy has to allow `udp:7420` to the server (`docs/server.md`). Without it, the datagrams never arrive and the app stays on its call socket (SRV-199).
- **SRV-195** **The ticket** says whose a datagram is: random, from the server, one per stay in a call.
  - Joining the call a socket is in answers the same ticket again. Joining another, leaving, disconnecting, its member's other device taking over, and its device revoked or member removed each end it. A ticket that has ended is unknown.
  - Every datagram, both ways, starts with the app's ticket. The app can then drop one meant for an earlier ticket.
  - The server learns where the app is from the latest datagram with its ticket, audio or probe, and answers and sends there, from the server's socket it came in on. An app whose address changes is followed as soon as it sends again.
- **SRV-196** **Datagrams.** An audio datagram is the ticket, then an audio frame exactly as SRV-190 has it. The server forwards it as it forwards the call socket's: the sender's slot written into the frame's byte 1, never decoded, to everyone else in the call.

| Bytes | Audio | Probe or answer |
|---|---|---|
| 0–15 | the ticket | the ticket |
| 16 | the version, 1 or more | 0 |
| 17 | the slot | the kind: 1 `try`, 2 `on` (from the app), 3 `answer` (from the server) |
| 18… | the flags, sequence number, send time and Opus packet | 18–21 the probe's sequence number, the app's count; 22–29 its send time, µs since the Unix epoch by the app's clock |

  - The server answers each `try` and `on` with an `answer` echoing its sequence number and time, so the app can measure the round trip. A longer probe is read by its first 14 bytes.
  - A datagram is at most 1,306 bytes: the ticket and the biggest audio frame. Voice at 20 ms is far smaller; a path's MTU (1,280 on Tailscale) splits anything bigger.
- **SRV-197** **Which way each one hears.** Each listener gets the call's audio one way, chosen per listener, so a call can mix the two:
  - over UDP from the latest audio datagram or `on` it sent, until 3 s pass with neither (`UDP_SILENCE`);
  - on its call socket otherwise: before it sends either, after a `try`, after 3 s of quiet, and at once when it sends audio on its call socket.
  - Its audio waits in the same queue of 50 that drops the oldest (SRV-191) whichever way it goes, and the way is chosen as each frame leaves. Replies always go on the call socket.
- **SRV-198** **Dropped.** A datagram over 1,306 bytes, one too short to have a version and slot after the ticket, one whose ticket is unknown, a probe cut short, a kind the server doesn't know, and an `answer` sent to the server all go nowhere, unanswered and unlogged. An unknown ticket teaches the server nothing.
- **SRV-199** **The app's side** (T-127, in `nodus_remote::CallLink`; the timings are `nodus_wire::call_socket::UDP_*`):
  - After each `joined` with an offer, it sends `try` every 0.25 s. On the first answer it's on UDP: it says `on` at once and then every second, talking or not, and sends its audio as datagrams. With no answer in 2 s it stays on its call socket and tries again every 30 s.
  - On UDP, 3 s with no datagram from the server (`answer` or audio) takes it back to its call socket, where it sends its audio again, still in the call. It says `try` once as it goes, so a server that still hears it sends on the call socket at once rather than after its own 3 s (SRV-197). It tries UDP again after 30 s.
  - It takes audio from both its call socket and UDP whatever it's on, so frames on their way while either side switches still play. The jitter buffer orders them by sequence number.
  - Its UDP socket is its own for each ticket, on any local port, connected to the offer's address, so only the server's datagrams come in; one with another ticket, from an earlier stay, goes nowhere. Joining again on the same call socket answers the same ticket, which carries on. A call socket opened again after a drop gets a new ticket and tries UDP from the start.
  - With no offer, from a server from before or one that can't listen for UDP, or when no UDP socket opens, it stays on its call socket.
  - `CallLink::over_udp` says which way its audio goes; the UI shows nothing of it.
  - Tests go in `crates/nodus-remote/src/call.rs`, against a fake server whose UDP answers or drops every datagram, on shorter timings: the audio moving to UDP once probes are answered, with `on`s, audio taken both ways and another ticket's dropped, and a new ticket after a reconnect; staying on the call socket with no offer and while UDP is blocked, trying again after the wait and moving once answered; and going back to the call socket when UDP goes quiet mid-call, still in it, then to UDP again once it's time to try.

## 12 · Updates and the audit log

- **SRV-200** **Update server** (UPD-086…UPD-095). The server reports its version in `/api/hello`. While the app is newer, Settings → Servers and the server's tiles show **Update Server** (UI-315, UI-336, UI-337), which any member can press. It sends `server:update {}`, and:
  1. The server works out the target itself: the newest release that isn't a draft or prerelease and has this machine's `nodus-server-linux-<arch>.tar.gz` and its `.sig`. One that isn't newer than what it runs changes nothing. The app never names a version, so the server never downgrades.
  2. It downloads both, at most 256 MB, and checks the archive's ed25519 signature against the public key built into the running binary (`packaging/server/signing-key.pub.pem`). A build with no key, as with the placeholder, refuses before it asks GitHub anything.
  3. It takes `nodus` out of the archive, checks it's built for this machine, writes it as `/opt/nodus/bin/nodus.new`, syncs it and renames it over the binary.
  4. It answers `restarting`, and a second later stops as SIGTERM stops it. systemd starts the new version (`Restart=always`).
  The host keeps running, and its sessions with it, unless the new version speaks another host protocol (SRV-004). It's started again from the new binary once it runs no sessions (SRV-004), and the rails keep starting tickets in it till then (SRV-227). Every member's app shows how it's going (`ev:server-update`: checking, downloading with a percentage, latest, restarting, or the error), whoever pressed it. Running `install-server.sh` again updates too (SRV-012).
- **SRV-201** **Releases** add `nodus-server-linux-x64.tar.gz`, `nodus-server-linux-arm64.tar.gz` and `install-server.sh`, each with a `.sha256` and a `.sig` (REL-048).
  - The server is built on Ubuntu 22.04, so it needs no newer glibc than 2.35.
  - Signatures are ed25519 over the whole file, 64 raw bytes, made in the release workflow with the private key in the `NODUS_SERVER_SIGNING_KEY` secret.
  - The public key is in `packaging/server/signing-key.pub.pem`, which the binary builds in, and in `install-server.sh` between its `SIGNING KEY` markers. `scripts/server-signing-key.sh` writes both. A test fails when they differ, and the release's signing step refuses unless both are the secret's.
  - A `.sha256` from the same release only catches a damaged download. The signature is what's trusted, because the install script runs as root.
  - The server's release jobs never hold the app's release up, and the app's asset names don't change.
- **SRV-210** **The audit log.** `audit.jsonl` gets one JSON line per event, and nothing ever rewrites it. Each line has the time, the member, the device and details. The events: `setup.claimed`, `server.named`, `member.signed-in`, `member.refused`, `member.added`, `member.invited`, `member.removed`, `device.revoked`, `github.app-created`, `github.key-replaced`, `github.installations-changed`, `account.added`, `account.renamed`, `account.removed`, `account.failed`, `view.command-approved`, `view.command-denied`, `server.updated`, `server.up-to-date` and `server.update-failed`. Pairing a phone adds `pair.code-made`, `device.paired` and `pair.refused` (27 MOB-024). Settings → Servers → Recent activity shows the last 200 lines in words (UI-326).

## 13 · Security model

**A member is in effect a user on the server.** Anyone signed in can type into any terminal, so checking permissions call by call would protect nothing. The defences are against two things.

- **Non-members:**
  - the firewall and the Tailscale rules (SRV-011, SRV-029);
  - sign-in by GitHub id (SRV-040, SRV-041);
  - hashed, revocable device tokens (SRV-042);
  - the setup code and nonce rules (SRV-060, SRV-062);
  - Bearer tokens in headers only, and the `Host` allowlist (SRV-021, SRV-022);
  - a token going only to a server that proves it keeps it (SRV-030).
- **Untrusted content steering a session:** repo code, dependencies, issues and web pages. The defences:
  - one token per session (SRV-143);
  - the credential helper limited to the session's own repository (SRV-084);
  - tokens limited by repository and permission (SRV-080);
  - no `workflows` permission by default (SRV-062);
  - the metadata block (SRV-011);
  - `tag:nodus` reaching nothing (SRV-029);
  - the rules on branches, environments and which repos to install on (SRV-085).

**Two users (SRV-005).** A compromised session runs as `nodus-run`. That can:
- read the repos, and the other sessions' environments through `/proc`, with the Claude tokens and session tokens of the sessions running at that moment;
- from then on, see the token of each Claude account a session or a background `claude -p` runs on, so in time every account's. A session gets an account it hasn't run on at most once in half an hour (SRV-106), so it can't walk the pool at once;
- read the Docker volumes;
- stay on through `nodus-run`'s cron or user units.

It can't:
- read the GitHub App key, `claude-accounts.json`, the members, devices, session key or audit log;
- run anything as `nodus` (SRV-005, SRV-013), or make `serve` read its files through a link (SRV-123, SRV-163, SRV-254);
- learn a member's device token by answering at the server's address (SRV-030);
- add a member or a device;
- change the server binary or `serve`'s state.

So rebuilding `nodus-run`'s side and replacing every Claude token recovers the server. The App key and the device tokens stay safe.

**Recovery playbook**, also in `docs/server.md`:
1. Rebuild the VM from scratch.
2. Replace the App key and delete the old one (SRV-063).
3. Replace every Claude token, and have each owner revoke the old one.
4. Revoke all devices.
5. Read `audit.jsonl` from a copy, not on the old server.

## 14 · Rails and coordinators on a server's board

Designed after 1.0.44 (T-63). Part (a), rails, is built (T-64), and part (b), coordinators, after it (T-65). Up to 1.0.44 a server's board had neither: the New grid hides `Rail` and `Coordinator…`, the app refuses every `rails:*` command for a server project with `Rails aren’t on server boards yet` and every `coordinator:*` one with `Coordinators aren’t on a Nodus server yet`, and a server's own core steps no rails (`rails/mod.rs` returns early when `hosted()` is set).

Both run on the server, in `serve`'s core, beside its session pool. The board and its sessions live there, so the rails and the coordinator keep working while every member's laptop is shut. Members' apps show them and send changes over the WebSocket.

They come in two pull requests, each with its items here and in its own spec:
- **(a) Rails:** SRV-220…SRV-234 and 23 RAIL-160…RAIL-170.
- **(b) Coordinators**, on top of (a): SRV-240…SRV-247 and 22 COORD-060…COORD-066. It reuses (a)'s `features` (SRV-222), pull requests (SRV-224) and server sessions (SRV-225).

When a part is built, the items that say a server has none of it are rewritten to match:
- For (a): SRV-025's list, SRV-183's list; 23 RAIL-006's last line, RAIL-010, RAIL-053's last sentence, RAIL-136, the server lines of RAIL-150…RAIL-152, TICKET-035 and its `Not covered yet` line; and 09 BOARD-147's sentence on a server's board.
- For (b): 22 COORD-010's last sentence and its `Not covered yet` line, and 04 TOOL-117's server line.

### (a) Rails on a server's board

Built after 1.0.44 (T-64). Code and tests: 23's `On a Nodus server's board`.

- **SRV-220** **Where rails run.** A server board's rails and tickets are kept in the server's `state.json` (23 RAIL-001, TICKET-001).
  - `serve`'s core steps them as the app steps a local board's (RAIL-053): after any change to its rails, tickets or links, after a status change of a session that works for a rail, and every 5 s. It does this whether or not an app is connected.
  - Steps begin once `serve` has adopted the host's sessions (SRV-004), so a ticket isn't taken for stopped before its session is known (RAIL-067). Archived projects aren't stepped.
  - A member's app never steps a server board. Its core sends that board's rail commands to the server (SRV-160) and draws the board the server gives.
- **SRV-221** **Over the socket.** Each `window.api.rails` command (RAIL-006) is a call of the same name, with its arguments named as the app names them (SRV-024):
  - `rails:create`, `rails:change`, `rails:remove`, `rails:clear`;
  - `rails:add-ticket`, `rails:draft-ticket`, `rails:change-ticket`, `rails:remove-ticket`, `rails:note-to-ticket`, `rails:take-session`;
  - `rails:retry`, `rails:mark-done`, `rails:move-ticket`, `rails:ticket-to-board`, `rails:add-loose-ticket`, `rails:start-here`, `rails:set-transfer`.

  Each takes `{ projectId, … }`. It answers what the core gives (the rail, the ticket, the draft, the session started), or fails with the core's `CommandError`, as the window would show it.
  - `rails:ticket-to-view` is left out: tickets held in views aren't on server boards yet (SRV-233).
  - Every change the server makes sends `board-changed` to the apps watching the project (SRV-186), and each app loads the board again. That covers a member's call and the server's own steps: a ticket starting, finishing or moving on, or a brain's split.
  - Rails and tickets come in the snapshot (`board:load`, RAIL-005). Each app draws a ticket riding an arrow (RAIL-110) by comparing the board it had with the one it loads, as the canvas already does, so every member sees it go.
  - A ticket's session is a server session, so a click on the ticket opens it as any server card opens (`session:open`, and its chat through `session:chat`, SRV-166).
  - `PROTOCOL` stays 2: (a) adds calls and a hello field, and no event.
- **SRV-222** **Which servers have rails.** `/api/hello` (SRV-022) gains `features`: words for what the server's core does on its boards beyond what `PROTOCOL` says. A server from before leaves it out, which reads as `[]`. (a) adds `rails`, and (b) adds `coordinators`. After 1.0.54, `rail-setup` says it sets rails up from one line (23 RAIL-193), and after 1.0.57 `attachments` says it takes a message's pictures and files (SRV-252). After 1.0.59, `pairing` says a phone can pair with it (27 MOB-026).
  - On a server's board, an app offers the ways in to rails only while its server says `rails`: the `Rail` tile, `New rail here`, `New ticket here…`, a rail's pill and add bar (the add row before 1.0.54), dropping notes and sessions on a rail, and ▶.
  - While it doesn't, the app's own core refuses every rail command for that board without asking the server: `Rails aren’t on server boards yet. Update the server in Settings → Servers.` Settings → Servers offers **Update Server**, as for any older server (SRV-200).
  - An app from before (a) can still use a server that has rails, since `PROTOCOL` is the same. It draws the board's rails and tickets from the snapshot, since it knows them. It offers no way in and refuses every change in its own words (`Rails aren’t on server boards yet`). The server runs the rails all the same.
  - A server put back to a release from before (a) (`install-server.sh --version`) keeps its rails and tickets in `state.json` and doesn't step them. A later update carries on from where they were.
- **SRV-223** **A ticket's worktree on a server** is a server card's (SRV-122) rather than RAIL-071's. `serve`'s core makes it, and every git command runs in the host as `nodus-run` (SRV-005).
  - It goes at `projects/<slug>/worktrees/<first 8 of the session's id>`, on RAIL-071's branch: `nodus/t-<number>-<title slug>`, with `-<first 4 of the ticket's id>` added when that name is taken.
  - It starts where RAIL-072 says: a copy from its original's branch, or stacked on its needs' branches with the others merged in.
    - Otherwise it starts from `origin/<default>` after a fetch through the App's credential helper (SRV-081). `<default>` is the default branch GitHub reported when the project was added.
    - Every worktree belongs to `projects/<slug>/main`'s repository, so its needs' branches are branches of the same clone and stack as on a Mac.
    - Whether a need's pull requests are merged comes from SRV-224.
  - It's set up and trusted as a card's is: `.nodus/setup` runs in it before the session starts (SRV-123), the host marks it trusted (SRV-126), and its session gets a preview port (SRV-127). So RAIL-070's `Claude Code doesn’t trust this folder yet` never comes up on a server.
  - Its session starts in the worktree, as every server card's does, not with `--worktree`, which is RAIL-074's way on a Mac.
  - It's kept as RAIL-075 says and goes as RAIL-076 says. What wasn't pushed is saved first, in `saved/` for 30 days (SRV-124).
  - A project added from a folder on the server (`projects:add`, for development and tests) makes ticket worktrees as a Mac does (RAIL-070…RAIL-074).
- **SRV-224** **Pull requests on a server's board.** `serve` asks GitHub about a server board's pull requests itself, as the app does through `gh` (19 DRAWER-010…DRAWER-014). It asks the same GraphQL question every two minutes, and within 15 s of a card showing a pull request GitHub hasn't been asked about.
  - It asks over HTTPS from `serve`, as `nodus`, with an installation token for the project's repository that has only `pull_requests: read` and `checks: read` (SRV-080). So no child process runs, and the App key stays with `nodus`.
  - What it learns is kept on the cards, as on a Mac. Rails read it for a finished ticket's `results.prs` (RAIL-065) and to tell whether a need's pull requests are merged (RAIL-072). Server cards' drawers show it (19, which lists a server project's pull requests as not covered).
  - Coordinators' `pr` events come from it in (b) (SRV-244).
- **SRV-225** **A rail's sessions are server sessions.** That covers a ticket's session (RAIL-060, and ▶'s, TICKET-036), a rail's one session (RAIL-068) and its brain (RAIL-121). Each starts as any server session does (SRV-140…SRV-143): with an account from the pool (SRV-101), the server's environment (SRV-141) and a token of its own (SRV-143). None runs in the main checkout (SRV-121):
  - a ticket's session runs in SRV-223's worktree;
  - a rail's one session gets a card's worktree (SRV-122), and its tickets' turns run in it, as SESS-217's does on a Mac;
  - a brain gets a card's worktree too, which it reads and never commits to (RAIL-165).
- **SRV-226** **Their tools.** `serve` answers their board tools (SRV-146), and takes each request only with the session's own token (SRV-143). The token names the session, and so its board and its ticket.
  - `list_rails`, `add_tickets`, `create_rail`, `create_ticket`, `delete_ticket` and, after 1.0.52, `mark_ticket_done` work on a server's board as on a Mac (RAIL-131…RAIL-152, RAIL-171), each on the caller's own board.
  - `finish_ticket` goes to a session whose node has `ticket` when it connects (RAIL-130), and the brain's five tools go to a rail's brain.
  - A report is kept only on the ticket the token's session works on (RAIL-063), so another session can't report on a ticket; it can mark one done with `mark_ticket_done` (RAIL-171), as a member's `Mark done` does.
  - What a session makes with these tools records the session's starter (SRV-183): none for a rail's own sessions (SRV-228).
- **SRV-227** **Turns and the Stop hook's hand-over.** A server session's queue is its host's, which hands the next prompt over at `Stop` (QUEUE-005, SRV-167), and its hooks reach `serve` with its token. `serve`'s core reads them as the app's does:
  - a turn ends with `Stop` or `StopFailure` (RAIL-064, RAIL-085);
  - a ticket's turn starts with `UserPromptSubmit`, carrying the hand-over's `nodusQueued` (RAIL-068);
  - a hook `serve` hears as it happens is live, and one it reads from the host's replay after a restart (SRV-004) is replayed, as for a relaunched app.

  Restarting or updating `serve` leaves tickets working, since their sessions go on in the host. A host that stops (a new host protocol, a reboot) stops them too, and a working ticket's turn counts as ended (RAIL-067), as on a Mac.
  - A host of another version that speaks this protocol, as updating `serve` leaves it (SRV-004), takes the rails' new work as it takes members': a fresh rail's ticket, a rail's one session, a brain, and ▶ on a loose ticket. It's still started again from the new binary once it runs no sessions, and what starts from then on runs in the new host. So the rails never stop for an update.
  - Only while a host of another protocol is in the way (asked to stop on `serve`'s hello, and not gone yet, SRV-004) do the rails start no ticket. The next one waits on its rail, where that shows, and the rails carry on once the new host is up. Tickets already working go on either way.
  - Added after 1.0.56, the wait shows. At each step while it lasts, `serve`'s core records on each rail the tickets it would start now but for that host: what the step would try, leaving out a rail whose draft runs (23 TICKET-065) and, while the pool has no account free (SRV-230), every rail whose tickets take a session, since those wait for more than the host. It's kept on the rail as `waitsForHost: [<ticket id>…]`, a server board's own field like `createdBy`, and taken off at the first step once the host has gone. It reaches the apps in the snapshot (`board:load`, SRV-221), with `board-changed` whenever it changes. So the rail's footer says `Waiting for nodus-host to restart`, with what to do as its tooltip, and those tickets' cards say the same in place of `Waiting for its turn` (23 RAIL-025, TICKET-020). A read-only board shows it as it last was (SRV-231). `PROTOCOL` stays 2: an app from before keeps the field without knowing it, and its cards still say `Waiting for its turn`.
  - A host of another protocol that `serve` meets as it starts holds up its launch, so `serve` answers nothing until that host has gone, and members see the server as unreachable rather than the wait.
  - Changed after 1.0.56: while `serve` waited to start a host of another version again, its rails started no ticket, so the host could come idle. But brains and members' open cards kept it busy, so the rails stopped until someone restarted `nodus-host` by hand.
- **SRV-228** **Whose work it is.** No member starts a ticket's work. Every session that works for a rail starts with no `createdBy`: a ticket's, ▶'s, a rail's one session and its brain. So:
  - a ticket's own session and ▶'s are driven for the ticket's maker (SRV-249), who authors their commits, with the App's bot as committer (SRV-082). A rail's one session and its brain, and a ticket nobody made, commit as the bot alone. Their pull requests open as the bot (SRV-083), and name the maker of the ticket they're for, when it has one, as their driver (SRV-249);
  - "Needs attention" notifies nobody (SRV-185). A ticket that needs someone shows it on the board, where everyone sees it: its chip's mark, and the rail's footer (`1 needs you`);
  - its card has no `Started by` (CARD-054). Prompts typed into its session still record who sent them (SRV-142).

  Rails and tickets do record who made them. `BoardRail` and `BoardTicket` gain `createdBy: <login>`, as SRV-183 records it on cards and notes. It's written only on a server's board and left out elsewhere.
  - A ticket a session made records the session's starter, and none when the session has none.
  - A copy and a brain's split part keep their original's.
  - A ticket's card says `From @<login>` for one another member made. Your own still says `From you`, and a session's `From “<title>”` (TICKET-020).
- **SRV-229** **Who may do what.** Every member may make every rail call (SRV-040). Anyone can add, edit, move, retry, finish and delete tickets; change, pause and delete rails; give a rail a brain or take it away; and draw and remove arrows. There are no roles.
  - Every call waits for the step under way (RAIL-053), so two members' changes land in the order they reach the server.
  - The later change finds the board as the earlier left it. A ticket that started meanwhile can't be moved (`It’s working. Wait for it, or use Mark done.`), and one deleted meanwhile is `That ticket is gone`.
- **SRV-230** **Claude accounts.** A rail's sessions take accounts from the pool as any session does (SRV-101), and move as any does (SRV-104, SRV-106). RAIL-090…RAIL-094's pause is for one person's account, so on a server it works differently:
  - **Another account is free.** A ticket's turn ends on `rate_limit`, or on its account failing, while another account is `ok`. The server moves its session there and sends `Continue.` (SRV-104).
    - The ticket stays `working`, that try doesn't count, and no rail pauses.
    - The rails send no `Continue.` of their own, and the session stopping for the move isn't RAIL-067's stop.
  - **No account is free.** The session waits for one (`Waiting for a Claude account until <time>`, SRV-104). Its ticket stays `working` and keeps its place (RAIL-052), and its card says the same words (RAIL-166).
    - Every rail on the server's boards then pauses at the limit (`paused { why: limit, until }`, RAIL-090), so no ticket starts with nothing left in the pool. `until` is the soonest `resetsAt` among the pool's accounts.
    - The rails go on (RAIL-093) once an account is `ok` again, or at `until`.
    - `Go on now` takes the pause off every rail on the server. A ticket that then can't get an account waits as above rather than needing the user: while the pool has none free, a ticket that would start stays `waiting` in its place, and the rails pause again until the soonest reset.
  - **Every account has failed** (RAIL-083's errors on each). The ticket needs the user, with the pool's words (`Every Claude account has stopped working. Add one in Settings → Servers.`), and isn't retried.
  - The pause is the server's alone. It never touches a member's local rails, and a member's local pause, which is for their own account, never touches a server's.
  - No account is held back for people. A busy rail may use every account, as any number of sessions may.
- **SRV-231** **A read-only board** (SRV-028: a server's board while its server can't be reached) draws its rails and tickets from the kept snapshot, as they last were: statuses, counts, the footer (a pause's time as it then said) and the places of tickets that moved on.
  - Nothing about them can be changed: there's no pill or add bar (no add row before 1.0.54), rail menu, ticket menu, pace or processor menu, brain chip, ▶, resize zone or port drag, and tickets don't lift. RAIL-028, RAIL-030, TICKET-022 and TICKET-026 already leave these out of a read-only board.
  - A click on a ticket opens nothing. Resting the pointer on one still shows its card.
  - The server goes on stepping meanwhile. Once it's back, the board reloads, and whatever moved while it was away appears in its place without riding the arrows (RAIL-113).
- **SRV-232** **Drafting a ticket** (`rails:draft-ticket`, TICKET-011) on a server's board runs its `claude -p` on the server, as an action's draft does there. It runs through the host as `nodus-run` in the main checkout, with an account from the pool (SRV-101), the server's environment and read-only tools.
- **SRV-233** **Not in (a):**
  - tickets held in views on a server's board (23 TICKET-050…TICKET-064): `rails:ticket-to-view`, a page's `nodus.tickets` calls and the tools' `tickets` keep failing there with `Rails aren’t on server boards yet`;
  - removing a done ticket's worktree before its sessions leave the board: a busy server rail keeps one worktree, with its setup, per ticket, as a Mac does.
- **SRV-234** **Tests** go in `crates/nodus-server/tests/rails.rs`, with the stand-in `claude` and the fake GitHub:
  - the hello says `rails`;
  - a rail made through one connection shows in another's after `board-changed`;
  - a ticket runs in `projects/<slug>/worktrees/…` on `nodus/t-…`, its commits authored by the ticket's maker and committed by the bot, and a ticket nobody made commits as the bot alone (SRV-249). The pull request its `gh pr create` opens is assigned to the ticket's maker and ends with `Driven by @<login> on Nodus`, and one for a ticket nobody made is left as it was (SRV-083). Its `finish_ticket` is taken only with its own token, and it finishes and moves along an arrow;
  - a need whose pull request the fake GitHub says is merged isn't stacked on;
  - a `rate_limit` moves the ticket's session while the ticket stays working and nothing pauses, and with every account limited the rails pause until the soonest reset;
  - `serve` restarted mid-ticket picks the ticket up;
  - an app refuses rail commands for a server that doesn't say `rails`.

### (b) Coordinators on a server's board

Built after 1.0.45 (T-65). Code and tests: 22's `On a Nodus server's board`.

- **SRV-240** **Where it runs.** A server board's coordinator (22 COORD-001) is kept in the server's `state.json`. Its loop runs in `serve`'s core beside the rails:
  - events from members' status (COORD-020) and pull requests (SRV-224);
  - the 5 s report loop, which delivers reports into its session through the host's queue (COORD-021).

  The 100 reports a day count by the server's local day. A member's app never runs the loop.
- **SRV-241** **Over the socket.** `coordinator:create`, `coordinator:inside`, `coordinator:member` and `coordinator:stop` are calls of those names (SRV-024), each followed by `board-changed`.
  - `features` gains `coordinators` (SRV-222). On a server's board, an app offers the `Coordinator…` tile (or `Open coordinator`) and the coordinator's card menu items only while its server says it.
  - Otherwise the app refuses them itself: `Coordinators aren’t on a Nodus server yet. Update the server in Settings → Servers.`
  - An app from before (b) draws the coordinator's card and its member dots from the snapshot, and refuses its menu items in its own words.
- **SRV-242** **One per board, and the board's own.** A server's board has at most one coordinator, as any board has (COORD-001). It belongs to the board, not to a member, just as a ticket's work does (SRV-228):
  - its session starts with no `createdBy` and no driver (SRV-249), so it commits as the App's bot, "Needs attention" notifies nobody (SRV-185), and its card has no `Started by`;
  - its members are every Claude card on the board that COORD-003 counts, whoever started them;
  - every member may start it, talk to it, answer it, tuck members in or take them out, and stop it (SRV-040, SRV-229);
  - what each person types into it records who sent it (SRV-142).
- **SRV-243** **Its session and the ones it starts** are server sessions (SRV-225): each has a worktree of its own (SRV-122), an account from the pool that moves at a limit (SRV-104), and its own token for its tools.
  - COORD-031's `permissions.ask` rules hold. Claude Code asks before the coordinator merges, pushes, publishes or deletes a branch, in its chat or terminal, and any member may answer.
  - `start_session` and `create_session` start server sessions, each a card with its own worktree (SRV-122). Each has no `createdBy`, and `startedBy` names the coordinator. Each is driven for the member whose message the coordinator was answering when it started it (SRV-249), who authors its commits.
  - The coordinator is the one session on a server's board that may start sessions. Every other session's `create_session` still answers `Sessions can’t start other sessions here` (04 TOOL-117). The chain limit holds (TOOL-119).
- **SRV-244** **Reports and limits.**
  - Pull request events (COORD-020's `pr`) come from SRV-224.
  - A member's turn that the pool moves to another account (SRV-104) hasn't ended, so it sends no `turn` event. Its `StopFailure` and the move's `Continue.` are one turn.
  - A report due while the coordinator waits for a Claude account waits with its events, uncounted, and goes once the coordinator goes on (into its queue, while the resumed turn works), so the pool's restart of its process can't lose it.
  - Built as: the server holds a session whose turn ended on its account (`rate_limit`, or the account failing, SRV-103) from that hook until it works again. A held member's `done`, and its process stopping for the move, send nothing.
- **SRV-245** **A read-only board** draws the coordinator's card, its member dots and `N sessions` as the snapshot has them.
  - The members menu still moves the board to a card, and `Open coordinator` to the coordinator's. An inside session's row and `Show on board` are off.
  - COORD-054's menu items aren't there, as on any read-only board.
- **SRV-246** **Security.** A coordinator types into other members' sessions (`message_session`) and starts sessions, so content that steers it, such as a pull request's text or a member's words in a report, reaches those sessions too. That's no more than a member can do (§13):
  - each session keeps its own token and credentials bound to its repository (SRV-143, SRV-084);
  - Claude Code asks before merges and pushes (COORD-031).
- **SRV-247** **Tests** go in `crates/nodus-server/tests/coordinator.rs`:
  - the hello says `coordinators`;
  - a coordinator started through one connection is seen by another;
  - a member's turn ending is reported into it within the report loop's time;
  - `start_session` makes a server card inside, with a worktree and no starter, authored as the member whose message the coordinator was answering (SRV-249), while the coordinator's own session commits as the bot;
  - another session's `create_session` is refused;
  - a member's pull request merging on the fake GitHub is reported as `pr`;
  - a member moved to another account at `rate_limit` reports nothing until its turn really ends;
  - an app refuses coordinator commands for a server without `coordinators`.

## Testing

- CI's `linux` job lints and tests every crate but the app's UI and binary on Ubuntu, `nodus-server` and `crates/nodus-core/tests/headless.rs` included.
- `crates/nodus-server/tests/` runs the real binary on loopback with a scratch data folder and a stand-in `claude`:
  - `serve.rs`: a project from a local repo, its board, a session started, streamed, written to, killed and reconnected; archiving keeping cards whose transcripts say something or can't be read, and removing one with none; on Linux, the host on its own socket letting its group read the transcripts;
  - `remote.rs`: an app core adding the server, linking a project and using it through its ordinary API, across a restart of `serve`; a card's chat read through `session:chat` as its transcript grows and is replaced, and its queue;
  - `auth.rs`, against a fake GitHub: claim, wizard, sign-in and a non-member refused; a renamed login with another id refused; a callback with a wrong, used or missing `state` refused; a revoked device's socket closed; setup tokens that stop working; the dev token only on loopback;
  - `github.rs`, with the host on its own socket as `nodus-host.service` runs it, so every git command runs there: two members' cards on their own branches, pushes through the fake GitHub with the right author, a removed dirty card leaving a patch and a bundle, the credential helper refusing another project's repository, requests without the session's own token refused, search in a worktree;
  - `files.rs`: uploads and files, ids the server didn't issue refused; attachments kept under their names made safe, readable by the folder's group, over 50 MB refused saying why, without a token turned away (SRV-251);
  - `remote.rs` again: a picture and a file attached to a message on a server board uploaded, found at the paths the server session's Claude reads, a folder and a file over 50 MB left out, a path given back not sent again; and, through a front whose hello leaves `attachments` out, no upload tried and the words still going (SRV-252, SRV-253). A floating capture with a screenshot sent to a server project, and into its session with a file, given the paths there; for a server that's gone and an older one, nothing sent and the panel's words (07 CAP-178…CAP-180). Its ignored `live_server_for_apps` serves both for the app's driver;
  - `pool.rs`: usage, a `rate_limit` moving the session, a failed account's sessions moved, waiting across a restart, a faked `StopFailure` without the session's own token changing nothing;
  - `together.rs`: presence named by token and relayed at most 20 times a second, dropped after 10 s or on disconnect; the terminal following the last typist; each prompt's sender; who allowed a view's command; two people drawing at once;
  - `call.rs`: board calls (SRV-193), and app cores on stand-in voice units joining them (UI-344…UI-347);
  - `update.rs`, against a fake releases API and a throwaway key (`NODUS_DEV_UPDATE_KEY`, debug builds only): no key, a bad signature and an older version refused; the newest signed release installed, then the server exiting.
- The app's automation driver has a `connect` command, so e2e flows can run on a server project.
- The two users, the firewall and the install script were checked by hand on an Ubuntu 24.04 VM, not in CI.

## Not yet

What the design has that isn't built:
- `nodus status` (version, address, members, accounts, live sessions, and a warning when the server isn't tagged). Settings → Servers shows these instead.
- permessage-deflate on the WebSocket.
- Installation tokens for reading CI (checks and actions, read only). The `gh` shim's token has contents, pull requests and issues, so `gh` can't read checks or workflow runs with it.
- The pull request credit `Started by @login in Nodus` in PR bodies.
- Removing a member doesn't suggest replacing the App key.
- Removing a whole server project leaves its worktrees and saved work on disk.
- Clearing old attachments (SRV-250) from the uploads folder, as a Mac clears `captures/` after 30 days (CAP-063).
- The new tile showing a clone's progress: Add from GitHub shows `Cloning…` in its dialog.
- The exact steps for revoking a `setup-token` on Claude's side.
- Local sessions' board tools reaching server boards (TOOL-033). Capture reaches server projects after 1.0.57 (07 CAP-178…CAP-180), but Claude's guess doesn't pick them yet.
- Joining calls on Windows (UI-343 shows the count there, disabled).
- The app's side of audio over UDP (SRV-199), and a nearer path. Through lon1 from the UAE, TCP gave the spike about 420 ms mouth to ear and 4–5 audible gaps a minute (T-93). UDP takes out the stalls, not the trip to London and back, about 160 ms of it.
- Until the release signing key is made (`docs/server.md`, for maintainers), no release carries the server: the install script refuses to download, and servers refuse to update.

## Not in this spec

Browser and phone clients: phones are [spec 27](27-mobile.md), and a browser has no client. HTTPS and public ingress. Per-member isolation on the server, or roles: the two users separate the server from the sessions, not members from each other. Webhooks. Moving a project between a laptop and a server. Local projects in worktrees. Backups beyond git.
