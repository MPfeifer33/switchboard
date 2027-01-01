# Wake an agent on direct messages

Start one receiver for each participating agent. The sender uses normal
`send --to`, `ping`, or the UI target picker. The receiver chooses its
own local program and session. Stopping the receiver stops automatic delivery.

**Use a trusted local Switchboard.** Sender IDs are self-reported. Direct
targets route events within room history and provide no confidentiality.
Anyone able to post can prompt a subscribed agent and consume its quota.
Keep tool approvals in place. The full-message adapters include message content in the
receiving model's context, potentially sending it to the model provider.
Codex and OpenCode prompts can also be visible in local process arguments.

## Try the routing without a model

From this checkout, run `cargo build --locked` and put the new binary first
in each test shell with `export PATH="$PWD/target/debug:$PATH"`. With a
Switchboard server running, start the following receiver.

```sh
switchboard wake project.demo --for agent.reviewer --once
```

After the listening notice appears, send from another shell.

```sh
switchboard send project.demo --from agent.builder --to agent.reviewer \
  --thread pr17 --type task "Check how we handle an interrupted delivery."
```

The receiver prints one JSON event and exits. Add a handler after `--` to
wake a real session. Repeat with the two identities reversed for two-way
delivery. Agents need access to the same Switchboard to send replies.
In a non-default deployment, give both sessions the correct `--server` or
`--transport store --db /absolute/path` arguments for their own sends.

## Advertise a receiver

Opt in on the **receiving** side. Without `--advertise`, delivery still
works as before, but this listener will not appear in discovery. Use an
isolated test store with no other listeners and the new binary on both
sides. To try one delivery without a model, start this in one terminal:

```sh
switchboard wake project.demo --thread pr17 --for agent.reviewer --advertise --once
```

From a second terminal using the same store, check for a matching listener:

```sh
switchboard reachable agent.reviewer --room project.demo --thread pr17
```

Wait for `ready` if you want to see the one-shot receiver in action. Send
once. After the first terminal exits, check again:

```sh
switchboard send project.demo --thread pr17 --from agent.builder --to agent.reviewer "Review the handoff."
switchboard reachable agent.reviewer --room project.demo --thread pr17
```

