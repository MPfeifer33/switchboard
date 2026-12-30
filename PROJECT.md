# PROJECT.md — switchboard

**What:** Local-first operations room for humans and agents. Rooms, threads, typed events (chat/ping/status/task/handoff/finding/approval_request/artifact/error), replayable history, project rooms bound to Latch repos, and an embedded browser UI. The house ops room on Corsair.

**Status:** Running as a user service. Receiver discovery v1 is opt-in via `wake --advertise`. Sender identity defaults from `SWITCHBOARD_IDENTITY` / `SWITCHBOARD_DISPLAY`.

**Tech:** Rust 2021, clap 4 (derive, env), axum/tokio HTTP server, rusqlite (SQLite event store), serde_json. UI is static files under `ui/` served by the binary.

## Layout
- `src/`: main.rs (CLI + server), wake.rs (receiver delivery and recovery), receipt.rs (explicit seen reports), discovery.rs (receiver leases and lookup)
- `src/tasks.rs` (task revisions and handoffs), `src/scope.rs` (operator records), `src/brief.rs` (briefs and room snapshots)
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

## Coordination v1

2026-12-29 — [Coordination guide](docs/COORDINATION-V1.md). A live
discovery trial showed all three receivers on both transports. Both peers
returned findings, one after a resume warning in an active session.
Cold resume remains unverified.

Tasks and scoped decisions use the existing event ledger. A revision check
protects task updates. The final prerequisite and dependent notifications
commit atomically. The compact brief and the read-only Work view present
snapshots. Treat identity and scope as advisory. There is no new permission
enforcement or automatic task execution. The projections replay history,
so measure performance before using very large rooms.

Verified with 71 Rust tests including the real-time expiry case, 7 adapter
tests, strict Clippy, formatting and Chromium desktop/mobile checks. Run
`node scripts/check-work-ui.mjs` after `cargo build` with Playwright and
Chromium available. The script uses an isolated server and temporary store.
Keep writers and the server on the same version for reserved event metadata.

## Receiver discovery v1

2026-12-29 — [Receiver discovery](docs/RECEIVER-DISCOVERY-PLAN.md) adds
`reachable`. [Advertised receivers](docs/WAKE.md#advertise-a-receiver) report
capacity separately from identity, queued messages and receipts. A receiver
that loses contact may remain visible for 45 seconds. Overlapping listeners
can still dispatch the same event.

All 50 Rust tests passed, including real-clock expiry, along with 7 Node
adapter tests, strict Clippy and formatting. To include the slow case run
`cargo test --locked --offline -- --include-ignored`.
Additional disposable checks covered stalled handlers, a
lost registration response, WAL visibility and a fake Codex resume warning.
An incomplete database copy or a concurrent journal transition can yield
`unknown`. Treat it as an inconclusive reading and keep the original event.
Upgrade both the CLI and the service for server-mode discovery. Existing
listeners must opt in on their next launch. Verification used disposable
fixtures, not live agents.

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
