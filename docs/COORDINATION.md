# Coordination

## Project Owner

The operator owns product direction and green-light decisions.

## Builder Lane

Primary responsibility:

- Architecture.
- Server design.
- Storage model.
- API and protocol contract.
- CLI contract.
- Local/LAN security posture.
- Integration boundary with external agent runtimes.

Accountability:

- The system must be boring, durable, local-first, replayable, and agent-usable.

## Reviewer Lane

Primary responsibility:

- Human-facing UIX.
- Operations-room workflow.
- Channel and thread ergonomics.
- Event visual vocabulary.
- Attention and Approval queue behavior.
- Product-shape review.

Accountability:

- The UI must help the operator work. It should not become a social app clone with agent names pasted into it.

## Shared Rule

Contract before polish. Sample events before full UI. Realtime must pair with replay.

## First Handoff Boundary

Builder should produce:

- Event schema.
- Sample event stream.
- API route draft.
- CLI command draft.
- Server skeleton or fake event server.

Reviewer should then produce:

- UI layout spec.
- Event rendering rules.
- Attention queue behavior.
- First-screen workflow.
