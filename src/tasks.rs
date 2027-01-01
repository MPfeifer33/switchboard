//! Thread-scoped task ownership and dependency handoffs.
mod checkpoint;
pub(crate) mod lifecycle;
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
    /// Record a recovery checkpoint without changing the working task.
    Checkpoint(checkpoint::Save),
    /// Show current tasks for a room or thread.
    List(Filter),
    /// Inspect message delivery, owner progress and independent verification.
    Lifecycle(Filter),
    /// Confirm another party's completed task with independent evidence.
    Verify(lifecycle::Verify),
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
    /// Queue a direct handoff now if all prerequisites are complete.
    #[arg(long)]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    notify: bool,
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
    /// Latest checkpoint event ID when submitting checkpointed work for review.
    #[arg(long, value_name = "EVENT_ID")]
    #[serde(skip_serializing_if = "Option::is_none")]
    checkpoint: Option<String>,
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
    #[serde(skip)]
    assignment_event_id: String,
    #[serde(skip)]
    checkpoint: Option<checkpoint::Saved>,
}

impl Task {
    fn from_event(record: Record, event: SwitchEvent) -> Result<Task> {
        Ok(Task {
            record,
            room_id: event.room_id,
            thread_id: event
                .thread_id
                .ok_or_else(|| anyhow!("task requires a thread"))?,
            assignment_event_id: event.id.clone(),
            checkpoint: None,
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
         AND target_kind='room' AND target_id=room_id AND event_type IN ('task','status')
         AND CASE WHEN json_valid(meta_json) THEN
             (event_type='task' AND json_type(meta_json, '$.task_v1')='object') OR
             (event_type='status' AND json_type(meta_json, '$.task_v1.checkpoint')='object') END
         ORDER BY seq",
    );
    let mut stmt = store.conn.prepare(&sql)?;
    let mut board = Board::new();
    for row in stmt.query_map(params![room, thread], event_from_row)? {
        let event = row?;
        let thread = event
            .thread_id
            .as_deref()
            .ok_or_else(|| anyhow!("missing thread"))?;
        let tasks = board.entry(thread.into()).or_default();
        if event.event_type == "status" {
            checkpoint::replay(tasks, event)?;
            continue;
        }
        let record: Record = serde_json::from_value(event.meta["task_v1"].clone())?;
        // Writers predating the reserved marker could supply arbitrary metadata.
        // Fail closed on an invalid history instead of unlocking work from it.
        check_record(tasks, &event.sender.id, &record)?;
        let mut task = Task::from_event(record, event)?;
        if let Some(old) = tasks.get_mut(&task.record.id) {
            task.checkpoint = old.checkpoint.take();
            task.assignment_event_id
                .clone_from(&old.assignment_event_id);
        }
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
    if a.notify && dependencies_complete(&board, &task.record) {
        handoff(
            store,
            &task,
            format!("Task {} assigned. Notification only.", task.record.id),
            json!({"id":task.record.id,"assignment_event_id":task.event_id}),
        )?;
    }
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
        let data = json!({
            "id": task.record.id,
            "dependency_id": completed.record.id,
            "completion_event_id": completed.event_id
        });
        handoff(store, task, text, data)?;
    }
    Ok(())
}

fn handoff(store: &Store, task: &Task, text: String, data: Value) -> Result<()> {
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
        meta: Some(json!({"task_v1":data})),
    })?;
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
    // A newer checkpoint can supersede the recovery plan without changing
    // the task revision. Pin both under the same write lock at review.
    if u.status == "review" {
        ensure!(
            u.checkpoint.as_deref() == checkpoint::current_id(old),
            Conflict(
                "refresh task lifecycle and supply the current --checkpoint for review".into()
            )
        );
    } else {
        ensure!(
            u.checkpoint.is_none(),
            "--checkpoint is only valid for review"
        );
    }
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

fn write<T: Serialize>(state: AppState, op: impl FnOnce(&Store) -> Result<T>) -> Response {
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
async fn post_checkpoint(State(s): State<AppState>, Json(c): Json<checkpoint::Save>) -> Response {
    write(s, |store| checkpoint::save(store, c))
}
async fn post_verify(State(s): State<AppState>, Json(v): Json<lifecycle::Verify>) -> Response {
    write(s, |store| lifecycle::verify(store, v))
}
async fn get_lifecycle(State(s): State<AppState>, Query(f): Query<Filter>) -> Response {
    crate::with_store(&s, |store| lifecycle::snapshot(store, &f))
        .map(|rows| ([(CACHE_CONTROL, "no-store")], Json(rows)))
        .into_response()
}

pub(crate) fn routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/tasks", get(get_tasks).post(post_assignment))
        .route("/tasks/update", post(post_update))
        .route("/tasks/checkpoint", post(post_checkpoint))
        .route("/tasks/verify", post(post_verify))
        .route("/tasks/lifecycle", get(get_lifecycle))
}

pub(crate) fn run(args: Commands, transport: TransportMode, server: &str, db: &Path) -> Result<()> {
    if transport == TransportMode::Store {
        return match args.action {
            Action::Assign(a) => print_json(&assign(&Store::open(db)?, a)?, args.pretty),
            Action::Update(u) => print_json(&update(&Store::open(db)?, u)?, args.pretty),
            Action::Checkpoint(c) => {
                print_json(&checkpoint::save(&Store::open(db)?, c)?, args.pretty)
            }
            Action::Verify(v) => print_json(&lifecycle::verify(&Store::open(db)?, v)?, args.pretty),
            Action::Lifecycle(f) => {
                let conn = rusqlite::Connection::open_with_flags(
                    db,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )?;
                print_json(&lifecycle::snapshot(&Store { conn }, &f)?, args.pretty)
            }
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
        Action::Checkpoint(c) => client.post(format!("{url}/checkpoint")).json(&c),
        Action::Verify(v) => client.post(format!("{url}/verify")).json(&v),
        Action::Lifecycle(f) => client.get(format!("{url}/lifecycle")).query(&f),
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
