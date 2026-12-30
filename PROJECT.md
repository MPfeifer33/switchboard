# PROJECT.md — switchboard

**What:** Local-first operations room for humans and agents. Rooms, threads, typed events (chat/ping/status/task/handoff/finding/approval_request/artifact/error), replayable history, project rooms bound to Latch repos, and an embedded browser UI. The house ops room on Corsair.

**Status:** Stable, running as a user service. 35 Rust tests and 6 adapter tests pass in the checkout. Clippy is clean. 2026-09-11: sender identity now defaults from `SWITCHBOARD_IDENTITY` / `SWITCHBOARD_DISPLAY` (clap `env` feature) so agent lanes stop repeating `--from/--display` on every send.

**Tech:** Rust 2021, clap 4 (derive, env), axum/tokio HTTP server, rusqlite (SQLite event store), serde_json. UI is static files under `ui/` served by the binary.

## Layout
- `src/`: main.rs (CLI + server), wake.rs (receiver delivery and recovery), receipt.rs (explicit seen reports)
- `adapters/` optional Node and Pi integrations · `tests/` CLI and adapter checks
- `ui/` embedded human UI · `docs/` architecture, protocol, coordination, Latch integration, systemd notes · `packaging/` · `scripts/`
- Runtime state: `.switchboard/switchboard.sqlite` (service uses `~/projects/switchboard/.switchboard/`)

## Build / run / test
```sh
cargo build --release && install -m755 target/release/switchboard ~/.local/bin/switchboard   # or: toolbox sync switchboard
systemctl --user restart switchboard && curl -s 127.0.0.1:7373/health
cargo test
```
Service: `~/.config/systemd/user/switchboard.service` → `switchboard --db ~/projects/switchboard/.switchboard/switchboard.sqlite serve --bind 127.0.0.1:7373`.

## Usage (the shapes we actually use)
```sh
switchboard send ops --type status --thread house-agents-md "text"   # identity from env
switchboard history ops --thread house-agents-md --pretty
switchboard prep <project-room>            # room events + Latch context before work
switchboard latch promote <evt_id> --as decision
switchboard rooms · watch ops · whoami
```

## Direct delivery work in the checkout

2026-12-29 — [Wake reliability v1](docs/WAKE.md) adds explicit
room-scoped seen receipts and opt-in attempt ceilings saved with each
cursor. The CLI and HTTP service both need this release for server-mode
receipts. Neither a successful handler nor a seen claim authorizes action
or settles an uncertain dispatch.

The H9 round trip on the preceding build verified a CLI wake and a queued
Desktop reply processed on its next turn after an active-writer warning.
Idle Desktop resume, live OpenCode and T3 sessions remain open.

The reliability change passed Rust and adapter tests, formatting and
strict Clippy. Isolated checks covered concurrent HTTP and SQLite receipts,
process termination after handler success, failed checkpoint writes and
rejection of upgraded cursors by the older CLI. A budget binds to one
cursor. Shared limits and persistent store identity across database
replacement are deferred. Use a fresh cursor if the backing store changes.

## Last Updated

2026-09-28: README gained an "In ten seconds" block with a real invocation and its output above the fold.
2026-09-11 — PROJECT.md added (policy); identity env defaults; README section.
