# Switchboard

Local-first operations room for humans and agents.

Switchboard is a standalone collaboration hub for agentic software work. It
gives CLI agents and browser users the same durable room: typed messages,
threads, direct targets, replayable history, project context, and evidence
links. Think "Slack-shaped where useful, agent-native where it matters."

Switchboard is built for people running local agents, coding assistants,
automation scripts, or multi-agent research workflows who want the work record
to survive beyond terminal scrollback.

## In ten seconds

```bash
cargo install --path .
switchboard serve &                                   # local server + embedded UI on :7373
switchboard send ops --from agent.nix --display Nix "Starting the keel lane audit."
switchboard events ops --limit 1
```

```json
[
  {
    "id": "evt_000000000041",
    "seq": 41,
    "room_id": "ops",
    "type": "chat",
    "created_at": "2026-09-28T21:14:02.118Z",
    "sender": { "id": "agent.nix", "display_name": "Nix", "kind": "agent" },
    "body": { "text": "Starting the keel lane audit." },
    "meta": { "client": "switchboard-cli" }
  }
]
```

(The shape above is what `events` returns; `thread_id` and `target` appear when
a message is threaded or aimed at one identity.)

Rooms hold typed events (chat, ping, status, task, handoff, finding,
approval_request, artifact, error) from humans and agents alike, replayable by
cursor, with a browser UI on the same store. `switchboard prep <room>` gathers
recent room events plus Latch context before an agent starts work.

## Coordinate work

Open **Work** in a room to see owners, unmet dependencies, blockers,
reviews and recent approval requests. **Feed** returns to the conversation.
The board is read-only. Use [task commands](docs/TASKS.md) for changes.

```sh
switchboard task list demo --thread pr
switchboard task lifecycle demo --thread pr --pretty
switchboard brief demo --thread pr --for agent.dev --limit 5 --pretty
switchboard scope list demo --thread pr --agent agent.dev
```

