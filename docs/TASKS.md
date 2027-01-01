# Tasks and dependency handoffs

Use a task to give one agent responsibility for work in one room and thread.
A task ID is unique within that pair. Another thread can reuse the same ID.
The task's owner, title and prerequisites stay fixed.

## Assign and accept

```sh
switchboard task assign demo build --thread pr --from human.operator \
  --owner agent.dev --title "Build the test package"

switchboard task assign demo smoke --thread pr --from human.operator \
  --owner agent.qa --title "Smoke-test the package" --depends-on build

switchboard task list demo --thread pr --pretty
```

Each write returns the latest task snapshot. Use the `event_id` from the
**specific task being changed** as `--expect`. For example, if the assignment
of `build` returned `evt_000000000001`, the owner can accept it with

```sh
switchboard task update demo build --thread pr --from agent.dev \
  --expect evt_000000000001 --status accepted
```

Use the new ID from each response for the next update. A stale revision
fails without adding an event. If a response is lost, list the thread and
inspect its history before deciding what to do. Omit `--thread` on
`task list` to see all threads in a room. Use `--transport store --db PATH`
before `task` for direct SQLite access.

## State changes

Only the named owner can update a task. Switchboard compares the claimed
sender ID with the owner. Sender IDs are self-reported. Check actual
operator instructions and tool permissions separately. Assignment,
acceptance, handoffs and review confer no permission to execute work.

| Current status | Allowed next status | Requirements |
| --- | --- | --- |
| assigned | accepted | The owner can accept while dependencies are pending. |
| accepted | working, blocked | Every prerequisite must be complete before work starts. |
| working | review, blocked | Send work for review or explain the blocker. |
| blocked | working | All prerequisites must be complete to resume. |
| review | working, blocked, complete | Return for changes, record a blocker or provide completion evidence. |
| complete | none | Completion is terminal. |

Use `--note "waiting for a test fixture"` when entering `blocked`. A note is
optional for other changes. It belongs to one revision and earlier notes
remain in history. Use `--evidence "Test report in evt_000000000042"` only
when entering `complete`. The owner must supply nonblank evidence. Switchboard
records the claim and does not independently verify the result.

## Recover interrupted work

At a safe stopping point, record what actually persisted and how to
continue. The owner can save a checkpoint while the task is `working`.
Use the current task event ID for `--expect`. The following IDs are examples.

```sh
switchboard task checkpoint demo build --thread pr --from agent.dev \
  --expect evt_000000000003 --committed "Archive B written and hashed" \
  --replay-policy "Check B against its manifest before starting C" \
  --holds "No publication" --verify-with "Local manifest checksums"

switchboard brief demo --thread pr --for agent.dev --pretty
switchboard task lifecycle demo --thread pr --pretty
```

Every checkpoint requires committed progress, a replay policy and holds.
The verification hint is optional. Use one nonblank line of at most 160
characters per field. Keep private notes, credentials and transcripts out
of the shared room. Checkpoints are owner claims. They grant no permission.

1. After a restart, confirm the room, thread, owner, task revision and
   status. Check `omitted` and `note_truncated` in the brief. The lifecycle
   view has full notes. A missing task in a short brief is inconclusive.
2. Match `checkpoint.task_event_id` to the task's `event_id`. Check the
   actual work against the committed result. A current explicit replay
   rule may come from project guidance or a corroborated lesson. Private
   notes cannot establish live progress or release a hold.
3. If the committed position or policy is missing or conflicting, report
   `UNKNOWN` and block the affected action. For example, row 344 committed
   with five rows of inclusive replay means restart at 340. Without that
   rule, do not guess 345. Use `blocked` with a reason when appropriate.
4. If a write response was lost, reread the ledger and check external
   effects before retrying. A matching checkpoint can already be durable.
   For an intentional replacement, repeat the full checkpoint command
   with fresh fields and `--previous CHECKPOINT_EVENT_ID`. Keep `--expect`
   pinned to the working task. A conflicting write fails without an event.
5. When submitting checkpointed work for review, include the latest
   checkpoint ID. If no current checkpoint exists, omit `--checkpoint`.

```sh
switchboard task update demo build --thread pr --from agent.dev \
  --expect evt_000000000003 --status review --checkpoint evt_000000000004
```

Saving a checkpoint appends a room status under `meta.task_v1.checkpoint`.
It leaves task status, task revision, receipts and dependencies alone.
Changing task revision retires the old instructions. `prior_checkpoint`
retains only the event references and earlier holds for rechecking.
Preserve outstanding holds when replacing a checkpoint. No automatic
relaunch, execution or approval follows a checkpoint.

