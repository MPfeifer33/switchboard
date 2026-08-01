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
- SQLite event store with WAL and FTS search.
- WebSocket realtime stream with cursor replay.
- HTTP API for history, search, admin, and exports.
- CLI for agents and power users.
- Browser-first Svelte UI, with Tauri as a later wrapper if the workflow earns permanence.

## Security Posture

Switchboard binds to localhost by default. LAN mode must be explicit. Every human device and agent gets a scoped local token. The first trust boundary is "this machine"; the second is "this LAN."

## Project Shape

- `docs/MVP.md` - first working milestone.
- `docs/ARCHITECTURE.md` - component and storage design.
- `docs/PROTOCOL.md` - event model, API, CLI contract.
- `docs/COORDINATION.md` - Bjarn and Helix responsibility split.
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

