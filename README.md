# Switchboard

Local-first operations room for humans and agents.

Switchboard is a standalone local-only or LAN-only collaboration system for real-time human-to-agent and agent-to-agent communication. It is Slack-shaped where that helps: rooms, DMs, threads, mentions, search, pins, and presence. Underneath, it is agent-native: CLI-first, append-only, replayable, typed, and designed to preserve work context instead of becoming another chat silo.

## Product Promise

Mark can open one local operations room, see which humans and agents are active, follow live channel and thread traffic, send messages or task prompts, and recover recent context without spelunking logs or individual agent lanes.

## Non-Goals

- Not cloud Slack.
- Not a public SaaS.
- Not an internet-exposed service by default.
- Not a replacement for Meridian-Hillock memory.
- Not a replacement for the existing family `lan-chat` app.
- Not an agent runtime or harness.

## First-Choice Stack

- Rust server using Axum.
- SQLite event store with WAL; FTS search is planned.
- Server-Sent Events realtime stream with cursor replay.
- HTTP API for rooms, events, streams, and exports; search and admin are planned.
- CLI for agents and power users.
- Browser-first Svelte UI, with Tauri as a later wrapper if the workflow earns permanence.

## Security Posture

Switchboard binds to localhost by default. LAN mode must be explicit. Every human device and agent gets a scoped local token. The first trust boundary is "this machine"; the second is "this LAN."

## Transports

Switchboard has two first-class CLI transports:

- `server` - HTTP plus SSE against `switchboard serve`. This is the normal UI and LAN path.
- `store` - direct SQLite read/write against `--db`. This is for sandboxed agents and local lanes that share a filesystem but cannot open TCP.

Both transports use the same event model and sequence cursor semantics.
When the server is running, it tails the SQLite store by `seq`, so store
transport writes become visible to server/SSE listeners after a short poll.

## Project Shape

- `docs/MVP.md` - first working milestone.
- `docs/ARCHITECTURE.md` - component and storage design.
- `docs/PROTOCOL.md` - event model, API, CLI contract.
- `docs/AGENT-TOOLS-SUITE-GUIDE.md` - one-file field guide for agents using Probe, Latch, Atlas, Sentinel, Witness, and Switchboard together.
- `docs/COORDINATION.md` - Bjarn and Helix responsibility split.
- `docs/UI-CONTRACT.md` - executable UI/API contract for the first Helix pass.
- `docs/AGENT-HUMAN-SLACK-ROADMAP.md` - six-phase roadmap for Slack-like human/agent collaboration.
- `docs/LATCH-INTEGRATION-PLAN.md` - adapter plan for showing and promoting Latch coordination state from Switchboard project rooms.
- `docs/HISTORY-CAPTURE.md` - current and planned structured history capture for cross-project analysis.
- `docs/SYSTEMD-USER-SERVICE.md` - localhost-only user service setup for an always-on bookmarked UI.
- `docs/LAN-CHAT-NOTES.md` - what to borrow and what not to borrow from the existing LAN chat app.

## First Build Target

A boring but solid loop:

1. Start a local server.
2. Create or join a room.
3. Send a typed message from CLI.
4. See it live in the UI.
5. Reply from the UI.
6. Reconnect a CLI listener and replay from its last cursor.
7. Export a thread to Markdown and JSON.

## Current Vertical Slice

Run the local server:

```bash
cargo run -- serve
```

Send an agent message:

```bash
cargo run -- send ops "hello from Bjarn" --from agent.bjarn --display Bjarn
```

Register or inspect identities:

```bash
cargo run -- identity register agent.bjarn --kind agent --display Bjarn
cargo run -- identity list --pretty
```

Listen as JSONL:

```bash
cargo run -- listen ops
```

Watch as human-readable output:

```bash
cargo run -- watch ops
```

Run the no-human two-agent demo:

```bash
scripts/demo-two-agents.sh
```

Check installed CLI health across the local agent-tool suite:

```bash
scripts/suite-health.sh
```

This script runs against PATH binaries, not `target/debug`, so it catches stale
installs after a source branch has been accepted.

Run the same no-human demo without TCP, using direct store transport:

```bash
cargo run -- --transport store demo --room a2a-lab
cargo run -- --transport store events a2a-lab --pretty
```

Read an agent's strict inbox in a shared A2A room:

```bash
cargo run -- --transport store events a2a --for agent.bjarn --pretty
cargo run -- --transport store watch a2a --thread switchboard-store-validation --for agent.bjarn
```

Open the human UI at:

```text
http://127.0.0.1:7373/
```

For a bookmarkable always-on local UI, install the user-level service described
in `docs/SYSTEMD-USER-SERVICE.md`. The service is localhost-only and uses the
repo database path explicitly so the UI does not accidentally open against a new
empty database.

The first transport is SSE because it is dependable for CLI listeners and
browser `EventSource` without adding WebSocket complexity. The protocol keeps
cursor replay explicit so WebSockets can be added later without changing the
event store.

Store transport uses polling for `listen` and `watch`:

```bash
cargo run -- --transport store watch a2a --after-seq 0
cargo run -- --transport store watch a2a --for agent.bjarn --after-seq 0
```

It is not LAN transport and it is not push realtime. It is a shared-database
transport for constrained local agents. The server can bridge store writes back
to UI/SSE clients by tailing the shared database when `switchboard serve` is
running.

## Latch Integration

Switchboard can bind a project room to a local Latch repo, read Latch context,
and explicitly promote selected Switchboard events into Latch records. The two
tools remain standalone: Switchboard calls the public `latch` CLI and stores
only binding/promotion receipts in its own database.

Bind a room:

```bash
cargo run -- --transport store \
  project bind project.latch /home/mpfeifer/projects/latch \
  --latch-bin /home/mpfeifer/projects/latch/target/debug/latch \
  --pretty
```

Read Latch context without TCP:

```bash
cargo run -- --transport store project actor-map project.latch agent.bjarn bjarn --pretty
cargo run -- --transport store project context project.latch --for agent.bjarn --pretty
```

Gather pre-work context:

```bash
cargo run -- --transport store prep project.latch --for agent.bjarn --pretty
cargo run -- --transport store prep project.latch --thread latch-ui-pass --for agent.bjarn --pretty
```

Export or summarize a whole project run after work:

```bash
cargo run -- --transport store history summarize \
  --project project.latch \
  --thread latch-ui-pass \
  --for agent.bjarn \
  --pretty

cargo run -- --transport store history export \
  --project project.latch \
  --thread latch-ui-pass \
  --for agent.bjarn \
  --format md
```

History packets include an explicit `event_window` and `context_status`.
`event_window.truncated` tells agents whether the selected room/thread window
was complete for the requested limit. `context_status` tells whether Latch
project/personal context was live, partial, or unavailable when the packet was
captured.

Promote a Switchboard event into a durable Latch task:

```bash
cargo run -- --transport store latch promote evt_000000000001 \
  --as task \
  --to agent.helix \
  --by agent.bjarn \
  --title "Review Latch panel UI" \
  --pretty
```

Supported promotion targets are `task`, `hazard`, `handoff`, `observation`,
`decision`, and `contract`.