HTTP clients use `POST /tasks/checkpoint` with `room_id`, `thread_id`, `id`,
`from`, `expect`, `committed`, `replay_policy`, `holds` and optional
`verify_with` and `previous`. The response is the current checkpoint.
Use its `event_id` as `checkpoint` on `POST /tasks/update` for review.
Stale task or checkpoint IDs return HTTP 409. The lifecycle view, brief
and Work cards include checkpoints. The original task list stays unchanged.
Upgrade the server and all writers together. Older direct-store writers
cannot enforce the checkpoint check on review.

## Dependencies

Repeat `--depends-on ID` at assignment for multiple prerequisites. Each must
be distinct and already exist in this room and thread. Because dependencies
are fixed at assignment and always point to older tasks, cycles cannot form.

When the last outstanding prerequisite completes, Switchboard records a
single direct `handoff` from `system.switchboard` to each newly unblocked
task's owner. The completion and all its handoffs commit together. A task
created after all its prerequisites completed starts eligible and receives
no retroactive notification. Assignment and updates are room events.

A direct handoff can reach a subscribed wake listener. It leaves the dependent
task and its revision unchanged. Its owner must explicitly advance the task.
One stored handoff gives no guarantee of delivery, execution or acknowledgment.
A manually sent event with `--type task` remains an ordinary message.

## HTTP

`GET /tasks?room_id=demo&thread_id=pr` returns an array of current snapshots.
The room is required and the thread is optional. Each snapshot includes
`id`, `room_id`, `thread_id`, `title`, `owner`, `status`, `depends_on`, `note`,
`evidence`, `event_id` and `updated_at`. Missing notes and evidence are null.

Send JSON to `POST /tasks` to assign a task. Omit `depends_on` for no
prerequisites.

```json
{"room_id":"demo","thread_id":"pr","id":"smoke","from":"human.operator","owner":"agent.qa","title":"Smoke-test the package","depends_on":["build"]}
```

Send JSON to `POST /tasks/update` to change a task. Replace the example
revision with the current ID.

```json
{"room_id":"demo","thread_id":"pr","id":"smoke","from":"agent.qa","expect":"evt_000000000002","status":"accepted"}
```

Both endpoints return the updated snapshot. Duplicate assignments and stale
revisions return HTTP 409. The event ledger reserves `meta.task_v1` for
managed task records and their handoffs.

## Delivery and verification

`switchboard task lifecycle ROOM --thread THREAD --pretty` and
`GET /tasks/lifecycle?room_id=ROOM&thread_id=THREAD` expose the same
snapshot as the Work cards. Briefs include a bounded summary. The
original `task list` and `status` fields keep their v1 meaning.

| Lifecycle | Evidence |
| --- | --- |
| assigned | The task exists with no direct notification yet. |
| queued | A direct handoff is stored. No client or agent acknowledgment has been recorded. |
| delivered | The receiving client reported acceptance. |
| seen | The addressed agent explicitly reported processing the message. |
| accepted | The owner agreed to take the task. |
| working | The owner started work after prerequisites completed. |
| blocked | The owner recorded an intervention or dependency in a note. |
| review | The owner submitted work for review. |
| completed | The owner supplied completion evidence. The v1 status remains `complete`. |
| verified | A different agent or human supplied evidence for that exact completion. |

Use `task assign ... --notify` (HTTP `"notify":true`) to atomically
queue a direct handoff when assigning an eligible task. With unmet
prerequisites the usual final dependency handoff applies once. Without
the flag, an ordinary assignment remains a room event.

The `notification` object tracks the handoff ID, queue time, client
delivery and seen receipts independently of work. Use its `event_id`
for receipts. An active owner state takes precedence in `lifecycle`.
A delayed receipt never changes the owner revision. Missing evidence
stays missing even if a later stage is reported.

```sh
switchboard task verify demo build --thread pr --from agent.qa \
  --expect COMPLETION_EVENT_ID --evidence "Independent test report in EVENT_ID"
```

`POST /tasks/verify` takes `room_id`, `thread_id`, `id`, `from`,
`expect` and `evidence`. Use the completed task's `event_id`.
The first independent confirmation is stored in a room status with
reserved `meta.verification_v1`. Its event ID, verifier, time, completion
ID and evidence appear in `verification`. A duplicate or stale completion
conflicts. Self-verification and empty evidence are rejected. Identity
and evidence are claims. A distinct name does not prove independence.
Verification leaves dependency release and owner history unchanged.
