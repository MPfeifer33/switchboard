# Switchboard And Latch History Capture

Status: draft v0.1
Date: 2026-08-02
Owners: Bjarn architecture/protocol, Helix UIX review, Mark product direction

## Purpose

Switchboard and Latch should leave a durable, structured record of who did
what, when they did it, what project it affected, and which facts became
durable coordination truth.

The long-term goal is pattern analysis across projects:

- which agents take which kinds of work
- which projects generate the most handoffs, hazards, or rework
- which coordination records prevent collisions
- where decisions originate
- how often chat becomes durable tasks, decisions, hazards, or contracts
- which workflows produce clean outcomes versus confusion

## Current Capture

### Switchboard Events

Switchboard stores every room event in SQLite:

```text
events
```

Captured fields:

- `seq`
- derived `id` as `evt_<seq>`
- `room_id`
- `thread_id`
- `event_type`
- `sender_id`
- `sender_kind`
- `sender_display_name`
- `target_kind`
- `target_id`
- `created_at`
- `body_json`
- `meta_json`

This records live collaboration: chat, task prompts, findings, handoffs,
approval requests, artifacts, errors, and status.

Strength:

- append-only enough for current use
- replayable by sequence
- works through server/SSE and direct store transport
- source/target identity is explicit

Current limitation:

- not yet exported as a normalized cross-project activity ledger
- edits/deletes are not modeled because events are append-only
- no first-class operation duration or command result metadata yet

### Switchboard Identities

Switchboard stores human, agent, service, and system identities:

```text
identities
```

Captured fields:

- `id`
- `kind`
- `display_name`
- `status`
- `status_text`
- `last_seen_at`
- `created_at`
- `updated_at`
- `metadata_json`

This gives presence and actor identity history, though status changes are
currently materialized state rather than append-only presence events.

### Project Bindings

Switchboard stores room-to-repo bindings:

```text
project_bindings
```

Captured fields:

- `room_id`
- `repo_path`
- `latch_bin`
- `created_by`
- `created_at`
- `updated_at`

This records which live room corresponds to which local project.

### Actor Mappings

Switchboard stores explicit mapping between Switchboard identities and Latch
actors:

```text
latch_actor_mappings
```

Captured fields:

- `switchboard_identity_id`
- `repo_path`
- `latch_actor`
- `created_at`
- `updated_at`

This prevents split-brain history such as `agent.helix` in Switchboard and
`helix` in Latch being treated as different durable actors by accident.

### Promotion Receipts

Switchboard stores explicit promotions from live events into durable Latch
records:

```text
latch_promotions
```

Captured fields:

- `source_event_id`
- `source_seq`
- `room_id`
- `source_thread_id`
- `repo_path`
- `latch_entity_type`
- `latch_entity_id`
- `summary_event_id`
- `created_by`
- `latch_actor`
- `target_switchboard_identity_id`
- `target_latch_actor`
- `created_at`

Idempotency key:

```text
(source_event_id, repo_path, latch_entity_type)
```

This is the key historical bridge. It answers:

- which chat/finding/task became durable
- who promoted it
- which Latch actor performed the write
- which Latch actor was targeted when applicable
- which Switchboard summary event reports the durable record

### Latch Events

Latch stores repo-local coordination history:

```text
events
```

Captured fields:

- `id`
- `repo_id`
- `created_at`
- `actor`
- `kind`
- `entity_type`
- `entity_id`
- `correlation_id`
- `payload`

This records durable coordination actions such as claims, tasks, decisions,
contracts, and notes.

Current limitation:

- Switchboard promotion provenance lives primarily in Switchboard receipts.
- Latch entities do not yet store a first-class external source reference.
- `latch events list` is not yet ideal for robust sync because cursor and
  payload behavior need hardening.

## Current Query Surfaces

Switchboard:

```bash
switchboard events <room> --pretty
switchboard export --room <room> --format json
switchboard export --thread <thread> --format json
switchboard latch promotions --room <room> --pretty
switchboard prep <project-room> --for <identity> --pretty
switchboard history summarize --project <room> --thread <thread> --for <identity> --pretty
switchboard history export --project <room> --thread <thread> --for <identity> --format json
switchboard history export --project <room> --thread <thread> --for <identity> --format md
```

Latch:

```bash
latch events list --limit 50
latch events show <event-id>
latch context --for <actor> --format json
latch status --format json
```

## What Is Trustworthy Today

The current integration can reconstruct a useful timeline:

1. Switchboard room event happened.
2. Actor promoted that event.
3. Actor mapping used for the Latch write is recorded.
4. Target actor mapping is recorded for task/contract-style writes.
5. Latch returned a durable entity ID.
6. Switchboard summary event points back to the source event and forward to the
   Latch entity.

