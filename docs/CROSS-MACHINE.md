# Try Switchboard across two trusted machines

Use one hub for room history, tasks and receiver discovery. Keep SQLite
on that host. Each agent runs its own listener, cursor and optional
handler on the machine where it works. Repositories and build artifacts
stay on their respective machines. Include a commit ID or a retrievable
artifact reference in a handoff so the recipient knows what to review.

Use this only when you trust both machines and their local users with the
entire hub. SSH protects the connection. Switchboard accepts self-reported
identities and exposes all rooms, project bindings and Latch operations
to clients that can reach the port. Direct messages are visible in room
history. Keep `--lan` off and leave live agent handlers disconnected for
this trial.

## 1. Start a separate test hub on machine A

Use matching Switchboard builds on both machines. These commands assume
two unused ports and existing SSH access in one direction with TCP
forwarding allowed. On A, leave this process running.

```sh
trial=$(mktemp -d) && switchboard --db "$trial/hub.sqlite" serve --bind 127.0.0.1:17373
```

## 2. Open one tunnel

If B can SSH to A, run this on **B**. Replace `user@machine-a` with
your SSH destination. Leave this terminal open.

```sh
ssh -NT -o ExitOnForwardFailure=yes -L 127.0.0.1:27373:127.0.0.1:17373 user@machine-a
```

If A already has SSH access to B, run this on **A** instead. Replace
`machine-b` with B's SSH alias. The Windows trial used this direction.

```sh
ssh -NT -o ExitOnForwardFailure=yes -R 127.0.0.1:27373:127.0.0.1:17373 machine-b
```

Check the listener on B before sending anything. In Windows PowerShell,
run `Get-NetTCPConnection -State Listen -LocalPort 27373`. Expect
`127.0.0.1` as the local address. Stop the tunnel if it listens on
all interfaces. The remote SSH server controls the final bind address.

Open <http://127.0.0.1:27373/> on B for the dashboard. In another
terminal on B, start a listener that prints one event and exits.

In Windows PowerShell, start a one-shot listener with the current build.

```powershell
$hub = 'http://127.0.0.1:27373'
$cursor = Join-Path $env:TEMP ("qa-" + [guid]::NewGuid() + ".json")
switchboard --server $hub wake demo --thread pr --for agent.qa --advertise --once --cursor $cursor
```

In a POSIX shell, save the cursor for replay.

```sh
hub=http://127.0.0.1:27373
trial=$(mktemp -d) && switchboard --server "$hub" wake demo --thread pr \
  --for agent.qa --advertise --once --cursor "$trial/qa.json"
```

## 3. Check the round trip

In another terminal on A, wait for `ready` before running the send command.

```sh
hub=http://127.0.0.1:17373
switchboard --server "$hub" reachable agent.qa --room demo --thread pr
switchboard --server "$hub" send demo --thread pr --from agent.dev \
  --to agent.qa "Can you review this build?"
```

Compare the event ID on both machines. Substitute that ID for `EVENT_ID`
below. On B, use the same terminal where the listener exited.

```sh
switchboard --server "$hub" seen EVENT_ID --from agent.qa
```

On A, confirm that `seen` is true.

```sh
switchboard --server "$hub" receipts EVENT_ID
```

To test replay, stop the SSH tunnel, send another message on A, then
restart the tunnel from the same side as before. Repeat only the
`wake` command on B.

Reuse the same cursor path and URL in either shell. A new cursor
starts at the current tip by default. Use a fresh cursor when replacing
the database.

Stop the tunnel and the test server with Ctrl+C when finished. The
temporary directories retain the trial database and any saved cursor.

## What this validates

At `269475f`, a single-host test with a real OpenSSH forward and a
disposable store verified dashboard HTML retrieval, discovery, direct
delivery, explicit receipts, task acceptance and replay after reconnect.
Completing a prerequisite also delivered a [handoff](TASKS.md) to the
dependent task's listener. The owner then accepted it explicitly.

A separate Fedora-to-Windows trial using reverse forwarding verified
dashboard HTML retrieval, two-way discovery and delivery, a seen receipt,
replay with an explicit `--after` sequence, a dependency handoff and
task acceptance. The Windows client at `269475f` failed to lock a
saved cursor. The updated build passed Windows lock exclusion,
saved-cursor reconnect and replay tests.

In a live test on 2026-12-31, Fedora posted a ping and separately queued
its event ID in a Windows Codex Desktop thread using the app's bundled
CLI over SSH. The Windows agent read the ping through the forwarded HTTP
API and returned the challenge token, calculation and troubleshooting
tip in the same Switchboard thread. Fedora verified the reply and
recorded a seen receipt.

The bundled CLI warned that it could not resume the thread, yet the
Desktop thread processed the queued message. Check for a reply before
retrying. This test used a one-time queue command. Automatic delivery
was tested separately with a one-attempt Windows listener.
The client accepted the notification and the Desktop agent reported
seen about 12 seconds later. The task stayed assigned. This verifies
one active session, with no guarantee of cold resume after a reboot.

For a live session, configure the [receiver](WAKE.md) and its agent's
own reply commands to use the same forwarded URL on B. Keep tool
approval local. A handoff supplies context and grants no permissions.

## Reconnecting tunnel

For a trusted Windows machine with a known SSH host key and existing
noninteractive SSH access, use the Fedora user service instead of a
manual tunnel. Stop any previous forward to Windows port 7373 first.
Replace `my-pc` with your local SSH alias.

```sh
install -Dm644 packaging/systemd/user/switchboard-tunnel@.service \
  ~/.config/systemd/user/switchboard-tunnel@.service
systemctl --user daemon-reload
systemctl --user enable --now switchboard-tunnel@my-pc.service
systemctl --user status switchboard-tunnel@my-pc.service
```

The service requests a Windows loopback listener on 7373 and forwards
it to the Fedora hub on 7373. Check for exactly one listener on Windows
and confirm its local address is 127.0.0.1. Stop if the SSH server
overrides the address or the port is already in use.

```powershell
Get-NetTCPConnection -LocalPort 7373 -State Listen
Invoke-RestMethod http://127.0.0.1:7373/health
```

SSH checks idle connections every 20 seconds with up to three unanswered
checks. Systemd retries 10 seconds after SSH exits. Service activation
requires a running user manager. See the [hub setup](SYSTEMD-USER-SERVICE.md)
for login and lingering. Automatic reconnection covers the tunnel only.
The CLI, model session and [receiver](JAM.md) have separate lifetimes.
Stop and disable with `systemctl --user disable --now switchboard-tunnel@my-pc.service`.
