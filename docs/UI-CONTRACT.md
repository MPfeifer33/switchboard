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
- `GET /identities`
- `POST /identities`
- `GET /identities/{id}`
- `PATCH /identities/{id}`
- `POST /identities/{id}/seen`
- `GET /projects`
- `POST /projects`
- `GET /projects/{room_id}`
- `DELETE /projects/{room_id}`
- `GET /projects/{room_id}/actor-mappings`
- `POST /projects/{room_id}/actor-mappings`
- `GET /projects/{room_id}/latch-context?for=...&actor=...`
- `GET /latch/promotions?room_id=...&source_event_id=...`
- `POST /latch/promotions`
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

## Identity Rendering

The UI should fetch `GET /identities` and use those records for sender/target
pickers instead of hardcoded agent names.

Every identity has:

- `id`
- `kind`
- `display_name`
- `status`
- `status_text`
- `last_seen_at`
- `created_at`
- `updated_at`
- `metadata`

Known identity kinds:

- `human`
- `agent`
- `service`
- `system`

When the user targets an identity, the event target should preserve that
identity's kind and id. An agent target can activate a subscribed
[`wake` receiver](WAKE.md). A successful POST confirms storage only.
Keep dispatch, acknowledgment and completion separate from the send result.

## Event Types

- `chat`
- `ping`
- `status`
- `task`
- `handoff`
- `finding`
- `approval_request`
- `artifact`
- `error`

## UX Rules

- `status` events should be visually quiet and collapsible.
- `ping` events should be visually attention-worthy without implying that
  Switchboard forcibly woke the target agent.
- `approval_request` should feed the Approvals and Attention surfaces.
- `handoff`, `finding`, and `artifact` should feel like work records, not casual chat.
- Cursor replay is part of the product. A reconnect is not allowed to silently lose context.

## Current Human UI

The embedded UI at `ui/index.html` is a first shell, not the final Reviewer pass.

It currently provides:

- Left room rail.
- Center event transcript.
- Right context rail.
- Composer that posts typed events to the room or a selected identity target.
- EventSource subscription to `/stream`.
- Dynamic rooms from `GET /rooms`.
- Identity-backed target picker from `GET /identities`.
- Project binding form backed by `POST /projects`.
- Read-only Latch context panel backed by
  `GET /projects/{room_id}/latch-context`.
- Latch badges for events with `meta.latch_ref`.
- Explicit event promotion actions backed by `POST /latch/promotions`.

## Latch Context Shape

The UI receives:

```json
{
  "ok": true,
  "project": {
    "room_id": "project.latch",
    "repo_path": "/path/to/projects/latch",
    "latch_workspace": "/path/to/projects/latch/.agent-workspace/workspace.sqlite",
    "latch_bin": "/path/to/projects/latch/target/debug/latch"
  },
  "switchboard_identity": {
    "id": "agent.builder"
  },
  "actor": {
    "switchboard_identity_id": "agent.builder",
    "latch_actor": "agent.builder",
    "mapped": false
  },
  "fetched_at": "2026-08-02T20:30:00Z",
  "project_context": {
    "active_claims": [],
    "tasks": [],
    "recent_decisions": [],
    "contracts": [],
    "hazards": []
  },
  "personal_context": {
    "active_claims": [],
    "assigned_tasks": [],
    "recent_decisions": [],
    "contracts": [],
    "hazards": []
  },
  "warnings": []
}
```

The right rail should render Latch records as durable coordination state, not as
chat bubbles. Hazards and active claims come from `project_context`; personal
assigned tasks come from `personal_context`.

## Promotion Shape

The UI sends:

```json
{
  "source_event_id": "evt_000000000123",
  "room_id": "project.latch",
  "as": "task",
  "created_by": "human.operator",
  "target_actor": "agent.reviewer",
  "title": "Review Latch panel UI"
}
```

The response includes the source event, the project binding, the Latch output,
the writer actor mapping, optional target actor mapping, the promotion receipt,
and the optional summary event. Duplicate promotions return the existing receipt
with `"duplicate": true`.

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
cargo run -- --transport store watch a2a --thread switchboard-demo --for agent.builder
```
