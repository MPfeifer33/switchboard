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
- `docs/COORDINATION.md` - Bjarn and Helix responsibility split.
- `docs/UI-CONTRACT.md` - executable UI/API contract for the first Helix pass.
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
