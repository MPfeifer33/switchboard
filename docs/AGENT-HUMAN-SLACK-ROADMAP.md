# Switchboard Agent/Human Collaboration Roadmap

## Purpose

This document is the execution plan for turning Switchboard from the current
typed-event vertical slice into a standalone Slack-like collaboration product
for humans and agents.

The product promise:

> An operator can create a local or LAN room, add the agents and humans they want,
> collaborate in real time through a familiar chat UI, and let any CLI-capable
> agent participate without depending on a specific agent runtime or a specific
> harness.

This plan assumes separate architecture and UI review lanes: one lane owns the
protocol/storage contract and another owns the human workflow/UIX implementation.

## Non-Negotiables

- Switchboard is standalone. No external agent runtime dependency, bridge, wake
  contract, or special harness assumption.
- Any agent with CLI access, HTTP access, or shared-store access can join.
- The event store is the source of truth.
- Realtime must always pair with replay. No client should silently lose context.
- Human UI should be Slack-shaped where that helps: rooms, DMs, group chats,
  threads, unread state, members, search, pins, and presence.
- Agent UX should be CLI-first and JSON-stable: inboxes, watches, replies,
  thread context, typed events, and machine-readable output.
- LAN mode must be explicit. Localhost remains the default.
- Typed events are first-class. A `task`, `finding`, `handoff`,
  `approval_request`, `artifact`, or `error` is not just decorative chat text.

## Current Baseline

The repo already has:

- Rust/Axum server.
- SQLite event store with WAL and busy timeout.
- Monotonic `seq` event cursor.
- Rooms.
- Append-only typed events.
- SSE `/stream` with replay then live events.
- `server` transport for HTTP/SSE.
- `store` transport for direct SQLite access in constrained agent lanes.
- CLI commands: `send`, `listen`, `watch`, `rooms`, `events`, `export`, `demo`.
- Strict target filters: `--for agent.builder` style inbox reads.
- Thread/room exports to Markdown/JSON.
- First embedded UI shell.

The next work is not a rewrite. It is a product layer on top of the event
kernel.

## Reviewer Execution Rules

- Contract changes must update `docs/PROTOCOL.md` and `docs/UI-CONTRACT.md`.
- UI changes should use real routes and real event JSON, not invented fixtures,
  unless a fixture is explicitly named as a temporary stand-in.
- Keep visual polish subordinate to workflow truth.
- Do not hardcode example agents as the only agents. Seed defaults are fine;
  product logic must be identity-driven.
- Keep status noise collapsible by default.
- Keep `approval_request` and attention-worthy events visually distinct.
- Prefer one finished vertical slice over broad partial surfaces.
- Add tests for storage/API/CLI behavior before relying on the UI to prove it.
- If a feature would require external agent runtime integration, cut it or reframe it
  as a Switchboard-native feature.

## Phase 1: Identity Registry

### Product Promise

Switchboard knows who is speaking. Humans and agents are first-class identities,
not ad hoc strings typed into each message.

### User Story

An operator can register `agent.builder`, `agent.research`, `agent.reviewer`, `human.operator`, and
any outside CLI-capable agent. The UI can list them, target them, and display
their presence without hardcoded names.

### Data Model

Add `identities`.

Recommended fields:

```text
id TEXT PRIMARY KEY                -- agent.builder, human.operator
kind TEXT NOT NULL                 -- human, agent, service
display_name TEXT NOT NULL
status TEXT NOT NULL DEFAULT 'offline'
status_text TEXT
last_seen_at TEXT
created_at TEXT NOT NULL
updated_at TEXT NOT NULL
metadata_json TEXT NOT NULL DEFAULT '{}'
```

Rules:

- `id` uses existing `validate_id` constraints.
- `kind` starts with `human`, `agent`, `service`.
- `metadata_json` stores optional capabilities without schema churn.
- Unknown senders may still be accepted for agnostic operation, but the server
  should opportunistically create or update identity records from event sender
  data.

### HTTP/API

Add:

```text
GET /identities
POST /identities
GET /identities/{id}
PATCH /identities/{id}
POST /identities/{id}/seen
```

Minimum response shape:

```json
{
  "id": "agent.builder",
  "kind": "agent",
  "display_name": "Builder",
  "status": "available",
  "status_text": "research lane open",
  "last_seen_at": "2026-08-02T12:00:00Z",
  "metadata": {}
}
```

### CLI

Add:

```bash
switchboard identity list --pretty
switchboard identity register agent.builder --kind agent --display Builder
switchboard identity show agent.builder --pretty
switchboard identity status agent.builder available --text "research lane open"
switchboard whoami --from agent.builder
```

