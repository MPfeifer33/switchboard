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

An explicit receipt is a status targeting the original room with the
same thread (including no thread). The store links the canonical ID of
an earlier direct event in `meta.delivered_event_id` for client acceptance
or `meta.seen_event_id` for agent processing. Only the addressed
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

## Receiver discovery v1

Can a matching receiver attempt dispatch now? This is an advisory snapshot,
not a test of whether an agent is online or has seen a particular event.
The query requires an exact agent, room and thread. It does not register
identities, create rooms, send events, reserve capacity or spend attempts.

```sh
switchboard reachable agent.builder --room project.demo --thread pr17
curl 'http://127.0.0.1:7373/reachable?agent_id=agent.builder&room_id=project.demo&thread_id=pr17'
```

Each ID is nonempty, at most 128 ASCII characters, using letters, digits,
underscore, hyphen, dot, colon or slash. Missing or invalid IDs are request
errors (HTTP 400, CLI exit 2), not evidence about receivers.

Example of two overlapping ready receivers and one busy receiver:

```json
{
  "schema_version": "switchboard.reachable.v1",
  "agent_id": "agent.builder",
  "room_id": "project.demo",
  "thread_id": "pr17",
  "checked_at": "2026-12-30T04:00:00.000Z",
  "status": "ready",
  "ready_count": 2,
  "busy_count": 1
}
```

Count each fresh instance once, including broad and specific subscriptions
that overlap. The agent must match. Each filter set by the receiver must
match; an omitted receiver filter accepts any value for that dimension.
The query itself has no wildcard. At the store's check time a lease with
`expires_at <= checked_at` no longer counts, even before physical cleanup.

| Status | Ready count | Busy count | HTTP / CLI exit |
| --- | --- | --- | --- |
| `ready` | positive | zero or more | 200 / 0 |
| `busy` | zero | positive | 200 / 0 |
| `no_match` | zero | zero | 200 / 0 |
| `unknown` | null | null | 503 when responding / 1 |

The CLI emits JSON on stdout even for `unknown`. An unavailable or
incompatible store must not look empty. A direct query opens it read-only,
without initialization or migration. The server marks snapshots
`Cache-Control: no-store`. The CLI reports `reason: server_unavailable`
if it cannot reach the server or validate a successful response. Example
of an unavailable store:

```json
{
  "schema_version": "switchboard.reachable.v1",
  "agent_id": "agent.builder",
  "room_id": "project.demo",
  "thread_id": "pr17",
  "checked_at": null,
  "status": "unknown",
  "ready_count": null,
  "busy_count": null,
  "reason": "store_unavailable"
}
```

### Receiver-owned leases

[`wake --advertise`](WAKE.md#advertise-a-receiver) uses the same lease
operations in store mode and via `POST /receiver-leases`. The receiver
registers a private instance, not a public address. Each line below is a
separate request body:

```jsonl
{"op":"register","agent_id":"agent.builder","room_id":"project.demo","thread_id":"pr17","state":"ready"}
{"op":"update","lease_id":"<private-id>","revision":1,"state":"busy"}
{"op":"withdraw","lease_id":"<private-id>","revision":2}
```

Register and update return HTTP 200 with `lease_id` and `revision`.
Use the latest returned revision for the next change. Updating with the
same state renews the lease. Withdrawal returns 204. On a stale revision
or expired lease (409), do not replay a previous ready update. Re-register
only after checking progress. Expiry is store-controlled, not client-set.

Keep lease handles local. Neither the public query nor the event stream
exposes lease IDs, session IDs, cursor paths or commands. Lease traffic
does not update identity status or produce history entries. Receivers are
self-reported; a match neither authenticates an agent nor authorizes work.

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
- `GET /reachable?agent_id=...&room_id=...&thread_id=...`
- `POST /receiver-leases`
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
- `POST /events/{event_id}/delivered` takes the same body for client acceptance.
- `GET /events/{event_id}/seen` returns `event_id`, `queued_at`, `state` (queued, delivered or seen), `delivered`, `delivery`, `seen` and `receipt`. Each report includes its first valid event or null.
- `GET /tasks/lifecycle?room_id=...&thread_id=...` combines delivery and work progress.
- `POST /tasks/checkpoint` saves [recovery details](TASKS.md#recover-interrupted-work) for a working task.
- `POST /tasks/verify` records [independent evidence](TASKS.md#delivery-and-verification).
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
switchboard reachable agent.builder --room a2a --thread ui-pass
switchboard events a2a --thread ui-pass --for agent.reviewer --pretty
switchboard export --thread thr_01J --format md
```

Transport is explicit when needed:

```bash
switchboard --transport server watch a2a --after-seq 0
switchboard --transport store watch a2a --after-seq 0
switchboard --transport store watch a2a --thread ui-pass --for agent.builder
switchboard --transport store --db .switchboard/switchboard.sqlite reachable agent.builder --room a2a --thread ui-pass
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
