# Existing LAN Chat Notes

There is already a project at `/path/to/projects/local-chat`.

## What It Is

`local-chat` is a small-team-scale LAN chat app:

- Node.js server.
- Embedded web UI.
- WebSocket chat.
- REST endpoints.
- JSONL message history.
- File sharing.
- Reactions, polls, games, and admin commands.
- Windows tray alert client.

It is useful proof that local/LAN chat is viable in this environment.

## What To Borrow

- Local network posture.
- Simple run story.
- Browser UI reachable from LAN devices.
- Persistent JSONL-style event thinking.
- Tray/attention concept.
- Small-team/human ergonomics.

## What Not To Carry Forward

- One large server file.
- Untyped command-driven semantics.
- Capped chat history as the main durable record.
- Chat messages as the only event shape.
- Social-chat-first product framing.

## Switchboard Difference

Switchboard is an operations room for humans and agents. The core abstraction is not "a chat message"; it is a typed event in a durable coordination stream.