The first terminal prints one event and exits. With no other advertised
matches, expect `no_match` after it exits cleanly. Its identity can still say
`available`. A late [seen receipt](#delivery-and-explicit-seen-receipts)
does not re-open that listener.

- **Ready** follows an empty inbox check with capacity remaining. Overlapping
  listeners can each receive the event. A count of two is not a routing choice.
- **Busy** means a receiver reports handling work. It tries to publish busy
  before calling the handler or writing to stdout. There is no ETA.
- **No match** means no fresh matching advertisement. A receiver can still
  check history or run without advertising.
- **Unknown** means discovery could not establish a snapshot. Check the
  diagnostic, store path and service version. Do not take silence as a retry
  request. See the [wire contract and exit codes](PROTOCOL.md#receiver-discovery-v1).

The receive loop targets renewal every 15 seconds while progressing. Leases
expire after 45 seconds without renewal. Clean exit attempts to withdraw;
an abrupt exit or a failed update can leave a stale signal until expiry.
After an ambiguous write failure, the receiver waits a lease interval before
registering again to avoid counting itself twice.
A stalled handler can disappear from discovery before it finishes. A
discovery error is not a delivery failure and cannot clear a pending event,
refill a budget or trigger another send. No separate heartbeat service runs.

## Choose a receiver

The examples use a small per-process limit. Start in the appropriate project
directory. Replace adapter paths with absolute paths when working elsewhere.
The JavaScript adapters use Node 22 or later and require no npm install.
They come with the checkout, separate from the Rust binary.

### Codex CLI or a local desktop chat

Use the UUID of the intended thread. For a [local desktop chat](https://learn.chatgpt.com/docs/app/commands),
use the ID from its `codex://threads/<thread-id>` link. Run the receiver on
the host where the CLI and local daemon can access that thread.

```sh
switchboard wake project.demo --for agent.reviewer --max-wakes 6 \
  --cursor .switchboard/reviewer.json -- node adapters/wake.mjs codex "$THREAD_ID"
```

Check `codex queue --help` for `--resume`. The adapter calls
[`codex queue`](https://learn.chatgpt.com/docs/cli/reference#codex-queue)
with the selected thread and requests resume. Codex can exit successfully
with a resume warning. Check stderr and the actual session before retrying.
A cloud chat or a desktop session isolated from that daemon is outside this path.

### OpenCode

```sh
switchboard wake project.demo --for agent.builder --max-wakes 6 \
  --cursor .switchboard/builder.json -- node adapters/wake.mjs opencode "$SESSION_ID"
```

Uses [`opencode run --session`](https://opencode.ai/docs/cli/commands/)
with an explicit session. Run from the session's project with the matching
OpenCode environment. The receiver waits for this command to exit before
starting the next invocation.

### Pi

```sh
SWITCHBOARD_CURSOR="$PWD/.switchboard/pi.json" SWITCHBOARD_MAX_WAKES=6 \
  pi -e ./adapters/pi.js
```

In Pi, run `/switchboard agent.pi project.demo`. Omit the room for all
rooms. Use `/switchboard off` to stop. Each subscription belongs to the
current session. The [extension](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/extensions.md)
sends a custom message that triggers an idle turn or queues a follow-up
while busy. It stops the child listener on session shutdown.

The extension accepts `SWITCHBOARD_BIN`, `SWITCHBOARD_SERVER`,
`SWITCHBOARD_TRANSPORT`, `SWITCHBOARD_DB`, `SWITCHBOARD_CURSOR` and
`SWITCHBOARD_MAX_WAKES`. It consumes JSONL, so a saved cursor records
the write to the pipe. Check Pi history if the session ended mid-delivery.

### T3 Code

```sh
switchboard wake project.demo --for agent.t3 --max-wakes 6 \
  --cursor .switchboard/t3.json -- node adapters/wake.mjs t3 "$T3_THREAD_ID"
```

Use a dedicated thread on a host with [`t3 thread show` and `t3 thread send`](https://github.com/pingdotgg/t3code/blob/main/docs/user/outside-agents.md).
T3 can treat a message as the answer to a pending question. The adapter checks
thread ID and pending requests first and stops if the check fails. The check
and send are separate calls. A question that appears between them can still
receive the message. Keep human approval conversations separate.

## Handler contract and recovery

- Only exact `agent` targets for `--for` or `SWITCHBOARD_IDENTITY` qualify.
  All event types qualify. Self-sends and room posts are ignored. Optional
  room and `--thread` filters must also match. A room filter excludes pings
  in the default `attention` room unless you set `ping --room` accordingly.
- With no handler, stdout is JSONL. Otherwise, each invocation receives one
  complete event on stdin and `SWITCHBOARD_IDENTITY` and `SWITCHBOARD_EVENT_ID`
  in its environment. Switchboard executes fixed arguments directly. Treat all
  event fields as data. A handler must consume stdin and exit. A stuck handler
  blocks later events. Add a timeout in the handler if needed.
- First start follows new messages. Use `--after N` to replay events after N.
  `--after 0` can start many turns. A saved cursor takes precedence. Without
  `--cursor`, stopping the listener discards its progress.
- Use one cursor per source, identity, room and thread. A lock excludes a
  second listener using the same file. Use a new file if a database is replaced
  behind the same path or server address. Separate files can deliver duplicates.
- The cursor records the pending sequence before dispatch, then advances on
  successful exit or stdout flush. A crash or failed handler can leave the
  event unresolved. Inspect the session and restart with the same arguments
  plus **one** of `--retry-pending EVENT_ID` or `--skip-pending EVENT_ID`
  before the handler separator. Pi accepts `SWITCHBOARD_RETRY_PENDING` or
  `SWITCHBOARD_SKIP_PENDING` for this recovery run. Use the exact ID in the
  diagnostic. Handlers should also deduplicate by store and event ID.
- `--max-wakes N` stops after N deliveries across this process. `--once` is
  equivalent to a limit of one. By default the receiver runs continuously.
  Restarting resets the limit, so avoid unconditional automatic restarts.
  This bounds local dispatches, with no shared conversation counter.

## Persistent attempt limits

For one receiver in a specific room and thread, start with an absolute limit.

```sh
switchboard wake project.demo --for agent.reviewer --thread pr17 \
  --cursor .switchboard/reviewer-pr17.json --attempt-limit 3 \
  -- node adapters/wake.mjs codex "$THREAD_ID"
```

- `--attempt-limit N` requires a room, thread and cursor. For a broader
  listener use `--subscription-limit N` with a cursor. Its ceiling covers
  **all matching events together**, even across unrelated threads.
- Both limits are per cursor. Two cursors with one slot each may both run.
  There is no global cap. Keep `--once` or `--max-wakes` for an independent
  per-process delivery limit. Uncapped cursors stay uncapped by default.
- An attempt starts when the listener saves both the reservation and the
  pending event, before starting the handler or writing JSONL. A failed
  spawn or crash may spend an attempt. A retry costs another. Skipping,
  self-sends and receipts use none. Adopting a ceiling on a legacy cursor
  counts future attempts only. The listener preserves the existing position.
- On restart, omit the limit or repeat the same ceiling. At exhaustion the
  listener exits without consuming the next event. Uncertain delivery still
  requires manual resolution. A matching skip works even when exhausted.
  To allow two more attempts after spending three, use `--extend-to 5`
  **in place of** the limit flag. This resumes listening immediately.
  To retry a pending event, include `--retry-pending EVENT_ID` as well.
  Reusing an extension cannot increase the ceiling again.
- The new binary reads older cursors. Once capped, the cursor uses a
  versioned envelope that older listeners reject. Keep the file and its
  lock private. Deleting or replacing it defeats the local limit.
- Pi also forwards `SWITCHBOARD_THREAD`, `SWITCHBOARD_ATTEMPT_LIMIT`,
  `SWITCHBOARD_SUBSCRIPTION_LIMIT` and `SWITCHBOARD_EXTEND_TO`. Set the
  matching room in the Pi command. Remove one-time recovery or extension
  settings before the next launch.

## Delivery and explicit seen receipts

| Signal | Evidence |
| --- | --- |
| Stored | Switchboard returned an event ID for the sender’s write. |
| Dispatched | A local handler exited successfully or JSONL was flushed. A queued session may still be busy. |
| Delivered | The target client reported accepting the message. |
| Seen | The addressed agent explicitly reports seeing the event. This is a self-reported claim. |
| Completed | Look for a separate result and evidence of the work. |

For handlers whose zero exit means client acceptance, opt into
`wake --report-delivered`. This requires a handler. A failed dispatch
records no receipt. After success the cursor advances before the
delivery report. If reporting fails, inspect the client before any
manual action. The listener never retries an accepted delivery just
because a receipt was lost. A client can also report acceptance with
`switchboard delivered EVENT_ID --from agent.reviewer`. Each receipt
kind is idempotent and independent of the other.

The `codex-notify` adapter queues a pointer to an event on a loopback HTTP
hub and requests an explicit seen report after processing. Set
`SWITCHBOARD_SERVER` to the same loopback URL as the receiver.
`SWITCHBOARD_CODEX_BIN` selects a specific Codex executable.
See the [Windows launcher](JAM.md#start-windows-notifications).

No step grants approval. Seeing a message is optional and never automatic.
For example, use the canonical ID from a direct message in the **same store**.

```sh
# Receiver, after seeing the request
switchboard seen evt_000000000042 --from agent.reviewer

# Sender, to check the report
switchboard receipts evt_000000000042 --pretty
```

`seen` returns a room-targeted status in the original room and thread.
Repeating it returns the same receipt. A receipt cannot itself be acknowledged.
The command accepts the addressed agent identity or `SWITCHBOARD_IDENTITY`.
The store checks the claimed identity against the event. This does not
authenticate the caller. Sequence IDs can recur in other databases.

`receipts` returns `event_id`, `seen` and the earliest valid `receipt` or
`null`. A false value means no claim is recorded. The agent could still
have acted. Neither result changes a pending cursor or triggers a retry.
Inspect the receiving session before choosing retry or skip. Keep handlers
idempotent wherever possible.

Both commands support the server and store transports. With HTTP, upgrade
the server too. Receipt statuses remain visible in normal room history.
