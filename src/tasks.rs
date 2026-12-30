//! Thread-scoped task ownership and dependency handoffs.
use crate::{
    default_display_name, event_from_row, event_select_sql, infer_identity_kind,
    is_sqlite_not_found, print_json, validate_id, validate_optional_id, AppState,
    CreateEventRequest, SenderInfo, Store, SwitchEvent, TargetInfo, TransportMode,
};
use anyhow::{anyhow, ensure, Result};
use axum::{
    extract::{Query, State},
    http::{header::CACHE_CONTROL, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json,
};
use rusqlite::{params, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Debug, clap::Args)]
pub(crate) struct Commands {
    #[command(subcommand)]
    action: Action,
    /// Pretty-print JSON.
    #[arg(long, global = true)]
    pretty: bool,
}

#[derive(Debug, clap::Subcommand)]
enum Action {
    /// Assign a new task in one thread.
    Assign(Assignment),
    /// Change a task using the latest event ID as its revision.
    Update(Update),
    /// Show current tasks for a room or thread.
    List(Filter),
}

#[derive(Debug, clap::Args, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Assignment {
    #[arg(value_name = "ROOM")]
    room_id: String,
    id: String,
    #[arg(long = "thread")]
    thread_id: String,
    /// Identity assigning the task.
    #[arg(long)]
    from: String,
    /// Agent responsible for subsequent updates.
    #[arg(long)]
    owner: String,
    #[arg(long)]
    title: String,
    /// Earlier task in this thread. Repeat for multiple prerequisites.
    #[arg(long)]
    #[serde(default)]
    depends_on: Vec<String>,
}

#[derive(Debug, clap::Args, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    #[arg(value_name = "ROOM")]
    room_id: String,
    id: String,
    #[arg(long = "thread")]
    thread_id: String,
    /// Claimed identity of the task owner.
    #[arg(long)]
    from: String,
    /// Current task revision from task list or the last write.
    #[arg(long, value_name = "EVENT_ID")]
    expect: String,
    #[arg(long, value_parser = ["accepted", "working", "blocked", "review", "complete"])]
    status: String,
    /// Explain this revision. Required when blocked.
    #[arg(long)]
    note: Option<String>,
    /// Completion evidence. Required and allowed only for complete.
    #[arg(long)]
    evidence: Option<String>,
}

#[derive(Debug, clap::Args, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    #[arg(value_name = "ROOM")]
    room_id: String,
    #[arg(long = "thread")]
    thread_id: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    id: String,
    title: String,
    owner: String,
    status: String,
    depends_on: Vec<String>,
    note: Option<String>,
    evidence: Option<String>,
}

#[derive(Clone, Serialize)]
struct Task {
    #[serde(flatten)]
    record: Record,
    room_id: String,
    thread_id: String,
    event_id: String,
    updated_at: String,
}

impl Task {
    fn from_event(record: Record, event: SwitchEvent) -> Result<Task> {
        Ok(Task {
            record,
            room_id: event.room_id,
            thread_id: event
                .thread_id
                .ok_or_else(|| anyhow!("task requires a thread"))?,
            event_id: event.id,
            updated_at: event.created_at,
        })
    }
}

type ThreadTasks = BTreeMap<String, Task>;
type Board = BTreeMap<String, ThreadTasks>;

fn in_thread(store: &Store, room: &str, thread: &str) -> Result<ThreadTasks> {
    Ok(load(store, room, Some(thread))?
        .remove(thread)
        .unwrap_or_default())
}

fn load(store: &Store, room: &str, thread: Option<&str>) -> Result<Board> {
    validate_id(room, "room id")?;
    validate_optional_id(thread, "thread id")?;
    let sql = event_select_sql(
        "WHERE room_id=?1 AND thread_id IS NOT NULL AND (?2 IS NULL OR thread_id=?2)
         AND event_type='task' AND target_kind='room' AND target_id=room_id
         AND CASE WHEN json_valid(meta_json) THEN json_type(meta_json, '$.task_v1')='object' END
         ORDER BY seq",
    );
    let mut stmt = store.conn.prepare(&sql)?;
    let mut board = Board::new();
    for row in stmt.query_map(params![room, thread], event_from_row)? {
        let event = row?;
        let record: Record = serde_json::from_value(event.meta["task_v1"].clone())?;
        let thread = event
            .thread_id
            .as_deref()
            .ok_or_else(|| anyhow!("missing thread"))?;
        let tasks = board.entry(thread.into()).or_default();
        // Writers predating the reserved marker could supply arbitrary metadata.
        // Fail closed on an invalid history instead of unlocking work from it.
        check_record(tasks, &event.sender.id, &record)?;
        let task = Task::from_event(record, event)?;
        tasks.insert(task.record.id.clone(), task);
    }
    Ok(board)
}