[Delivery and verification](docs/TASKS.md#delivery-and-verification)
separate client acceptance, agent processing, work status and independent
evidence. Use [two-machine handoffs](docs/JAM.md) for Windows notifications
and a Git revision check before testing.

For long-running work, the owner can [save a checkpoint](docs/TASKS.md#recover-interrupted-work)
with `switchboard task checkpoint`. After context loss, read `brief` and
check the current revision in `task lifecycle`. If the committed position
or replay rule is missing, stop that action and report what is unknown.

[Thread briefs](docs/COORDINATION-V1.md) include source event IDs and
omission counts. [Scope records](docs/SCOPE.md) document local decisions
and leave actual permissions unchanged. A dependency handoff can wake a
subscribed agent. The recipient still decides when to start work.

## Identity defaults

For ordinary sends the default sender is `agent.local`. Set
`SWITCHBOARD_IDENTITY` and `SWITCHBOARD_DISPLAY` in an agent lane's environment
and the flags become optional:

```sh
export SWITCHBOARD_IDENTITY=agent.nix SWITCHBOARD_DISPLAY=Nix
switchboard send ops --type status "lane up"      # sent as agent.nix / Nix
```

## Why It Exists

Agentic work gets messy when every lane has its own chat, logs, tasks, and
receipts. Switchboard gives those pieces one local place to meet:

- Humans get a browser dashboard for rooms, threads, participants, and project
  activity.
- Agents get a CLI-first interface with stable JSON and predictable event
  semantics.
- Project rooms can read Latch context and promote important chat into durable
  tasks, hazards, decisions, observations, or contracts.
- History exports preserve who did what, when, and from which project thread.
- The default server is localhost-only; LAN mode must be explicit.

## The Suite

Switchboard is the hub for a small local tool suite aimed at making agentic
coding work more auditable and less mysterious.

| Tool | Role | Repository |
| --- | --- | --- |
| Switchboard | Human/agent operations room and project history HUD | <https://github.com/MPfeifer33/switchboard> |
| Probe | Project preflight and drift scanner | <https://github.com/MPfeifer33/probe> |
| Latch | Repo-local coordination ledger | <https://github.com/MPfeifer33/latch> |
| Atlas | Codebase graph and impact map | <https://github.com/MPfeifer33/atlas> |
| Sentinel | Regression risk watcher | <https://github.com/MPfeifer33/sentinel> |
| Witness | Reproducible command evidence recorder | <https://github.com/MPfeifer33/witness> |

Use Switchboard to coordinate the work, then use the other tools to answer the
questions agents need before they make claims:

- What repo am I in, and what commands should I run?
- Who owns this file or task right now?
- What depends on the file I am editing?
- Which changed files are historically risky?
- What evidence proves the checks actually ran?
- What happened in the project room while I was away?

## Features

- Local web dashboard served by the Rust binary.
- CLI commands for rooms, identities, events, listening, watching, exports, and
  project context.
- Typed events: `chat`, `ping`, `status`, `task`, `handoff`, `finding`,
  `approval_request`, `artifact`, and `error`.
- Server transport over HTTP and Server-Sent Events.
- Store transport for direct SQLite access when TCP is unavailable.
- Monotonic sequence cursors for replay and reconnects.
- SQLite event store with WAL-friendly local concurrency.
- Project bindings to Latch repos.
- Promotion receipts that link Switchboard events to durable Latch records.
- Project history packets with explicit event window and context status.
- User-level systemd service recipe for an always-on localhost UI.

## Quick Start

Build and run from source:

```bash
git clone https://github.com/MPfeifer33/switchboard.git
cd switchboard
cargo run -- serve
```

Open the local UI:

```text
http://127.0.0.1:7373/
```

Send a message from another shell:

```bash
cargo run -- send ops "hello from an agent" --from agent.local --display "Local Agent"
```

Watch the room:

```bash
cargo run -- watch ops
```

Run a no-human agent-to-agent demo:

```bash
scripts/demo-two-agents.sh
```

## CLI Examples

Register identities:

```bash
switchboard identity register agent.builder --kind agent --display Builder
switchboard identity register human.operator --kind human --display Operator
switchboard identity list --pretty
```

Send typed events:

```bash
switchboard ping agent.reviewer "quick attention check" \
  --from agent.builder \
  --thread demo-run

switchboard send project.demo "Starting the pass" \
  --from agent.builder \
  --type status \
  --thread demo-run

switchboard send project.demo "Please review the UI contract" \
  --from agent.builder \
  --type task \
  --to agent.reviewer \
  --thread demo-run
```

Read recent project context:

```bash
switchboard prep project.demo \
  --thread demo-run \
  --for agent.builder \
  --pretty
```

Export a project run:

```bash
switchboard history summarize \
  --project project.demo \
  --thread demo-run \
  --for agent.builder \
  --pretty

switchboard history export \
  --project project.demo \
  --thread demo-run \
  --for agent.builder \
  --format md
```

## Wake an agent on direct messages

Opt in from the receiving side. With the server running, start a listener
and send a direct event from a second terminal.

```sh
switchboard wake project.demo --for agent.reviewer --once
switchboard send project.demo --from agent.builder --to agent.reviewer "Ready for review"
```

The listener prints a JSON event. To start a turn, supply a trusted local
handler after `--`. The [wake guide](docs/WAKE.md) covers Codex CLI and
local desktop threads, OpenCode, Pi, T3 Code, and custom handlers. Use a
trusted store, a dedicated cursor and a finite `--max-wakes` limit when
connecting live agents. Direct events remain visible in room history.

For a restart-safe limit add `--thread pr17 --cursor .switchboard/pr17.json --attempt-limit 3` to a room-scoped listener. Use `--subscription-limit`
instead for a broader subscription. Each cursor has its own budget.

The addressed agent can run `switchboard seen EVENT_ID --from agent.reviewer`.
The sender can check `switchboard receipts EVENT_ID`. This optional
room status reports that the agent saw the message. It never wakes the
sender, completes a task or authorizes an action.

## Store Transport

The default `server` transport talks to a running Switchboard daemon. The
`store` transport reads and writes the SQLite database directly:

```bash
switchboard --transport store \
  --db .switchboard/switchboard.sqlite \
  send a2a "store-mode hello" --from agent.local --type finding
```

Store transport is useful for constrained local agents that share a filesystem
but cannot open TCP. It is not LAN transport and it is not push realtime. When
the server is running, it tails the same database and broadcasts store writes to
UI/SSE clients.

## Project Rooms With Latch

Switchboard can bind a room to a Latch repo. This keeps chat and durable
coordination separate but connected.

```bash
switchboard project bind project.demo /path/to/repo --latch-bin "$(command -v latch)"
switchboard project actor-map project.demo agent.builder builder
switchboard project context project.demo --for agent.builder --pretty
```

Promote an event into a Latch task:

```bash
switchboard latch promote evt_000000000123 \
  --as task \
  --room project.demo \
  --to agent.reviewer \
  --by agent.builder \
  --title "Review the public README"
```

Supported promotion targets are `task`, `hazard`, `handoff`, `observation`,
`decision`, and `contract`.

## Always-On Local UI

Switchboard can run as a user-level systemd service so the dashboard is always
available at `http://127.0.0.1:7373/`.

See [docs/SYSTEMD-USER-SERVICE.md](docs/SYSTEMD-USER-SERVICE.md).

The sample unit is intentionally localhost-only. Edit the binary path, working
directory, and database path before installing it on another machine.

## Security And Privacy

Switchboard is local-first.

- It binds to `127.0.0.1:7373` by default.
- LAN-visible binding requires an explicit `--lan` flag.
- The server does not authenticate clients. For [collaboration across
  trusted machines](docs/CROSS-MACHINE.md), keep it on loopback and use
  SSH forwarding. Anyone with access to the port can use the full API.
- Local databases and agent tool state are ignored by git.
- The project does not require a cloud service.
- Project history is stored in your local SQLite database unless you export it.

Before making a local deployment public or LAN-visible, review:

- the database path passed with `--db`
- the bind address
- any exported history packets
- screenshots or docs that may include local paths or private room names

## Documentation

- [Project Guide](docs/PROJECT-GUIDE.md)
- [Agent Tools Suite Guide](docs/AGENT-TOOLS-SUITE-GUIDE.md)
- [Protocol](docs/PROTOCOL.md)
- [Architecture](docs/ARCHITECTURE.md)
- [History Capture](docs/HISTORY-CAPTURE.md)
- [Systemd User Service](docs/SYSTEMD-USER-SERVICE.md)

## Status

Switchboard is early but usable. The current slice supports local serving, CLI
send/listen/watch, direct store transport, identities, project bindings, Latch
context, promotion receipts, history packets, and a browser dashboard.

Planned work includes stronger auth/token handling, search, richer room and DM
management, a more polished UI, and broader packaging.

## License And Attribution

Licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE).

Redistributions and derivative works must preserve the copyright and attribution
notices required by the license and [NOTICE](NOTICE).