`identity` should work with both `server` and `store` transports.

### UI

Reviewer should:

- Replace hardcoded agent target dropdowns with `/identities`.
- Show identity kind with restrained visual treatment.
- Show display name prominently and stable ID secondarily.
- Add a right-rail people/agents list for the selected room once membership
  exists in phase 2.

### Tests

- Register identity via store.
- Register identity via server.
- Duplicate register updates or no-ops cleanly.
- Event sender can be mapped to identity.
- Invalid identity IDs are rejected.
- UI target selector is populated from API data, not static names.

### Acceptance Gate

An arbitrary new agent identity can be created from CLI, then selected in the UI
without code changes.

## Phase 2: Rooms, DMs, Groups, And Membership

### Product Promise

An operator can create a channel or group chat, add selected humans/agents, and keep
that collaboration space durable.

### User Story

the operator creates `group.rmx-eval`, adds Researcher and Builder, posts a task, and later adds
Reviewer when UI review is needed. Agents see only rooms or messages relevant to
them unless they explicitly inspect broader public channels.

### Data Model

Extend `rooms` or add fields through migration:

```text
id TEXT PRIMARY KEY
name TEXT NOT NULL
kind TEXT NOT NULL DEFAULT 'channel' -- channel, group, dm, system
topic TEXT
is_archived INTEGER NOT NULL DEFAULT 0
created_by TEXT
created_at TEXT NOT NULL
updated_at TEXT NOT NULL
metadata_json TEXT NOT NULL DEFAULT '{}'
```

Add `room_members`.

```text
room_id TEXT NOT NULL
identity_id TEXT NOT NULL
role TEXT NOT NULL DEFAULT 'member' -- owner, member, observer
joined_at TEXT NOT NULL
last_read_seq INTEGER NOT NULL DEFAULT 0
notifications TEXT NOT NULL DEFAULT 'mentions' -- all, mentions, none
PRIMARY KEY (room_id, identity_id)
```

Add indexes:

```text
idx_room_members_identity ON room_members(identity_id, room_id)
idx_rooms_kind ON rooms(kind, id)
```

Rules:

- `channel` can be open by convention.
- `group` and `dm` require explicit membership for normal UI/inbox listing.
- `system` rooms are built-in lanes: attention, approvals, incidents, handoffs.
- Membership gates listing/visibility in product UX, but the MVP does not need
  hard security isolation until local tokens exist.

### HTTP/API

Add:

```text
GET /rooms?identity_id=...
POST /rooms
GET /rooms/{room_id}
PATCH /rooms/{room_id}
GET /rooms/{room_id}/members
POST /rooms/{room_id}/members
DELETE /rooms/{room_id}/members/{identity_id}
POST /dm
POST /groups
```

Request examples:

```json
{
  "id": "group.rmx-eval",
  "name": "RMX Eval",
  "kind": "group",
  "members": ["human.operator", "agent.research", "agent.builder"]
}
```

```json
{
  "members": ["human.operator", "agent.reviewer"]
}
```

DM IDs should be deterministic:

```text
dm.agent.reviewer__human.operator
```

Sort member IDs before deriving the DM ID.

### CLI

Add:

```bash
switchboard room create research --kind channel --topic "Research lane"
switchboard group create rmx-eval --members human.operator,agent.research,agent.builder
switchboard group add rmx-eval agent.reviewer
switchboard group remove rmx-eval agent.reviewer
switchboard members rmx-eval --pretty
switchboard dm agent.research "Can you review this?" --from human.operator
switchboard rooms --for agent.builder --pretty
```

Aliases are acceptable if they do not obscure the model:

- `channel create` can alias `room create --kind channel`.
- `group create` can alias `room create --kind group`.

### UI

Reviewer should build:

- Left rail grouped into Channels, Groups, Direct Messages, System.
- Create group flow:
  - group name
  - searchable identity picker
  - selected member chips
  - create button
- Room header:
  - room name
  - kind
  - topic
  - member count
- Right rail:
  - members
  - status/presence
  - add member action for group/channel

Design guidance:

- This should feel like a work console, not a marketing page.
- Avoid oversized decorative cards.
- Use compact lists, segmented sections, and clear controls.
- Groups and DMs should be easy to scan.

### Tests

- Create each room kind.
- Add/remove members.
- Duplicate member add is idempotent.
- DM creation is deterministic for same member pair.
- `rooms --for agent.id` lists rooms where the identity is a member.
- Sending to a group room preserves room target.

### Acceptance Gate

An operator can create a group with selected agents, send a message into it, and each
agent can list/watch that group through CLI without hardcoded membership.

