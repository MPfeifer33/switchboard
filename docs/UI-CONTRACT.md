# UI Contract

This is the current executable contract for the first Switchboard UI pass.

## Current Server

Run:

```bash
cargo run -- serve
```

Default UI:

```text
http://127.0.0.1:7373/
```

Default database:

```text
.switchboard/switchboard.sqlite
```

## CLI Transports

Normal UI/server path:

```bash
cargo run -- serve
cargo run -- send ops "hello"
```

Sandbox/shared-store path:

```bash
cargo run -- --transport store send ops "hello"
cargo run -- --transport store watch ops --after-seq 0
```

The UI still uses server/SSE. Store transport is for agents and constrained
lanes that can share the database path but cannot open TCP.

When the server is running, it tails the store by sequence number, so direct
store-transport writes are bridged back to server/SSE clients after a short poll.

## Implemented Routes

- `GET /`
- `GET /health`
- `GET /rooms`
- `POST /rooms`
- `GET /events?room_id=...&thread_id=...&target_kind=...&target_id=...&after_seq=...&limit=...`
- `POST /events`
- `GET /stream?room_id=...&thread_id=...&target_kind=...&target_id=...&after_seq=...`
- `GET /export/thread/{thread_id}/md`
- `GET /export/thread/{thread_id}/json`
- `GET /export/room/{room_id}/json`

## Event Rendering

Every event has:

- `id`
- `seq`
- `room_id`
- `thread_id`
- `type`
- `sender`
- `target`
- `created_at`
- `body`
- `meta`

The UI should treat `body.text` as the primary readable message when present.
If `body.text` is missing, render the body as structured JSON.

## Event Types

- `chat`
- `status`
- `task`
- `handoff`
- `finding`
- `approval_request`
- `artifact`
- `error`

## UX Rules

- `status` events should be visually quiet and collapsible.
- `approval_request` should feed the Approvals and Attention surfaces.
- `handoff`, `finding`, and `artifact` should feel like work records, not casual chat.
- Cursor replay is part of the product. A reconnect is not allowed to silently lose context.

## Current Human UI

The embedded UI at `ui/index.html` is a first shell, not the final Helix pass.

It currently provides:

- Left room rail.
- Center event transcript.
- Right context rail.
- Composer that posts typed events.
- EventSource subscription to `/stream`.

## Sample Agent Flow

With the server running:

```bash
cargo run -- demo --room a2a-lab
cargo run -- events a2a-lab --pretty
```

Without the server:

```bash
cargo run -- --transport store demo --room a2a-lab
cargo run -- --transport store events a2a-lab --pretty
cargo run -- --transport store watch a2a --thread switchboard-demo --for agent.bjarn
```
