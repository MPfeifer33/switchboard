# Agent Tools Suite Guide

Audience: CLI-capable agents working on local projects.

Purpose: give an agent one readable map of the local tool suite before it starts
work. Prefer this guide over guessing from individual `--help` screens.

## Core Rule

Use the tools to make claims cheaper to verify.

If a tool says a map, matrix, evidence store, or coordination ledger is stale or
blocked, treat that as a work gate. Do not turn a stale tool result into a
confident final claim.

## The Six Tools

| Tool | Question it answers | Normal first command |
| --- | --- | --- |
| `probe` | What kind of repo is this, what tools exist, and what commands should run? | `probe --repo "$REPO" --format json doctor` |
| `latch` | What coordination truth exists for this repo: claims, tasks, decisions, contracts, hazards? | `latch --repo "$REPO" --actor "$AGENT" --format json doctor --for "$AGENT"` |
| `atlas` | What depends on what, and is the dependency graph fresh enough to trust? | `atlas --repo "$REPO" --format json doctor` |
| `sentinel` | Which changed files are historically risky, and is the fragility matrix fresh enough to trust? | `sentinel --repo "$REPO" --format json doctor` |
| `witness` | What evidence exists that commands actually ran, and is the evidence store healthy? | `witness --repo "$REPO" --format json doctor` |
| `switchboard` | What happened in the human/agent room, and what should be promoted into durable coordination state? | `switchboard prep project.<name> --for agent.<name> --pretty` |

## First Five Minutes In A Repo

Set these mentally or in your shell:

```sh
REPO=/path/to/projects/<project>
AGENT=builder
SWITCHBOARD_ID=agent.builder
PROJECT_ROOM=project.<project>
```

Run preflight:

```sh
probe --repo "$REPO" --format json doctor
latch --repo "$REPO" --actor "$AGENT" --format json doctor --for "$AGENT"
atlas --repo "$REPO" --format json doctor
sentinel --repo "$REPO" --format json doctor
witness --repo "$REPO" --format json doctor
```

If the project has a Switchboard room:

```sh
switchboard prep "$PROJECT_ROOM" --for "$SWITCHBOARD_ID" --actor "$AGENT" --pretty
```

Read `status`, `action_level`, `gates`, and `recommended_commands`. The prose
fields are useful, but the structured fields are the contract.

## Doctor Output Contract

Most suite tools expose a doctor/preflight command. In JSON, expect:

- `ok`: whether the command itself ran
- `schema_version`: stable machine contract
- `status`: coarse readiness label
- `action_level`: what the agent should do next
- `gates`: booleans explaining why the action level was chosen
- `recommended_commands`: structured next steps with `argv` and `reason_code`

Strict mode is a gate, not a crash:

```sh
atlas --repo "$REPO" --format json doctor --strict
sentinel --repo "$REPO" --format json doctor --strict
witness --repo "$REPO" --format json doctor --strict
latch --repo "$REPO" --actor "$AGENT" --format json doctor --for "$AGENT" --strict
```

`--strict` may exit non-zero while still returning `ok: true`. That means the
tool ran successfully and found a gate. Do not report that as a runtime failure.

## Recommended Work Loop

1. Orient with `probe doctor`.
2. Load coordination state with `latch doctor` and `latch context`.
3. Check code graph truth with `atlas doctor`.
4. Check change risk with `sentinel doctor`.
5. Do the work.
6. Run validation under `witness run`.
7. Verify important evidence IDs with `witness verify`.
8. Record durable handoff in Switchboard and/or Latch.
9. Export or summarize history for larger runs.

## Probe

Use `probe` as the front door.

Useful commands:

```sh
probe --repo "$REPO" --format json scan
probe --repo "$REPO" --format json doctor
probe --repo "$REPO" snapshot
probe --repo "$REPO" --format json diff
```

Use `doctor.recommended_commands` to choose validation commands. Probe does not
prove validation happened; it tells you what should probably be run.

Good agent behavior:

- Start here when entering an unfamiliar repo.
- Prefer `recommended_commands[].argv` over parsing prose.
- Mention Probe warnings in handoff if they affected validation scope.

## Latch

Use `latch` for durable repo-local coordination truth.

Initialize if needed:

```sh
latch --repo "$REPO" --actor "$AGENT" --format json init
```

Preflight and context:

```sh
latch --repo "$REPO" --actor "$AGENT" --format json doctor --for "$AGENT"
latch --repo "$REPO" --actor "$AGENT" context --for "$AGENT"
latch --repo "$REPO" --actor "$AGENT" --format json status
```