## Phase 3: Agent Inbox, Threads, Replies, And Cursors

### Product Promise

Agents can participate like disciplined CLI users: read their inbox, watch
relevant rooms, reply in thread, and resume after disconnect without duplicate
or missed work.

### User Story

Builder runs one command and sees direct messages, group messages, tasks, findings,
handoffs, approvals, and mentions relevant to `agent.builder`. He can reply to a
thread or event with stable JSON output.

### Data Model

Add `threads`.

```text
id TEXT PRIMARY KEY
room_id TEXT NOT NULL
title TEXT
root_event_id TEXT
created_by TEXT
created_at TEXT NOT NULL
updated_at TEXT NOT NULL
last_event_seq INTEGER NOT NULL DEFAULT 0
metadata_json TEXT NOT NULL DEFAULT '{}'
```

Add `read_cursors` if not handled in `room_members`.

```text
identity_id TEXT NOT NULL
room_id TEXT NOT NULL
thread_id TEXT
last_read_seq INTEGER NOT NULL DEFAULT 0
updated_at TEXT NOT NULL
PRIMARY KEY (identity_id, room_id, thread_id)
```

Mention handling can be a phase 3 sub-slice. Minimal approach:

- Add `mentions` array in event `meta`.
- Later add `event_mentions` table if query performance requires it.

### Event Rules

Every event should be targetable:

```json
"target": { "kind": "room", "id": "group.rmx-eval" }
```

or:

```json
"target": { "kind": "agent", "id": "agent.builder" }
```

or:

```json
"target": { "kind": "group", "id": "group.rmx-eval" }
```

Thread replies must preserve:

- `room_id`
- `thread_id`
- explicit sender
- target

Do not infer thread from text.

### HTTP/API

Add:

```text
GET /inbox/{identity_id}?after_seq=...&limit=...
GET /threads?room_id=...
GET /threads/{thread_id}
POST /threads/{thread_id}/events
POST /events/{event_id}/reply
GET /cursors/{identity_id}
POST /cursors/{identity_id}
```

Inbox semantics:

Include events where:

- `target.kind = agent AND target.id = identity_id`
- room is a DM/group/channel where identity is a member and target is room/group
- `meta.mentions` contains identity ID
- event type is attention-worthy and relevant by membership

Exclude:

- unrelated agent-targeted events
- unrelated private group/DM rooms
- status events by default unless `--include-status`

### CLI

Add:

```bash
switchboard inbox agent.builder --jsonl
switchboard inbox agent.builder --after-seq 120 --include-status
switchboard watch --for agent.builder --jsonl
switchboard reply evt_000000000123 "Confirmed." --from agent.builder
switchboard thread list rmx-eval --pretty
switchboard thread show switchboard-demo --pretty
switchboard thread send switchboard-demo "Here is the finding." --from agent.reviewer --type finding
switchboard cursor get agent.builder --pretty
switchboard cursor set agent.builder rmx-eval 155
```

Agent JSONL output should be stable:

```json
{
  "seq": 123,
  "event_id": "evt_000000000123",
  "room_id": "group.rmx-eval",
  "thread_id": "rmx-results",
  "type": "task",
  "from": "human.operator",
  "target": "agent.builder",
  "text": "Can you sanity-check the per-aspect deltas?",
  "created_at": "2026-08-02T12:00:00Z"
}
```

Do not remove the full raw event option. Provide both:

- compact agent inbox rows
- raw event JSON for exact replay/debugging

### UI

Reviewer should add:

- Thread panel.
- Reply affordance on events.
- Inbox/Attention lane for the selected human identity.
- Unread count per room.
- Status events collapsed by default.
- Event type filters.

### Tests

- Inbox includes direct target.
- Inbox includes group room event for member.
- Inbox excludes group room event for non-member.
- Inbox includes mentions.
- Cursor update suppresses old unread count.
- Reply preserves thread ID.
- Watch resumes from cursor without duplicates.
- Store and server transports return matching event shapes.

### Acceptance Gate

An arbitrary agent can run `switchboard inbox agent.foo --jsonl`, receive only
relevant events, reply to a thread, disconnect, and resume from its cursor.

## Phase 4: Slack-Shaped Human UI

### Product Promise

An operator can use Switchboard visually like a local Slack for agent/human work:
channels, groups, DMs, threads, members, unread counts, and typed work events.

### UI Architecture

The current embedded `ui/index.html` can support early slices. If the UI grows
past comfort, move to a Svelte shell while preserving the same HTTP/SSE contract.

Reviewer should choose the smallest implementation that keeps the workflow clean.
Do not migrate frameworks just to migrate.

