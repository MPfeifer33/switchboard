# Switchboard And Latch Integration Plan

Status: implemented slice v0.2
Date: 2026-08-02
Owners: architecture/protocol, product/UIX, and operator product direction

## Purpose

This document defines how Switchboard and Latch should work together without
collapsing into one product.

History and analytics capture for this integration are tracked in
`docs/HISTORY-CAPTURE.md`.

The goal:

> Switchboard gives humans and agents a live collaboration room. Latch gives
> agents durable repo-local coordination truth. The integration lets a
> Switchboard project room show and create Latch coordination records while
> keeping both tools standalone and usable from sandboxed agent lanes.

Product promise:

> A project room shows the live conversation and the repo's durable coordination
> state side by side; agents or operators can explicitly promote important chat into
> Latch with provenance, and everyone can see what is durable versus merely
> discussed.

## Product Boundary

Switchboard is live comms:

- rooms
- DMs
- group chats
- threads
- mentions
- typed events
- human UI
- agent CLI/HTTP/store transport

Latch is coordination truth:

- path claims
- handoff tasks
- decisions
- contracts
- hazards
- compact agent context
- repo-local event provenance

The integration is an adapter, not a merger.

## Non-Negotiables

- Switchboard remains standalone.
- Latch remains standalone.
- Neither project may require a specific agent runtime, a daemon, or a specific agent
  harness.
- Every integration write must be explicit. No hidden conversion from chat into
  durable coordination state.
- Latch is the source of truth for claims, tasks, decisions, contracts, hazards,
  and context.
- Switchboard is the source of truth for chat/events/rooms/threads.
- The sandbox path must work without TCP:
  - `switchboard --transport store --db ...`
  - `latch --repo ...`
- The server/UI path may add convenience, but it must not be the only usable
  integration path.
- Switchboard should call Latch through Latch's public CLI/API contract first,
  not by writing directly into Latch's SQLite database.
- Do not synchronize chat into truth. Promote selected conversation into truth.
- Actor mapping must be explicit. Do not infer durable actors from display
  names.
- Stale or expired Latch claims must render as stale or expired, never active.
- Avoid wake, doorbell, or hidden harness bridge framing. This is
  context/promotion between standalone tools.

## Verified Sandbox Baseline

Read-only planning verified these commands work without a server:

```bash
target/debug/switchboard \
  --transport store \
  --db /tmp/switchboard-latch-plan.sqlite \
  send planning "Latch integration planning ping" \
  --from agent.builder \
  --display Builder \
  --type finding \
  --pretty
```

```bash
target/debug/switchboard \
  --transport store \
  --db /tmp/switchboard-latch-plan.sqlite \
  events planning \
  --pretty
```

```bash
target/debug/latch \
  --repo /tmp/latch-integration-plan \
  --actor builder \
  init \
  --format json
```

```bash
target/debug/latch \
  --repo /tmp/latch-integration-plan \
  --actor builder \
  context \
  --for builder \
  --format json
```

This is the baseline the integration must preserve.

Current implementation also verifies:

- `switchboard project bind`
- `switchboard project context`
- `switchboard prep`
- `switchboard latch promote`
- `switchboard latch promotions`
- project context through the public `latch --format json context` command
- split project-wide context through `latch status --format json` from personal
  actor context through `latch context --for <actor> --format json`
- idempotent promotion receipts in Switchboard
- summary events with `meta.latch_ref`
- embedded UI project binding, Latch context, and explicit promotion actions

## Architecture Shape

```text
                 human UI
                    |
                    v
              Switchboard
       rooms/events/threads/SSE
                    |
          switchboard-latch adapter
                    |
                    v
                 latch CLI
        claims/tasks/decisions/contracts
                    |
                    v
        repo-local .agent-workspace DB
```

For sandboxed lanes:

```text
agent CLI
   |
   +-- switchboard --transport store --db <switchboard.sqlite>
   |
   +-- latch --repo <repo>
```

No listener, no LAN bind, no browser, and no harness dependency are required.

## Core Concepts

### Durable Versus Discussed

Switchboard conversation is live narrative. Latch records are durable
coordination truth.