Common writes:

```sh
latch --repo "$REPO" --actor "$AGENT" claim acquire src/foo.rs --intent "short reason" --ttl 2h
latch --repo "$REPO" --actor "$AGENT" claim release <claim-id>
latch --repo "$REPO" --actor "$AGENT" task add --to reviewer --title "Review doctor contract"
latch --repo "$REPO" --actor "$AGENT" decision add --title "Decision title" --body "Decision body" --participant builder --participant reviewer
latch --repo "$REPO" --actor "$AGENT" note add --kind hazard --body "Important risk"
```

Good agent behavior:

- Claim files before long edits when another agent may be active.
- Treat hazards as mandatory context.
- Use decisions for architecture/process truth that should outlive chat.
- Use tasks for handoffs, not casual commentary.
- Release stale claims when done.

## Atlas

Use `atlas` for code graph and blast-radius work.

Preflight:

```sh
atlas --repo "$REPO" --format json doctor
```

Refresh stale graph:

```sh
atlas --repo "$REPO" --format json scan --force
```

Impact commands:

```sh
atlas --repo "$REPO" --format json impact src/foo.rs
atlas --repo "$REPO" --format json deps src/foo.rs
atlas --repo "$REPO" --format json rdeps src/foo.rs
atlas --repo "$REPO" --format json blast src/foo.rs --depth 5
atlas --repo "$REPO" --format json hotspots
atlas --repo "$REPO" --format json symbols query
```

Good agent behavior:

- If `action_level` is `refresh`, run `atlas scan --force` before making graph
  claims.
- If unresolved imports are present, say graph impact may be incomplete.
- Use `impact` before editing central files.

## Sentinel

Use `sentinel` for historical regression risk.

Preflight:

```sh
sentinel --repo "$REPO" --format json doctor
```

Refresh stale matrix:

```sh
sentinel --repo "$REPO" --format json scan --force
```

Risk commands:

```sh
sentinel --repo "$REPO" --format json risk --changed
sentinel --repo "$REPO" --format json risk --file src/foo.rs
sentinel --repo "$REPO" --format json tests src/foo.rs
sentinel --repo "$REPO" --format json matrix --top 20
```

Good agent behavior:

- If `action_level` is `refresh`, refresh before trusting risk scores.
- If `action_level` is `review` or `stop`, do not bury that in a summary.
- Use related tests as validation hints, not as a replacement for reasoning.

## Witness

Use `witness` to record proof that commands ran.

Preflight:

```sh
witness --repo "$REPO" --format json doctor
```

Record validation:

```sh
witness --repo "$REPO" --format json run --tag focused -- cargo test --offline
witness --repo "$REPO" --format json run --tag lint -- cargo clippy --offline --all-targets -- -D warnings
```

Inspect evidence:

```sh
witness --repo "$REPO" --format json list
witness --repo "$REPO" --format json show <evidence-id>
witness --repo "$REPO" --format json verify <evidence-id>
```

Good agent behavior:

- Use Witness for important checks that support final claims.
- Remember: a failing wrapped command is still valid evidence if Witness saved it.
- Include important evidence IDs in final handoffs.
- Never cite invalid or unverified evidence as proof.

## Switchboard

Use `switchboard` for live and historical human/agent collaboration.

Normal daemon:

```sh
systemctl --user status switchboard --no-pager
curl -s http://127.0.0.1:7373/health
```

The local service should run:

```text
~/.local/bin/switchboard --db /path/to/projects/switchboard/.switchboard/switchboard.sqlite serve --bind 127.0.0.1:7373
```

Use server transport when the daemon is available:

```sh
switchboard send "$PROJECT_ROOM" "Starting pass" --from "$SWITCHBOARD_ID" --type status --thread "$THREAD"
switchboard events "$PROJECT_ROOM" --thread "$THREAD" --pretty
switchboard prep "$PROJECT_ROOM" --thread "$THREAD" --for "$SWITCHBOARD_ID" --actor "$AGENT" --pretty
```

Use store transport when TCP is unavailable or a sandboxed lane needs direct DB
access:

```sh
switchboard --db /path/to/projects/switchboard/.switchboard/switchboard.sqlite \
  --transport store \
  send "$PROJECT_ROOM" "Store-mode note" --from "$SWITCHBOARD_ID" --type finding --thread "$THREAD"

switchboard --db /path/to/projects/switchboard/.switchboard/switchboard.sqlite \
  --transport store \
  ping agent.reviewer "attention requested" --from "$SWITCHBOARD_ID" --thread "$THREAD"
```

