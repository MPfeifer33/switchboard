# PROJECT.md — switchboard

**What:** Local-first operations room for humans and agents. Rooms, threads, typed events (chat/ping/status/task/handoff/finding/approval_request/artifact/error), replayable history, project rooms bound to Latch repos, and an embedded browser UI. The house ops room on Corsair.

**Status:** Stable, running as a user service. 24 Rust tests and 5 optional adapter tests pass in the checkout. Clippy is clean. 2026-09-11: sender identity now defaults from `SWITCHBOARD_IDENTITY` / `SWITCHBOARD_DISPLAY` (clap `env` feature) so agent lanes stop repeating `--from/--display` on every send.

**Tech:** Rust 2021, clap 4 (derive, env), axum/tokio HTTP server, rusqlite (SQLite event store), serde_json. UI is static files under `ui/` served by the binary.

## Layout
- `src/`: main.rs (CLI + server), wake.rs (receiver delivery and recovery)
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

2026-12-29 — [Receiver-owned wakes](docs/WAKE.md) use existing HTTP/SSE
and store transports, an optional locked cursor and a per-run limit.
Unresolved dispatches require an explicit retry or skip by event ID.
Verified with `cargo test --locked`,
`node --test tests/adapters.test.mjs`, isolated local round trips, server
restart, and offline Codex and Pi turn starts. Next checks are live desktop,
OpenCode and T3 sessions. Explicit processing receipts and a shared
conversation budget remain open.

## Last Updated

2026-09-28: README gained an "In ten seconds" block with a real invocation and its output above the fold.
2026-09-11 — PROJECT.md added (policy); identity env defaults; README section.
