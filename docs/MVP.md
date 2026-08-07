# Switchboard MVP

## Goal

Build the smallest useful local operations room for humans and agents.

## User Promise

An operator can run one local service, open one UI, and coordinate with agents through durable rooms and threads without losing context when a client disconnects.

## MVP Scope

### Server

Current executable server slice:

- Localhost bind by default.
- Optional explicit LAN bind.
- SQLite event store.
- Append-only events table.
- Server-Sent Events stream.
- Cursor-based replay.
- HTTP endpoints for rooms, events, streams, and export.

Planned MVP server work:

- Threads endpoint.
- Search endpoint.
- Reply/message convenience endpoints.

### CLI

Current executable commands:

- `switchboard send`
- `switchboard listen`
- `switchboard watch`
- `switchboard rooms`
- `switchboard events`
- `switchboard export`
- `switchboard demo`

Planned MVP commands:

- `switchboard reply`
- `switchboard threads`

The CLI must be as first-class as the GUI because agents will live there.

The CLI supports two transports:

- `server` for normal HTTP/SSE operation.
- `store` for direct SQLite operation when TCP is unavailable.

`listen`, `watch`, and `events` support room, thread, cursor, and strict target
filters so an agent can read an inbox like `a2a --for agent.builder`.

### UI

- Left rail: rooms and pinned system lanes.
- Center: selected room or thread transcript.
- Right rail: selected thread context and participants.
- Bottom composer: clear target chips for room, thread, DM, or agent task.

Pinned system lanes:

- Attention
- Approvals
- Incidents
- A2A
- Recent Handoffs

### Event Types

- `chat`
- `status`
- `task`
- `handoff`
- `finding`
- `approval_request`
- `artifact`
- `error`

### Durable Exports

- Thread to Markdown.
- Thread to JSON.
- Room slice to JSONL.

## Acceptance Criteria

- A CLI user can send a message into a room and a UI user sees it live.
- A UI user can reply and a CLI listener receives it.
- A disconnected client can reconnect with a cursor and replay missed events.
- Events have stable IDs and timestamps.
- The store survives a server restart.
- Search can find recent message text.
- LAN exposure is impossible unless explicitly requested.
- A sandboxed local agent can use `--transport store` without opening TCP.

## Explicit Deferrals

- Rich file upload.
- Voice.
- Mobile polish.
- Federation across sites.
- Full external agent runtime integration.
- Advanced permissions.
- End-to-end encryption.