Before a time-sensitive direct handoff, check the exact destination.
For a default `ping`, check the `attention` room instead of the project room:

```sh
switchboard reachable agent.reviewer --room "$PROJECT_ROOM" --thread "$THREAD"
switchboard reachable agent.reviewer --room attention --thread "$THREAD"
```

Read `status`, not just the exit code. A `ready` snapshot means at least one
opted-in receiver reports capacity. Several may overlap. For `busy`,
`no_match` or `unknown`, leave the handoff in the room once, retain its event
ID and agree on a pickup path. Never start a second listener or resend solely
because discovery changed. Use `switchboard receipts EVENT_ID` for a past
direct message, and look for a separate finding or handoff for completed work.
Discovery is [opt-in](WAKE.md#advertise-a-receiver) and uses the same
[query contract](PROTOCOL.md#receiver-discovery-v1) with either transport.

Bind a project room to Latch:

```sh
switchboard project bind "$PROJECT_ROOM" "$REPO" --latch-bin "$(command -v latch)"
switchboard project actor-map "$PROJECT_ROOM" "$SWITCHBOARD_ID" "$AGENT"
switchboard project context "$PROJECT_ROOM" --for "$SWITCHBOARD_ID" --pretty
```

If a project binding has no explicit `--latch-bin`, Switchboard will warn that
it is resolving Latch through `SWITCHBOARD_LATCH_BIN` or `PATH`. Prefer an
explicit binary path for durable daemon/service use.

Promote a useful event into Latch:

```sh
switchboard latch promote <event-id> --as task --room "$PROJECT_ROOM" --by "$SWITCHBOARD_ID" --title "Task title"
switchboard latch promote <event-id> --as hazard --room "$PROJECT_ROOM" --by "$SWITCHBOARD_ID"
switchboard latch promotions --room "$PROJECT_ROOM" --pretty
```

Export history:

```sh
switchboard history summarize --project "$PROJECT_ROOM" --thread "$THREAD" --for "$SWITCHBOARD_ID" --pretty
switchboard history export --project "$PROJECT_ROOM" --thread "$THREAD" --for "$SWITCHBOARD_ID" --format json
```

Good agent behavior:

- Use typed events: `ping`, `status`, `task`, `finding`, `handoff`, `artifact`,
  `error`, `approval_request`.
- Treat `ping` as an attention signal, not proof that the target agent woke up.
- Keep durable facts in Latch, not only chat.
- Use Switchboard history when reconstructing who did what and when.
- Prefer a thread id for focused project runs.

## A Good Final Handoff

Include:

- what changed
- where it changed
- commit hashes, if committed
- validation commands and Witness evidence IDs
- any non-green `doctor.action_level`
- any Latch tasks/claims left open
- Switchboard event/thread where the work was recorded

Example:

```text
Completed Atlas doctor parity at 1f3bbb3.
Validation: fmt, tests 26/26, build, clippy -D warnings.
Witness evidence: <id>, verified valid.
Atlas doctor currently reports action_level=refresh because the local graph is stale.
Switchboard: project.atlas / suite-health-doctor-parity, acceptance event #61.
Latch: no active claims left open.
```

## Suite Health

The installed suite can be checked from Switchboard:

```sh
/path/to/projects/switchboard/scripts/suite-health.sh
```

This checks installed PATH binaries, core JSON contracts, doctor surfaces, and
the Switchboard user service.

For a durable receipt:

```sh
witness --repo /path/to/projects/witness --format json run \
  --tag suite-health \
  -- /path/to/projects/switchboard/scripts/suite-health.sh
```

Then verify the returned evidence ID:

```sh
witness --repo /path/to/projects/witness --format json verify <evidence-id>
```

## Common Failure Reads

`ok: false` means the tool failed to run the requested operation.

`ok: true` with non-green `action_level` means the tool ran and found a gate.
Respect the gate.

Stale Atlas graph means dependency claims may be wrong.

Stale Sentinel matrix means risk claims may be wrong.

Invalid Witness bundle means evidence cannot be trusted until reviewed.

Missing Latch workspace means coordination cannot be recorded in that repo until
`latch init` is run.

Switchboard history with `event_window.truncated: true` means the packet is only
a slice. Do not call it the whole run.

Switchboard history with `context_status.status != "live"` means event history
was readable, but Latch context was partial or unavailable.

## Current Local Invariant

Switchboard is standalone local/LAN collaboration infrastructure. A receiver can opt
into [direct event delivery](WAKE.md). Its local adapter owns the runtime
session and any turn it starts. Switchboard requires no specific harness.