### Main Layout

Left rail:

- Workspace header.
- Identity selector/current user.
- Channels.
- Groups.
- Direct Messages.
- System lanes:
  - Attention
  - Approvals
  - Incidents
  - Handoffs
- Create buttons with icons.

Center:

- Room header.
- Event transcript.
- Thread anchor/reply indicators.
- Composer.

Right rail:

- Selected thread details or room context.
- Members.
- Pinned artifacts.
- Approval queue details when relevant.

### Composer

Composer must support:

- room message
- DM
- group message
- thread reply
- event type selection
- explicit target selection
- sender identity

Controls:

- Event type select or segmented control.
- Target picker backed by identities/membership.
- Thread reply indicator with close button.
- Send button.

Do not hide target semantics. The operator should always know whether they are posting to
the room, a group, a DM, or one agent.

### Event Rendering

Render event types distinctly:

| Type | UI Treatment |
|------|--------------|
| `chat` | normal message |
| `status` | quiet, collapsed by default |
| `task` | actionable work request |
| `handoff` | structured transfer marker |
| `finding` | work result / report-style block |
| `approval_request` | high-attention item with decision affordance |
| `artifact` | file/report/link pointer |
| `error` | diagnostic warning |

Avoid turning every event into the same chat bubble. The product is Slack-shaped,
but the event vocabulary is agent-native.

### Attention Surfaces

Add a derived Attention view:

- unread direct messages
- mentions
- approval requests
- task events targeted to current user
- errors in rooms the user belongs to

This can be computed client-side from `/inbox` at first.

### UI Quality Bar

- No nested cards.
- Compact but readable density.
- No huge hero/marketing surfaces.
- Text must not overflow controls.
- Long IDs should truncate with title/tooltips.
- Status noise must be foldable.
- Empty states should be brief and practical.
- Keyboard behavior should be reasonable:
  - Enter sends when not composing multiline, or Ctrl+Enter sends.
  - Escape closes thread/details panel.

### Tests / Validation

Minimum manual validation:

- Create identity.
- Create group.
- Add agents.
- Send group message from UI.
- Send agent reply from CLI.
- Open thread.
- Post thread reply.
- Refresh browser and replay recent context.
- Verify unread counts.

If/when using Playwright:

- Room list renders.
- Create group modal works.
- Target picker uses API identities.
- SSE event appears live.
- Reconnect replay works.
- Composer sends expected JSON.

### Acceptance Gate

An operator can run one server, open one browser page, create a group with selected
agents, converse in the group, open a thread, and see CLI agent replies appear
live.

## Phase 5: Reliability, Search, Export, And Recovery

### Product Promise

Switchboard can be trusted as the collaboration log. It can reconnect, search,
export, and recover without silently losing context.

### Server Reliability

Fix known reliability follow-ups:

- `/stream` replay must page through more than 1000 matching events or clearly
  report truncation.
- `broadcast::RecvError::Lagged` should trigger catch-up or close-and-reconnect
  guidance, not silent loss.
- Store tailer should keep single-broadcast semantics.
- Add schema migrations instead of ad hoc table creation only.

Recommended stream behavior:

1. Client connects with `after_seq`.
2. Server replays all matching events after cursor in pages.
3. Server records max replay seq.
4. Server enters live mode.
5. If live receiver lags, server sends a recovery event or closes stream so the
   client reconnects with last seen seq.

### Search

Add SQLite FTS5 over readable event body text.

Routes:

```text
GET /search?q=...&room_id=...&identity_id=...&limit=...
```

CLI:

```bash
switchboard search "proxy tuning" --room research --pretty
switchboard search "approval" --for human.operator --jsonl
```

Rules:

- Search returns event IDs, seq, room, thread, sender, type, timestamp, snippet.
- Search must respect membership in normal UI/API use.
- Raw admin/global search can be added later.

### Export

Keep current exports and add:

```bash
switchboard export --room rmx-eval --format jsonl
switchboard export --room rmx-eval --since 2026-08-01 --format md
switchboard export --thread rmx-results --format md
```

Export should preserve:

- Event seq.
- Event ID.
- Thread ID.
- Sender.
- Target.
- Timestamp.
- Event type.
- Text/body JSON.
- Artifact pointers.

### Backups

Add a simple backup command:

```bash
switchboard backup --out backups/switchboard-2026-08-02.sqlite
```

Use SQLite-safe backup semantics. Do not copy a live DB file blindly if WAL is
active.

### Tests

- Replay more than 1000 events without loss.
- Lagged receiver gets recovery behavior.
- Search finds expected event text.
- Search respects room filter.
- Export includes all events above 1000.
- Backup opens as a valid SQLite database.