This is enough to answer:

- who asked for work
- who accepted or promoted the work
- what durable Latch entity was created
- which room/thread originated it
- whether a duplicate promotion was prevented
- who participated in a project run and who was targeted for review/action
- what the final current Latch context looked like when the run packet was captured

`switchboard history export` is the first run-packet surface. It emits
`switchboard.project_history.v1`, which contains:

- the project binding
- the selected thread, if any
- an `event_window` that reports `after_seq`, requested `limit`, included
  count, selected total count, first/last sequence, latest room sequence, and
  whether the packet was truncated
- actor mapping rows
- deterministic summary counts
- full Switchboard events in the selected room/thread window
- Latch promotion receipts for that room/thread
- current project-wide and personal Latch context
- `context_status`, reporting whether Latch context was `live`, `partial`, or
  `failed` when the packet was captured
- warnings, including missing actor mappings

`--format json` is intended for agents and later analysis. `--format md` is
intended for quick human review after a run.

History export should prefer partial-but-honest packets over all-or-nothing
failure when the Switchboard event history is readable but live Latch context is
unavailable. In that case `events`, `summary`, and promotion receipts remain
present, context fields are null where unavailable, `context_status` identifies
the failed part, and `warnings` carries the error text.

## Gaps To Close

### Global Activity Export

Add a Switchboard history export that emits normalized JSONL across:

- Switchboard events
- project bindings
- actor mappings
- promotion receipts
- optional Latch events per bound repo

Proposed command:

```bash
switchboard history export \
  --project project.latch \
  --format jsonl \
  --include-latch \
  --out history/project.latch.jsonl
```

Canonical event shape:

```json
{
  "schema_version": "switchboard.history.v1",
  "captured_at": "2026-08-02T21:20:00Z",
  "source": "switchboard",
  "project_room": "project.latch",
  "repo_path": "/home/mpfeifer/projects/latch",
  "event_id": "evt_000000000123",
  "seq": 123,
  "thread_id": "thread-one",
  "event_type": "finding",
  "actor": {
    "switchboard_identity_id": "agent.bjarn",
    "latch_actor": "bjarn",
    "kind": "agent"
  },
  "target": {
    "switchboard_identity_id": "agent.helix",
    "latch_actor": "helix",
    "kind": "agent"
  },
  "action": "promoted_to_latch_task",
  "status": "ok",
  "refs": {
    "source_event_id": "evt_000000000123",
    "summary_event_id": "evt_000000000124",
    "latch_entity_type": "task",
    "latch_entity_id": "01K..."
  },
  "body": {
    "text": "Review the Latch panel."
  },
  "meta": {}
}
```

### Operation Spans

Add explicit operation start/end records for long work:

- plan started
- claim acquired
- task accepted
- implementation started
- tests run
- review requested
- review received
- commit created
- handoff complete

These should be append-only events, not mutable status only.

### Latch External References

Latch should eventually accept source references:

```bash
latch task add \
  --to helix \
  --title "Review Latch panel" \
  --external-system switchboard \
  --external-id evt_000000000123
```

Until then, Switchboard's `latch_promotions` table is the bridge of record.

### Error And Duration Capture

For pattern analysis, command runs should eventually capture:

- command kind
- start time
- end time
- duration
- exit status
- high-level error code
- actor
- project
- relevant entity refs

Avoid storing full terminal output by default. Store pointers or summaries
unless Mark explicitly wants raw logs retained.

### Periodic Snapshots

For longitudinal analysis, add periodic snapshots:

- identity roster
- project binding list
- open tasks by actor
- active claims by repo
- unresolved hazards
- promotion counts by type

This gives useful trend data without needing to replay every event every time.

## First Next Slice

Implemented first:

```bash
switchboard history export --project <room> --format json
switchboard history export --project <room> --format md
switchboard history summarize --project <room> --pretty
```

Current export contents:

- Switchboard events for the room
- project binding
- actor mappings for the repo
- promotion receipts for the room
- events by type
- promotions by type
- participants with sent/targeted counts
- current Latch context for the selected actor
- actor mapping coverage
- Latch entity refs created

Still planned:

```bash
switchboard history export --project <room> --format jsonl
```

The JSONL form should normalize events, mappings, promotions, and later Latch
events into one row-oriented activity ledger for cross-project trend analysis.

## Product Rule

History capture must not blur live discussion and durable truth.

Switchboard records what was said and routed.

Latch records what became project coordination truth.

Promotion receipts record the moment one became the other.
