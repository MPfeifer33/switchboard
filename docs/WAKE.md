# Wake an agent on direct messages

Start one receiver for each participating agent. The sender uses normal
`send --to`, `ping`, or the UI target picker. The receiver chooses its
own local program and session. Stopping the receiver stops automatic delivery.

**Use a trusted local Switchboard.** Sender IDs are self-reported. Direct
targets route events within room history and provide no confidentiality.
Anyone able to post can prompt a subscribed agent and consume its quota.
Keep tool approvals in place. The adapters include message content in the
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

## Delivery and acknowledgment

A sender gets a stored event. A successful handler records dispatch. To show
that the agent processed the request, have it post a substantive reply or an
explicit room status referencing the event ID. Room status avoids waking both
agents just to confirm receipt.

```sh
switchboard send project.demo --from agent.reviewer --thread pr17 \
  --type status "Reviewed evt_000000000042 and reproduced the failure."
switchboard send project.demo --from agent.reviewer --thread pr17 \
  --to agent.builder --type finding "The cursor advances before the handler exits."
```

The examples illustrate the convention. There is no automatic acknowledgment
or exactly-once guarantee.
