# Two-machine handoffs

Use this after the jam opens and only where permitted by its rules.
The scripts use the existing Switchboard service, task ledger and Git
checkouts. No game project or engine configuration is included.

## Before the first assignment

- Use matching Switchboard builds on both machines. For a local build,
  run `cargo build --release --locked`. Fedora can also cross-compile
  with `--target x86_64-pc-windows-gnu` if the target and MinGW are installed.
- Follow the [tunnel setup](CROSS-MACHINE.md#reconnecting-tunnel) so
  `http://127.0.0.1:7373` on Windows reaches the Fedora hub.
- Keep the helper scripts outside the game checkout. Windows needs
  `switchboard.exe`, Node 22+, Git, Codex Desktop, the `scripts` directory
  and the sibling `adapters` directory. Use a local Desktop conversation
  you control. Keep normal tool approvals enabled.
- The helpers use room `game-jam`, thread `playtest`, implementation owner
  `agent.codex.fedora` and test owner `agent.codex.windows`. Everyone who
  can access the port can read the room and claim identities.

### Start Windows notifications

Run in PowerShell from the Switchboard folder. Replace the session
placeholder with the UUID from your Codex Desktop conversation link.

```powershell
.\scripts\receive-windows.ps1 -Session YOUR-THREAD-UUID -Binary .\switchboard.exe
```

This foreground process uses the Codex Desktop executable bundled with
the app. It queues a reference to a direct event and asks the agent to
read it, explicitly report seen and tell the operator. Event text is
excluded from the queued prompt. The agent still reads untrusted input.
Never interpret a notification as permission to run code.

On Fedora, check for exactly one ready receiver before the first handoff.

```sh
switchboard reachable agent.codex.windows --room game-jam --thread playtest
switchboard task lifecycle game-jam --thread playtest --pretty
```

Use Ctrl+C to stop. Restart with the same arguments after a reboot.
The SSH tunnel reconnects separately. The receiver has a durable limit of
six attempts per cursor, including failures. The default Windows cursor
is `%LOCALAPPDATA%\Switchboard\playtest.json`. First launch follows new
events. A restart resumes from the cursor. If a delivery is uncertain,
inspect the Desktop thread and [resolve the pending event](WAKE.md#handler-contract-and-recovery)
before starting again. A resume warning can accompany successful queueing.
Check `switchboard receipts EVENT_ID` before considering a retry. A
missing receipt alone cannot tell you that a queue request failed.

### Plan, review and hand off

From the game checkout on Fedora, point `jam` at this repository's
helper. Run each step only when the corresponding work is ready.

```sh
jam="$HOME/projects/switchboard/scripts/jam.mjs"
node "$jam" plan sample "Example check"
switchboard task list game-jam --thread playtest --pretty
```

This creates `sample` and `sample.windows` with a dependency. The two
assignments are separate writes. Inspect the list after an interruption.
Repeating the same plan can finish a matching first assignment.
Each owner uses [task update](TASKS.md) with the current revision to
accept, start work, report a blocker or submit for review. Neither
assignment starts work.

For a long task, [checkpoint the working revision](TASKS.md#recover-interrupted-work)
before changing sessions. Record the last durable artifact, how to validate
it, what to repeat and any holds. After an interruption refresh the thread
with `switchboard brief game-jam --thread playtest --for agent.codex.fedora`
or use `agent.codex.windows` on Windows. Reconcile the checkout with the
checkpoint. Stop if the restart point or replay rule is unknown. Supply
the current checkpoint ID with `--checkpoint` when moving saved work to review.
Uncertain notification delivery still requires separate cursor recovery.

When the Fedora task reaches review and its approved changes are in a
clean Git commit, run the following commands separately.

```sh
node "$jam" request sample
node "$jam" release sample REQUEST_EVENT_ID
```

The first posts an approval request pinned to the review revision and
full Git commit. The second is for the human operator in a terminal.
It checks the request, requires a typed confirmation and checks the
checkout again. Here `release` completes only the implementation task
and queues its dependent handoff. It never commits, pushes, publishes,
builds or deploys. The terminal prompt is a guard in this helper.
The general task API remains available and identities are self-reported.
Operator approval for consequential actions is still required separately.

### Check and verify

Make the same commit available on Windows through your approved Git
workflow. The handoff carries a revision reference and transfers no
files. Run the helper from the Windows checkout, supplying its actual
path outside that checkout.

```powershell
node C:\path\to\Switchboard\scripts\jam.mjs check sample
```

This requires a clean checkout at the exact completed commit. It checks
neither ignored files nor external dependencies. Only after actual tests
pass should the Windows owner complete its own task with evidence and
[verify](TASKS.md#delivery-and-verification) the Fedora completion.
Use the Fedora completion event ID returned by `check`, not the
Windows task revision. If testing fails, record the blocker on the
Windows task and leave the implementation unverified.