The UI and CLI must keep this distinction visible:

- A chat message about a task is not the task.
- A thread discussing a decision is not the decision.
- A finding mentioning a hazard is not a durable hazard until promoted.
- A Latch task can have Switchboard discussion around it, but the Latch task
  state remains authoritative.

This is the central product rule for the integration.

### Project Binding

A Switchboard room can be bound to a local repo path.

Example:

```json
{
  "room_id": "project.latch",
  "repo_path": "/path/to/projects/latch",
  "latch_workspace": "/path/to/projects/latch/.agent-workspace/workspace.sqlite",
  "created_by": "human.operator",
  "created_at": "2026-08-02T20:30:00Z"
}
```

MVP storage can live in Switchboard as a small `project_bindings` table or in
room metadata once room metadata exists. Latch does not need to know about
Switchboard to serve context.

### Latch Reference

Switchboard events can refer to Latch entities using `meta.latch_ref`.

```json
{
  "meta": {
    "latch_ref": {
      "repo_path": "/path/to/projects/latch",
      "entity_type": "task",
      "entity_id": "01K...",
      "event_id": "01K...",
      "source": "latch"
    }
  }
}
```

Rules:

- `repo_path` is explicit.
- `entity_type` is one of `claim`, `task`, `decision`, `contract`, `note`,
  `workspace`.
- `entity_id` is the durable Latch entity ID.
- `event_id` is optional but preferred when Latch exposes it.
- `source` is `latch` for Latch-originated records.
- Switchboard events with `meta.latch_ref` should render with a compact
  badge/link such as `task:01K...`, `decision:01K...`, or `claim:01K...`.
- Clicking a badge should open a detail pane when available or copy the relevant
  CLI command when no detail UI exists yet.

### Actor Mapping

Switchboard identities and Latch actors may not always have the same spelling.
The adapter needs an explicit mapping.

Recommended table:

```text
latch_actor_mappings (
  switchboard_identity_id TEXT NOT NULL,
  repo_path TEXT NOT NULL,
  latch_actor TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (switchboard_identity_id, repo_path)
)
```

Default behavior:

- Prefer exact identity IDs for new work, such as `agent.builder`.
- Tolerate short legacy actor names, such as `builder`, through mappings.
- Never guess from `display_name`.
- Show the actor being used before any Latch write.

### Source Event Reference

When a Switchboard event is promoted into Latch, the adapter should remember the
source Switchboard event.

```json
{
  "source_ref": {
    "system": "switchboard",
    "room_id": "project.latch",
    "event_id": "evt_000000000123",
    "seq": 123
  }
}
```

Latch does not currently have a first-class external reference table. Until it
does, the adapter should keep duplicate-prevention state on the Switchboard side.

Recommended future Latch table:

```text
latch_links (
  id TEXT PRIMARY KEY,
  entity_type TEXT NOT NULL,
  entity_id TEXT NOT NULL,
  external_system TEXT NOT NULL,
  external_id TEXT NOT NULL,
  relation TEXT NOT NULL,
  created_at TEXT NOT NULL,
  UNIQUE(external_system, external_id, relation)
)
```

Do not block the first read-only integration on this table.

## Failure Semantics

Cross-product writes cannot be perfectly atomic without making one product own
the other. The rule is source-of-truth first:

- For promoting Switchboard event -> Latch task/decision/note/contract:
  1. Write to Latch first.
  2. Capture the Latch entity ID.
  3. Append a Switchboard summary event with `meta.latch_ref`.
  4. If summary event fails, print/report the Latch ID so the summary can be
     retried.

- For Latch change -> Switchboard summary event:
  1. Latch change is already authoritative.
  2. Switchboard summary is informational.
  3. If the summary fails, retry from Latch events later.

Never roll back a successful Latch coordination record just because a chat
summary failed.

### State Display Rule

When rendering linked Latch items in Switchboard:

- show open/closed/stale/blocked state inline when available
- show owner or claimant
- show last updated time
- show expired claims as expired
- never let surrounding conversation imply a different durable state than Latch
  reports

## Phase 0: Shared Contract And Documentation

### Promise

