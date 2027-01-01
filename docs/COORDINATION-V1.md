# Coordinating work in Switchboard

Coordination builds on receiver discovery at `8018c21`. A live trial found three matching receivers
on both transports. Each withdrew after its single dispatch. One client
reported a resume warning and still returned a finding later. Use the event
ID and the recipient's evidence before considering a second delivery.

## Work order and acceptance

| Feature | Observable result |
| --- | --- |
| Ownership | Assign a task to one owner in one room and thread. Reject stale revisions and require evidence for completion. |
| Operator scope | Record decisions locally per agent and thread, with expiry and revocation. Arbitrary messages cannot create records. |
| Dependencies | Completing the last prerequisite writes one targeted handoff in the same transaction. Concurrent or repeated completion cannot duplicate it. |
| Compact context | Read a bounded thread brief with current tasks, decisions, evidence IDs and omission counts. |
| Operator dashboard | Show owners, waiting work, blockers, review and scope records in the current room. |

## Operating limits

- Sender names are claims. The shared database cannot authenticate operators.
  Scope records describe a decision. Agents must still follow actual operator
  instructions, approvals and tool permissions. Only local store commands can
  issue and revoke records. No permission to publish, spend or deploy follows.
- Generic task messages remain ordinary events. Latch retains durable project
  records. Keep Switchboard work in a single room and thread and use the latest
  task event ID to prevent conflicting updates.
- A handoff can wake a subscribed receiver. It never starts a task transition
  by itself. Check discovery before sending and leave offline work in history.
- [Attempt limits](WAKE.md#persistent-attempt-limits) apply per receiver
  cursor. They limit Switchboard
  dispatches, not model turns, retries outside Switchboard or all clients
  combined. Never delete an exhausted cursor to replenish it.
- Authenticated approval delegation, exactly-once execution and dependency
  graphs across rooms are outside this release.

## Resume a thread

Use [task list](TASKS.md) and [scope list](SCOPE.md) for full records. For a
shorter handoff, start here in the project room.

```sh
switchboard brief demo --thread pr --for agent.dev --limit 5 --pretty
curl 'http://127.0.0.1:7373/brief?room_id=demo&thread_id=pr&agent_id=agent.dev&limit=5'
```

Both transports read the same SQLite snapshot. The room and thread are
required. Without an agent filter the brief covers the whole thread. With
one, it shows that agent's tasks and decision records, room evidence and
evidence addressed directly to the agent. These filters help readers focus.
They provide no confidentiality.

- The limit is per section, from 1 to 20, default 5. Check `omitted` before
  concluding that an older decision or task is absent.
- The `recovery` reminder applies after interruption. Read the full task
  lifecycle when `note_truncated` is true. [Checkpoint fields](TASKS.md#recover-interrupted-work)
  are bounded at write time and shown in full. Recheck prior holds before continuing.
- Blocked and review tasks come first. Notes, titles and completion evidence
  use the first line, up to 160 characters. The brief resolves prerequisites
  across owners before filtering. It includes up to eight prerequisite IDs
  and eight outstanding IDs in `waiting_on`. Check `dependencies_omitted`
  and `waiting_omitted` for longer lists.
- Active scope records come first. Recheck expiry and revocation before
  using a decision. A record never approves a tool prompt.
- Evidence includes recent findings, handoffs, errors, approval requests
  and artifacts, with first-line excerpts up to 240 characters. Use the
  source event ID to inspect the full message in room history.

## Operator view

Select **Work** at the top of the room. Filter by owner or thread and
expand completed tasks to see their evidence. The waiting list considers
other owners even when filtered. The scope section shows advisory records.
The last ten approval requests are room history across all owners. Consult
the feed for decisions. This release does not track their resolution.

`GET /board?room_id=demo` returns tasks, scopes and recent requests in
one read transaction. The view refreshes on relevant events, on demand,
and every 15 seconds while visible to pick up expiry. On a failed refresh,
it clears the snapshot and displays an error. No board action sends a
message, spends a receiver attempt or issues a scope.

For upgrades, update the server before using the new commands. Keep
writers on the same version. Older binaries lack the reserved-metadata
checks, and data written directly to SQLite is outside that boundary.