pub(crate) fn list(store: &Store, room: &str, thread: Option<&str>) -> Result<Vec<Value>> {
    load(store, room, thread)?
        .into_values()
        .flat_map(ThreadTasks::into_values)
        .map(|task| Ok(serde_json::to_value(task)?))
        .collect()
}

fn sender(store: &Store, id: &str) -> Result<SenderInfo> {
    match store.identity_by_id(id) {
        Ok(identity) => Ok(SenderInfo {
            id: id.into(),
            kind: identity.kind,
            display_name: identity.display_name,
        }),
        Err(e) if is_sqlite_not_found(&e) => Ok(SenderInfo {
            id: id.into(),
            kind: infer_identity_kind(id).into(),
            display_name: default_display_name(id),
        }),
        Err(e) => Err(e),
    }
}

fn append(store: &Store, room: &str, thread: &str, from: &str, record: Record) -> Result<Task> {
    let event = store.insert_event(CreateEventRequest {
        room_id: room.into(),
        thread_id: Some(thread.into()),
        event_type: Some("task".into()),
        sender: Some(sender(store, from)?),
        target: None,
        text: Some(format!(
            "Task {} ({}) {} — {}",
            record.id, record.owner, record.status, record.title
        )),
        body: None,
        meta: Some(json!({"task_v1":record})),
    })?;
    Task::from_event(record, event)
}

fn assign(store: &Store, a: Assignment) -> Result<Task> {
    validate_id(&a.owner, "task owner")?;
    let tx = Transaction::new_unchecked(&store.conn, TransactionBehavior::Immediate)?;
    ensure!(
        sender(store, &a.owner)?.kind == "agent",
        "task owner must be an agent"
    );
    let board = in_thread(store, &a.room_id, &a.thread_id)?;
    ensure!(
        !board.contains_key(&a.id),
        Conflict("task already exists".into())
    );
    let record = Record {
        id: a.id,
        title: a.title,
        owner: a.owner,
        status: "assigned".into(),
        depends_on: a.depends_on,
        note: None,
        evidence: None,
    };
    check_record(&board, &a.from, &record)?;
    let task = append(store, &a.room_id, &a.thread_id, &a.from, record)?;
    tx.commit()?;
    Ok(task)
}

// Apply the same rules to a proposed write and to each historical revision.
fn check_record(board: &ThreadTasks, sender: &str, record: &Record) -> Result<()> {
    let Some(old) = board.get(&record.id) else {
        validate_id(&record.id, "task id")?;
        validate_id(&record.owner, "task owner")?;
        ensure!(
            !record.title.trim().is_empty(),
            "task title must not be empty"
        );
        ensure!(
            record.status == "assigned" && record.note.is_none() && record.evidence.is_none(),
            "expected an initial assignment"
        );
        // Dependencies are immutable. Every edge points to an earlier assignment.
        let mut seen = BTreeSet::new();
        for dep in &record.depends_on {
            ensure!(seen.insert(dep), "duplicate dependency {dep}");
            ensure!(
                board.contains_key(dep),
                "dependency {dep} must already exist in this thread"
            );
        }
        return Ok(());
    };
    ensure!(
        old.record.owner == sender,
        "only the task owner can update it"
    );
    ensure!(
        record.owner == old.record.owner
            && record.title == old.record.title
            && record.depends_on == old.record.depends_on,
        "task assignment cannot change"
    );
    let from = old.record.status.as_str();
    let to = record.status.as_str();
    ensure!(
        matches!(
            (from, to),
            ("assigned", "accepted")
                | ("accepted" | "working" | "review", "blocked")
                | ("accepted" | "blocked" | "review", "working")
                | ("working", "review")
                | ("review", "complete")
        ),
        "invalid task transition {from} to {to}"
    );
    if to == "working" {
        ensure!(
            dependencies_complete(board, record),
            "task has incomplete dependencies"
        );
    }
    if let Some(note) = &record.note {
        ensure!(!note.trim().is_empty(), "empty task note");
    }
    ensure!(
        to != "blocked" || record.note.is_some(),
        "blocked requires --note"
    );
    if to == "complete" {
        ensure!(
            record
                .evidence
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty()),
            "completion requires --evidence"
        );
    } else {
        ensure!(
            record.evidence.is_none(),
            "evidence is only valid on completion"
        );
    }
    Ok(())
}