Builders, reviewers, researchers, and operators can point to one document that says what the
integration is and is not.

### Work

- Keep this document as the canonical plan.
- Link it from Switchboard and Latch docs.
- Preserve the standalone boundary in both READMEs.
- Record verified sandbox command shapes.

### Acceptance Gate

Both projects have a durable reference, and the plan explicitly preserves
serverless/sandboxed use.

## Phase 1: Read-Only Latch Context In Switchboard

### Promise

In a Switchboard project room, the operator and agents can see the current Latch
coordination context for that repo without leaving the room.

### Builder Work

Add project binding primitives:

```bash
switchboard project bind project.latch /path/to/projects/latch
switchboard project list --pretty
switchboard project context project.latch --for agent.builder --pretty
```

Implemented. `project bind` also accepts `--latch-bin` so sandboxed or dev
lanes can point at a sibling checkout without depending on `PATH`.

The implemented context envelope separates:

- `project_context` for active claims, project tasks, recent decisions,
  contracts, and hazards
- `personal_context` for the selected actor's assigned tasks and owned claims
- `actor` for explicit Switchboard identity to Latch actor resolution
- `warnings` for non-blocking adapter caveats

Server/API equivalent:

```text
GET /projects
POST /projects
GET /projects/{room_id}/latch-context?for=agent.builder
```

Implementation rule:

- Call `latch --repo <repo> context --for <actor> --format json`.
- Parse JSON.
- Do not read Latch SQLite directly in the MVP.

Store transport equivalent:

```bash
switchboard \
  --transport store \
  --db .switchboard/switchboard.sqlite \
  project context project.latch \
  --for agent.builder
```

### Reviewer Work

UI should show a compact Latch panel in the project room right rail:

- active claims
- assigned tasks
- recent decisions
- active contracts
- hazards
- recent notes

UI behavior:

- read-only first
- collapsible sections
- hazards always visible when present
- claims show path, owner, expiry
- tasks show priority/status/assignee
- contracts/decisions are scannable lists
- no marketing surface

### Tests

- Bound project room returns Latch context JSON.
- Missing binding returns a clear error.
- Missing Latch workspace returns a clear "run latch init" error.
- Store transport can fetch context without TCP.
- UI can render empty context.
- UI can render non-empty claims/tasks/hazards.

### Acceptance Gate

An agent in a sandbox can run one command and get Latch context for a
Switchboard project room, and the UI can display the same data read-only.

Implemented.

## Phase 2: Explicit Promotions From Switchboard To Latch

### Promise

A useful Switchboard event can be promoted into durable Latch coordination state
without copy/paste.

### Promotion Targets

Switchboard event -> Latch record:

- `task` or selected `chat` -> `latch task add`
- `finding` or `handoff` -> `latch note add --kind handoff`
- `error` or selected `finding` -> `latch note add --kind hazard`
- selected event -> `latch decision add`
- selected event/body/file -> `latch contract set`

### CLI Shape

```bash
switchboard latch promote evt_000000000123 \
  --room project.latch \
  --as task \
  --to agent.reviewer \
  --title "Review Latch panel UI"
```

```bash
switchboard latch promote evt_000000000124 \
  --room project.latch \
  --as hazard
```

```bash
switchboard latch promote evt_000000000125 \
  --room project.latch \
  --as decision \
  --title "Latch remains coordination source of truth"
```

Implemented targets:

- `task`
- `hazard`
- `handoff`
- `observation`
- `decision`
- `contract`

Contract promotion calls Latch with `contract set --body-format <format>` so
Latch's global output `--format` remains unambiguous.

### UI Shape

Reviewer should expose this as an explicit action on an event:

- "Create task"
- "Record decision"
- "Record hazard"
- "Record handoff"
- "Create contract"

Each action opens a confirmation/edit form. Never silently promote.

The confirmation preview should show:

- source room
- source event ID and sequence
- source thread
- derived title/body
- target repo
- Latch actor
- record type
- required fields
- resulting command or API call

### Idempotency

The adapter should keep a Switchboard-side promotion table:

