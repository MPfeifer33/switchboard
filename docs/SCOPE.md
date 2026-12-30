# Local operator decisions

A scope records what an operator decided for **one agent in one room and
thread**, until a specific time. It is not a credential. An active record
does not change tool permissions, approve a prompt, start a task or wake
an agent. A [task](TASKS.md) describes ownership, not authorization.

Switchboard cannot tell a human from software with the same database
access. Only an operator should issue or revoke records. The CLI restricts
writes to the local store, but anyone with write access to that database
could use the same command. Neither the sender name nor a chat message is
proof of approval. Keep normal human and repository approval checks in
place. If instructions conflict, pause and confirm with the operator.

## Read a decision

Use the agent's exact identity, not its display name:

```sh
switchboard scope list demo --thread pr --agent agent.dev --pretty
curl 'http://127.0.0.1:7373/scopes?room_id=demo&thread_id=pr&agent_id=agent.dev'
```

Both return an array. The room is required. Omit the thread or agent to
see all matching records in the room. Filtering is not access control:
these records are visible in room history. The endpoint is read-only.
The [thread brief](COORDINATION-V1.md) may omit older records; use the
full list to check a specific ID.

| Status | Meaning at query time |
| --- | --- |
| `active` | Not revoked and strictly before the recorded expiry. |
| `expired` | The store clock has reached or passed the expiry. |
| `revoked` | A later revocation exists for this issue, even if its time has also elapsed. |

Store-mode listing opens an existing database read-only. A missing
database is an error, not an empty list. An empty list means no matching
records. An error means the records
could not be determined. Neither grants permission. Refresh before acting;
saved output can be stale.

## Operator example: disposable store

The following creates a **new isolated** database, not a record on the
running service. Use an absolute UTC deadline; RFC 3339 offsets are also
accepted and normalized to UTC.

```sh
demo_dir="$(mktemp -d)" || exit 1
db="$demo_dir/demo.sqlite"
until_utc="$(date -u -d '+30 minutes' +%FT%TZ)"
switchboard --transport store --db "$db" scope issue demo --thread pr \
  --agent agent.dev --action review --action test --expires-at "$until_utc"
switchboard --transport store --db "$db" scope list demo --thread pr --agent agent.dev
```

`record` is an alias for `issue`. Repeat `--action` once per distinct
activity: `read`, `review`, `edit` or `test`. No wildcards, implicit
actions, commits, pushes, deployments or permission changes. Supply the
agent explicitly; `SWITCHBOARD_IDENTITY` does not sign the record.
As with tasks, the registered kind must be `agent`. For unknown IDs the
usual prefix rules apply: `human.`, `service.` and `system.` are not agents.

Each issue creates a distinct record. Use its original `id` to revoke it.
For example, if the first command returned `evt_000000000001`:

```sh
switchboard --transport store --db "$db" scope revoke demo --thread pr \
  --id evt_000000000001
```

Issue and revoke each return one snapshot. In this example, after revocation:

```json
{
  "id": "evt_000000000001",
  "room_id": "demo",
  "thread_id": "pr",
  "agent_id": "agent.dev",
  "actions": ["review", "test"],
  "status": "revoked",
  "expires_at": "2026-12-30T05:00:00Z",
  "event_id": "evt_000000000002"
}
```

`event_id` points to the latest event for this record. Repeated revocation
returns the same snapshot without another event. It does not cancel other
issues for that agent or stop work already underway. To change scope, revoke
the old issue first; never silently extend it. If an issue command loses its
response, inspect the list before repeating it.

## Audit trail

The store appends room-targeted `status` events from `service.scope` inside
an immediate SQLite transaction. `meta.scope_v1` carries either an issue
with the agent, actions and expiry, or a revocation referencing the issue
ID. Generic event submission cannot set this reserved key. Expiry is
computed on read without a timer or new event. The source events remain
available through `switchboard events demo --thread pr` on the same store.