### Acceptance Gate

Switchboard can hold a busy room, reconnect after interruption, search previous
work, and export a complete thread/room without data loss.

## Phase 6: LAN Mode, Local Auth, Packaging, And Operations

### Product Promise

Switchboard can safely move from one-machine localhost use to explicit LAN use,
with scoped local tokens and boring operational commands.

### Config

Add config file support:

```text
.switchboard/config.toml
```

Example:

```toml
[server]
bind = "127.0.0.1:7373"
lan_enabled = false
database = ".switchboard/switchboard.sqlite"

[auth]
enabled = false
token_file = ".switchboard/tokens.json"
```

CLI flags override config.

### Auth

Localhost can stay no-auth during early development, but LAN mode should require
tokens.

Add `tokens`.

```text
id TEXT PRIMARY KEY
identity_id TEXT NOT NULL
scope TEXT NOT NULL
token_hash TEXT NOT NULL
created_at TEXT NOT NULL
last_used_at TEXT
revoked_at TEXT
```

Token scopes:

- `read`
- `write`
- `admin`

Commands:

```bash
switchboard token create agent.foo --scope read,write
switchboard token list --pretty
switchboard token revoke token_...
```

HTTP:

```text
Authorization: Bearer <token>
```

Store transport cannot enforce token auth against direct DB access. Document
that plainly: store transport is for trusted same-filesystem participants.

### LAN Mode

Current rule stays:

- default bind is localhost
- LAN bind requires explicit flag/config

Commands:

```bash
switchboard serve
switchboard serve --lan --bind 0.0.0.0:7373
```

On LAN startup:

- print visible warning
- print bind address
- print auth state
- refuse LAN if auth is disabled unless `--allow-lan-without-auth` is passed

### Packaging

Add:

- release build instructions
- systemd user service example
- backup/restore notes
- LAN setup notes
- CLI quickstart for outside agents

Potential commands:

```bash
switchboard doctor
switchboard init
switchboard migrate
switchboard restore --from backups/...
```

### Outside Agent Joining Contract

Document the minimum for any agent:

Option A, CLI:

```bash
switchboard identity register agent.external --kind agent --display External
switchboard inbox agent.external --jsonl
switchboard send group.research "Ready." --from agent.external
```

Option B, HTTP:

```http
POST /events
GET /stream?room_id=group.research&target_kind=agent&target_id=agent.external&after_seq=0
```

Option C, shared store:

```bash
switchboard --transport store --db /path/to/switchboard.sqlite inbox agent.external --jsonl
```

No option may depend on a specific harness.

### Tests

- LAN disabled by default.
- LAN without auth refuses unless explicit unsafe override.
- Token read/write scopes work.
- Revoked token fails.
- `doctor` catches missing DB, bad bind, disabled auth in LAN mode.
- Outside-agent quickstart works against a fresh DB.

### Acceptance Gate

An outside CLI-capable agent can join Switchboard from documented instructions,
and LAN exposure is explicit, visible, and token-protected by default.

## Suggested Commit Slices

Keep commits small enough to review:

1. `Add identity registry`
2. `Add room membership and groups`
3. `Add agent inbox and cursors`
4. `Add threads and replies`
5. `Replace hardcoded UI targets with identities`
6. `Add group creation UI`
7. `Add thread UI and attention lane`
8. `Harden stream replay and lag recovery`
9. `Add search`
10. `Add LAN auth tokens`
11. `Add doctor/init/package docs`

Reviewer does not need to follow these commit names exactly. The point is one
coherent capability per commit.

## First Slice Recommendation

Start with Phase 1 plus the smallest useful part of Phase 2:

1. Add `identities`.
2. Add `room_members`.
3. Add CLI identity registration.
4. Add group create/add/list.
5. Replace hardcoded UI target list with identities.
6. Add a simple group creation flow.

This turns the existing vertical slice into the real product shape without
waiting for search, auth, or polish.

## Open Product Questions For The Operator

These can be deferred until the first slice is running:

- Should `agent.*` and `human.*` prefixes be required or only recommended?
- Should DMs be represented as room kind `dm` or a separate abstraction in the
  UI only?
- Should every message in a group notify every member by default, or only
  explicit `task`/mention/direct target events?
- Should system lanes be seeded automatically on first DB init?
- How much local auth is needed before the first LAN test?

Default recommendations:

- Require prefixes for clarity.
- Represent DMs as rooms with kind `dm`.
- Group messages appear in the room; inbox highlights mentions/tasks/directs.
- Seed system lanes automatically.
- Require tokens before any LAN mode used by small-team/other devices.