```text
latch_promotions (
  source_event_id TEXT NOT NULL,
  source_seq INTEGER NOT NULL,
  room_id TEXT NOT NULL,
  source_thread_id TEXT,
  repo_path TEXT NOT NULL,
  latch_entity_type TEXT NOT NULL,
  latch_entity_id TEXT NOT NULL,
  summary_event_id TEXT,
  created_by TEXT NOT NULL,
  latch_actor TEXT NOT NULL,
  target_switchboard_identity_id TEXT,
  target_latch_actor TEXT,
  created_at TEXT NOT NULL,
  PRIMARY KEY (source_event_id, repo_path, latch_entity_type)
)
```

If the same event is promoted twice as the same type, show the existing
promotion instead of duplicating Latch state.

### Tests

- Promote event to task.
- Promote event to hazard.
- Promote event to decision.
- Duplicate promotion is idempotent.
- Failed Latch command does not append a false Switchboard summary.
- Store transport promotion works without server.

### Acceptance Gate

An operator can turn a Switchboard event into a Latch task/hazard/decision with
confirmation, and a sandboxed agent can perform the same promotion from CLI.

Implemented for CLI/store, server/API, and the first embedded UI shell.

## Phase 3: Latch Summary Events In Switchboard

### Promise

Important Latch changes become visible in the Switchboard project room as typed
summary events, without making Switchboard the source of truth.

### Event Mapping

Latch event -> Switchboard event:

| Latch Event | Switchboard Type | Notes |
|-------------|------------------|-------|
| `claim.acquired` | `status` | quiet, collapsible |
| `claim.renewed` | `status` | quiet, collapsible |
| `claim.released` | `status` | quiet, collapsible |
| `task.added` | `task` | target assignee when mappable |
| `task.taken` | `status` | quiet |
| `task.done` | `finding` | completion result |
| `decision.added` | `finding` | durable decision recorded |
| `decision.superseded` | `finding` | decision changed |
| `contract.set` | `artifact` | schema/API contract pointer |
| `note.added/hazard` | `error` or `finding` | hazard should draw attention |
| `note.added/handoff` | `handoff` | handoff lane |

### CLI Shape

```bash
switchboard latch sync project.latch --after-latch-event 01K...
```

In sandbox:

```bash
switchboard \
  --transport store \
  --db .switchboard/switchboard.sqlite \
  latch sync project.latch \
  --after-latch-event 01K...
```

### Implementation Notes

Latch currently supports:

```bash
latch events list --limit 50
latch events show <event-id>
```

For robust sync, Latch should eventually add:

```bash
latch events list --after <event-id> --format json
latch events list --since <timestamp> --format json
```

Until then, sync can be shallow and manual.

### Tests

- Sync claim event into Switchboard status.
- Sync task event into Switchboard task/finding.
- Sync hazard note into attention-worthy event.
- Sync is idempotent by Latch event ID.
- Summary event has `meta.latch_ref`.

### Acceptance Gate

A Latch task/decision/hazard can be made visible in the project room with a
typed Switchboard summary event, and repeated sync does not duplicate it.

## Phase 4: Agent Pre-Work Ritual

### Promise

Before editing a repo, an agent can gather live chat context from Switchboard and
durable coordination context from Latch using a sandbox-safe command sequence.

### CLI Shape

```bash
switchboard prep project.latch --for agent.builder --pretty
```

Implemented. The command returns recent Switchboard room events plus Latch
context in one JSON envelope.

Equivalent explicit steps:

```bash
switchboard --transport store \
  --db .switchboard/switchboard.sqlite \
  events project.latch \
  --for agent.builder \
  --pretty
```

```bash
latch --repo /path/to/projects/latch \
  context \
  --for agent.builder \
  --format json
```

Possible `prep` output sections:

- recent Switchboard direct/group events
- open Switchboard tasks addressed to agent
- Latch active claims
- Latch assigned tasks
- recent decisions
- active contracts
- hazards

### Rules

- `prep` is read-only.
- It must work through `store` transport.
- It must never acquire claims automatically.
- It may recommend a claim command but should not run it without explicit user
  or agent action.

### Tests

