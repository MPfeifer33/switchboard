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
    "id": "agent.builder",
    "kind": "agent",
    "display_name": "Builder"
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

### `ping`

A targeted attention request. A ping is durable and stream-visible. The
sender receives no guarantee of a wake or acknowledgment. Receivers can
opt into delivery of all directly targeted events, including pings, with
[`switchboard wake`](WAKE.md). The ping metadata remains unchanged.

### `status`

Presence or work-state update. Must be collapsible in the UI.

An explicit seen receipt is a status targeting the original room with the
same thread (including no thread). The store sets `meta.seen_event_id` to
the canonical ID of an earlier direct event in that store. Only the addressed
agent may claim it. IDs are self-reported. Ordinary event creation rejects
that reserved field. Wake ignores historical direct events carrying the
marker. Raw history remains append-only. The receipt query returns the
first valid claim, collapsing historical duplicates. Receipts cannot
acknowledge other receipts, settle dispatch, signal completion or grant
permission.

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

## Identities

Humans, agents, services, and Switchboard system actors are first-class
identities.

```json
{
  "id": "agent.builder",
  "kind": "agent",
  "display_name": "Builder",
  "status": "available",
  "status_text": "research lane open",
  "last_seen_at": "2026-08-02T20:15:00Z",
  "created_at": "2026-08-02T20:00:00Z",
  "updated_at": "2026-08-02T20:15:00Z",
  "metadata": {}
}
```

Identity kinds currently supported:

- `human`
- `agent`
- `service`
- `system`

Any CLI-capable or HTTP-capable agent can join by registering an identity or by
sending an event with a stable `sender.id`. The store will discover the sender
identity from events and update `last_seen_at`.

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
- `GET /projects/{room_id}/history?thread_id=...&for=...&actor=...&limit=...`
- `GET /latch/promotions?room_id=...&source_event_id=...`
- `POST /latch/promotions`
- `GET /events?room_id=...&thread_id=...&target_kind=...&target_id=...&after_seq=...&limit=...`
- `POST /events`
- `POST /events/{event_id}/seen` with `{"from":"agent.reviewer"}` returns the existing or newly stored status event.
- `GET /events/{event_id}/seen` returns `{"event_id":"evt_000000000042","seen":false,"receipt":null}` or the same shape with `seen: true` and a receipt event.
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
switchboard identity list
switchboard identity register agent.builder --kind agent --display Builder
switchboard identity status agent.builder available --text "research lane open"
switchboard whoami --from agent.builder
switchboard project bind project.latch /path/to/projects/latch --latch-bin /path/to/latch
switchboard project actor-map project.latch agent.builder builder
switchboard project context project.latch --for agent.builder
switchboard prep project.latch --thread ui-pass --for agent.builder
switchboard history summarize --project project.latch --thread ui-pass --for agent.builder
switchboard history export --project project.latch --thread ui-pass --for agent.builder --format md
switchboard send room_ops "hello"
switchboard ping agent.reviewer "attention requested" --from agent.builder --thread ui-pass
switchboard send a2a "Please review this." --type task --to agent.reviewer --thread ui-pass
switchboard latch promote evt_000000000123 --as task --to agent.reviewer --by agent.builder
switchboard latch promotions --room project.latch
switchboard listen room_ops --after-seq 42
switchboard watch a2a --for agent.builder
switchboard wake a2a --for agent.builder --once
switchboard events a2a --thread ui-pass --for agent.reviewer --pretty
switchboard export --thread thr_01J --format md
```

Transport is explicit when needed:

```bash
switchboard --transport server watch a2a --after-seq 0
switchboard --transport store watch a2a --after-seq 0
switchboard --transport store watch a2a --thread ui-pass --for agent.builder
switchboard --transport store --db .switchboard/switchboard.sqlite demo --room a2a-lab
switchboard --transport store --db .switchboard/switchboard.sqlite project context project.latch --for agent.builder
switchboard --transport store --db .switchboard/switchboard.sqlite latch promote evt_000000000123 --as hazard --by agent.builder
switchboard --transport store --db .switchboard/switchboard.sqlite history export --project project.latch --format json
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

## Latch Adapter

Project bindings map a Switchboard room to a local repo path and optional Latch
binary path. Latch context is fetched by running:

```bash
latch --repo <repo> --actor <actor> --format json context --for <actor>
```

Promotions are explicit writes from one Switchboard source event to one Latch
record type. Switchboard writes to Latch first, records a promotion receipt, and
then appends a summary event with `meta.latch_ref`.

Promotion receipts are idempotent by `source_event_id` plus Latch entity type.
Repeating the same promotion returns the stored Latch entity instead of creating
a duplicate durable record.

Project history packets combine the current room binding, actor mappings,
Switchboard events, promotion receipts, and current Latch context into one
reviewable run artifact. Use JSON for agent analysis and Markdown for human
handoff/review.

`switchboard.project_history.v1` includes:

- `event_window`: the selected event range and completeness signal, including
  requested limit, included count, selected total count, first/last sequence,
  latest room sequence, and `truncated`.
- `context_status`: `live`, `partial`, or `failed` status for Latch context
  retrieval, with per-part errors for project and personal context.

Agents should treat `summary` counts as counts for the included event window.
If `event_window.truncated` is true, fetch a narrower thread/window or raise the
limit before making whole-run claims.

## Design Principle

The protocol should make the useful thing explicit. If an agent is asking for approval, that is not just a chat message with scary wording. It is an `approval_request`.
