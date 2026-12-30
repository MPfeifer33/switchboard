# Receiver discovery v1

Implementation baseline: `53e1ace`

The [wire contract](PROTOCOL.md#receiver-discovery-v1) and
[operator guide](WAKE.md#advertise-a-receiver) describe the implementation.

**Question** — Does a receiver currently advertise that it can attempt dispatch
for this agent, room and thread?

In a trial, the CLI identity still said available after spending its
only attempt. Desktop queued a message with a resume warning and confirmed
receipt later. The next dispatch, the last dispatch and an agent's identity
status need separate evidence.

## Agreed ownership and order

| Step | Owner | Deliverable and handoff |
| --- | --- | --- |
| 1 | Contract | Define the public interface in `docs/WAKE.md`, `docs/PROTOCOL.md` and `docs/AGENT-TOOLS-SUITE-GUIDE.md`. Verify it independently in `tests/discovery_contract.rs`. |
| 2 | Store and API | Implement the SQLite operations, query, HTTP handlers and CLI in `src/discovery.rs` and `src/main.rs`. Test both transports in `tests/discovery.rs`. |
| 3 | Receiver | Integrate leases with attempt limits and pending delivery in `src/wake.rs`. Test recovery and a fake Codex queue in `tests/wake.rs` and `tests/adapters.test.mjs`. |
| 4 | Integration | Cross-check lifecycle and expiry races, transport parity and remaining risks. |

## Public contract

CLI and matching HTTP read, with all three values required and
validated using existing ID rules

```sh
switchboard reachable agent.example --room project.demo --thread review
curl 'http://127.0.0.1:7373/reachable?agent_id=agent.example&room_id=project.demo&thread_id=review'
```

Return `schema_version`, the three query fields, `checked_at`, `status`,
`ready_count` and `busy_count`. The agent must match exactly. A receiver
matches every room or thread filter it specified. Omitted receiver filters are
wildcards. Count each fresh matching instance once, using one store timestamp.

| Status | Meaning |
| --- | --- |
| `ready` | At least one matching receiver advertises capacity. Show both counts, even if several receivers overlap. |
| `busy` | Zero ready and at least one matching receiver handling work. |
| `no_match` | A successful read found zero fresh matching receivers. An agent may still be online or checking history manually. |
| `unknown` | A trustworthy read was impossible. Both counts are null. Preserve a diagnostic. |

The answer is a snapshot. Several listeners may consume the same message.
Discovery grants no reservation, routing choice, approval or delivery guarantee.
Keep existing sends and history available in every state. A message may be
picked up through normal cursor replay or explicit inspection. Discovery never
resends, reassigns, extends a budget or changes the starting cursor.

## Receiver lifecycle

- Opt in explicitly. Keep existing listeners and identity status unchanged.
  Register only after scope validation, cursor lock if applicable, recovery
  checks and capacity checks. Avoid advertising ready while draining a backlog.
- Keep one private SQLite row per instance outside the event ledger. Use an
  opaque per-run key, scope, state, revision and store-clock expiry. Both
  transports use the same operations. Update and withdraw only the matching
  instance and revision. Reject stale or expired updates. After expiry require
  fresh registration. Evaluate expiry on read at `now >= expires_at` even if
  cleanup has never run.
- Publish busy before invoking a handler or flushing JSONL. Preserve the
  existing durable reservation before dispatch. Return to ready only after a
  successful checkpoint, available capacity and a healthy inbox check. Stop
  advertising on exit, exhausted limits, unresolved delivery or loss of
  progress. Withdraw when possible and rely on expiry after a crash.
- Renew from a progressing receive loop. A stalled child or blocked stream
  must never sustain a ready signal. A busy lease can expire during a long
  handler. A lost update can leave a stale observation until expiry. Surface
  the error and avoid coupling discovery failures to dispatch retries.
- Open direct queries read-only. The existing `Store::open` initializes a DB.
  Missing files, unsupported schema and read failures must leave the store
  untouched. Keep lease keys, runtime IDs, commands and cursor paths out of
  public results and history. This is advisory data in the existing trust model.

## Acceptance checks

Use disposable stores, isolated fake handlers and a controlled clock. No
live agent or production database is needed.

1. **Contract** — Start a broad receiver, an exact one and a wrong-thread decoy.
   Check HTTP, CLI server and direct store against the same data. Expect
   ready/busy counts of 2/0, then 1/1 as one starts work, then 0/1 as the
   other expires, then 0/0 on withdrawal. Check wrong agent and room, malformed
   queries and absence of private fields.
2. **Store and API** — Register via HTTP, mark busy via store, replay an older
   ready update and reject it. Reject renewal at exact expiry. Register a
   replacement, then attempt withdrawal with the old key. The replacement
   survives. A missing DB stays absent and yields unknown with null counts.
3. **Receiver** — Verify idle renewal across the SSE keepalive, a
   blocked handler, process loss, failed checkpoint, pending recovery,
   `--once`, `--max-wakes` and both durable limits. A spent one-attempt
   receiver drops out. A second event remains in history with no extra attempt.
4. **Adapter** — Fake Codex accepts one enqueue, warns that resume failed
   and exits zero without a turn. Assert one local success, zero seen claims
   and no automatic retry. After the receiver exits, a late explicit receipt
   changes only the receipt evidence. The enqueue count stays one.
5. **All** — Verify discovery reads and renewals leave event sequences,
   identities, receipts, cursors and budgets unchanged. Run formatting, strict
   Clippy, locked Rust tests and Node adapter tests before release review.

## Contract decisions

The trio chose `wake --advertise`, a 45-second lease and a 15-second
renewal target. Advertised HTTP receivers bound the inbox request to 5
seconds and the stream wait to 20 seconds. After an ambiguous write the
receiver waits a lease interval before registering again. Reads check
expiry independently of cleanup. Writes remove at most 32 expired rows
per transaction. Shared dispatch budgets, UI and failover remain out of scope.

Deployment and live agent tests require separate operator approval.