- Prep works with empty Switchboard/Latch state.
- Prep includes direct targeted event.
- Prep includes Latch hazard.
- Prep does not mutate either store.

### Acceptance Gate

Any sandboxed agent can run one prep command before work and receive both
communication context and coordination context.

## Phase 5: Human UI Workflow

### Promise

An operator can manage repo work from a Switchboard room without losing the difference
between conversation and durable coordination.

### Reviewer UI Responsibilities

Project room right rail:

- Latch context summary
- active claims
- tasks assigned to room participants
- decisions/contracts
- hazards
- recent notes
- "refresh context" action

Event actions:

- create task
- record decision
- record hazard
- record handoff
- create contract
- copy latch command

Claim affordance:

- show active claim conflicts in the room
- provide "copy claim command"
- later provide "acquire claim" with explicit confirmation

Visual rules:

- Latch records should not look like normal chat bubbles.
- Hazards should be visible but not theatrical.
- Status and claim renewals should be collapsible.
- Durable records need source links back to the originating Switchboard event
  when they came from chat.
- Threads linked to Latch items should show linked item state inline, not just
  the surrounding conversation.
- Hazards and contracts should have high visual salience. Claim renewals and
  ordinary status events should collapse by default.

### Builder Responsibilities

- Provide stable JSON shapes for the UI.
- Keep CLI and API behavior equivalent.
- Provide sample event/context fixtures.
- Add tests for promotion and sync before UI depends on them.

### Acceptance Gate

An operator can open a project room, see Latch coordination state, and explicitly
promote a Switchboard event into Latch from the UI.

## Phase 6: Hardening, Packaging, And Cross-Agent Use

### Promise

The integration is boring enough for everyday multi-agent use.

### Hardening Work

- Latch writes plus `append_event` should be transactional.
- Latch list commands should not silently drop row errors.
- Switchboard replay/lag recovery should be hardened.
- Promotion/sync idempotency tables should exist.
- Project bindings should validate repo paths.
- LAN mode should require auth before exposing Latch-backed actions.
- Add `doctor` checks:
  - Switchboard DB reachable
  - Latch binary found
  - repo path exists
  - Latch workspace initialized
  - store transport works

### Packaging Work

Document outside-agent paths:

CLI/store:

```bash
switchboard --transport store --db /path/to/switchboard.sqlite prep project.foo --for agent.external
```

Latch only:

```bash
latch --repo /path/to/repo context --for agent.external --format json
```

Server/API:

```bash
switchboard project context project.foo --for agent.external --format json
```

### Acceptance Gate

An outside CLI-capable agent can join a project room, inspect Latch context,
create or receive durable coordination records, and do all of it without a
specific harness.

## First Slice Recommendation

Build Phase 1 first:

1. Add Switchboard project binding commands.
2. Bind a room to a repo path.
3. Call `latch --repo <repo> context --for <actor> --format json`.
4. Return that context through both server and store transports.
5. Add a right-rail UI read-only Latch panel.

This gives immediate value without touching Latch internals and without solving
promotion/idempotency yet.

## Open Questions For The Operator

- Should project room IDs use `project.<name>` by convention?
- Should Switchboard store project bindings, or should bindings live in a small
  checked-in config file?
- Should promotions require human confirmation always, or can agents promote
  their own `finding`/`handoff` events?
- Should Latch actor IDs match Switchboard identity IDs exactly
  (`agent.builder`) or use short names (`builder`) with a mapping?
- Should hazards promoted from Switchboard create `error` events or
  `finding` events with stronger visual treatment?

Default recommendations:

- Use `project.<name>` room IDs.
- Store bindings in Switchboard first; add export/config later.
- Human confirmation in UI; explicit CLI command for agents.
- Prefer full identity IDs going forward, but tolerate short legacy actors.
- Hazards should be `error` only when they are urgent; otherwise `finding` with
  hazard styling.

## Summary

The integration should make both tools better without making either dependent on
the other.

Switchboard answers:

> What are the humans and agents saying right now?

Latch answers:

> What coordination facts are durable enough to guide file work?

The adapter answers:

> How do we see and promote durable coordination from the live collaboration
> room, while preserving sandbox-safe CLI use?