fn dependencies_complete(board: &ThreadTasks, record: &Record) -> bool {
    record.depends_on.iter().all(|id| {
        board
            .get(id)
            .is_some_and(|dep| dep.record.status == "complete")
    })
}

// Called only in the transaction that made a terminal completion. Since
// completion cannot be repeated, one dependency can close the set only once.
fn notify_dependents(store: &Store, board: &ThreadTasks, completed: &Task) -> Result<()> {
    for task in board.values() {
        if !task.record.depends_on.contains(&completed.record.id)
            || !dependencies_complete(board, &task.record)
        {
            continue;
        }
        let text = format!(
            "All dependencies for task {} are complete. Task status is unchanged. This is a notification only.",
            task.record.id
        );
        let handoff = json!({
            "id": task.record.id,
            "dependency_id": completed.record.id,
            "completion_event_id": completed.event_id
        });
        store.insert_event(CreateEventRequest {
            room_id: task.room_id.clone(),
            thread_id: Some(task.thread_id.clone()),
            event_type: Some("handoff".into()),
            sender: Some(sender(store, "system.switchboard")?),
            target: Some(TargetInfo {
                kind: "agent".into(),
                id: task.record.owner.clone(),
            }),
            text: Some(text),
            body: None,
            meta: Some(json!({"task_v1":handoff})),
        })?;
    }
    Ok(())
}

fn update(store: &Store, u: Update) -> Result<Task> {
    validate_id(&u.id, "task id")?;
    validate_id(&u.from, "task owner")?;
    let tx = Transaction::new_unchecked(&store.conn, TransactionBehavior::Immediate)?;
    let mut board = in_thread(store, &u.room_id, &u.thread_id)?;
    let old = board
        .get(&u.id)
        .ok_or_else(|| anyhow!("unknown task in this thread"))?;
    ensure!(
        old.event_id == u.expect,
        Conflict(format!(
            "stale task revision, current event is {}",
            old.event_id
        ))
    );
    let record = Record {
        status: u.status,
        note: u.note,
        evidence: u.evidence,
        ..old.record.clone()
    };
    check_record(&board, &u.from, &record)?;
    let task = append(store, &u.room_id, &u.thread_id, &u.from, record)?;
    if task.record.status == "complete" {
        board.insert(u.id, task.clone());
        notify_dependents(store, &board, &task)?;
    }
    tx.commit()?;
    Ok(task)
}

#[derive(Debug)]
struct Conflict(String);
impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Conflict {}

fn write(state: AppState, op: impl FnOnce(&Store) -> Result<Task>) -> Response {
    let Ok(store) = state.store.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    match op(&store) {
        Ok(task) => Json(task).into_response(),
        Err(e) if e.is::<Conflict>() => (StatusCode::CONFLICT, e.to_string()).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

async fn post_assignment(State(s): State<AppState>, Json(a): Json<Assignment>) -> Response {
    write(s, |store| assign(store, a))
}
async fn post_update(State(s): State<AppState>, Json(u): Json<Update>) -> Response {
    write(s, |store| update(store, u))
}
async fn get_tasks(State(s): State<AppState>, Query(f): Query<Filter>) -> Response {
    crate::with_store(&s, |store| list(store, &f.room_id, f.thread_id.as_deref()))
        .map(|tasks| ([(CACHE_CONTROL, "no-store")], Json(tasks)))
        .into_response()
}
pub(crate) fn routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/tasks", get(get_tasks).post(post_assignment))
        .route("/tasks/update", post(post_update))
}

pub(crate) fn run(args: Commands, transport: TransportMode, server: &str, db: &Path) -> Result<()> {
    if transport == TransportMode::Store {
        return match args.action {
            Action::Assign(a) => print_json(&assign(&Store::open(db)?, a)?, args.pretty),
            Action::Update(u) => print_json(&update(&Store::open(db)?, u)?, args.pretty),
            Action::List(f) => {
                let conn = rusqlite::Connection::open_with_flags(
                    db,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )?;
                print_json(
                    &list(&Store { conn }, &f.room_id, f.thread_id.as_deref())?,
                    args.pretty,
                )
            }
        };
    }
    let url = format!("{}/tasks", crate::trim_server(server));
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let response = match args.action {
        Action::Assign(a) => client.post(url).json(&a),
        Action::Update(u) => client.post(format!("{url}/update")).json(&u),
        Action::List(f) => client.get(url).query(&f),
    }
    .send()?;
    ensure!(
        response.status().is_success(),
        "task request failed ({}): {}",
        response.status(),
        response.text()?
    );
    print_json(&response.json::<Value>()?, args.pretty)
}
