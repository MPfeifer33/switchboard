use anyhow::{anyhow, Context, Result};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{
        sse::{Event as SseEvent, KeepAlive, Sse},
        Html, IntoResponse, Response,
    },
    routing::get,
    Json, Router,
};
use chrono::{SecondsFormat, Utc};
use clap::{Parser, Subcommand, ValueEnum};
use futures_util::{stream, Stream, StreamExt};
use rusqlite::{params, Connection, Error as SqlError, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    convert::Infallible,
    fs,
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    net::SocketAddr,
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tokio::sync::broadcast;

const DEFAULT_BIND: &str = "127.0.0.1:7373";
const DEFAULT_SERVER: &str = "http://127.0.0.1:7373";
const DEFAULT_DB: &str = ".switchboard/switchboard.sqlite";
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(10);
const SQLITE_OPEN_RETRIES: usize = 12;
const EVENT_TYPES: &[&str] = &[
    "chat",
    "status",
    "task",
    "handoff",
    "finding",
    "approval_request",
    "artifact",
    "error",
];

#[derive(Parser, Debug)]
#[command(name = "switchboard")]
#[command(about = "Local-first operations room for humans and agents")]
struct Args {
    #[arg(long, global = true, default_value = DEFAULT_SERVER)]
    server: String,

    #[arg(long, global = true, default_value = DEFAULT_DB)]
    db: PathBuf,

    #[arg(long, global = true, value_enum, default_value = "server")]
    transport: TransportMode,

    #[command(subcommand)]
    command: Command,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
enum TransportMode {
    Server,
    Store,
}

#[derive(Subcommand, Debug)]
enum Command {
    #[command(about = "Run the local Switchboard server and embedded human UI")]
    Serve {
        /// Address to bind. Non-local addresses require --lan.
        #[arg(long, default_value = DEFAULT_BIND)]
        bind: String,

        /// Allow binding to a LAN-visible address.
        #[arg(long)]
        lan: bool,
    },
    #[command(about = "Send one typed event into a room")]
    Send {
        /// Room id, such as ops, a2a, or approvals.
        room: String,

        /// Message text. If omitted, stdin is used.
        text: Vec<String>,

        /// Stable sender id.
        #[arg(long = "from", default_value = "agent.local")]
        from_id: String,

        /// Human-readable sender name.
        #[arg(long)]
        display: Option<String>,

        /// Sender kind: agent, human, system, or device.
        #[arg(long, default_value = "agent")]
        kind: String,

        /// Event type: chat, status, task, handoff, finding, approval_request, artifact, or error.
        #[arg(long = "type", default_value = "chat")]
        event_type: String,

        /// Optional thread id.
        #[arg(long)]
        thread: Option<String>,

        /// Optional agent target id. Defaults to the room.
        #[arg(long)]
        to: Option<String>,

        /// Print human-readable output instead of JSON.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Stream events as JSONL, with optional cursor replay")]
    Listen {
        /// Optional room filter.
        room: Option<String>,

        /// Replay events after this sequence, then continue live.
        #[arg(long, visible_alias = "after-seq", default_value_t = 0)]
        after: i64,

        /// Filter to one thread id.
        #[arg(long)]
        thread: Option<String>,

        /// Filter to events addressed to this target id, such as agent.bjarn.
        #[arg(long = "for", visible_alias = "target")]
        for_id: Option<String>,

        /// Target kind for --for filters.
        #[arg(long, default_value = "agent")]
        target_kind: String,

        /// Print human-readable output instead of JSONL.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Human-readable alias for listen --pretty")]
    Watch {
        /// Optional room filter.
        room: Option<String>,

        /// Replay events after this sequence, then continue live.
        #[arg(long, visible_alias = "after-seq", default_value_t = 0)]
        after: i64,

        /// Filter to one thread id.
        #[arg(long)]
        thread: Option<String>,

        /// Filter to events addressed to this target id, such as agent.bjarn.
        #[arg(long = "for", visible_alias = "target")]
        for_id: Option<String>,

        /// Target kind for --for filters.
        #[arg(long, default_value = "agent")]
        target_kind: String,
    },
    #[command(about = "List known rooms")]
    Rooms {
        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Fetch historical events without staying connected")]
    Events {
        /// Optional room filter.
        room: Option<String>,

        /// Return events after this sequence.
        #[arg(long, visible_alias = "after-seq", default_value_t = 0)]
        after: i64,

        /// Maximum events to return.
        #[arg(long, default_value_t = 100)]
        limit: i64,

        /// Filter to one thread id.
        #[arg(long)]
        thread: Option<String>,

        /// Filter to events addressed to this target id, such as agent.bjarn.
        #[arg(long = "for", visible_alias = "target")]
        for_id: Option<String>,

        /// Target kind for --for filters.
        #[arg(long, default_value = "agent")]
        target_kind: String,

        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Export a room or thread")]
    Export {
        /// Thread id to export.
        #[arg(long)]
        thread: Option<String>,

        /// Room id to export.
        #[arg(long)]
        room: Option<String>,

        /// Export format: md for threads, json for rooms or threads.
        #[arg(long, default_value = "md")]
        format: String,
    },
    #[command(about = "Send a no-human two-agent demo exchange")]
    Demo {
        /// Room to use for the demo exchange.
        #[arg(long, default_value = "a2a-lab")]
        room: String,
    },
}

#[derive(Clone)]
struct AppState {
    store: Arc<Mutex<Store>>,
    tx: broadcast::Sender<SwitchEvent>,
    db_path: PathBuf,
    bind_mode: String,
}

struct Store {
    conn: Connection,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SenderInfo {
    id: String,
    kind: String,
    display_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TargetInfo {
    kind: String,
    id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SwitchEvent {
    id: String,
    seq: i64,
    room_id: String,
    thread_id: Option<String>,
    #[serde(rename = "type")]
    event_type: String,
    sender: SenderInfo,
    target: TargetInfo,
    created_at: String,
    body: Value,
    meta: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Room {
    id: String,
    name: String,
    created_at: String,
}

#[derive(Debug, Deserialize)]
struct CreateRoomRequest {
    id: String,
    name: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct CreateEventRequest {
    room_id: String,
    thread_id: Option<String>,
    #[serde(rename = "type")]
    event_type: Option<String>,
    sender: Option<SenderInfo>,
    target: Option<TargetInfo>,
    body: Option<Value>,
    meta: Option<Value>,
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct EventsQuery {
    room_id: Option<String>,
    thread_id: Option<String>,
    target_kind: Option<String>,
    target_id: Option<String>,
    after_seq: Option<i64>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct StreamQuery {
    room_id: Option<String>,
    thread_id: Option<String>,
    target_kind: Option<String>,
    target_id: Option<String>,
    after_seq: Option<i64>,
}

#[derive(Debug, Serialize)]
struct Health {
    status: &'static str,
    latest_seq: i64,
    bind_mode: String,
    db_path: String,
}

fn main() -> Result<()> {
    let args = Args::parse();
    match args.command {
        Command::Serve { bind, lan } => tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("failed to create Tokio runtime")?
            .block_on(serve(bind, args.db, lan)),
        Command::Send {
            room,
            text,
            from_id,
            display,
            kind,
            event_type,
            thread,
            to,
            pretty,
        } => cli_send(
            args.transport,
            &args.server,
            &args.db,
            room,
            text,
            from_id,
            display,
            kind,
            event_type,
            thread,
            to,
            pretty,
        ),
        Command::Listen {
            room,
            after,
            thread,
            for_id,
            target_kind,
            pretty,
        } => cli_listen(
            args.transport,
            &args.server,
            &args.db,
            room,
            after,
            thread,
            for_id,
            target_kind,
            pretty,
        ),
        Command::Watch {
            room,
            after,
            thread,
            for_id,
            target_kind,
        } => cli_listen(
            args.transport,
            &args.server,
            &args.db,
            room,
            after,
            thread,
            for_id,
            target_kind,
            true,
        ),
        Command::Rooms { pretty } => cli_rooms(args.transport, &args.server, &args.db, pretty),
        Command::Events {
            room,
            after,
            limit,
            thread,
            for_id,
            target_kind,
            pretty,
        } => cli_events(
            args.transport,
            &args.server,
            &args.db,
            room,
            after,
            limit,
            thread,
            for_id,
            target_kind,
            pretty,
        ),
        Command::Export {
            thread,
            room,
            format,
        } => cli_export(args.transport, &args.server, &args.db, thread, room, format),
        Command::Demo { room } => cli_demo(args.transport, &args.server, &args.db, room),
    }
}

async fn serve(bind: String, db_path: PathBuf, lan: bool) -> Result<()> {
    let addr: SocketAddr = bind
        .parse()
        .with_context(|| format!("invalid bind address `{bind}`"))?;
    if !lan && !addr.ip().is_loopback() {
        return Err(anyhow!(
            "refusing non-local bind `{bind}` without --lan; Switchboard is localhost-only by default"
        ));
    }

    let store = Store::open(&db_path)?;
    let latest_seq = store.latest_seq()?;
    let (tx, _) = broadcast::channel(1024);
    let state = AppState {
        store: Arc::new(Mutex::new(store)),
        tx,
        db_path: db_path.clone(),
        bind_mode: if addr.ip().is_loopback() {
            "local".to_string()
        } else {
            "lan".to_string()
        },
    };
    tokio::spawn(poll_store_for_broadcasts(state.clone(), latest_seq));

    let app = Router::new()
        .route("/", get(ui_index))
        .route("/health", get(health))
        .route("/rooms", get(list_rooms).post(create_room))
        .route("/events", get(list_events).post(create_event))
        .route("/stream", get(stream_events))
        .route("/export/thread/{thread_id}/md", get(export_thread_md))
        .route("/export/thread/{thread_id}/json", get(export_thread_json))
        .route("/export/room/{room_id}/json", get(export_room_json))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    eprintln!(
        "switchboard listening on http://{} ({}, latest seq {}, db {})",
        addr,
        if lan { "LAN enabled" } else { "local only" },
        latest_seq,
        db_path.display()
    );
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

async fn ui_index() -> Html<&'static str> {
    Html(include_str!("../ui/index.html"))
}

async fn health(State(state): State<AppState>) -> Response {
    let latest_seq = match state.store.lock() {
        Ok(store) => store.latest_seq().unwrap_or(0),
        Err(_) => 0,
    };
    Json(Health {
        status: "ok",
        latest_seq,
        bind_mode: state.bind_mode,
        db_path: state.db_path.display().to_string(),
    })
    .into_response()
}

async fn list_rooms(State(state): State<AppState>) -> Response {
    with_store(&state, |store| store.list_rooms())
        .map(Json)
        .into_response()
}

async fn create_room(
    State(state): State<AppState>,
    Json(req): Json<CreateRoomRequest>,
) -> Response {
    with_store(&state, |store| {
        store.create_room(&req.id, req.name.as_deref())
    })
    .map(Json)
    .into_response()
}

async fn list_events(State(state): State<AppState>, Query(q): Query<EventsQuery>) -> Response {
    let after = q.after_seq.unwrap_or(0);
    let limit = clamp_limit(q.limit.unwrap_or(100));
    with_store(&state, |store| {
        store.list_events(
            q.room_id.as_deref(),
            q.thread_id.as_deref(),
            q.target_kind.as_deref(),
            q.target_id.as_deref(),
            after,
            limit,
        )
    })
    .map(Json)
    .into_response()
}

async fn create_event(
    State(state): State<AppState>,
    Json(req): Json<CreateEventRequest>,
) -> Response {
    let event = match with_store(&state, |store| store.append_event(req)) {
        ApiResult::Ok(event) => event,
        ApiResult::Err(status, msg) => return (status, msg).into_response(),
    };
    Json(event).into_response()
}

async fn poll_store_for_broadcasts(state: AppState, mut last_seq: i64) {
    loop {
        let saw_events = broadcast_new_events(&state, &mut last_seq, 100)
            .map(|count| count > 0)
            .unwrap_or(false);
        tokio::time::sleep(Duration::from_millis(if saw_events { 50 } else { 250 })).await;
    }
}

fn broadcast_new_events(state: &AppState, last_seq: &mut i64, limit: i64) -> Result<usize> {
    let events = match state.store.lock() {
        Ok(store) => store.list_events(None, None, None, None, *last_seq, limit)?,
        Err(_) => return Err(anyhow!("store lock poisoned")),
    };
    let count = events.len();
    for event in events {
        *last_seq = event.seq;
        let _ = state.tx.send(event);
    }
    Ok(count)
}

async fn stream_events(
    State(state): State<AppState>,
    Query(q): Query<StreamQuery>,
) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let after = q.after_seq.unwrap_or(0);
    let rx = state.tx.subscribe();
    let replay = match state.store.lock() {
        Ok(store) => store
            .list_events(
                q.room_id.as_deref(),
                q.thread_id.as_deref(),
                q.target_kind.as_deref(),
                q.target_id.as_deref(),
                after,
                1000,
            )
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    let max_replay_seq = replay.last().map(|event| event.seq).unwrap_or(after);

    let replay_stream = stream::iter(replay.into_iter().map(sse_from_event));
    let live_room = q.room_id.clone();
    let live_thread = q.thread_id.clone();
    let live_target_kind = q.target_kind.clone();
    let live_target_id = q.target_id.clone();
    let live_stream = stream::unfold(
        (
            rx,
            live_room,
            live_thread,
            live_target_kind,
            live_target_id,
            max_replay_seq,
        ),
        |(mut rx, room, thread, target_kind, target_id, max_replay_seq)| async move {
            loop {
                match rx.recv().await {
                    Ok(event)
                        if live_event_matches(
                            &event,
                            room.as_deref(),
                            thread.as_deref(),
                            target_kind.as_deref(),
                            target_id.as_deref(),
                            max_replay_seq,
                        ) =>
                    {
                        return Some((
                            sse_from_event(event),
                            (rx, room, thread, target_kind, target_id, max_replay_seq),
                        ));
                    }
                    Ok(_) => continue,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        },
    );

    Sse::new(replay_stream.chain(live_stream)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("switchboard keepalive"),
    )
}

async fn export_thread_md(
    State(state): State<AppState>,
    Path(thread_id): Path<String>,
) -> Response {
    with_store(&state, |store| {
        store.export_markdown(None, Some(&thread_id))
    })
    .map(|md| {
        (
            [(
                axum::http::header::CONTENT_TYPE,
                "text/markdown; charset=utf-8",
            )],
            md,
        )
    })
    .into_response()
}

async fn export_thread_json(
    State(state): State<AppState>,
    Path(thread_id): Path<String>,
) -> Response {
    with_store(&state, |store| {
        store.list_events(None, Some(&thread_id), None, None, 0, 10_000)
    })
    .map(Json)
    .into_response()
}

async fn export_room_json(State(state): State<AppState>, Path(room_id): Path<String>) -> Response {
    with_store(&state, |store| {
        store.list_events(Some(&room_id), None, None, None, 0, 10_000)
    })
    .map(Json)
    .into_response()
}

fn sse_from_event(event: SwitchEvent) -> Result<SseEvent, Infallible> {
    let data = serde_json::to_string(&event).unwrap_or_else(|_| "{}".to_string());
    Ok(SseEvent::default()
        .event("switchboard.event")
        .id(event.seq.to_string())
        .data(data))
}

fn event_matches(
    event: &SwitchEvent,
    room: Option<&str>,
    thread: Option<&str>,
    target_kind: Option<&str>,
    target_id: Option<&str>,
) -> bool {
    let room_ok = room.map_or(true, |room| event.room_id == room);
    let thread_ok = thread.map_or(true, |thread| event.thread_id.as_deref() == Some(thread));
    let target_kind_ok = target_kind.map_or(true, |kind| event.target.kind == kind);
    let target_id_ok = target_id.map_or(true, |id| event.target.id == id);
    room_ok && thread_ok && target_kind_ok && target_id_ok
}

fn live_event_matches(
    event: &SwitchEvent,
    room: Option<&str>,
    thread: Option<&str>,
    target_kind: Option<&str>,
    target_id: Option<&str>,
    max_replay_seq: i64,
) -> bool {
    event.seq > max_replay_seq && event_matches(event, room, thread, target_kind, target_id)
}

enum ApiResult<T> {
    Ok(T),
    Err(StatusCode, String),
}

impl<T> ApiResult<T> {
    fn map<U>(self, f: impl FnOnce(T) -> U) -> ApiResult<U> {
        match self {
            ApiResult::Ok(value) => ApiResult::Ok(f(value)),
            ApiResult::Err(status, msg) => ApiResult::Err(status, msg),
        }
    }

    fn into_response(self) -> Response
    where
        T: IntoResponse,
    {
        match self {
            ApiResult::Ok(value) => value.into_response(),
            ApiResult::Err(status, msg) => (status, msg).into_response(),
        }
    }
}

fn with_store<T>(state: &AppState, f: impl FnOnce(&Store) -> Result<T>) -> ApiResult<T> {
    match state.store.lock() {
        Ok(store) => match f(&store) {
            Ok(value) => ApiResult::Ok(value),
            Err(err) => ApiResult::Err(StatusCode::BAD_REQUEST, err.to_string()),
        },
        Err(_) => ApiResult::Err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "store lock poisoned".to_string(),
        ),
    }
}

impl Store {
    fn open(path: &FsPath) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut last_error = None;
        for attempt in 0..SQLITE_OPEN_RETRIES {
            match Self::open_once(path) {
                Ok(store) => return Ok(store),
                Err(err) if is_sqlite_lock(&err) => {
                    last_error = Some(err);
                    thread::sleep(sqlite_retry_delay(attempt));
                }
                Err(err) => return Err(err),
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow!("failed to open SQLite store")))
    }

    fn open_once(path: &FsPath) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(SQLITE_BUSY_TIMEOUT)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let store = Self { conn };
        store.init()?;
        Ok(store)
    }

    fn init(&self) -> Result<()> {
        self.conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS rooms (
              id TEXT PRIMARY KEY,
              name TEXT NOT NULL,
              created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS events (
              seq INTEGER PRIMARY KEY AUTOINCREMENT,
              room_id TEXT NOT NULL,
              thread_id TEXT,
              event_type TEXT NOT NULL,
              sender_id TEXT NOT NULL,
              sender_kind TEXT NOT NULL,
              sender_display_name TEXT NOT NULL,
              target_kind TEXT NOT NULL,
              target_id TEXT NOT NULL,
              created_at TEXT NOT NULL,
              body_json TEXT NOT NULL,
              meta_json TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_events_room_seq ON events(room_id, seq);
            CREATE INDEX IF NOT EXISTS idx_events_thread_seq ON events(thread_id, seq);
            CREATE INDEX IF NOT EXISTS idx_events_target_seq ON events(target_kind, target_id, seq);
            "#,
        )?;
        self.create_room("ops", Some("Operations"))?;
        self.create_room("attention", Some("Attention"))?;
        self.create_room("approvals", Some("Approvals"))?;
        self.create_room("a2a", Some("A2A"))?;
        self.create_room("incidents", Some("Incidents"))?;
        self.create_room("handoffs", Some("Recent Handoffs"))?;
        Ok(())
    }

    fn latest_seq(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |row| {
                row.get(0)
            })?)
    }

    fn create_room(&self, id: &str, name: Option<&str>) -> Result<Room> {
        validate_id(id, "room id")?;
        let created_at = now();
        let name = name.unwrap_or(id);
        self.conn.execute(
            "INSERT OR IGNORE INTO rooms (id, name, created_at) VALUES (?1, ?2, ?3)",
            params![id, name, created_at],
        )?;
        self.conn
            .query_row(
                "SELECT id, name, created_at FROM rooms WHERE id = ?1",
                params![id],
                room_from_row,
            )
            .map_err(Into::into)
    }

    fn list_rooms(&self) -> Result<Vec<Room>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name, created_at FROM rooms ORDER BY id")?;
        let rooms = stmt
            .query_map([], room_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rooms)
    }

    fn append_event(&self, req: CreateEventRequest) -> Result<SwitchEvent> {
        validate_id(&req.room_id, "room id")?;
        if let Some(thread_id) = &req.thread_id {
            validate_id(thread_id, "thread id")?;
        }
        self.create_room(&req.room_id, None)?;

        let event_type = normalize_event_type(req.event_type.as_deref().unwrap_or("chat"))?;
        let sender = req.sender.unwrap_or(SenderInfo {
            id: "agent.local".to_string(),
            kind: "agent".to_string(),
            display_name: "agent.local".to_string(),
        });
        validate_id(&sender.id, "sender id")?;
        validate_id(&sender.kind, "sender kind")?;
        let target = req.target.unwrap_or(TargetInfo {
            kind: "room".to_string(),
            id: req.room_id.clone(),
        });
        validate_id(&target.kind, "target kind")?;
        validate_id(&target.id, "target id")?;

        let body = match (req.body, req.text) {
            (Some(body), _) => body,
            (None, Some(text)) => json!({ "text": text }),
            (None, None) => json!({ "text": "" }),
        };
        let meta = req.meta.unwrap_or_else(|| json!({}));
        let created_at = now();
        let body_json = serde_json::to_string(&body)?;
        let meta_json = serde_json::to_string(&meta)?;

        self.conn.execute(
            r#"
            INSERT INTO events (
              room_id, thread_id, event_type,
              sender_id, sender_kind, sender_display_name,
              target_kind, target_id,
              created_at, body_json, meta_json
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
            "#,
            params![
                req.room_id,
                req.thread_id,
                event_type,
                sender.id,
                sender.kind,
                sender.display_name,
                target.kind,
                target.id,
                created_at,
                body_json,
                meta_json
            ],
        )?;
        let seq = self.conn.last_insert_rowid();
        self.event_by_seq(seq)
    }

    fn event_by_seq(&self, seq: i64) -> Result<SwitchEvent> {
        self.conn
            .query_row(
                event_select_sql("WHERE seq = ?1").as_str(),
                params![seq],
                event_from_row,
            )
            .map_err(Into::into)
    }

    fn list_events(
        &self,
        room_id: Option<&str>,
        thread_id: Option<&str>,
        target_kind: Option<&str>,
        target_id: Option<&str>,
        after_seq: i64,
        limit: i64,
    ) -> Result<Vec<SwitchEvent>> {
        validate_optional_id(room_id, "room id")?;
        validate_optional_id(thread_id, "thread id")?;
        validate_optional_id(target_kind, "target kind")?;
        validate_optional_id(target_id, "target id")?;
        if limit < 1 {
            return Err(anyhow!("event limit must be at least 1"));
        }

        let sql = event_select_sql(
            r#"
            WHERE seq > ?1
              AND (?2 IS NULL OR room_id = ?2)
              AND (?3 IS NULL OR thread_id = ?3)
              AND (?4 IS NULL OR target_kind = ?4)
              AND (?5 IS NULL OR target_id = ?5)
            ORDER BY seq LIMIT ?6
            "#,
        );
        let mut stmt = self.conn.prepare(sql.as_str())?;
        let rows = stmt.query_map(
            params![after_seq, room_id, thread_id, target_kind, target_id, limit],
            event_from_row,
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn export_markdown(&self, room_id: Option<&str>, thread_id: Option<&str>) -> Result<String> {
        let events = self.list_events(room_id, thread_id, None, None, 0, 10_000)?;
        let title = thread_id
            .map(|id| format!("Thread `{id}`"))
            .or_else(|| room_id.map(|id| format!("Room `{id}`")))
            .unwrap_or_else(|| "Switchboard Export".to_string());
        let mut out = format!("# {title}\n\n");
        for event in events {
            let text = event.body.get("text").and_then(Value::as_str).unwrap_or("");
            out.push_str(&format!(
                "## {} [{}] {}\n\n{}\n\n",
                event.created_at, event.event_type, event.sender.display_name, text
            ));
        }
        Ok(out)
    }
}

fn is_sqlite_lock(err: &anyhow::Error) -> bool {
    err.downcast_ref::<SqlError>().is_some_and(|err| {
        matches!(
            err,
            SqlError::SqliteFailure(error, _)
                if matches!(error.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
        )
    })
}

fn sqlite_retry_delay(attempt: usize) -> Duration {
    Duration::from_millis(50 * (attempt as u64 + 1))
}

fn room_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Room> {
    Ok(Room {
        id: row.get(0)?,
        name: row.get(1)?,
        created_at: row.get(2)?,
    })
}

fn event_select_sql(where_clause: &str) -> String {
    format!(
        r#"
        SELECT
          seq, room_id, thread_id, event_type,
          sender_id, sender_kind, sender_display_name,
          target_kind, target_id,
          created_at, body_json, meta_json
        FROM events
        {where_clause}
        "#
    )
}

fn event_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SwitchEvent> {
    let seq: i64 = row.get(0)?;
    let body_json: String = row.get(10)?;
    let meta_json: String = row.get(11)?;
    Ok(SwitchEvent {
        id: event_id(seq),
        seq,
        room_id: row.get(1)?,
        thread_id: row.get(2)?,
        event_type: row.get(3)?,
        sender: SenderInfo {
            id: row.get(4)?,
            kind: row.get(5)?,
            display_name: row.get(6)?,
        },
        target: TargetInfo {
            kind: row.get(7)?,
            id: row.get(8)?,
        },
        created_at: row.get(9)?,
        body: serde_json::from_str(&body_json).unwrap_or_else(|_| json!({ "text": body_json })),
        meta: serde_json::from_str(&meta_json).unwrap_or_else(|_| json!({})),
    })
}

fn event_id(seq: i64) -> String {
    format!("evt_{seq:012}")
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn normalize_event_type(value: &str) -> Result<String> {
    let normalized = value.trim().to_ascii_lowercase().replace('-', "_");
    if EVENT_TYPES.contains(&normalized.as_str()) {
        Ok(normalized)
    } else {
        Err(anyhow!(
            "unknown event type `{}`; expected one of {}",
            value,
            EVENT_TYPES.join(", ")
        ))
    }
}

fn validate_id(id: &str, label: &str) -> Result<()> {
    if id.is_empty() {
        return Err(anyhow!("{label} cannot be empty"));
    }
    if id.len() > 128 {
        return Err(anyhow!("{label} cannot be longer than 128 characters"));
    }
    if id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/'))
    {
        Ok(())
    } else {
        Err(anyhow!(
            "{label} `{id}` can only contain letters, numbers, `_`, `-`, `.`, `:`, and `/`"
        ))
    }
}

fn validate_optional_id(id: Option<&str>, label: &str) -> Result<()> {
    if let Some(id) = id {
        validate_id(id, label)?;
    }
    Ok(())
}

fn clamp_limit(limit: i64) -> i64 {
    limit.clamp(1, 1000)
}

fn cli_send(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    room: String,
    text_parts: Vec<String>,
    from_id: String,
    display: Option<String>,
    kind: String,
    event_type: String,
    thread: Option<String>,
    to: Option<String>,
    pretty: bool,
) -> Result<()> {
    let req = build_event_request(
        room, text_parts, from_id, display, kind, event_type, thread, to,
    )?;
    let event = match transport {
        TransportMode::Server => send_event_server(server, req)?,
        TransportMode::Store => send_event_store(db_path, req)?,
    };
    print_event(&event, pretty)
}

fn build_event_request(
    room: String,
    text_parts: Vec<String>,
    from_id: String,
    display: Option<String>,
    kind: String,
    event_type: String,
    thread: Option<String>,
    to: Option<String>,
) -> Result<CreateEventRequest> {
    let text = read_text(text_parts)?;
    let display_name = display.unwrap_or_else(|| from_id.clone());
    let target = to
        .map(|id| TargetInfo {
            kind: "agent".to_string(),
            id,
        })
        .unwrap_or_else(|| TargetInfo {
            kind: "room".to_string(),
            id: room.clone(),
        });
    Ok(CreateEventRequest {
        room_id: room,
        thread_id: thread,
        event_type: Some(event_type),
        sender: Some(SenderInfo {
            id: from_id,
            kind,
            display_name,
        }),
        target: Some(target),
        body: Some(json!({ "text": text })),
        meta: Some(json!({ "client": "switchboard-cli" })),
        text: None,
    })
}

fn send_event_server(server: &str, req: CreateEventRequest) -> Result<SwitchEvent> {
    let client = reqwest::blocking::Client::new();
    Ok(client
        .post(format!("{}/events", trim_server(server)))
        .json(&req)
        .send()?
        .error_for_status()?
        .json()?)
}

fn send_event_store(db_path: &FsPath, req: CreateEventRequest) -> Result<SwitchEvent> {
    let store = Store::open(db_path)?;
    store.append_event(req)
}

fn cli_listen(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    room: Option<String>,
    after: i64,
    thread: Option<String>,
    for_id: Option<String>,
    target_kind: String,
    pretty: bool,
) -> Result<()> {
    match transport {
        TransportMode::Server => {
            cli_listen_server(server, room, after, thread, for_id, target_kind, pretty)
        }
        TransportMode::Store => {
            cli_listen_store(db_path, room, after, thread, for_id, target_kind, pretty)
        }
    }
}

fn cli_listen_server(
    server: &str,
    room: Option<String>,
    after: i64,
    thread: Option<String>,
    for_id: Option<String>,
    target_kind: String,
    pretty: bool,
) -> Result<()> {
    let mut url = format!("{}/stream?after_seq={}", trim_server(server), after);
    if let Some(room) = room {
        url.push_str("&room_id=");
        url.push_str(&url_encode(&room));
    }
    if let Some(thread) = thread {
        url.push_str("&thread_id=");
        url.push_str(&url_encode(&thread));
    }
    append_target_filter_query(&mut url, for_id.as_deref(), &target_kind);

    let response = reqwest::blocking::Client::new()
        .get(url)
        .send()?
        .error_for_status()?;
    let reader = BufReader::new(response);
    let mut data_lines = Vec::new();
    for line in reader.lines() {
        let line = line?;
        if let Some(data) = line.strip_prefix("data:") {
            data_lines.push(data.trim_start().to_string());
        } else if line.is_empty() && !data_lines.is_empty() {
            let data = data_lines.join("\n");
            data_lines.clear();
            if data == "switchboard keepalive" {
                continue;
            }
            if let Ok(event) = serde_json::from_str::<SwitchEvent>(&data) {
                print_event(&event, pretty)?;
            }
        }
    }
    Ok(())
}

fn cli_listen_store(
    db_path: &FsPath,
    room: Option<String>,
    after: i64,
    thread: Option<String>,
    for_id: Option<String>,
    target_kind: String,
    pretty: bool,
) -> Result<()> {
    let store = Store::open(db_path)?;
    let mut last_seq = after;
    let target_kind = target_kind_for_filter(for_id.as_deref(), &target_kind);
    loop {
        let events = store.list_events(
            room.as_deref(),
            thread.as_deref(),
            target_kind,
            for_id.as_deref(),
            last_seq,
            100,
        )?;
        let saw_events = !events.is_empty();
        for event in events {
            last_seq = event.seq;
            print_event(&event, pretty)?;
        }
        io::stdout().flush()?;
        thread::sleep(Duration::from_millis(if saw_events { 250 } else { 750 }));
    }
}

fn cli_rooms(transport: TransportMode, server: &str, db_path: &FsPath, pretty: bool) -> Result<()> {
    match transport {
        TransportMode::Server => cli_get_json(&format!("{}/rooms", trim_server(server)), pretty),
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            let rooms = store.list_rooms()?;
            print_json(&rooms, pretty)
        }
    }
}

fn cli_get_json(url: &str, pretty: bool) -> Result<()> {
    let value: Value = reqwest::blocking::get(url)?.error_for_status()?.json()?;
    print_json_value(&value, pretty)
}

fn cli_events(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    room: Option<String>,
    after: i64,
    limit: i64,
    thread: Option<String>,
    for_id: Option<String>,
    target_kind: String,
    pretty: bool,
) -> Result<()> {
    let limit = clamp_limit(limit);
    if transport == TransportMode::Store {
        let store = Store::open(db_path)?;
        let target_kind = target_kind_for_filter(for_id.as_deref(), &target_kind);
        let events = store.list_events(
            room.as_deref(),
            thread.as_deref(),
            target_kind,
            for_id.as_deref(),
            after,
            limit,
        )?;
        return print_json(&events, pretty);
    }

    let mut url = format!(
        "{}/events?after_seq={}&limit={}",
        trim_server(server),
        after,
        limit
    );
    if let Some(room) = room {
        url.push_str("&room_id=");
        url.push_str(&url_encode(&room));
    }
    if let Some(thread) = thread {
        url.push_str("&thread_id=");
        url.push_str(&url_encode(&thread));
    }
    append_target_filter_query(&mut url, for_id.as_deref(), &target_kind);
    cli_get_json(&url, pretty)
}

fn cli_export(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    thread: Option<String>,
    room: Option<String>,
    format: String,
) -> Result<()> {
    if transport == TransportMode::Store {
        return cli_export_store(db_path, thread, room, format);
    }

    let base = trim_server(server);
    let url = match (thread, room, format.as_str()) {
        (Some(thread), None, "md") => format!("{base}/export/thread/{}/md", url_encode(&thread)),
        (Some(thread), None, "json") => {
            format!("{base}/export/thread/{}/json", url_encode(&thread))
        }
        (None, Some(room), "json") => format!("{base}/export/room/{}/json", url_encode(&room)),
        (Some(thread), None, other) => {
            return Err(anyhow!(
                "unsupported thread export format `{other}`; use md or json for thread {thread}"
            ));
        }
        (None, Some(room), other) => {
            return Err(anyhow!(
                "unsupported room export format `{other}`; use json for room {room}"
            ));
        }
        _ => {
            return Err(anyhow!(
                "choose exactly one export target: --thread <id> or --room <id>"
            ))
        }
    };
    let text = reqwest::blocking::get(url)?.error_for_status()?.text()?;
    print!("{text}");
    Ok(())
}

fn cli_export_store(
    db_path: &FsPath,
    thread: Option<String>,
    room: Option<String>,
    format: String,
) -> Result<()> {
    let store = Store::open(db_path)?;
    match (thread, room, format.as_str()) {
        (Some(thread), None, "md") => {
            print!("{}", store.export_markdown(None, Some(&thread))?);
            Ok(())
        }
        (Some(thread), None, "json") => {
            let events = store.list_events(None, Some(&thread), None, None, 0, 10_000)?;
            print_json(&events, false)
        }
        (None, Some(room), "json") => {
            let events = store.list_events(Some(&room), None, None, None, 0, 10_000)?;
            print_json(&events, false)
        }
        (Some(thread), None, other) => Err(anyhow!(
            "unsupported thread export format `{other}`; use md or json for thread {thread}"
        )),
        (None, Some(room), other) => Err(anyhow!(
            "unsupported room export format `{other}`; use json for room {room}"
        )),
        _ => Err(anyhow!(
            "choose exactly one export target: --thread <id> or --room <id>"
        )),
    }
}

fn cli_demo(transport: TransportMode, server: &str, db_path: &FsPath, room: String) -> Result<()> {
    let messages = [
        (
            "agent.bjarn",
            "Bjarn",
            "task",
            "agent.helix",
            "Helix, confirm Switchboard A2A lane is live and reply with the first UI concern.",
        ),
        (
            "agent.helix",
            "Helix",
            "finding",
            "agent.bjarn",
            "A2A lane confirmed. First UI concern: typed status events must be collapsible so the room does not turn into noise.",
        ),
        (
            "agent.bjarn",
            "Bjarn",
            "handoff",
            "room",
            "Agreed. Contract note: status is stream-visible but folded by default in the human operations room.",
        ),
    ];

    for (from, display, event_type, target, text) in messages {
        cli_send(
            transport,
            server,
            db_path,
            room.clone(),
            vec![text.to_string()],
            from.to_string(),
            Some(display.to_string()),
            "agent".to_string(),
            event_type.to_string(),
            Some("switchboard-demo".to_string()),
            if target == "room" {
                None
            } else {
                Some(target.to_string())
            },
            false,
        )?;
    }
    Ok(())
}

fn read_text(parts: Vec<String>) -> Result<String> {
    if !parts.is_empty() {
        return Ok(parts.join(" "));
    }
    if io::stdin().is_terminal() {
        return Err(anyhow!(
            "message text missing; pass text args or pipe stdin"
        ));
    }
    let mut text = String::new();
    io::stdin().read_to_string(&mut text)?;
    Ok(text.trim_end().to_string())
}

fn print_event(event: &SwitchEvent, pretty: bool) -> Result<()> {
    if pretty {
        let text = event.body.get("text").and_then(Value::as_str).unwrap_or("");
        println!(
            "#{:<4} {:<10} {:<14} {}",
            event.seq, event.event_type, event.sender.display_name, text
        );
    } else {
        println!("{}", serde_json::to_string(event)?);
    }
    Ok(())
}

fn print_json<T: Serialize>(value: &T, pretty: bool) -> Result<()> {
    if pretty {
        println!("{}", serde_json::to_string_pretty(value)?);
    } else {
        println!("{}", serde_json::to_string(value)?);
    }
    Ok(())
}

fn print_json_value(value: &Value, pretty: bool) -> Result<()> {
    if pretty {
        println!("{}", serde_json::to_string_pretty(value)?);
    } else {
        println!("{}", serde_json::to_string(value)?);
    }
    Ok(())
}

fn trim_server(server: &str) -> String {
    server.trim_end_matches('/').to_string()
}

fn append_target_filter_query(url: &mut String, for_id: Option<&str>, target_kind: &str) {
    if let Some(for_id) = for_id {
        url.push_str("&target_kind=");
        url.push_str(&url_encode(target_kind));
        url.push_str("&target_id=");
        url.push_str(&url_encode(for_id));
    }
}

fn target_kind_for_filter<'a>(for_id: Option<&str>, target_kind: &'a str) -> Option<&'a str> {
    for_id.map(|_| target_kind)
}

fn url_encode(value: &str) -> String {
    value
        .bytes()
        .flat_map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                vec![b as char]
            }
            _ => format!("%{b:02X}").chars().collect(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(name: &str) -> PathBuf {
        let stamp = Utc::now().timestamp_nanos_opt().unwrap_or_default();
        std::env::temp_dir().join(format!("switchboard-{name}-{stamp}.sqlite"))
    }

    fn agent(id: &str, display_name: &str) -> SenderInfo {
        SenderInfo {
            id: id.to_string(),
            kind: "agent".to_string(),
            display_name: display_name.to_string(),
        }
    }

    fn agent_target(id: &str) -> TargetInfo {
        TargetInfo {
            kind: "agent".to_string(),
            id: id.to_string(),
        }
    }

    fn event_req(
        room_id: &str,
        thread_id: &str,
        event_type: &str,
        sender: SenderInfo,
        target: TargetInfo,
        text: &str,
    ) -> CreateEventRequest {
        CreateEventRequest {
            room_id: room_id.to_string(),
            thread_id: Some(thread_id.to_string()),
            event_type: Some(event_type.to_string()),
            sender: Some(sender),
            target: Some(target),
            body: Some(json!({ "text": text })),
            meta: Some(json!({ "test": true })),
            text: None,
        }
    }

    #[test]
    fn two_agents_exchange_typed_events_without_human_intervention() -> Result<()> {
        let path = temp_db("a2a");
        let store = Store::open(&path)?;

        let first = store.append_event(event_req(
            "a2a-lab",
            "switchboard-demo",
            "task",
            agent("agent.bjarn", "Bjarn"),
            agent_target("agent.helix"),
            "Helix, confirm Switchboard A2A lane is live.",
        ))?;
        let second = store.append_event(event_req(
            "a2a-lab",
            "switchboard-demo",
            "finding",
            agent("agent.helix", "Helix"),
            agent_target("agent.bjarn"),
            "A2A lane confirmed. Status events should be collapsible.",
        ))?;

        assert_eq!(first.seq + 1, second.seq);
        assert_eq!(store.latest_seq()?, second.seq);

        let replay =
            store.list_events(Some("a2a-lab"), Some("switchboard-demo"), None, None, 0, 10)?;
        assert_eq!(replay.len(), 2);
        assert_eq!(replay[0].event_type, "task");
        assert_eq!(replay[1].event_type, "finding");
        assert_eq!(replay[0].target.id, "agent.helix");
        assert_eq!(replay[1].target.id, "agent.bjarn");

        let after_first = store.list_events(
            Some("a2a-lab"),
            Some("switchboard-demo"),
            None,
            None,
            first.seq,
            10,
        )?;
        assert_eq!(after_first.len(), 1);
        assert_eq!(after_first[0].seq, second.seq);

        let _ = fs::remove_file(path);
        Ok(())
    }

    #[test]
    fn target_filter_reads_strict_agent_inbox() -> Result<()> {
        let path = temp_db("target-filter");
        let store = Store::open(&path)?;

        store.append_event(event_req(
            "a2a",
            "inbox-check",
            "task",
            agent("agent.bjarn", "Bjarn"),
            agent_target("agent.helix"),
            "Helix, please review the UI contract.",
        ))?;
        let bjarn_event = store.append_event(event_req(
            "a2a",
            "inbox-check",
            "finding",
            agent("agent.helix", "Helix"),
            agent_target("agent.bjarn"),
            "Bjarn, target filtering should make this easy to see.",
        ))?;
        store.append_event(event_req(
            "a2a",
            "inbox-check",
            "handoff",
            agent("agent.nix", "Nix"),
            TargetInfo {
                kind: "room".to_string(),
                id: "a2a".to_string(),
            },
            "Room-visible handoff, not part of Bjarn's strict inbox.",
        ))?;
        let other_thread = store.append_event(event_req(
            "a2a",
            "other-thread",
            "task",
            agent("agent.nix", "Nix"),
            agent_target("agent.bjarn"),
            "Bjarn, this is for you, but not in the inbox-check thread.",
        ))?;

        let inbox =
            store.list_events(Some("a2a"), None, Some("agent"), Some("agent.bjarn"), 0, 10)?;

        assert_eq!(inbox.len(), 2);
        assert_eq!(inbox[0].seq, bjarn_event.seq);
        assert_eq!(inbox[0].target.kind, "agent");
        assert_eq!(inbox[0].target.id, "agent.bjarn");
        assert_eq!(inbox[1].seq, other_thread.seq);

        let thread_inbox = store.list_events(
            Some("a2a"),
            Some("inbox-check"),
            Some("agent"),
            Some("agent.bjarn"),
            0,
            10,
        )?;

        assert_eq!(thread_inbox.len(), 1);
        assert_eq!(thread_inbox[0].seq, bjarn_event.seq);

        let _ = fs::remove_file(path);
        Ok(())
    }

    #[test]
    fn store_event_limits_are_clamped_like_server_limits() -> Result<()> {
        assert_eq!(clamp_limit(-20), 1);
        assert_eq!(clamp_limit(0), 1);
        assert_eq!(clamp_limit(50), 50);
        assert_eq!(clamp_limit(5000), 1000);
        Ok(())
    }

    #[test]
    fn store_listing_can_exceed_history_endpoint_cap_for_exports() -> Result<()> {
        let path = temp_db("export-cap");
        let store = Store::open(&path)?;

        for i in 0..1001 {
            store.append_event(event_req(
                "ops",
                "large-export",
                "chat",
                agent("agent.bjarn", "Bjarn"),
                TargetInfo {
                    kind: "room".to_string(),
                    id: "ops".to_string(),
                },
                &format!("export row {i}"),
            ))?;
        }

        let events = store.list_events(None, Some("large-export"), None, None, 0, 10_000)?;
        assert_eq!(events.len(), 1001);

        let _ = fs::remove_file(path);
        Ok(())
    }

    #[test]
    fn live_stream_predicate_skips_replayed_seq_and_keeps_filters() -> Result<()> {
        let path = temp_db("live-predicate");
        let store = Store::open(&path)?;

        let replayed = store.append_event(event_req(
            "a2a",
            "race-check",
            "task",
            agent("agent.bjarn", "Bjarn"),
            agent_target("agent.helix"),
            "This event was already included in replay.",
        ))?;
        let live = store.append_event(event_req(
            "a2a",
            "race-check",
            "finding",
            agent("agent.helix", "Helix"),
            agent_target("agent.bjarn"),
            "This event arrived after replay.",
        ))?;

        assert!(!live_event_matches(
            &replayed,
            Some("a2a"),
            Some("race-check"),
            Some("agent"),
            Some("agent.helix"),
            replayed.seq
        ));
        assert!(live_event_matches(
            &live,
            Some("a2a"),
            Some("race-check"),
            Some("agent"),
            Some("agent.bjarn"),
            replayed.seq
        ));
        assert!(!live_event_matches(
            &live,
            Some("ops"),
            Some("race-check"),
            Some("agent"),
            Some("agent.bjarn"),
            replayed.seq
        ));

        let _ = fs::remove_file(path);
        Ok(())
    }

    #[test]
    fn store_tail_broadcasts_external_store_writes() -> Result<()> {
        let path = temp_db("store-tail");
        let server_store = Store::open(&path)?;
        let (tx, mut rx) = broadcast::channel(16);
        let state = AppState {
            store: Arc::new(Mutex::new(server_store)),
            tx,
            db_path: path.clone(),
            bind_mode: "local".to_string(),
        };

        let external_store = Store::open(&path)?;
        let written = external_store.append_event(event_req(
            "a2a",
            "store-tail",
            "finding",
            agent("agent.nix", "Nix"),
            agent_target("agent.bjarn"),
            "Store transport write should become visible to SSE listeners.",
        ))?;

        let mut last_seq = 0;
        assert_eq!(broadcast_new_events(&state, &mut last_seq, 100)?, 1);
        assert_eq!(last_seq, written.seq);
        let received = rx.try_recv()?;
        assert_eq!(received.seq, written.seq);
        assert_eq!(received.target.id, "agent.bjarn");
        assert_eq!(broadcast_new_events(&state, &mut last_seq, 100)?, 0);

        let _ = fs::remove_file(path);
        Ok(())
    }

    #[test]
    fn markdown_export_preserves_thread_context() -> Result<()> {
        let path = temp_db("export");
        let store = Store::open(&path)?;

        store.append_event(event_req(
            "ops",
            "thread-alpha",
            "handoff",
            agent("agent.bjarn", "Bjarn"),
            TargetInfo {
                kind: "room".to_string(),
                id: "ops".to_string(),
            },
            "Contract is ready for UI pass.",
        ))?;

        let md = store.export_markdown(None, Some("thread-alpha"))?;
        assert!(md.contains("# Thread `thread-alpha`"));
        assert!(md.contains("[handoff] Bjarn"));
        assert!(md.contains("Contract is ready for UI pass."));

        let _ = fs::remove_file(path);
        Ok(())
    }

    #[test]
    fn store_transport_helper_appends_same_cli_event_shape() -> Result<()> {
        let path = temp_db("store-transport");
        let req = build_event_request(
            "a2a-lab".to_string(),
            vec!["hello through the store".to_string()],
            "agent.bjarn".to_string(),
            Some("Bjarn".to_string()),
            "agent".to_string(),
            "chat".to_string(),
            Some("store-thread".to_string()),
            Some("agent.helix".to_string()),
        )?;

        let event = send_event_store(&path, req)?;
        assert_eq!(event.seq, 1);
        assert_eq!(event.room_id, "a2a-lab");
        assert_eq!(event.thread_id.as_deref(), Some("store-thread"));
        assert_eq!(event.sender.id, "agent.bjarn");
        assert_eq!(event.target.id, "agent.helix");
        assert_eq!(
            event.body.get("text").and_then(Value::as_str),
            Some("hello through the store")
        );

        let store = Store::open(&path)?;
        let replay = store.list_events(Some("a2a-lab"), Some("store-thread"), None, None, 0, 10)?;
        assert_eq!(replay.len(), 1);
        assert_eq!(replay[0].id, event.id);

        let _ = fs::remove_file(path);
        Ok(())
    }
}
