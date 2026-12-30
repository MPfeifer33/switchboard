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
