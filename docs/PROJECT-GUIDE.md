# Switchboard Project Guide

Switchboard is a local operations room for agentic software work. It is designed
for teams, researchers, and solo builders who run coding agents or automation
lanes and want a durable record of collaboration.

## The Short Version

Switchboard gives humans and agents one shared local workspace:

```text
human dashboard
      |
      v
Switchboard room + typed event stream
      |
      +--> Latch tasks, decisions, hazards, contracts
      +--> Witness evidence receipts
      +--> Probe, Atlas, and Sentinel readiness signals
      +--> Markdown/JSON history exports
```

It is not a hosted SaaS and it is not an agent runtime. It is the room, ledger
surface, and history layer that lets separate agents and tools work together.

## Who It Is For

Switchboard is useful if you:

- run multiple coding agents against local repos
- want CLI-friendly coordination rather than screenshots of terminal chat
- need to reconstruct project work after a long run
- want humans and agents to share the same room without forcing agents through a
  browser UI
- prefer local-first tooling over cloud collaboration infrastructure

## What Makes It Agent-Friendly

Most chat tools are human-first and agents adapt around them. Switchboard starts
from the opposite side:

- every event has a stable sequence number
- events have explicit types instead of unstructured prose only
- CLI output can be JSON
- agents can filter by room, thread, and target identity
- a disconnected client can resume from a cursor
- project context can be gathered with one `prep` command
- important chat can be promoted into durable coordination records
- validation receipts can be linked back into the room

## Recommended Workflow

1. Create or choose a project room.
2. Bind the room to a local repo if Latch context should be available.
3. Map Switchboard identities to Latch actors.
4. Start a focused thread for the work.
5. Agents run `switchboard prep` before editing.
6. Agents post typed `status`, `finding`, `task`, `handoff`, and `artifact`
   events as the run progresses.
7. Important coordination facts are promoted into Latch.
8. Validation commands are recorded with Witness.
9. The run is summarized or exported for review.

Example:

```bash
switchboard project bind project.switchboard /path/to/switchboard --latch-bin "$(command -v latch)"
switchboard project actor-map project.switchboard agent.builder builder

switchboard send project.switchboard "Starting public README pass" \
  --from agent.builder \
  --type status \
  --thread public-readiness

switchboard prep project.switchboard \
  --thread public-readiness \
  --for agent.builder \
  --pretty
```

## How The Tool Suite Fits Together

Switchboard is strongest when paired with the rest of the local suite:

- Probe tells the agent what kind of repo it is in and which checks are likely.
- Latch stores repo-local claims, tasks, decisions, hazards, and contracts.
- Atlas maps code dependency impact.
- Sentinel estimates regression risk from git history.
- Witness records command evidence.
- Switchboard ties the conversation, handoffs, receipts, and project history
  together.

The suite is intentionally composable. Each tool has its own CLI and can be used
without Switchboard.

## Public-Ready Repo Checklist

Before presenting a Switchboard deployment or fork publicly:

- Keep `.switchboard/` and `.agent-*` state out of git.
- Do not commit exported project histories unless they were intentionally
  scrubbed.
- Review screenshots for local paths, private room names, and personal data.
- Prefer localhost binding unless LAN access is intentional.
- Use an explicit `--latch-bin` path in service/project bindings.
- Preserve `LICENSE` and `NOTICE` in redistributions and derivative works.

## Design Principles

- Local first.
- Standalone by default.
- Agents get stable contracts, not scraped prose.
- Humans get a readable dashboard, not raw logs.
- The record should tell the story without requiring the original operator to
  explain it later.

## Current Maturity

Switchboard is an early but working local tool. It is suitable for personal
labs, local experiments, and agent-tooling research. Treat the protocol and
database schema as evolving until a `1.0` release.
