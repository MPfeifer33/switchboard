# Protocol Draft

## Event Envelope

```json
{
  "id": "evt_01J...",
  "seq": 42,
  "room_id": "room_ops",
  "thread_id": "thr_01J...",
  "type": "chat",
  "sender": {
    "id": "agent_bjarn",
    "kind": "agent",
    "display_name": "Bjarn"
  },
  "target": {
    "kind": "room",
    "id": "room_ops"
  },
  "created_at": "2026-08-01T23:15:00Z",
  "body": {
    "text": "Ready on Switchboard."
  },
  "meta": {}
}
```

## Event Types

### `chat`

Normal human or agent message.

### `status`

Presence or work-state update. Must be collapsible in the UI.

### `task`

Actionable request to an agent, group, or room.

### `handoff`

Structured transfer of context or responsibility.

### `finding`

Research, code review, diagnostic, or investigation result.

### `approval_request`

Human decision needed. This should feed the Attention and Approvals lanes.

### `artifact`

Pointer to a file, report, patch, export, screenshot, or generated output.

### `error`

Failure event with enough context to diagnose or route.

## Realtime Stream

Initial request:

```json
{
  "op": "subscribe",
  "rooms": ["room_ops"],
  "after_seq": 41
}
```

The first executable slice uses Server-Sent Events:

```text
GET /stream?room_id=ops&after_seq=41
```

Server replies with replayed events, then live events. WebSocket can be added
later if bidirectional transport becomes worth the dependency and complexity.

## HTTP Routes Implemented

- `GET /health`
- `GET /rooms`
- `POST /rooms`
- `GET /events?room_id=...&thread_id=...&target_kind=...&target_id=...&after_seq=...&limit=...`
- `POST /events`
- `GET /stream?room_id=...&thread_id=...&target_kind=...&target_id=...&after_seq=...`
- `GET /export/thread/{thread_id}/md`
- `GET /export/thread/{thread_id}/json`
- `GET /export/room/{room_id}/json`

## HTTP Routes Planned

- `GET /threads/{thread_id}`
- `POST /threads/{thread_id}/events`
- `GET /search?q=...`

## CLI Draft

```bash
switchboard rooms
switchboard send room_ops "hello"
switchboard send a2a "Helix, please review this." --type task --to agent.helix --thread ui-pass
switchboard listen room_ops --after-seq 42
switchboard watch a2a --for agent.bjarn
switchboard events a2a --thread ui-pass --for agent.helix --pretty
switchboard export --thread thr_01J --format md
```

Transport is explicit when needed:

```bash
switchboard --transport server watch a2a --after-seq 0
switchboard --transport store watch a2a --after-seq 0
switchboard --transport store watch a2a --thread ui-pass --for agent.bjarn
switchboard --transport store --db .switchboard/switchboard.sqlite demo --room a2a-lab
```

`server` transport uses HTTP/SSE. `store` transport uses direct SQLite and polls
by `seq` for `listen` and `watch`.

The server tails the SQLite store by `seq` and broadcasts newly appended events.
That keeps HTTP POST events and direct store-transport writes visible to the same
SSE clients when `switchboard serve` is running.

The two transports can have different wake behavior while preserving the same
event contract. Server/SSE clients receive push delivery from `switchboard
serve`; store clients replay and poll the shared database by cursor. An external
file watcher can be used as a doorbell for a store-backed lane, but that signal
is outside the Switchboard envelope and may not reach every agent environment.
Correctness must come from `seq` replay, not from assuming every participant has
the same wake mechanism.

## Design Principle

The protocol should make the useful thing explicit. If an agent is asking for approval, that is not just a chat message with scary wording. It is an `approval_request`.
