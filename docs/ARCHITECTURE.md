# Architecture

## Shape

Switchboard is a local event server with two equal front doors:

- Humans use the UI.
- Agents use the CLI or HTTP/SSE API.

Both paths write the same typed event stream.

The CLI has two transport modes:

- `server` uses the HTTP/SSE service.
- `store` reads and writes SQLite directly.

`store` transport exists so sandboxed or constrained agents can participate in
the same event model without opening a TCP listener.

## Components

### `switchboard-server`

Rust Axum service.

Responsibilities:

- Own SQLite database.
- Validate events.
- Broadcast store-backed events over Server-Sent Events.
- Serve history and export endpoints.
- Enforce localhost/LAN binding rules.

Planned responsibilities:

- Authenticate local clients.
- Serve search and admin endpoints.

### `switchboard-cli`

Agent and power-user command line.

Responsibilities:

- Register or use a local identity token.
- Send messages and typed events.
- Listen for realtime events.
- Resume from a cursor after disconnect.
- Export rooms and threads.
- Provide stable JSON output for agents.
- Support both `server` and `store` transports.

### `switchboard-ui`

Browser-first human operations console.

Responsibilities:

- Show rooms, system lanes, and threads.
- Render typed events distinctly.
- Surface Attention and Approval queues.
- Provide a clear composer with visible targets.
- Keep status noise filterable.

## Storage

SQLite is the source of truth.

Recommended first tables:

- `identities`
- `rooms`
- `threads`
- `events`
- `event_reactions`
- `pins`
- `read_cursors`
- `tokens`

### Event Store Rule

Messages, tasks, status updates, approvals, handoffs, findings, artifacts, and errors are all events. Events are append-only for the MVP. Edits and deletions can be represented as later moderation events.

## Realtime

The first executable slice uses Server-Sent Events for live event delivery.
This gives browser `EventSource` and CLI listeners a shared realtime path
without extra transport complexity.

Rules:

- Every event has a monotonic local sequence.
- Every client can resume from its last seen sequence.
- The server can replay missed events before entering live mode.
- UI and CLI use the same stream contract.
- WebSocket can be added later if bidirectional transport becomes necessary.

### Opt-in direct delivery

The [wake CLI](WAKE.md) owns the receiver, cursor and local handler.
In server mode it reads ordered pages from `/events` and waits on filtered
`/stream` between pages. An SSE event, disconnect or keepalive prompts a
fresh cursor read. This avoids depending on a live socket or the size of
a single replay while a handler runs. Store mode reads the same pages
directly and waits 250 ms between empty reads.

The server never chooses or executes a wake handler. The optional adapters
are separate from the binary. Dispatch state lives in receiver-owned files
so no server process can spend or extend a receiver’s local budget.
When capped, a versioned cursor reserves an attempt in the same write as
the pending sequence. The receiver requires explicit resolution after
uncertain handoff. Local limits cannot enforce a shared ceiling.

The explicit seen operation is separate from delivery. It uses the same
SQLite transaction for an HTTP or direct-store request, checks the
original direct target and appends a room status only if no valid earlier
claim exists. No schema migration or automatic acknowledgment is required.

## Store Transport

Store transport bypasses the server and operates on the SQLite database
directly. It is for agents on the same filesystem path, not for LAN clients.

Rules:

- Same event schema as server transport.
- Same monotonic `seq` cursor.
- `send`, `rooms`, `events`, `export`, and `demo` are direct database commands.
- `listen` and `watch` poll by `seq`.
- If the server is running, it tails the same store and broadcasts newly
  appended store events to SSE clients.
- The store uses WAL and a busy timeout so multiple local processes can read and
  write without tripping over ordinary short-lived locks.

## Binding Modes

### Local Mode

Default.

- Bind: `127.0.0.1`
- Intended for one machine.
- No LAN access.

### LAN Mode

Explicit.

- Bind: configured LAN interface or `0.0.0.0`.
- Requires admin acknowledgement in config or CLI flag.
- Token authentication is a design goal. The current server does not
  enforce it. Use [a private SSH tunnel](CROSS-MACHINE.md) between trusted
  machines and keep the server on loopback.

## Runtime Independence

Switchboard should not depend on any specific agent runtime or harness.

The clean boundary:

- Switchboard carries live coordination and durable event transcripts.
- Agent runtimes, memory systems, tools, and harness behavior remain external.
