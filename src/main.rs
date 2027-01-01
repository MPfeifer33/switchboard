use anyhow::{anyhow, Context, Result};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{
        sse::{Event as SseEvent, KeepAlive, Sse},
        Html, IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use chrono::{SecondsFormat, Utc};
use clap::{Parser, Subcommand, ValueEnum};
use futures_util::{stream, Stream, StreamExt};
use rusqlite::{params, Connection, Error as SqlError, ErrorCode, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    fs,
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    net::SocketAddr,
    path::{Path as FsPath, PathBuf},
    process::Command as ProcessCommand,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tokio::sync::broadcast;

mod brief;
mod discovery;
mod receipt;
mod scope;
mod tasks;
mod wake;

const DEFAULT_BIND: &str = "127.0.0.1:7373";
const DEFAULT_SERVER: &str = "http://127.0.0.1:7373";
const DEFAULT_DB: &str = ".switchboard/switchboard.sqlite";
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(10);
const SQLITE_OPEN_RETRIES: usize = 12;
const EVENT_TYPES: &[&str] = &[
    "chat",
    "ping",
    "status",
    "task",
    "handoff",
    "finding",
    "approval_request",
    "artifact",
    "error",
];
const IDENTITY_KINDS: &[&str] = &["human", "agent", "service", "system"];

#[derive(Parser, Debug)]
#[command(name = "switchboard")]
#[command(about = "Local-first operations room for humans and agents")]
#[command(version)]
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
    /// Read a compact thread summary with task revisions and evidence IDs.
    Brief {
        #[command(flatten)]
        query: brief::BriefQuery,
        #[arg(long)]
        pretty: bool,
    },
    /// Review advisory scope records. Issue and revoke locally via store only.
    Scope(scope::Commands),
    /// Assign work, track progress and release dependency handoffs.
    Task(tasks::Commands),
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
        #[arg(
            long = "from",
            env = "SWITCHBOARD_IDENTITY",
            default_value = "agent.local"
        )]
        from_id: String,

        /// Human-readable sender name.
        #[arg(long, env = "SWITCHBOARD_DISPLAY")]
        display: Option<String>,

        /// Sender kind: agent, human, system, or device.
        #[arg(long, default_value = "agent")]
        kind: String,

        /// Event type: chat, ping, status, task, handoff, finding, approval_request, artifact, or error.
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
    #[command(about = "Send a direct attention ping to an identity")]
    Ping {
        /// Target identity id, such as agent.builder.
        target: String,

        /// Optional ping text. If omitted, a small default ping is used.
        text: Vec<String>,

        /// Room that should carry the ping event.
        #[arg(long, default_value = "attention")]
        room: String,

        /// Stable sender id.
        #[arg(
            long = "from",
            env = "SWITCHBOARD_IDENTITY",
            default_value = "agent.local"
        )]
        from_id: String,

        /// Human-readable sender name.
        #[arg(long, env = "SWITCHBOARD_DISPLAY")]
        display: Option<String>,

        /// Sender kind override. Inferred from --from when omitted.
        #[arg(long)]
        kind: Option<String>,

        /// Target kind for the ping.
        #[arg(long, default_value = "agent")]
        target_kind: String,

        /// Optional thread id.
        #[arg(long)]
        thread: Option<String>,

        /// Print human-readable output instead of JSON.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Report that the addressed agent has seen a direct event")]
    Seen {
        event_id: String,
        /// Must match the original agent target.
        #[arg(long = "from", env = "SWITCHBOARD_IDENTITY")]
        from_id: String,
        #[arg(long)]
        pretty: bool,
    },
    /// Report that the target client accepted a direct event.
    Delivered {
        event_id: String,
        #[arg(long = "from", env = "SWITCHBOARD_IDENTITY")]
        from_id: String,
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Check independent delivery and seen receipts for a direct event")]
    Receipts {
        event_id: String,
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Check advertised receiver capacity for an agent in one room and thread")]
    Reachable {
        #[command(flatten)]
        query: discovery::Lookup,
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Wake a receiving agent on direct events, or emit them as JSONL")]
    Wake(wake::Wake),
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
    #[command(about = "Manage human, agent, service, and system identities")]
    Identity {
        #[command(subcommand)]
        command: IdentityCommand,
    },
    #[command(about = "Manage project rooms bound to local Latch repos")]
    Project {
        #[command(subcommand)]
        command: ProjectCommand,
    },
    #[command(about = "Promote Switchboard events into explicit Latch records")]
    Latch {
        #[command(subcommand)]
        command: LatchCommand,
    },
    #[command(about = "Export and summarize project collaboration history")]
    History {
        #[command(subcommand)]
        command: HistoryCommand,
    },
    #[command(about = "Gather recent room events and Latch context before work")]
    Prep {
        /// Bound project room id.
        project: String,

        /// Optional thread id to narrow recent events to one run.
        #[arg(long)]
        thread: Option<String>,

        /// Switchboard identity to prepare context for.
        #[arg(
            long = "for",
            env = "SWITCHBOARD_IDENTITY",
            default_value = "agent.local"
        )]
        for_id: String,

        /// Optional explicit Latch actor override.
        #[arg(long)]
        actor: Option<String>,

        /// Number of recent Switchboard events to include.
        #[arg(long, default_value_t = 25)]
        limit: i64,

        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Show one identity by sender id")]
    Whoami {
        /// Identity id to show.
        #[arg(
            long = "from",
            env = "SWITCHBOARD_IDENTITY",
            default_value = "agent.local"
        )]
        from_id: String,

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

#[derive(Subcommand, Debug)]
enum ProjectCommand {
    #[command(about = "Bind a Switchboard room to a local Latch repo")]
    Bind {
        /// Switchboard room id.
        room: String,

        /// Local repository path with a Latch workspace.
        repo: PathBuf,

        /// Identity creating the binding.
        #[arg(long = "by", default_value = "human.mark")]
        created_by: String,

        /// Optional path to the latch binary for this project.
        #[arg(long)]
        latch_bin: Option<PathBuf>,

        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "List bound projects")]
    List {
        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Show one project binding")]
    Show {
        /// Switchboard room id.
        room: String,

        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Remove a project binding")]
    Unbind {
        /// Switchboard room id.
        room: String,

        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Fetch Latch context for a bound project room")]
    Context {
        /// Switchboard room id.
        room: String,

        /// Switchboard identity to fetch context for.
        #[arg(
            long = "for",
            env = "SWITCHBOARD_IDENTITY",
            default_value = "agent.local"
        )]
        for_id: String,

        /// Optional explicit Latch actor override.
        #[arg(long)]
        actor: Option<String>,

        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Map a Switchboard identity to a Latch actor for one project")]
    ActorMap {
        /// Switchboard room id.
        room: String,

        /// Switchboard identity id.
        identity: String,

        /// Latch actor id.
        actor: String,

        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "List actor mappings for one project")]
    ActorList {
        /// Switchboard room id.
        room: String,

        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
}

#[derive(Subcommand, Debug)]
#[allow(clippy::large_enum_variant)]
enum LatchCommand {
    #[command(about = "Promote a Switchboard event into a durable Latch record")]
    Promote {
        /// Source Switchboard event id, such as evt_000000000123.
        source_event_id: String,

        /// Optional bound project room. Defaults to the event's room.
        #[arg(long)]
        room: Option<String>,

        /// Latch record type to create.
        #[arg(long = "as", value_enum)]
        as_type: LatchPromotionKind,

        /// Switchboard identity creating the durable record.
        #[arg(
            long = "by",
            env = "SWITCHBOARD_IDENTITY",
            default_value = "agent.local"
        )]
        created_by: String,

        /// Optional explicit Latch actor override.
        #[arg(long)]
        actor: Option<String>,

        /// Task assignee or contract consumer override.
        #[arg(long = "to")]
        target_actor: Option<String>,

        /// Durable record title. Derived from the event text when omitted.
        #[arg(long)]
        title: Option<String>,

        /// Durable record body. Derived from the event text when omitted.
        #[arg(long)]
        body: Option<String>,

        /// Task priority.
        #[arg(long)]
        priority: Option<String>,

        /// Contract name for --as contract.
        #[arg(long)]
        contract_name: Option<String>,

        /// Contract version for --as contract.
        #[arg(long)]
        contract_version: Option<String>,

        /// Contract body format for --as contract.
        #[arg(long, default_value = "text")]
        contract_format: String,

        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "List Switchboard-to-Latch promotions")]
    Promotions {
        /// Optional room filter.
        #[arg(long)]
        room: Option<String>,

        /// Optional source event id filter.
        #[arg(long)]
        source_event_id: Option<String>,

        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
}

#[derive(Subcommand, Debug)]
enum HistoryCommand {
    #[command(
        about = "Export a project run packet with events, promotions, mappings, and Latch context"
    )]
    Export {
        /// Bound project room id.
        #[arg(long)]
        project: String,

        /// Optional thread id to narrow the packet to one run.
        #[arg(long)]
        thread: Option<String>,

        /// Switchboard identity to fetch personal Latch context for.
        #[arg(
            long = "for",
            env = "SWITCHBOARD_IDENTITY",
            default_value = "agent.local"
        )]
        for_id: String,

        /// Optional explicit Latch actor override.
        #[arg(long)]
        actor: Option<String>,

        /// Maximum Switchboard events to include.
        #[arg(long, default_value_t = 500)]
        limit: i64,

        /// Export format: json or md.
        #[arg(long, default_value = "json")]
        format: String,
    },
    #[command(about = "Summarize a project run packet without full event bodies")]
    Summarize {
        /// Bound project room id.
        #[arg(long)]
        project: String,

        /// Optional thread id to narrow the summary to one run.
        #[arg(long)]
        thread: Option<String>,

        /// Switchboard identity to fetch personal Latch context for.
        #[arg(
            long = "for",
            env = "SWITCHBOARD_IDENTITY",
            default_value = "agent.local"
        )]
        for_id: String,

        /// Optional explicit Latch actor override.
        #[arg(long)]
        actor: Option<String>,

        /// Maximum Switchboard events to summarize.
        #[arg(long, default_value_t = 500)]
        limit: i64,

        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LatchPromotionKind {
    Task,
    Hazard,
    Handoff,
    Observation,
    Decision,
    Contract,
}

#[derive(Subcommand, Debug)]
enum IdentityCommand {
    #[command(about = "List known identities")]
    List {
        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Register or update an identity")]
    Register {
        /// Stable identity id, such as agent.bjarn or human.mark.
        id: String,

        /// Identity kind: human, agent, service, or system.
        #[arg(long, default_value = "agent")]
        kind: String,

        /// Human-readable display name.
        #[arg(long)]
        display: Option<String>,

        /// Presence/status value.
        #[arg(long, default_value = "available")]
        status: String,

        /// Optional status text.
        #[arg(long)]
        text: Option<String>,

        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Show one identity")]
    Show {
        /// Identity id.
        id: String,

        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Update identity presence/status")]
    Status {
        /// Identity id.
        id: String,

        /// Presence/status value.
        status: String,

        /// Optional status text.
        #[arg(long)]
        text: Option<String>,

        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
    },
    #[command(about = "Mark an identity as seen now")]
    Seen {
        /// Identity id.
        id: String,

        /// Optional presence/status value.
        #[arg(long)]
        status: Option<String>,

        /// Optional status text.
        #[arg(long)]
        text: Option<String>,

        /// Pretty-print JSON.
        #[arg(long)]
        pretty: bool,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectBinding {
    room_id: String,
    repo_path: String,
    latch_workspace: String,
    latch_bin: Option<String>,
    created_by: String,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LatchActorMapping {
    switchboard_identity_id: String,
    repo_path: String,
    latch_actor: String,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LatchActorResolution {
    switchboard_identity_id: String,
    latch_actor: String,
    mapped: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Identity {
    id: String,
    kind: String,
    display_name: String,
    status: String,
    status_text: Option<String>,
    last_seen_at: Option<String>,
    created_at: String,
    updated_at: String,
    metadata: Value,
}

#[derive(Debug, Deserialize)]
struct CreateRoomRequest {
    id: String,
    name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BindProjectRequest {
    room_id: String,
    repo_path: String,
    latch_bin: Option<String>,
    created_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SetActorMappingRequest {
    switchboard_identity_id: String,
    latch_actor: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct CreateIdentityRequest {
    id: String,
    kind: Option<String>,
    display_name: Option<String>,
    status: Option<String>,
    status_text: Option<String>,
    metadata: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize)]
struct UpdateIdentityRequest {
    kind: Option<String>,
    display_name: Option<String>,
    status: Option<String>,
    status_text: Option<String>,
    metadata: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize)]
struct SeenIdentityRequest {
    status: Option<String>,
    status_text: Option<String>,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectContextResponse {
    ok: bool,
    project: ProjectBinding,
    switchboard_identity: Option<Identity>,
    actor: LatchActorResolution,
    fetched_at: String,
    project_context: Value,
    personal_context: Value,
    warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ContextStatus {
    status: String,
    project_context: ContextPartStatus,
    personal_context: ContextPartStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ContextPartStatus {
    status: String,
    error: Option<String>,
}

impl ContextStatus {
    fn from_parts(project_context: ContextPartStatus, personal_context: ContextPartStatus) -> Self {
        let status = match (
            project_context.status.as_str(),
            personal_context.status.as_str(),
        ) {
            ("live", "live") => "live",
            ("failed", "failed") => "failed",
            _ => "partial",
        };
        Self {
            status: status.to_string(),
            project_context,
            personal_context,
        }
    }
}

impl ContextPartStatus {
    fn live() -> Self {
        Self {
            status: "live".to_string(),
            error: None,
        }
    }

    fn failed(error: String) -> Self {
        Self {
            status: "failed".to_string(),
            error: Some(error),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LatchPromotion {
    source_event_id: String,
    source_seq: i64,
    room_id: String,
    source_thread_id: Option<String>,
    repo_path: String,
    latch_entity_type: String,
    latch_entity_id: String,
    summary_event_id: Option<String>,
    created_by: String,
    latch_actor: String,
    target_switchboard_identity_id: Option<String>,
    target_latch_actor: Option<String>,
    created_at: String,
}

struct NewLatchPromotion<'a> {
    source_event_id: &'a str,
    source_seq: i64,
    room_id: &'a str,
    source_thread_id: Option<&'a str>,
    repo_path: &'a str,
    latch_entity_type: &'a str,
    latch_entity_id: &'a str,
    created_by: &'a str,
    latch_actor: &'a str,
    target_switchboard_identity_id: Option<&'a str>,
    target_latch_actor: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PromoteLatchRequest {
    source_event_id: String,
    room_id: Option<String>,
    #[serde(rename = "as")]
    as_type: LatchPromotionKind,
    created_by: Option<String>,
    latch_actor: Option<String>,
    target_actor: Option<String>,
    title: Option<String>,
    body: Option<String>,
    priority: Option<String>,
    contract_name: Option<String>,
    contract_version: Option<String>,
    contract_format: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PromoteLatchResponse {
    ok: bool,
    duplicate: bool,
    project: ProjectBinding,
    source_event: SwitchEvent,
    actor: LatchActorResolution,
    target_actor: Option<LatchActorResolution>,
    promotion: LatchPromotion,
    latch_output: Value,
    summary_event: Option<SwitchEvent>,
    summary_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PrepResponse {
    ok: bool,
    project: ProjectBinding,
    actor: LatchActorResolution,
    thread_id: Option<String>,
    events: Vec<SwitchEvent>,
    project_context: Value,
    personal_context: Value,
    warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectHistoryPacket {
    ok: bool,
    schema_version: String,
    fetched_at: String,
    project: ProjectBinding,
    switchboard_identity: Option<Identity>,
    actor: LatchActorResolution,
    thread_id: Option<String>,
    event_limit: i64,
    event_window: EventWindow,
    context_status: ContextStatus,
    actor_mappings: Vec<LatchActorMapping>,
    summary: ProjectHistorySummary,
    events: Vec<SwitchEvent>,
    promotions: Vec<LatchPromotion>,
    project_context: Value,
    personal_context: Value,
    warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectHistorySummary {
    room_id: String,
    repo_path: String,
    thread_id: Option<String>,
    event_count: usize,
    promotion_count: usize,
    first_seq: Option<i64>,
    last_seq: Option<i64>,
    first_event_at: Option<String>,
    last_event_at: Option<String>,
    events_by_type: BTreeMap<String, usize>,
    promotions_by_type: BTreeMap<String, usize>,
    participants: Vec<ProjectParticipantSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectParticipantSummary {
    identity_id: String,
    kind: String,
    display_name: String,
    sent: usize,
    targeted: usize,
    first_seq: Option<i64>,
    last_seq: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectHistorySummaryPacket {
    ok: bool,
    schema_version: String,
    fetched_at: String,
    project: ProjectBinding,
    actor: LatchActorResolution,
    thread_id: Option<String>,
    event_limit: i64,
    event_window: EventWindow,
    context_status: ContextStatus,
    actor_mappings: Vec<LatchActorMapping>,
    summary: ProjectHistorySummary,
    promotions: Vec<LatchPromotion>,
    warnings: Vec<String>,
}

#[derive(Default)]
struct ParticipantAccumulator {
    kind: String,
    display_name: String,
    sent: usize,
    targeted: usize,
    first_seq: Option<i64>,
    last_seq: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EventWindow {
    after_seq: i64,
    limit: i64,
    included: usize,
    truncated: bool,
    first_seq: Option<i64>,
    last_seq: Option<i64>,
    selected_total_count: i64,
    room_latest_seq: Option<i64>,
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

#[derive(Debug, Deserialize)]
struct ProjectContextQuery {
    #[serde(rename = "for")]
    for_id: Option<String>,
    actor: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ProjectHistoryQuery {
    thread_id: Option<String>,
    #[serde(rename = "for")]
    for_id: Option<String>,
    actor: Option<String>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct PromotionsQuery {
    room_id: Option<String>,
    source_event_id: Option<String>,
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
        Command::Ping {
            target,
            text,
            room,
            from_id,
            display,
            kind,
            target_kind,
            thread,
            pretty,
        } => cli_ping(
            args.transport,
            &args.server,
            &args.db,
            target,
            text,
            room,
            from_id,
            display,
            kind,
            target_kind,
            thread,
            pretty,
        ),
        Command::Seen {
            event_id,
            from_id,
            pretty,
        } => receipt::cli(
            args.transport,
            &args.server,
            &args.db,
            &event_id,
            Some((from_id, receipt::Kind::Seen)),
            pretty,
        ),
        Command::Delivered {
            event_id,
            from_id,
            pretty,
        } => receipt::cli(
            args.transport,
            &args.server,
            &args.db,
            &event_id,
            Some((from_id, receipt::Kind::Delivered)),
            pretty,
        ),
        Command::Receipts { event_id, pretty } => receipt::cli(
            args.transport,
            &args.server,
            &args.db,
            &event_id,
            None,
            pretty,
        ),
        Command::Reachable { query, pretty } => {
            query.run(args.transport, &args.server, &args.db, pretty)
        }
        Command::Task(command) => tasks::run(command, args.transport, &args.server, &args.db),
        Command::Scope(command) => scope::run(command, args.transport, &args.server, &args.db),
        Command::Brief { query, pretty } => {
            query.run(args.transport, &args.server, &args.db, pretty)
        }
        Command::Wake(wake) => wake.run(args.transport, &args.server, &args.db),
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
        Command::Identity { command } => {
            cli_identity(args.transport, &args.server, &args.db, command)
        }
        Command::Project { command } => {
            cli_project(args.transport, &args.server, &args.db, command)
        }
        Command::Latch { command } => cli_latch(args.transport, &args.server, &args.db, command),
        Command::History { command } => {
            cli_history(args.transport, &args.server, &args.db, command)
        }
        Command::Prep {
            project,
            thread,
            for_id,
            actor,
            limit,
            pretty,
        } => cli_prep(
            args.transport,
            &args.server,
            &args.db,
            project,
            thread,
            for_id,
            actor,
            limit,
            pretty,
        ),
        Command::Whoami { from_id, pretty } => {
            cli_identity_show(args.transport, &args.server, &args.db, from_id, pretty)
        }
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
        .merge(scope::routes())
        .merge(tasks::routes())
        .route("/", get(ui_index))
        .route(
            "/work.css",
            get(|| async {
                (
                    [("content-type", "text/css; charset=utf-8")],
                    include_str!("../ui/work.css"),
                )
            }),
        )
        .route(
            "/work.js",
            get(|| async {
                (
                    [("content-type", "text/javascript; charset=utf-8")],
                    include_str!("../ui/work.js"),
                )
            }),
        )
        .route("/health", get(health))
        .route("/brief", get(brief::get))
        .route("/board", get(brief::board))
        .route("/rooms", get(list_rooms).post(create_room))
        .route("/identities", get(list_identities).post(create_identity))
        .route("/identities/{id}", get(get_identity).patch(update_identity))
        .route("/identities/{id}/seen", post(mark_identity_seen))
        .route("/projects", get(list_projects).post(bind_project))
        .route(
            "/projects/{room_id}",
            get(get_project).delete(unbind_project),
        )
        .route(
            "/projects/{room_id}/actor-mappings",
            get(list_project_actor_mappings).post(set_project_actor_mapping),
        )
        .route(
            "/projects/{room_id}/latch-context",
            get(get_project_latch_context),
        )
        .route("/projects/{room_id}/history", get(get_project_history))
        .route(
            "/latch/promotions",
            get(list_latch_promotions).post(promote_latch),
        )
        .route("/events", get(list_events).post(create_event))
        .route(
            "/events/{event_id}/seen",
            get(receipt::get).post(receipt::post),
        )
        .route("/events/{event_id}/delivered", post(receipt::delivered))
        .route("/reachable", get(discovery::reachable))
        .route("/receiver-leases", post(discovery::change))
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
    // A fabricated zero here could replay the full inbox of a new wake listener.
    with_store(&state, Store::latest_seq)
        .map(|latest_seq| {
            Json(Health {
                status: "ok",
                latest_seq,
                bind_mode: state.bind_mode,
                db_path: state.db_path.display().to_string(),
            })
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

async fn list_identities(State(state): State<AppState>) -> Response {
    with_store(&state, |store| store.list_identities())
        .map(Json)
        .into_response()
}

async fn create_identity(
    State(state): State<AppState>,
    Json(req): Json<CreateIdentityRequest>,
) -> Response {
    with_store(&state, |store| store.register_identity(req))
        .map(Json)
        .into_response()
}

async fn get_identity(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    with_store(&state, |store| store.identity_by_id(&id))
        .map(Json)
        .into_response()
}

async fn update_identity(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateIdentityRequest>,
) -> Response {
    with_store(&state, |store| store.update_identity(&id, req))
        .map(Json)
        .into_response()
}

async fn mark_identity_seen(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SeenIdentityRequest>,
) -> Response {
    with_store(&state, |store| store.mark_identity_seen(&id, req))
        .map(Json)
        .into_response()
}

async fn list_projects(State(state): State<AppState>) -> Response {
    with_store(&state, |store| store.list_projects())
        .map(Json)
        .into_response()
}

async fn bind_project(
    State(state): State<AppState>,
    Json(req): Json<BindProjectRequest>,
) -> Response {
    with_store(&state, |store| store.bind_project(req))
        .map(Json)
        .into_response()
}

async fn get_project(State(state): State<AppState>, Path(room_id): Path<String>) -> Response {
    with_store(&state, |store| store.project_by_room(&room_id))
        .map(Json)
        .into_response()
}

async fn unbind_project(State(state): State<AppState>, Path(room_id): Path<String>) -> Response {
    with_store(&state, |store| store.unbind_project(&room_id))
        .map(Json)
        .into_response()
}

async fn list_project_actor_mappings(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
) -> Response {
    with_store(&state, |store| store.list_project_actor_mappings(&room_id))
        .map(Json)
        .into_response()
}

async fn set_project_actor_mapping(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    Json(req): Json<SetActorMappingRequest>,
) -> Response {
    with_store(&state, |store| {
        store.set_project_actor_mapping(&room_id, req)
    })
    .map(Json)
    .into_response()
}

async fn get_project_latch_context(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    Query(q): Query<ProjectContextQuery>,
) -> Response {
    let for_id = q.for_id.unwrap_or_else(|| "agent.local".to_string());
    with_store(&state, |store| {
        store.project_latch_context(&room_id, &for_id, q.actor.as_deref())
    })
    .map(Json)
    .into_response()
}

async fn get_project_history(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    Query(q): Query<ProjectHistoryQuery>,
) -> Response {
    let for_id = q.for_id.unwrap_or_else(|| "agent.local".to_string());
    let limit = history_limit(q.limit.unwrap_or(500));
    with_store(&state, |store| {
        store.project_history(
            &room_id,
            q.thread_id.as_deref(),
            &for_id,
            q.actor.as_deref(),
            limit,
        )
    })
    .map(Json)
    .into_response()
}

async fn list_latch_promotions(
    State(state): State<AppState>,
    Query(q): Query<PromotionsQuery>,
) -> Response {
    with_store(&state, |store| {
        store.list_latch_promotions(q.room_id.as_deref(), q.source_event_id.as_deref())
    })
    .map(Json)
    .into_response()
}

async fn promote_latch(
    State(state): State<AppState>,
    Json(req): Json<PromoteLatchRequest>,
) -> Response {
    with_store(&state, |store| store.promote_latch_event(req))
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
    let room_ok = room.is_none_or(|room| event.room_id == room);
    let thread_ok = thread.is_none_or(|thread| event.thread_id.as_deref() == Some(thread));
    let target_kind_ok = target_kind.is_none_or(|kind| event.target.kind == kind);
    let target_id_ok = target_id.is_none_or(|id| event.target.id == id);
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
        self.conn.execute_batch(discovery::INIT)?;
        self.conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS identities (
              id TEXT PRIMARY KEY,
              kind TEXT NOT NULL,
              display_name TEXT NOT NULL,
              status TEXT NOT NULL,
              status_text TEXT,
              last_seen_at TEXT,
              created_at TEXT NOT NULL,
              updated_at TEXT NOT NULL,
              metadata_json TEXT NOT NULL DEFAULT '{}'
            );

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

            CREATE TABLE IF NOT EXISTS project_bindings (
              room_id TEXT PRIMARY KEY,
              repo_path TEXT NOT NULL,
              latch_bin TEXT,
              created_by TEXT NOT NULL,
              created_at TEXT NOT NULL,
              updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS latch_actor_mappings (
              switchboard_identity_id TEXT NOT NULL,
              repo_path TEXT NOT NULL,
              latch_actor TEXT NOT NULL,
              created_at TEXT NOT NULL,
              updated_at TEXT NOT NULL,
              PRIMARY KEY (switchboard_identity_id, repo_path)
            );

            CREATE TABLE IF NOT EXISTS latch_promotions (
              source_event_id TEXT NOT NULL,
              source_seq INTEGER NOT NULL,
              room_id TEXT NOT NULL,
              source_thread_id TEXT,
              repo_path TEXT NOT NULL,
              latch_entity_type TEXT NOT NULL,
              latch_entity_id TEXT NOT NULL,
              summary_event_id TEXT,
              created_by TEXT NOT NULL,
              latch_actor TEXT NOT NULL,
              target_switchboard_identity_id TEXT,
              target_latch_actor TEXT,
              created_at TEXT NOT NULL,
              PRIMARY KEY (source_event_id, repo_path, latch_entity_type)
            );

            CREATE INDEX IF NOT EXISTS idx_identities_kind ON identities(kind, id);
            CREATE INDEX IF NOT EXISTS idx_identities_status ON identities(status, id);
            CREATE INDEX IF NOT EXISTS idx_events_room_seq ON events(room_id, seq);
            CREATE INDEX IF NOT EXISTS idx_events_thread_seq ON events(thread_id, seq);
            CREATE INDEX IF NOT EXISTS idx_events_target_seq ON events(target_kind, target_id, seq);
            CREATE INDEX IF NOT EXISTS idx_project_bindings_repo ON project_bindings(repo_path);
            CREATE INDEX IF NOT EXISTS idx_latch_promotions_room ON latch_promotions(room_id, created_at);
            "#,
        )?;
        self.ensure_column(
            "latch_promotions",
            "source_seq",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        self.ensure_column("latch_promotions", "source_thread_id", "TEXT")?;
        self.ensure_column("latch_promotions", "summary_event_id", "TEXT")?;
        self.ensure_column(
            "latch_promotions",
            "latch_actor",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        self.ensure_column("latch_promotions", "target_switchboard_identity_id", "TEXT")?;
        self.ensure_column("latch_promotions", "target_latch_actor", "TEXT")?;
        self.seed_identity("system.switchboard", "system", "Switchboard", "available")?;
        self.seed_identity("agent.local", "agent", "Local Agent", "offline")?;
        self.seed_identity("human.mark", "human", "Mark", "offline")?;
        self.seed_identity("agent.bjarn", "agent", "Bjarn", "offline")?;
        self.seed_identity("agent.nix", "agent", "Nix", "offline")?;
        self.seed_identity("agent.helix", "agent", "Helix", "offline")?;
        self.create_room("ops", Some("Operations"))?;
        self.create_room("attention", Some("Attention"))?;
        self.create_room("approvals", Some("Approvals"))?;
        self.create_room("a2a", Some("A2A"))?;
        self.create_room("incidents", Some("Incidents"))?;
        self.create_room("handoffs", Some("Recent Handoffs"))?;
        Ok(())
    }

    fn ensure_column(&self, table: &str, column: &str, declaration: &str) -> Result<()> {
        validate_id(table, "table name")?;
        validate_id(column, "column name")?;
        let mut stmt = self.conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let columns = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !columns.iter().any(|name| name == column) {
            self.conn.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN {column} {declaration}"
            ))?;
        }
        Ok(())
    }

    fn latest_seq(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |row| {
                row.get(0)
            })?)
    }

    fn seed_identity(&self, id: &str, kind: &str, display_name: &str, status: &str) -> Result<()> {
        validate_id(id, "identity id")?;
        validate_identity_kind(kind)?;
        validate_status(status)?;
        let now = now();
        self.conn.execute(
            r#"
            INSERT OR IGNORE INTO identities (
              id, kind, display_name, status, status_text,
              last_seen_at, created_at, updated_at, metadata_json
            )
            VALUES (?1, ?2, ?3, ?4, NULL, NULL, ?5, ?5, '{}')
            "#,
            params![id, kind, display_name, status, now],
        )?;
        Ok(())
    }

    fn register_identity(&self, req: CreateIdentityRequest) -> Result<Identity> {
        validate_id(&req.id, "identity id")?;
        let kind = req
            .kind
            .unwrap_or_else(|| infer_identity_kind(&req.id).to_string());
        validate_identity_kind(&kind)?;
        let display_name = req
            .display_name
            .unwrap_or_else(|| default_display_name(&req.id));
        validate_display_name(&display_name)?;
        let status = req.status.unwrap_or_else(|| "available".to_string());
        validate_status(&status)?;
        validate_status_text(req.status_text.as_deref())?;
        let metadata = req.metadata.unwrap_or_else(|| json!({}));
        let metadata_json = serde_json::to_string(&metadata)?;
        let updated_at = now();

        self.conn.execute(
            r#"
            INSERT INTO identities (
              id, kind, display_name, status, status_text,
              last_seen_at, created_at, updated_at, metadata_json
            )
            VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?6, ?7)
            ON CONFLICT(id) DO UPDATE SET
              kind = excluded.kind,
              display_name = excluded.display_name,
              status = excluded.status,
              status_text = excluded.status_text,
              updated_at = excluded.updated_at,
              metadata_json = excluded.metadata_json
            "#,
            params![
                req.id,
                kind,
                display_name,
                status,
                req.status_text,
                updated_at,
                metadata_json
            ],
        )?;
        self.identity_by_id(&req.id)
    }

    fn update_identity(&self, id: &str, req: UpdateIdentityRequest) -> Result<Identity> {
        validate_id(id, "identity id")?;
        let existing = self.identity_by_id(id)?;
        let kind = req.kind.unwrap_or(existing.kind);
        validate_identity_kind(&kind)?;
        let display_name = req.display_name.unwrap_or(existing.display_name);
        validate_display_name(&display_name)?;
        let status = req.status.unwrap_or(existing.status);
        validate_status(&status)?;
        let status_text = req.status_text.or(existing.status_text);
        validate_status_text(status_text.as_deref())?;
        let metadata = req.metadata.unwrap_or(existing.metadata);
        let metadata_json = serde_json::to_string(&metadata)?;
        let updated_at = now();

        self.conn.execute(
            r#"
            UPDATE identities
            SET kind = ?2,
                display_name = ?3,
                status = ?4,
                status_text = ?5,
                updated_at = ?6,
                metadata_json = ?7
            WHERE id = ?1
            "#,
            params![
                id,
                kind,
                display_name,
                status,
                status_text,
                updated_at,
                metadata_json
            ],
        )?;
        self.identity_by_id(id)
    }

    fn mark_identity_seen(&self, id: &str, req: SeenIdentityRequest) -> Result<Identity> {
        validate_id(id, "identity id")?;
        let now = now();
        match self.identity_by_id(id) {
            Ok(existing) => {
                let status = req.status.unwrap_or(existing.status);
                validate_status(&status)?;
                let status_text = req.status_text.or(existing.status_text);
                validate_status_text(status_text.as_deref())?;
                self.conn.execute(
                    r#"
                    UPDATE identities
                    SET status = ?2,
                        status_text = ?3,
                        last_seen_at = ?4,
                        updated_at = ?4
                    WHERE id = ?1
                    "#,
                    params![id, status, status_text, now],
                )?;
            }
            Err(err) if is_sqlite_not_found(&err) => {
                let kind = infer_identity_kind(id);
                let status = req.status.unwrap_or_else(|| "available".to_string());
                validate_status(&status)?;
                validate_status_text(req.status_text.as_deref())?;
                self.conn.execute(
                    r#"
                    INSERT INTO identities (
                      id, kind, display_name, status, status_text,
                      last_seen_at, created_at, updated_at, metadata_json
                    )
                    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?6, '{}')
                    "#,
                    params![
                        id,
                        kind,
                        default_display_name(id),
                        status,
                        req.status_text,
                        now
                    ],
                )?;
            }
            Err(err) => return Err(err),
        }
        self.identity_by_id(id)
    }

    fn touch_sender_identity(&self, sender: &SenderInfo) -> Result<()> {
        validate_id(&sender.id, "sender id")?;
        validate_identity_kind(&sender.kind)?;
        validate_display_name(&sender.display_name)?;
        let now = now();
        self.conn.execute(
            r#"
            INSERT INTO identities (
              id, kind, display_name, status, status_text,
              last_seen_at, created_at, updated_at, metadata_json
            )
            VALUES (?1, ?2, ?3, 'available', NULL, ?4, ?4, ?4, '{}')
            ON CONFLICT(id) DO UPDATE SET
              kind = excluded.kind,
              display_name = excluded.display_name,
              last_seen_at = excluded.last_seen_at,
              updated_at = excluded.updated_at
            "#,
            params![sender.id, sender.kind, sender.display_name, now],
        )?;
        Ok(())
    }

    fn identity_by_id(&self, id: &str) -> Result<Identity> {
        validate_id(id, "identity id")?;
        self.conn
            .query_row(
                r#"
                SELECT
                  id, kind, display_name, status, status_text,
                  last_seen_at, created_at, updated_at, metadata_json
                FROM identities
                WHERE id = ?1
                "#,
                params![id],
                identity_from_row,
            )
            .map_err(Into::into)
    }

    fn list_identities(&self) -> Result<Vec<Identity>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT
              id, kind, display_name, status, status_text,
              last_seen_at, created_at, updated_at, metadata_json
            FROM identities
            ORDER BY kind, display_name, id
            "#,
        )?;
        let identities = stmt
            .query_map([], identity_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(identities)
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

    fn bind_project(&self, req: BindProjectRequest) -> Result<ProjectBinding> {
        validate_id(&req.room_id, "room id")?;
        let repo_path = canonical_repo_path(FsPath::new(&req.repo_path))?;
        let latch_bin = normalize_latch_bin(req.latch_bin.as_deref())?;
        let created_by = req.created_by.unwrap_or_else(|| "human.mark".to_string());
        validate_id(&created_by, "created by")?;
        let updated_at = now();
        self.create_room(&req.room_id, Some(&req.room_id))?;
        self.conn.execute(
            r#"
            INSERT INTO project_bindings (
              room_id, repo_path, latch_bin, created_by, created_at, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?5)
            ON CONFLICT(room_id) DO UPDATE SET
              repo_path = excluded.repo_path,
              latch_bin = excluded.latch_bin,
              created_by = excluded.created_by,
              updated_at = excluded.updated_at
            "#,
            params![req.room_id, repo_path, latch_bin, created_by, updated_at],
        )?;
        self.project_by_room(&req.room_id)
    }

    fn list_projects(&self) -> Result<Vec<ProjectBinding>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT room_id, repo_path, latch_bin, created_by, created_at, updated_at
            FROM project_bindings
            ORDER BY room_id
            "#,
        )?;
        let projects = stmt
            .query_map([], project_binding_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(projects)
    }

    fn project_by_room(&self, room_id: &str) -> Result<ProjectBinding> {
        validate_id(room_id, "room id")?;
        self.conn
            .query_row(
                r#"
                SELECT room_id, repo_path, latch_bin, created_by, created_at, updated_at
                FROM project_bindings
                WHERE room_id = ?1
                "#,
                params![room_id],
                project_binding_from_row,
            )
            .optional()?
            .ok_or_else(|| anyhow!("project room `{room_id}` is not bound to a Latch repo"))
    }

    fn unbind_project(&self, room_id: &str) -> Result<ProjectBinding> {
        let binding = self.project_by_room(room_id)?;
        self.conn.execute(
            "DELETE FROM project_bindings WHERE room_id = ?1",
            params![room_id],
        )?;
        Ok(binding)
    }

    fn set_project_actor_mapping(
        &self,
        room_id: &str,
        req: SetActorMappingRequest,
    ) -> Result<LatchActorMapping> {
        let binding = self.project_by_room(room_id)?;
        validate_id(&req.switchboard_identity_id, "switchboard identity id")?;
        validate_id(&req.latch_actor, "Latch actor")?;
        let updated_at = now();
        self.conn.execute(
            r#"
            INSERT INTO latch_actor_mappings (
              switchboard_identity_id, repo_path, latch_actor, created_at, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?4)
            ON CONFLICT(switchboard_identity_id, repo_path) DO UPDATE SET
              latch_actor = excluded.latch_actor,
              updated_at = excluded.updated_at
            "#,
            params![
                req.switchboard_identity_id,
                binding.repo_path,
                req.latch_actor,
                updated_at
            ],
        )?;
        self.latch_actor_mapping_by_identity(&binding.repo_path, &req.switchboard_identity_id)?
            .ok_or_else(|| anyhow!("failed to read stored actor mapping"))
    }

    fn latch_actor_mapping_by_identity(
        &self,
        repo_path: &str,
        identity_id: &str,
    ) -> Result<Option<LatchActorMapping>> {
        self.conn
            .query_row(
                r#"
                SELECT switchboard_identity_id, repo_path, latch_actor, created_at, updated_at
                FROM latch_actor_mappings
                WHERE repo_path = ?1 AND switchboard_identity_id = ?2
                "#,
                params![repo_path, identity_id],
                latch_actor_mapping_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    fn list_project_actor_mappings(&self, room_id: &str) -> Result<Vec<LatchActorMapping>> {
        let binding = self.project_by_room(room_id)?;
        let mut stmt = self.conn.prepare(
            r#"
            SELECT switchboard_identity_id, repo_path, latch_actor, created_at, updated_at
            FROM latch_actor_mappings
            WHERE repo_path = ?1
            ORDER BY switchboard_identity_id
            "#,
        )?;
        let mappings = stmt
            .query_map(params![binding.repo_path], latch_actor_mapping_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(mappings)
    }

    fn resolve_latch_actor(
        &self,
        binding: &ProjectBinding,
        identity_id: &str,
        actor_override: Option<&str>,
    ) -> Result<LatchActorResolution> {
        validate_id(identity_id, "Switchboard identity id")?;
        if let Some(actor) = actor_override {
            validate_id(actor, "Latch actor")?;
            return Ok(LatchActorResolution {
                switchboard_identity_id: identity_id.to_string(),
                latch_actor: actor.to_string(),
                mapped: actor != identity_id,
            });
        }
        if let Some(mapping) =
            self.latch_actor_mapping_by_identity(&binding.repo_path, identity_id)?
        {
            return Ok(LatchActorResolution {
                switchboard_identity_id: identity_id.to_string(),
                latch_actor: mapping.latch_actor,
                mapped: true,
            });
        }
        Ok(LatchActorResolution {
            switchboard_identity_id: identity_id.to_string(),
            latch_actor: identity_id.to_string(),
            mapped: false,
        })
    }

    fn project_latch_context(
        &self,
        room_id: &str,
        for_id: &str,
        actor_override: Option<&str>,
    ) -> Result<ProjectContextResponse> {
        let (context, _status) =
            self.project_latch_context_inner(room_id, for_id, actor_override, false)?;
        Ok(context)
    }

    fn project_latch_context_inner(
        &self,
        room_id: &str,
        for_id: &str,
        actor_override: Option<&str>,
        allow_partial: bool,
    ) -> Result<(ProjectContextResponse, ContextStatus)> {
        validate_id(for_id, "Switchboard identity id")?;
        let project = self.project_by_room(room_id)?;
        let actor = self.resolve_latch_actor(&project, for_id, actor_override)?;
        let switchboard_identity = self.identity_by_id(for_id).ok();
        let project_status_result = run_latch_json(
            &project,
            [
                "--repo",
                &project.repo_path,
                "--actor",
                &actor.latch_actor,
                "--format",
                "json",
                "status",
            ],
        );
        let personal_context_result = run_latch_json(
            &project,
            [
                "--repo",
                &project.repo_path,
                "--actor",
                &actor.latch_actor,
                "--format",
                "json",
                "context",
                "--for",
                &actor.latch_actor,
            ],
        );
        let mut warnings = project_binding_warnings(&project);
        if !actor.mapped && actor_override.is_none() {
            warnings.push(format!(
                "no actor mapping for `{}`; using exact Latch actor `{}`",
                actor.switchboard_identity_id, actor.latch_actor
            ));
        }

        let (project_context, project_context_status) = match project_status_result {
            Ok(project_status) => (
                project_status
                    .get("status")
                    .cloned()
                    .unwrap_or(project_status),
                ContextPartStatus::live(),
            ),
            Err(err) if allow_partial => {
                let error = err.to_string();
                warnings.push(format!("project Latch status unavailable: {error}"));
                (Value::Null, ContextPartStatus::failed(error))
            }
            Err(err) => return Err(err),
        };
        let (personal_context, personal_context_status) = match personal_context_result {
            Ok(personal_context) => (
                personal_context
                    .get("context")
                    .cloned()
                    .unwrap_or(personal_context),
                ContextPartStatus::live(),
            ),
            Err(err) if allow_partial => {
                let error = err.to_string();
                warnings.push(format!("personal Latch context unavailable: {error}"));
                (Value::Null, ContextPartStatus::failed(error))
            }
            Err(err) => return Err(err),
        };
        let context_status =
            ContextStatus::from_parts(project_context_status, personal_context_status);

        Ok((
            ProjectContextResponse {
                ok: true,
                project,
                switchboard_identity,
                actor,
                fetched_at: now(),
                project_context,
                personal_context,
                warnings,
            },
            context_status,
        ))
    }

    fn event_window(
        &self,
        room_id: Option<&str>,
        thread_id: Option<&str>,
        after_seq: i64,
        limit: i64,
        events: &[SwitchEvent],
    ) -> Result<EventWindow> {
        let selected_total_count = self.count_events(room_id, thread_id, None, None, after_seq)?;
        let room_latest_seq = match room_id {
            Some(room_id) => self.latest_seq_for_room(room_id)?,
            None => Some(self.latest_seq()?),
        };
        Ok(EventWindow {
            after_seq,
            limit,
            included: events.len(),
            truncated: selected_total_count > events.len() as i64,
            first_seq: events.first().map(|event| event.seq),
            last_seq: events.last().map(|event| event.seq),
            selected_total_count,
            room_latest_seq,
        })
    }

    fn count_events(
        &self,
        room_id: Option<&str>,
        thread_id: Option<&str>,
        target_kind: Option<&str>,
        target_id: Option<&str>,
        after_seq: i64,
    ) -> Result<i64> {
        validate_optional_id(room_id, "room id")?;
        validate_optional_id(thread_id, "thread id")?;
        validate_optional_id(target_kind, "target kind")?;
        validate_optional_id(target_id, "target id")?;
        let count = self.conn.query_row(
            r#"
            SELECT COUNT(*) FROM events
            WHERE seq > ?1
              AND (?2 IS NULL OR room_id = ?2)
              AND (?3 IS NULL OR thread_id = ?3)
              AND (?4 IS NULL OR target_kind = ?4)
              AND (?5 IS NULL OR target_id = ?5)
            "#,
            params![after_seq, room_id, thread_id, target_kind, target_id],
            |row| row.get(0),
        )?;
        Ok(count)
    }

    fn latest_seq_for_room(&self, room_id: &str) -> Result<Option<i64>> {
        validate_id(room_id, "room id")?;
        let latest = self.conn.query_row(
            "SELECT MAX(seq) FROM events WHERE room_id = ?1",
            params![room_id],
            |row| row.get(0),
        )?;
        Ok(latest)
    }

    fn project_history(
        &self,
        room_id: &str,
        thread_id: Option<&str>,
        for_id: &str,
        actor_override: Option<&str>,
        limit: i64,
    ) -> Result<ProjectHistoryPacket> {
        let limit = history_limit(limit);
        let (context, context_status) =
            self.project_latch_context_inner(room_id, for_id, actor_override, true)?;
        let actor_mappings = self.list_project_actor_mappings(room_id)?;
        let events = self.list_events(Some(room_id), thread_id, None, None, 0, limit)?;
        let event_window = self.event_window(Some(room_id), thread_id, 0, limit, &events)?;
        let promotions = self
            .list_latch_promotions(Some(room_id), None)?
            .into_iter()
            .filter(|promotion| {
                thread_id.is_none_or(|thread_id| {
                    promotion.source_thread_id.as_deref() == Some(thread_id)
                })
            })
            .collect::<Vec<_>>();
        let summary = summarize_project_history(
            &context.project,
            thread_id.map(ToString::to_string),
            &events,
            &promotions,
        );

        Ok(ProjectHistoryPacket {
            ok: true,
            schema_version: "switchboard.project_history.v1".to_string(),
            fetched_at: now(),
            project: context.project,
            switchboard_identity: context.switchboard_identity,
            actor: context.actor,
            thread_id: thread_id.map(ToString::to_string),
            event_limit: limit,
            event_window,
            context_status,
            actor_mappings,
            summary,
            events,
            promotions,
            project_context: context.project_context,
            personal_context: context.personal_context,
            warnings: context.warnings,
        })
    }

    fn project_prep(
        &self,
        room_id: &str,
        thread_id: Option<&str>,
        for_id: &str,
        actor_override: Option<&str>,
        limit: i64,
    ) -> Result<PrepResponse> {
        let context = self.project_latch_context(room_id, for_id, actor_override)?;
        let events = self.list_events(Some(room_id), thread_id, None, None, 0, limit)?;
        Ok(PrepResponse {
            ok: true,
            project: context.project,
            actor: context.actor,
            thread_id: thread_id.map(ToString::to_string),
            events,
            project_context: context.project_context,
            personal_context: context.personal_context,
            warnings: context.warnings,
        })
    }

    fn resolve_promotion_target_actor(
        &self,
        binding: &ProjectBinding,
        source_event: &SwitchEvent,
        req: &PromoteLatchRequest,
    ) -> Result<Option<LatchActorResolution>> {
        if let Some(target_actor) = &req.target_actor {
            return self
                .resolve_latch_actor(binding, target_actor, None)
                .map(Some);
        }
        if matches!(
            source_event.target.kind.as_str(),
            "agent" | "human" | "service"
        ) {
            return self
                .resolve_latch_actor(binding, &source_event.target.id, None)
                .map(Some);
        }
        Ok(None)
    }

    fn append_event(&self, req: CreateEventRequest) -> Result<SwitchEvent> {
        if let Some(meta) = &req.meta {
            for key in ["task_v1", "scope_v1", "verification_v1"] {
                if meta.get(key).is_some() {
                    return Err(anyhow!("meta.{key} is reserved for managed records"));
                }
            }
        }
        if req.meta.as_ref().is_some_and(receipt::has_marker) {
            return Err(anyhow!(
                "meta.seen_event_id and meta.delivered_event_id are reserved for receipts"
            ));
        }
        self.insert_event(req)
    }

    fn insert_event(&self, req: CreateEventRequest) -> Result<SwitchEvent> {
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
        validate_identity_kind(&sender.kind)?;
        validate_display_name(&sender.display_name)?;
        self.touch_sender_identity(&sender)?;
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

    fn event_by_id(&self, event_id: &str) -> Result<SwitchEvent> {
        let seq = seq_from_event_id(event_id)?;
        self.event_by_seq(seq)
            .with_context(|| format!("Switchboard event `{event_id}` not found"))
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

    fn promote_latch_event(&self, req: PromoteLatchRequest) -> Result<PromoteLatchResponse> {
        let source_event = self.event_by_id(&req.source_event_id)?;
        let source_event_id = source_event.id.clone();
        let room_id = req
            .room_id
            .clone()
            .unwrap_or_else(|| source_event.room_id.clone());
        validate_id(&room_id, "room id")?;
        if source_event.room_id != room_id {
            return Err(anyhow!(
                "event `{}` belongs to room `{}`, not `{room_id}`",
                source_event.id,
                source_event.room_id
            ));
        }
        let project = self.project_by_room(&room_id)?;
        let latch_entity_type = req.as_type.entity_type().to_string();
        let created_by = req.created_by.as_deref().unwrap_or("agent.local");
        validate_id(created_by, "created by")?;

        if let Some(existing) = self.latch_promotion_by_source(
            &source_event_id,
            &project.repo_path,
            &latch_entity_type,
        )? {
            let actor =
                self.resolve_latch_actor(&project, created_by, req.latch_actor.as_deref())?;
            let target_actor = promotion_target_resolution(&existing);
            return Ok(PromoteLatchResponse {
                ok: true,
                duplicate: true,
                project,
                source_event,
                actor,
                target_actor,
                promotion: existing,
                latch_output: json!({
                    "ok": true,
                    "duplicate": true,
                    "message": "promotion already exists"
                }),
                summary_event: None,
                summary_error: None,
            });
        }

        let actor = self.resolve_latch_actor(&project, created_by, req.latch_actor.as_deref())?;
        let source_sender_actor =
            self.resolve_latch_actor(&project, &source_event.sender.id, None)?;
        let target_actor = self.resolve_promotion_target_actor(&project, &source_event, &req)?;
        let latch_output = run_latch_promotion(
            &project,
            &source_event,
            &req,
            &actor.latch_actor,
            &source_sender_actor.latch_actor,
            target_actor
                .as_ref()
                .map(|actor| actor.latch_actor.as_str()),
        )?;
        let latch_entity_id = extract_latch_entity_id(&latch_output, req.as_type)?;
        let mut promotion = self.insert_latch_promotion(NewLatchPromotion {
            source_event_id: &source_event_id,
            source_seq: source_event.seq,
            room_id: &room_id,
            source_thread_id: source_event.thread_id.as_deref(),
            repo_path: &project.repo_path,
            latch_entity_type: &latch_entity_type,
            latch_entity_id: &latch_entity_id,
            created_by,
            latch_actor: &actor.latch_actor,
            target_switchboard_identity_id: target_actor
                .as_ref()
                .map(|actor| actor.switchboard_identity_id.as_str()),
            target_latch_actor: target_actor
                .as_ref()
                .map(|actor| actor.latch_actor.as_str()),
        })?;

        let summary_result = self.append_event(build_promotion_summary_request(
            &source_event,
            &project,
            &promotion,
            req.as_type,
            created_by,
        ));
        let (summary_event, summary_error) = match summary_result {
            Ok(event) => {
                promotion = self.update_latch_promotion_summary(
                    &source_event_id,
                    &project.repo_path,
                    &latch_entity_type,
                    &event.id,
                )?;
                (Some(event), None)
            }
            Err(err) => (None, Some(err.to_string())),
        };

        Ok(PromoteLatchResponse {
            ok: true,
            duplicate: false,
            project,
            source_event,
            actor,
            target_actor,
            promotion,
            latch_output,
            summary_event,
            summary_error,
        })
    }

    fn insert_latch_promotion(&self, new: NewLatchPromotion<'_>) -> Result<LatchPromotion> {
        let created_at = now();
        self.conn.execute(
            r#"
            INSERT INTO latch_promotions (
              source_event_id, source_seq, room_id, source_thread_id, repo_path,
              latch_entity_type, latch_entity_id, summary_event_id,
              created_by, latch_actor, target_switchboard_identity_id,
              target_latch_actor, created_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, ?10, ?11, ?12)
            "#,
            params![
                new.source_event_id,
                new.source_seq,
                new.room_id,
                new.source_thread_id,
                new.repo_path,
                new.latch_entity_type,
                new.latch_entity_id,
                new.created_by,
                new.latch_actor,
                new.target_switchboard_identity_id,
                new.target_latch_actor,
                created_at
            ],
        )?;
        self.latch_promotion_by_source(new.source_event_id, new.repo_path, new.latch_entity_type)?
            .ok_or_else(|| anyhow!("failed to read stored Latch promotion"))
    }

    fn update_latch_promotion_summary(
        &self,
        source_event_id: &str,
        repo_path: &str,
        latch_entity_type: &str,
        summary_event_id: &str,
    ) -> Result<LatchPromotion> {
        self.conn.execute(
            r#"
            UPDATE latch_promotions
            SET summary_event_id = ?4
            WHERE source_event_id = ?1 AND repo_path = ?2 AND latch_entity_type = ?3
            "#,
            params![
                source_event_id,
                repo_path,
                latch_entity_type,
                summary_event_id
            ],
        )?;
        self.latch_promotion_by_source(source_event_id, repo_path, latch_entity_type)?
            .ok_or_else(|| anyhow!("failed to read updated Latch promotion"))
    }

    fn latch_promotion_by_source(
        &self,
        source_event_id: &str,
        repo_path: &str,
        latch_entity_type: &str,
    ) -> Result<Option<LatchPromotion>> {
        validate_id(source_event_id, "source event id")?;
        validate_id(latch_entity_type, "Latch entity type")?;
        self.conn
            .query_row(
                r#"
                SELECT source_event_id, source_seq, room_id, source_thread_id,
                       repo_path, latch_entity_type, latch_entity_id,
                       summary_event_id, created_by, latch_actor,
                       target_switchboard_identity_id, target_latch_actor, created_at
                FROM latch_promotions
                WHERE source_event_id = ?1 AND repo_path = ?2 AND latch_entity_type = ?3
                "#,
                params![source_event_id, repo_path, latch_entity_type],
                latch_promotion_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    fn list_latch_promotions(
        &self,
        room_id: Option<&str>,
        source_event_id: Option<&str>,
    ) -> Result<Vec<LatchPromotion>> {
        validate_optional_id(room_id, "room id")?;
        validate_optional_id(source_event_id, "source event id")?;
        let mut stmt = self.conn.prepare(
            r#"
            SELECT source_event_id, source_seq, room_id, source_thread_id,
                   repo_path, latch_entity_type, latch_entity_id,
                   summary_event_id, created_by, latch_actor,
                   target_switchboard_identity_id, target_latch_actor, created_at
            FROM latch_promotions
            WHERE (?1 IS NULL OR room_id = ?1)
              AND (?2 IS NULL OR source_event_id = ?2)
            ORDER BY created_at DESC
            "#,
        )?;
        let promotions = stmt
            .query_map(params![room_id, source_event_id], latch_promotion_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(promotions)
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

fn is_sqlite_not_found(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<SqlError>(),
        Some(SqlError::QueryReturnedNoRows)
    )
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

fn project_binding_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectBinding> {
    let repo_path: String = row.get(1)?;
    Ok(ProjectBinding {
        room_id: row.get(0)?,
        latch_workspace: latch_workspace_path(&repo_path),
        repo_path,
        latch_bin: row.get(2)?,
        created_by: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
    })
}

fn latch_actor_mapping_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<LatchActorMapping> {
    Ok(LatchActorMapping {
        switchboard_identity_id: row.get(0)?,
        repo_path: row.get(1)?,
        latch_actor: row.get(2)?,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
    })
}

fn latch_promotion_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<LatchPromotion> {
    Ok(LatchPromotion {
        source_event_id: row.get(0)?,
        source_seq: row.get(1)?,
        room_id: row.get(2)?,
        source_thread_id: row.get(3)?,
        repo_path: row.get(4)?,
        latch_entity_type: row.get(5)?,
        latch_entity_id: row.get(6)?,
        summary_event_id: row.get(7)?,
        created_by: row.get(8)?,
        latch_actor: row.get(9)?,
        target_switchboard_identity_id: row.get(10)?,
        target_latch_actor: row.get(11)?,
        created_at: row.get(12)?,
    })
}

fn identity_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Identity> {
    let metadata_json: String = row.get(8)?;
    Ok(Identity {
        id: row.get(0)?,
        kind: row.get(1)?,
        display_name: row.get(2)?,
        status: row.get(3)?,
        status_text: row.get(4)?,
        last_seen_at: row.get(5)?,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
        metadata: serde_json::from_str(&metadata_json).unwrap_or_else(|_| json!({})),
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

fn seq_from_event_id(event_id: &str) -> Result<i64> {
    let raw = event_id.strip_prefix("evt_").unwrap_or(event_id);
    let seq = raw
        .parse::<i64>()
        .with_context(|| format!("invalid Switchboard event id `{event_id}`"))?;
    if seq < 1 {
        return Err(anyhow!(
            "Switchboard event id `{event_id}` must be positive"
        ));
    }
    Ok(seq)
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

fn validate_identity_kind(kind: &str) -> Result<()> {
    validate_id(kind, "identity kind")?;
    if IDENTITY_KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(anyhow!(
            "unknown identity kind `{}`; expected one of {}",
            kind,
            IDENTITY_KINDS.join(", ")
        ))
    }
}

fn validate_display_name(display_name: &str) -> Result<()> {
    if display_name.trim().is_empty() {
        return Err(anyhow!("display name cannot be empty"));
    }
    if display_name.len() > 128 {
        return Err(anyhow!("display name cannot be longer than 128 characters"));
    }
    Ok(())
}

fn validate_status(status: &str) -> Result<()> {
    validate_id(status, "identity status")
}

fn validate_status_text(status_text: Option<&str>) -> Result<()> {
    if let Some(status_text) = status_text {
        if status_text.len() > 512 {
            return Err(anyhow!("status text cannot be longer than 512 characters"));
        }
    }
    Ok(())
}

fn infer_identity_kind(id: &str) -> &'static str {
    if id.starts_with("human.") {
        "human"
    } else if id.starts_with("service.") {
        "service"
    } else if id.starts_with("system.") {
        "system"
    } else {
        "agent"
    }
}

fn default_display_name(id: &str) -> String {
    let tail = id.rsplit(['.', ':', '/']).next().unwrap_or(id);
    let mut chars = tail.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => id.to_string(),
    }
}

fn clamp_limit(limit: i64) -> i64 {
    limit.clamp(1, 1000)
}

fn history_limit(limit: i64) -> i64 {
    limit.clamp(1, 10_000)
}

fn summarize_project_history(
    project: &ProjectBinding,
    thread_id: Option<String>,
    events: &[SwitchEvent],
    promotions: &[LatchPromotion],
) -> ProjectHistorySummary {
    let mut events_by_type = BTreeMap::new();
    let mut promotions_by_type = BTreeMap::new();
    let mut participants: BTreeMap<String, ParticipantAccumulator> = BTreeMap::new();

    for event in events {
        *events_by_type.entry(event.event_type.clone()).or_insert(0) += 1;
        record_participant(
            &mut participants,
            &event.sender.id,
            &event.sender.kind,
            &event.sender.display_name,
            event.seq,
            true,
        );
        if matches!(event.target.kind.as_str(), "agent" | "human" | "service") {
            record_participant(
                &mut participants,
                &event.target.id,
                &event.target.kind,
                &default_display_name(&event.target.id),
                event.seq,
                false,
            );
        }
    }

    for promotion in promotions {
        *promotions_by_type
            .entry(promotion.latch_entity_type.clone())
            .or_insert(0) += 1;
    }

    let participants = participants
        .into_iter()
        .map(|(identity_id, participant)| ProjectParticipantSummary {
            identity_id,
            kind: participant.kind,
            display_name: participant.display_name,
            sent: participant.sent,
            targeted: participant.targeted,
            first_seq: participant.first_seq,
            last_seq: participant.last_seq,
        })
        .collect();

    ProjectHistorySummary {
        room_id: project.room_id.clone(),
        repo_path: project.repo_path.clone(),
        thread_id,
        event_count: events.len(),
        promotion_count: promotions.len(),
        first_seq: events.first().map(|event| event.seq),
        last_seq: events.last().map(|event| event.seq),
        first_event_at: events.first().map(|event| event.created_at.clone()),
        last_event_at: events.last().map(|event| event.created_at.clone()),
        events_by_type,
        promotions_by_type,
        participants,
    }
}

fn record_participant(
    participants: &mut BTreeMap<String, ParticipantAccumulator>,
    identity_id: &str,
    kind: &str,
    display_name: &str,
    seq: i64,
    sent: bool,
) {
    let participant = participants
        .entry(identity_id.to_string())
        .or_insert_with(|| ParticipantAccumulator {
            kind: kind.to_string(),
            display_name: display_name.to_string(),
            ..ParticipantAccumulator::default()
        });
    if sent {
        participant.sent += 1;
        participant.display_name = display_name.to_string();
        participant.kind = kind.to_string();
    } else {
        participant.targeted += 1;
    }
    participant.first_seq = Some(participant.first_seq.map_or(seq, |first| first.min(seq)));
    participant.last_seq = Some(participant.last_seq.map_or(seq, |last| last.max(seq)));
}

fn project_history_summary_packet(packet: &ProjectHistoryPacket) -> ProjectHistorySummaryPacket {
    ProjectHistorySummaryPacket {
        ok: packet.ok,
        schema_version: packet.schema_version.clone(),
        fetched_at: packet.fetched_at.clone(),
        project: packet.project.clone(),
        actor: packet.actor.clone(),
        thread_id: packet.thread_id.clone(),
        event_limit: packet.event_limit,
        event_window: packet.event_window.clone(),
        context_status: packet.context_status.clone(),
        actor_mappings: packet.actor_mappings.clone(),
        summary: packet.summary.clone(),
        promotions: packet.promotions.clone(),
        warnings: packet.warnings.clone(),
    }
}

fn project_history_markdown(packet: &ProjectHistoryPacket) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# Switchboard Project History: `{}`\n\n",
        packet.project.room_id
    ));
    out.push_str(&format!("- Fetched: `{}`\n", packet.fetched_at));
    out.push_str(&format!("- Repo: `{}`\n", packet.project.repo_path));
    if let Some(thread_id) = &packet.thread_id {
        out.push_str(&format!("- Thread: `{thread_id}`\n"));
    }
    out.push_str(&format!(
        "- Events: `{}`\n- Latch promotions: `{}`\n",
        packet.summary.event_count, packet.summary.promotion_count
    ));
    out.push_str(&format!(
        "- Event window: included `{}` of `{}` matching event(s), truncated: `{}`\n",
        packet.event_window.included,
        packet.event_window.selected_total_count,
        packet.event_window.truncated
    ));
    out.push_str(&format!(
        "- Latch context status: `{}`\n",
        packet.context_status.status
    ));
    if let (Some(first), Some(last)) = (packet.summary.first_seq, packet.summary.last_seq) {
        out.push_str(&format!("- Sequence span: `{first}` to `{last}`\n"));
    }
    out.push('\n');

    out.push_str("## Participants\n\n");
    if packet.summary.participants.is_empty() {
        out.push_str("_No participants in the selected event window._\n\n");
    } else {
        for participant in &packet.summary.participants {
            out.push_str(&format!(
                "- {} (`{}`, {}): sent {}, targeted {}\n",
                participant.display_name,
                participant.identity_id,
                participant.kind,
                participant.sent,
                participant.targeted
            ));
        }
        out.push('\n');
    }

    out.push_str("## Event Types\n\n");
    if packet.summary.events_by_type.is_empty() {
        out.push_str("_No events in the selected event window._\n\n");
    } else {
        for (event_type, count) in &packet.summary.events_by_type {
            out.push_str(&format!("- `{event_type}`: {count}\n"));
        }
        out.push('\n');
    }

    out.push_str("## Latch Promotions\n\n");
    if packet.promotions.is_empty() {
        out.push_str("_No Switchboard events were promoted into Latch in this selection._\n\n");
    } else {
        for promotion in &packet.promotions {
            let target = promotion
                .target_latch_actor
                .as_deref()
                .map(|actor| format!(" -> `{actor}`"))
                .unwrap_or_default();
            out.push_str(&format!(
                "- `{}` `{}` from `{}` by `{}`{} at `{}`\n",
                promotion.latch_entity_type,
                promotion.latch_entity_id,
                promotion.source_event_id,
                promotion.latch_actor,
                target,
                promotion.created_at
            ));
        }
        out.push('\n');
    }

    if !packet.warnings.is_empty() {
        out.push_str("## Warnings\n\n");
        for warning in &packet.warnings {
            out.push_str(&format!("- {warning}\n"));
        }
        out.push('\n');
    }

    out.push_str("## Timeline\n\n");
    if packet.events.is_empty() {
        out.push_str("_No events in the selected event window._\n");
    } else {
        for event in &packet.events {
            let text = shorten_line(&event_text(event), 180);
            out.push_str(&format!(
                "### #{} `{}` {} -> {} `{}`\n\n{}\n\n",
                event.seq,
                event.event_type,
                event.sender.display_name,
                event.target.kind,
                event.target.id,
                text
            ));
        }
    }
    out
}

impl LatchPromotionKind {
    fn entity_type(self) -> &'static str {
        match self {
            LatchPromotionKind::Task => "task",
            LatchPromotionKind::Hazard
            | LatchPromotionKind::Handoff
            | LatchPromotionKind::Observation => "note",
            LatchPromotionKind::Decision => "decision",
            LatchPromotionKind::Contract => "contract",
        }
    }

    fn output_key(self) -> &'static str {
        match self {
            LatchPromotionKind::Task => "task",
            LatchPromotionKind::Hazard
            | LatchPromotionKind::Handoff
            | LatchPromotionKind::Observation => "note",
            LatchPromotionKind::Decision => "decision",
            LatchPromotionKind::Contract => "contract",
        }
    }

    fn note_kind(self) -> Option<&'static str> {
        match self {
            LatchPromotionKind::Hazard => Some("hazard"),
            LatchPromotionKind::Handoff => Some("handoff"),
            LatchPromotionKind::Observation => Some("observation"),
            _ => None,
        }
    }

    fn summary_event_type(self) -> &'static str {
        match self {
            LatchPromotionKind::Task => "task",
            LatchPromotionKind::Handoff => "handoff",
            LatchPromotionKind::Contract => "artifact",
            LatchPromotionKind::Hazard
            | LatchPromotionKind::Observation
            | LatchPromotionKind::Decision => "finding",
        }
    }

    fn label(self) -> &'static str {
        match self {
            LatchPromotionKind::Task => "task",
            LatchPromotionKind::Hazard => "hazard",
            LatchPromotionKind::Handoff => "handoff",
            LatchPromotionKind::Observation => "observation",
            LatchPromotionKind::Decision => "decision",
            LatchPromotionKind::Contract => "contract",
        }
    }
}

fn canonical_repo_path(path: &FsPath) -> Result<String> {
    let canonical = fs::canonicalize(path)
        .with_context(|| format!("repo path `{}` does not exist", path.display()))?;
    if !canonical.is_dir() {
        return Err(anyhow!("repo path `{}` is not a directory", path.display()));
    }
    Ok(canonical.display().to_string())
}

fn normalize_latch_bin(raw: Option<&str>) -> Result<Option<String>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.trim().is_empty() {
        return Err(anyhow!("latch binary path cannot be empty"));
    }
    let path = FsPath::new(raw);
    if path.is_absolute() || raw.contains('/') {
        let canonical = fs::canonicalize(path)
            .with_context(|| format!("latch binary `{}` does not exist", path.display()))?;
        if !canonical.is_file() {
            return Err(anyhow!(
                "latch binary `{}` is not a file",
                canonical.display()
            ));
        }
        return Ok(Some(canonical.display().to_string()));
    }
    Ok(Some(raw.to_string()))
}

fn latch_workspace_path(repo_path: &str) -> String {
    FsPath::new(repo_path)
        .join(".agent-workspace")
        .join("workspace.sqlite")
        .display()
        .to_string()
}

fn resolve_latch_bin(project: &ProjectBinding) -> PathBuf {
    project
        .latch_bin
        .as_deref()
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("SWITCHBOARD_LATCH_BIN")
                .ok()
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| PathBuf::from("latch"))
}

fn project_binding_warnings(project: &ProjectBinding) -> Vec<String> {
    if project.latch_bin.is_none() {
        vec![
            "project binding has no explicit latch_bin; Switchboard will resolve Latch via SWITCHBOARD_LATCH_BIN or PATH".to_string(),
        ]
    } else {
        Vec::new()
    }
}

fn warn_project_binding_if_needed(project: &ProjectBinding) {
    for warning in project_binding_warnings(project) {
        eprintln!("warning: {warning}");
    }
}

fn run_latch_json<I, S>(project: &ProjectBinding, args: I) -> Result<Value>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let latch_bin = resolve_latch_bin(project);
    let output = ProcessCommand::new(&latch_bin)
        .args(args)
        .output()
        .with_context(|| {
            format!(
                "failed to run latch binary `{}`; bind the project with --latch-bin or set SWITCHBOARD_LATCH_BIN",
                latch_bin.display()
            )
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if stderr.is_empty() { stdout } else { stderr };
        return Err(anyhow!("latch command failed: {detail}"));
    }
    let stdout = String::from_utf8(output.stdout).context("latch output was not valid UTF-8")?;
    serde_json::from_str(&stdout).with_context(|| "latch output was not valid JSON")
}

fn run_latch_promotion(
    project: &ProjectBinding,
    source_event: &SwitchEvent,
    req: &PromoteLatchRequest,
    latch_actor: &str,
    source_sender_latch_actor: &str,
    target_latch_actor: Option<&str>,
) -> Result<Value> {
    let source_text = event_text(source_event);
    let title = promotion_title(req.title.as_deref(), &source_text, req.as_type);
    let body = promotion_body(req.body.as_deref(), &source_text, source_event);
    let mut args = vec![
        "--repo".to_string(),
        project.repo_path.clone(),
        "--actor".to_string(),
        latch_actor.to_string(),
        "--format".to_string(),
        "json".to_string(),
    ];

    match req.as_type {
        LatchPromotionKind::Task => {
            let target = target_latch_actor
                .ok_or_else(|| anyhow!("task promotion requires --to <actor>"))?;
            validate_id(target, "task assignee")?;
            args.extend([
                "task".to_string(),
                "add".to_string(),
                "--to".to_string(),
                target.to_string(),
                "--title".to_string(),
                title,
                "--body".to_string(),
                body,
            ]);
            if let Some(priority) = &req.priority {
                validate_id(priority, "task priority")?;
                args.extend(["--priority".to_string(), priority.clone()]);
            }
        }
        LatchPromotionKind::Hazard
        | LatchPromotionKind::Handoff
        | LatchPromotionKind::Observation => {
            args.extend([
                "note".to_string(),
                "add".to_string(),
                "--kind".to_string(),
                req.as_type.note_kind().unwrap_or("observation").to_string(),
                "--body".to_string(),
                body,
            ]);
        }
        LatchPromotionKind::Decision => {
            args.extend([
                "decision".to_string(),
                "add".to_string(),
                "--title".to_string(),
                title,
                "--body".to_string(),
                body,
                "--participant".to_string(),
                latch_actor.to_string(),
            ]);
            push_unique_arg(&mut args, "--participant", source_sender_latch_actor);
            if let Some(target) = target_latch_actor {
                push_unique_arg(&mut args, "--participant", target);
            }
        }
        LatchPromotionKind::Contract => {
            let name = req
                .contract_name
                .clone()
                .or_else(|| req.title.clone())
                .ok_or_else(|| anyhow!("contract promotion requires --contract-name"))?;
            let version = req
                .contract_version
                .clone()
                .unwrap_or_else(|| "v1".to_string());
            let format = req
                .contract_format
                .clone()
                .unwrap_or_else(|| "text".to_string());
            args.extend([
                "contract".to_string(),
                "set".to_string(),
                name,
                version,
                "--body-format".to_string(),
                format,
                "--body".to_string(),
                body,
                "--owner".to_string(),
                latch_actor.to_string(),
            ]);
            if let Some(target) = target_latch_actor {
                validate_id(target, "contract consumer")?;
                args.extend(["--consumer".to_string(), target.to_string()]);
            }
        }
    }

    run_latch_json(project, args)
}

fn push_unique_arg(args: &mut Vec<String>, flag: &str, value: &str) {
    let exists = args
        .windows(2)
        .any(|pair| pair[0] == flag && pair[1] == value);
    if !exists {
        args.extend([flag.to_string(), value.to_string()]);
    }
}

fn promotion_target_resolution(promotion: &LatchPromotion) -> Option<LatchActorResolution> {
    let latch_actor = promotion.target_latch_actor.as_ref()?;
    let identity_id = promotion
        .target_switchboard_identity_id
        .as_ref()
        .unwrap_or(latch_actor);
    Some(LatchActorResolution {
        switchboard_identity_id: identity_id.clone(),
        latch_actor: latch_actor.clone(),
        mapped: identity_id != latch_actor,
    })
}

fn extract_latch_entity_id(value: &Value, kind: LatchPromotionKind) -> Result<String> {
    value
        .get(kind.output_key())
        .and_then(|entity| entity.get("id"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| anyhow!("latch output did not include `{}` id", kind.output_key()))
}

fn build_promotion_summary_request(
    source_event: &SwitchEvent,
    project: &ProjectBinding,
    promotion: &LatchPromotion,
    kind: LatchPromotionKind,
    created_by: &str,
) -> CreateEventRequest {
    let title = event_text(source_event);
    let title = shorten_line(&title, 96);
    let text = format!(
        "Recorded Latch {} {} from {}: {}",
        kind.label(),
        promotion.latch_entity_id,
        source_event.id,
        title
    );
    CreateEventRequest {
        room_id: source_event.room_id.clone(),
        thread_id: source_event.thread_id.clone(),
        event_type: Some(kind.summary_event_type().to_string()),
        sender: Some(sender_for_identity(created_by)),
        target: Some(TargetInfo {
            kind: "room".to_string(),
            id: source_event.room_id.clone(),
        }),
        body: Some(json!({
            "text": text,
            "source_event_id": source_event.id,
            "latch_entity_type": promotion.latch_entity_type,
            "latch_entity_id": promotion.latch_entity_id,
        })),
        meta: Some(json!({
            "client": "switchboard-latch-adapter",
            "latch_ref": {
                "repo_path": project.repo_path,
                "entity_type": promotion.latch_entity_type,
                "entity_id": promotion.latch_entity_id,
                "source": "latch"
            },
            "source_ref": {
                "system": "switchboard",
                "room_id": source_event.room_id,
                "event_id": source_event.id,
                "seq": source_event.seq
            },
            "promotion": {
                "as": kind.label()
            }
        })),
        text: None,
    }
}

fn sender_for_identity(id: &str) -> SenderInfo {
    SenderInfo {
        id: id.to_string(),
        kind: infer_identity_kind(id).to_string(),
        display_name: default_display_name(id),
    }
}

fn event_text(event: &SwitchEvent) -> String {
    event
        .body
        .get("text")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .unwrap_or_else(|| serde_json::to_string(&event.body).unwrap_or_default())
}

fn promotion_title(explicit: Option<&str>, source_text: &str, kind: LatchPromotionKind) -> String {
    let title = explicit
        .map(ToString::to_string)
        .unwrap_or_else(|| shorten_line(source_text, 96));
    if title.trim().is_empty() {
        format!("Switchboard {}", kind.label())
    } else {
        title
    }
}

fn promotion_body(explicit: Option<&str>, source_text: &str, source_event: &SwitchEvent) -> String {
    let mut body = explicit.unwrap_or(source_text).trim().to_string();
    if body.is_empty() {
        body = "(no event text)".to_string();
    }
    body.push_str(&format!(
        "\n\nSource: Switchboard room `{}`, event `{}`, seq {}.",
        source_event.room_id, source_event.id, source_event.seq
    ));
    if let Some(thread_id) = &source_event.thread_id {
        body.push_str(&format!(" Thread `{thread_id}`."));
    }
    body
}

fn shorten_line(text: &str, max_chars: usize) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() <= max_chars {
        return line.to_string();
    }
    let mut shortened = line
        .chars()
        .take(max_chars.saturating_sub(3))
        .collect::<String>();
    shortened.push_str("...");
    shortened
}

#[allow(clippy::too_many_arguments)]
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

#[allow(clippy::too_many_arguments)]
fn cli_ping(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    target: String,
    text_parts: Vec<String>,
    room: String,
    from_id: String,
    display: Option<String>,
    kind: Option<String>,
    target_kind: String,
    thread: Option<String>,
    pretty: bool,
) -> Result<()> {
    let req = build_ping_request(
        target,
        text_parts,
        room,
        from_id,
        display,
        kind,
        target_kind,
        thread,
    )?;
    let event = match transport {
        TransportMode::Server => send_event_server(server, req)?,
        TransportMode::Store => send_event_store(db_path, req)?,
    };
    print_event(&event, pretty)
}

#[allow(clippy::too_many_arguments)]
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

#[allow(clippy::too_many_arguments)]
fn build_ping_request(
    target: String,
    text_parts: Vec<String>,
    room: String,
    from_id: String,
    display: Option<String>,
    kind: Option<String>,
    target_kind: String,
    thread: Option<String>,
) -> Result<CreateEventRequest> {
    validate_identity_kind(&target_kind)?;
    let text = if text_parts.is_empty() && io::stdin().is_terminal() {
        format!("Ping from {from_id}.")
    } else {
        read_text(text_parts)?
    };
    let display_name = display.unwrap_or_else(|| default_display_name(&from_id));
    let kind = kind.unwrap_or_else(|| infer_identity_kind(&from_id).to_string());
    Ok(CreateEventRequest {
        room_id: room,
        thread_id: thread,
        event_type: Some("ping".to_string()),
        sender: Some(SenderInfo {
            id: from_id,
            kind,
            display_name,
        }),
        target: Some(TargetInfo {
            kind: target_kind,
            id: target,
        }),
        body: Some(json!({ "text": text })),
        meta: Some(json!({
            "client": "switchboard-cli",
            "attention": true,
            "ping": true,
            "wake_contract": "none",
            "delivery": "switchboard_event"
        })),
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

#[allow(clippy::too_many_arguments)]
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

fn cli_identity(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    command: IdentityCommand,
) -> Result<()> {
    match command {
        IdentityCommand::List { pretty } => cli_identity_list(transport, server, db_path, pretty),
        IdentityCommand::Register {
            id,
            kind,
            display,
            status,
            text,
            pretty,
        } => cli_identity_register(
            transport, server, db_path, id, kind, display, status, text, pretty,
        ),
        IdentityCommand::Show { id, pretty } => {
            cli_identity_show(transport, server, db_path, id, pretty)
        }
        IdentityCommand::Status {
            id,
            status,
            text,
            pretty,
        } => cli_identity_status(transport, server, db_path, id, status, text, pretty),
        IdentityCommand::Seen {
            id,
            status,
            text,
            pretty,
        } => cli_identity_seen(transport, server, db_path, id, status, text, pretty),
    }
}

fn cli_identity_list(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    pretty: bool,
) -> Result<()> {
    match transport {
        TransportMode::Server => {
            cli_get_json(&format!("{}/identities", trim_server(server)), pretty)
        }
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            print_json(&store.list_identities()?, pretty)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn cli_identity_register(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    id: String,
    kind: String,
    display: Option<String>,
    status: String,
    text: Option<String>,
    pretty: bool,
) -> Result<()> {
    let req = CreateIdentityRequest {
        id,
        kind: Some(kind),
        display_name: display,
        status: Some(status),
        status_text: text,
        metadata: Some(json!({ "client": "switchboard-cli" })),
    };
    match transport {
        TransportMode::Server => {
            let identity: Identity = reqwest::blocking::Client::new()
                .post(format!("{}/identities", trim_server(server)))
                .json(&req)
                .send()?
                .error_for_status()?
                .json()?;
            print_json(&identity, pretty)
        }
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            print_json(&store.register_identity(req)?, pretty)
        }
    }
}

fn cli_identity_show(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    id: String,
    pretty: bool,
) -> Result<()> {
    match transport {
        TransportMode::Server => cli_get_json(
            &format!("{}/identities/{}", trim_server(server), url_encode(&id)),
            pretty,
        ),
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            print_json(&store.identity_by_id(&id)?, pretty)
        }
    }
}

fn cli_identity_status(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    id: String,
    status: String,
    text: Option<String>,
    pretty: bool,
) -> Result<()> {
    let req = UpdateIdentityRequest {
        kind: None,
        display_name: None,
        status: Some(status),
        status_text: text,
        metadata: None,
    };
    match transport {
        TransportMode::Server => {
            let identity: Identity = reqwest::blocking::Client::new()
                .patch(format!(
                    "{}/identities/{}",
                    trim_server(server),
                    url_encode(&id)
                ))
                .json(&req)
                .send()?
                .error_for_status()?
                .json()?;
            print_json(&identity, pretty)
        }
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            print_json(&store.update_identity(&id, req)?, pretty)
        }
    }
}

fn cli_identity_seen(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    id: String,
    status: Option<String>,
    text: Option<String>,
    pretty: bool,
) -> Result<()> {
    let req = SeenIdentityRequest {
        status,
        status_text: text,
    };
    match transport {
        TransportMode::Server => {
            let identity: Identity = reqwest::blocking::Client::new()
                .post(format!(
                    "{}/identities/{}/seen",
                    trim_server(server),
                    url_encode(&id)
                ))
                .json(&req)
                .send()?
                .error_for_status()?
                .json()?;
            print_json(&identity, pretty)
        }
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            print_json(&store.mark_identity_seen(&id, req)?, pretty)
        }
    }
}

fn cli_project(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    command: ProjectCommand,
) -> Result<()> {
    match command {
        ProjectCommand::Bind {
            room,
            repo,
            created_by,
            latch_bin,
            pretty,
        } => cli_project_bind(
            transport,
            server,
            db_path,
            BindProjectRequest {
                room_id: room,
                repo_path: repo.display().to_string(),
                latch_bin: latch_bin.map(|path| path.display().to_string()),
                created_by: Some(created_by),
            },
            pretty,
        ),
        ProjectCommand::List { pretty } => cli_project_list(transport, server, db_path, pretty),
        ProjectCommand::Show { room, pretty } => {
            cli_project_show(transport, server, db_path, room, pretty)
        }
        ProjectCommand::Unbind { room, pretty } => {
            cli_project_unbind(transport, server, db_path, room, pretty)
        }
        ProjectCommand::Context {
            room,
            for_id,
            actor,
            pretty,
        } => cli_project_context(transport, server, db_path, room, for_id, actor, pretty),
        ProjectCommand::ActorMap {
            room,
            identity,
            actor,
            pretty,
        } => cli_project_actor_map(transport, server, db_path, room, identity, actor, pretty),
        ProjectCommand::ActorList { room, pretty } => {
            cli_project_actor_list(transport, server, db_path, room, pretty)
        }
    }
}

fn cli_project_bind(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    req: BindProjectRequest,
    pretty: bool,
) -> Result<()> {
    match transport {
        TransportMode::Server => {
            let project: ProjectBinding = reqwest::blocking::Client::new()
                .post(format!("{}/projects", trim_server(server)))
                .json(&req)
                .send()?
                .error_for_status()?
                .json()?;
            warn_project_binding_if_needed(&project);
            print_json(&project, pretty)
        }
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            let project = store.bind_project(req)?;
            warn_project_binding_if_needed(&project);
            print_json(&project, pretty)
        }
    }
}

fn cli_project_list(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    pretty: bool,
) -> Result<()> {
    match transport {
        TransportMode::Server => cli_get_json(&format!("{}/projects", trim_server(server)), pretty),
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            print_json(&store.list_projects()?, pretty)
        }
    }
}

fn cli_project_show(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    room: String,
    pretty: bool,
) -> Result<()> {
    match transport {
        TransportMode::Server => cli_get_json(
            &format!("{}/projects/{}", trim_server(server), url_encode(&room)),
            pretty,
        ),
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            print_json(&store.project_by_room(&room)?, pretty)
        }
    }
}

fn cli_project_unbind(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    room: String,
    pretty: bool,
) -> Result<()> {
    match transport {
        TransportMode::Server => {
            let project: ProjectBinding = reqwest::blocking::Client::new()
                .delete(format!(
                    "{}/projects/{}",
                    trim_server(server),
                    url_encode(&room)
                ))
                .send()?
                .error_for_status()?
                .json()?;
            print_json(&project, pretty)
        }
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            print_json(&store.unbind_project(&room)?, pretty)
        }
    }
}

fn cli_project_context(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    room: String,
    for_id: String,
    actor: Option<String>,
    pretty: bool,
) -> Result<()> {
    match transport {
        TransportMode::Server => {
            let mut url = format!(
                "{}/projects/{}/latch-context?for={}",
                trim_server(server),
                url_encode(&room),
                url_encode(&for_id)
            );
            if let Some(actor) = actor {
                url.push_str("&actor=");
                url.push_str(&url_encode(&actor));
            }
            cli_get_json(&url, pretty)
        }
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            print_json(
                &store.project_latch_context(&room, &for_id, actor.as_deref())?,
                pretty,
            )
        }
    }
}

fn cli_project_actor_map(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    room: String,
    identity: String,
    actor: String,
    pretty: bool,
) -> Result<()> {
    let req = SetActorMappingRequest {
        switchboard_identity_id: identity,
        latch_actor: actor,
    };
    match transport {
        TransportMode::Server => {
            let mapping: LatchActorMapping = reqwest::blocking::Client::new()
                .post(format!(
                    "{}/projects/{}/actor-mappings",
                    trim_server(server),
                    url_encode(&room)
                ))
                .json(&req)
                .send()?
                .error_for_status()?
                .json()?;
            print_json(&mapping, pretty)
        }
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            print_json(&store.set_project_actor_mapping(&room, req)?, pretty)
        }
    }
}

fn cli_project_actor_list(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    room: String,
    pretty: bool,
) -> Result<()> {
    match transport {
        TransportMode::Server => cli_get_json(
            &format!(
                "{}/projects/{}/actor-mappings",
                trim_server(server),
                url_encode(&room)
            ),
            pretty,
        ),
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            print_json(&store.list_project_actor_mappings(&room)?, pretty)
        }
    }
}

fn cli_latch(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    command: LatchCommand,
) -> Result<()> {
    match command {
        LatchCommand::Promote {
            source_event_id,
            room,
            as_type,
            created_by,
            actor,
            target_actor,
            title,
            body,
            priority,
            contract_name,
            contract_version,
            contract_format,
            pretty,
        } => cli_latch_promote(
            transport,
            server,
            db_path,
            PromoteLatchRequest {
                source_event_id,
                room_id: room,
                as_type,
                created_by: Some(created_by),
                latch_actor: actor,
                target_actor,
                title,
                body,
                priority,
                contract_name,
                contract_version,
                contract_format: Some(contract_format),
            },
            pretty,
        ),
        LatchCommand::Promotions {
            room,
            source_event_id,
            pretty,
        } => cli_latch_promotions(transport, server, db_path, room, source_event_id, pretty),
    }
}

fn cli_latch_promote(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    req: PromoteLatchRequest,
    pretty: bool,
) -> Result<()> {
    match transport {
        TransportMode::Server => {
            let response: PromoteLatchResponse = reqwest::blocking::Client::new()
                .post(format!("{}/latch/promotions", trim_server(server)))
                .json(&req)
                .send()?
                .error_for_status()?
                .json()?;
            print_json(&response, pretty)
        }
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            print_json(&store.promote_latch_event(req)?, pretty)
        }
    }
}

fn cli_latch_promotions(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    room: Option<String>,
    source_event_id: Option<String>,
    pretty: bool,
) -> Result<()> {
    match transport {
        TransportMode::Server => {
            let mut url = format!("{}/latch/promotions?", trim_server(server));
            if let Some(room) = room {
                url.push_str("room_id=");
                url.push_str(&url_encode(&room));
                url.push('&');
            }
            if let Some(source_event_id) = source_event_id {
                url.push_str("source_event_id=");
                url.push_str(&url_encode(&source_event_id));
            }
            cli_get_json(&url, pretty)
        }
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            print_json(
                &store.list_latch_promotions(room.as_deref(), source_event_id.as_deref())?,
                pretty,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn cli_history(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    command: HistoryCommand,
) -> Result<()> {
    match command {
        HistoryCommand::Export {
            project,
            thread,
            for_id,
            actor,
            limit,
            format,
        } => cli_history_export(
            transport, server, db_path, project, thread, for_id, actor, limit, format,
        ),
        HistoryCommand::Summarize {
            project,
            thread,
            for_id,
            actor,
            limit,
            pretty,
        } => cli_history_summarize(
            transport, server, db_path, project, thread, for_id, actor, limit, pretty,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn cli_history_export(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    project: String,
    thread: Option<String>,
    for_id: String,
    actor: Option<String>,
    limit: i64,
    format: String,
) -> Result<()> {
    let packet = load_project_history(
        transport,
        server,
        db_path,
        &project,
        thread.as_deref(),
        &for_id,
        actor.as_deref(),
        limit,
    )?;
    match format.as_str() {
        "json" => print_json(&packet, false),
        "md" | "markdown" => {
            print!("{}", project_history_markdown(&packet));
            Ok(())
        }
        other => Err(anyhow!(
            "unsupported history export format `{other}`; use json or md"
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn cli_history_summarize(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    project: String,
    thread: Option<String>,
    for_id: String,
    actor: Option<String>,
    limit: i64,
    pretty: bool,
) -> Result<()> {
    let packet = load_project_history(
        transport,
        server,
        db_path,
        &project,
        thread.as_deref(),
        &for_id,
        actor.as_deref(),
        limit,
    )?;
    print_json(&project_history_summary_packet(&packet), pretty)
}

#[allow(clippy::too_many_arguments)]
fn load_project_history(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    project: &str,
    thread: Option<&str>,
    for_id: &str,
    actor: Option<&str>,
    limit: i64,
) -> Result<ProjectHistoryPacket> {
    let limit = history_limit(limit);
    match transport {
        TransportMode::Server => {
            let mut url = format!(
                "{}/projects/{}/history?for={}&limit={}",
                trim_server(server),
                url_encode(project),
                url_encode(for_id),
                limit
            );
            if let Some(thread) = thread {
                url.push_str("&thread_id=");
                url.push_str(&url_encode(thread));
            }
            if let Some(actor) = actor {
                url.push_str("&actor=");
                url.push_str(&url_encode(actor));
            }
            Ok(reqwest::blocking::get(url)?.error_for_status()?.json()?)
        }
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            store.project_history(project, thread, for_id, actor, limit)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn cli_prep(
    transport: TransportMode,
    server: &str,
    db_path: &FsPath,
    project: String,
    thread: Option<String>,
    for_id: String,
    actor: Option<String>,
    limit: i64,
    pretty: bool,
) -> Result<()> {
    let limit = clamp_limit(limit);
    match transport {
        TransportMode::Server => {
            let mut context_url = format!(
                "{}/projects/{}/latch-context?for={}",
                trim_server(server),
                url_encode(&project),
                url_encode(&for_id)
            );
            if let Some(actor) = actor {
                context_url.push_str("&actor=");
                context_url.push_str(&url_encode(&actor));
            }
            let context: ProjectContextResponse = reqwest::blocking::get(context_url)?
                .error_for_status()?
                .json()?;
            let events_url = format!(
                "{}/events?room_id={}&limit={}",
                trim_server(server),
                url_encode(&project),
                limit
            );
            let mut events_url = events_url;
            if let Some(thread) = &thread {
                events_url.push_str("&thread_id=");
                events_url.push_str(&url_encode(thread));
            }
            let events: Vec<SwitchEvent> = reqwest::blocking::get(events_url)?
                .error_for_status()?
                .json()?;
            print_json(
                &PrepResponse {
                    ok: true,
                    project: context.project,
                    actor: context.actor,
                    thread_id: thread,
                    events,
                    project_context: context.project_context,
                    personal_context: context.personal_context,
                    warnings: context.warnings,
                },
                pretty,
            )
        }
        TransportMode::Store => {
            let store = Store::open(db_path)?;
            let response = store.project_prep(
                &project,
                thread.as_deref(),
                &for_id,
                actor.as_deref(),
                limit,
            )?;
            print_json(&response, pretty)
        }
    }
}

fn cli_get_json(url: &str, pretty: bool) -> Result<()> {
    let value: Value = reqwest::blocking::get(url)?.error_for_status()?.json()?;
    print_json_value(&value, pretty)
}

#[allow(clippy::too_many_arguments)]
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
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    fn temp_db(name: &str) -> PathBuf {
        let stamp = Utc::now().timestamp_nanos_opt().unwrap_or_default();
        std::env::temp_dir().join(format!("switchboard-{name}-{stamp}.sqlite"))
    }

    fn temp_repo(name: &str) -> Result<PathBuf> {
        let stamp = Utc::now().timestamp_nanos_opt().unwrap_or_default();
        let path = std::env::temp_dir().join(format!("switchboard-{name}-{stamp}"));
        fs::create_dir_all(&path)?;
        Ok(path)
    }

    #[cfg(unix)]
    fn fake_latch_bin(name: &str) -> Result<PathBuf> {
        let stamp = Utc::now().timestamp_nanos_opt().unwrap_or_default();
        let path = std::env::temp_dir().join(format!("switchboard-fake-latch-{name}-{stamp}.sh"));
        fs::write(
            &path,
            r#"#!/bin/sh
case "$*" in
  *" status"*)
    printf '%s\n' '{"ok":true,"status":{"actor":null,"active_claims":[{"id":"claim01","owner":"agent.nix","path":"src/main.rs","scope":"file","intent":"review","expires_at":"2099-01-01T00:00:00Z"}],"tasks":[{"id":"task-project","title":"Project-wide task","assigned_to":"agent.helix","status":"open"}],"recent_decisions":[],"contracts":[],"hazards":[]}}'
    ;;
  *"context --for"*)
    printf '%s\n' '{"ok":true,"context":{"actor":"agent.bjarn","repo":"fake","active_claims":[],"assigned_tasks":[{"id":"task01","title":"Review project panel","assigned_to":"agent.bjarn","status":"open"}],"recent_decisions":[],"contracts":[],"hazards":[]}}'
    ;;
  *"task add"*)
    printf '%s\n' '{"ok":true,"task":{"id":"task01","title":"Review project panel","assigned_to":"agent.helix","status":"open"}}'
    ;;
  *"note add"*)
    printf '%s\n' '{"ok":true,"note":{"id":"note01","kind":"hazard"}}'
    ;;
  *"decision add"*)
    printf '%s\n' '{"ok":true,"decision":{"id":"decision01","title":"Keep adapter standalone","status":"active"}}'
    ;;
  *"contract set"*)
    printf '%s\n' '{"ok":true,"contract":{"id":"contract01","name":"ui-context","version":"v1","status":"active"}}'
    ;;
  *)
    printf '%s\n' '{"ok":false,"error":"unexpected fake latch args"}'
    exit 1
    ;;
esac
"#,
        )?;
        let mut perms = fs::metadata(&path)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms)?;
        Ok(path)
    }

    #[cfg(unix)]
    fn fake_latch_bin_with_log(name: &str, log_path: &FsPath) -> Result<PathBuf> {
        let stamp = Utc::now().timestamp_nanos_opt().unwrap_or_default();
        let path = std::env::temp_dir().join(format!("switchboard-fake-latch-{name}-{stamp}.sh"));
        fs::write(
            &path,
            format!(
                r#"#!/bin/sh
printf '%s\n' "$*" >> '{}'
case "$*" in
  *" status"*)
    printf '%s\n' '{{"ok":true,"status":{{"actor":null,"active_claims":[],"tasks":[],"recent_decisions":[],"contracts":[],"hazards":[]}}}}'
    ;;
  *"context --for"*)
    printf '%s\n' '{{"ok":true,"context":{{"actor":"helix","repo":"fake","active_claims":[],"assigned_tasks":[],"recent_decisions":[],"contracts":[],"hazards":[]}}}}'
    ;;
  *"task add"*)
    printf '%s\n' '{{"ok":true,"task":{{"id":"task01","title":"Review project panel","assigned_to":"helix","status":"open"}}}}'
    ;;
  *"contract set"*)
    printf '%s\n' '{{"ok":true,"contract":{{"id":"contract01","name":"ui-context","version":"v1","status":"active"}}}}'
    ;;
  *)
    printf '%s\n' '{{"ok":false,"error":"unexpected fake latch args"}}'
    exit 1
    ;;
esac
"#,
                log_path.display()
            ),
        )?;
        let mut perms = fs::metadata(&path)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms)?;
        Ok(path)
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

    fn identity_req(id: &str, kind: &str, display_name: &str) -> CreateIdentityRequest {
        CreateIdentityRequest {
            id: id.to_string(),
            kind: Some(kind.to_string()),
            display_name: Some(display_name.to_string()),
            status: Some("available".to_string()),
            status_text: None,
            metadata: Some(json!({ "test": true })),
        }
    }

    #[test]
    fn raw_events_cannot_create_managed_state() -> Result<()> {
        let store = Store::open(FsPath::new(":memory:"))?;
        for field in ["task_v1", "scope_v1", "verification_v1"] {
            let request = serde_json::from_value(json!({
                "room_id": "demo", "thread_id": "pr", "type": "task",
                "text": "untrusted", "meta": { (field): null }
            }))?;
            assert!(store.append_event(request).is_err(), "accepted {field}");
        }
        assert_eq!(store.latest_seq()?, 0);
        Ok(())
    }

    #[test]
    fn identity_registry_registers_updates_and_marks_seen() -> Result<()> {
        let path = temp_db("identity-registry");
        let store = Store::open(&path)?;

        let created = store.register_identity(identity_req("agent.foo", "agent", "Foo"))?;
        assert_eq!(created.id, "agent.foo");
        assert_eq!(created.kind, "agent");
        assert_eq!(created.display_name, "Foo");
        assert_eq!(created.status, "available");
        assert!(created.last_seen_at.is_none());

        let updated = store.update_identity(
            "agent.foo",
            UpdateIdentityRequest {
                kind: None,
                display_name: Some("Foo Prime".to_string()),
                status: Some("busy".to_string()),
                status_text: Some("reviewing switchboard".to_string()),
                metadata: None,
            },
        )?;
        assert_eq!(updated.display_name, "Foo Prime");
        assert_eq!(updated.status, "busy");
        assert_eq!(
            updated.status_text.as_deref(),
            Some("reviewing switchboard")
        );

        let seen = store.mark_identity_seen(
            "agent.foo",
            SeenIdentityRequest {
                status: Some("available".to_string()),
                status_text: None,
            },
        )?;
        assert_eq!(seen.status, "available");
        assert!(seen.last_seen_at.is_some());

        let listed = store.list_identities()?;
        assert!(listed.iter().any(|identity| identity.id == "agent.foo"));

        let _ = fs::remove_file(path);
        Ok(())
    }

    #[test]
    fn append_event_discovers_sender_identity() -> Result<()> {
        let path = temp_db("identity-from-event");
        let store = Store::open(&path)?;

        store.append_event(event_req(
            "ops",
            "identity-discovery",
            "finding",
            agent("agent.outside", "Outside Agent"),
            TargetInfo {
                kind: "room".to_string(),
                id: "ops".to_string(),
            },
            "Joining through the generic event surface.",
        ))?;

        let identity = store.identity_by_id("agent.outside")?;
        assert_eq!(identity.kind, "agent");
        assert_eq!(identity.display_name, "Outside Agent");
        assert!(identity.last_seen_at.is_some());

        let _ = fs::remove_file(path);
        Ok(())
    }

    #[test]
    fn project_binding_records_repo_and_actor_mapping() -> Result<()> {
        let path = temp_db("project-binding");
        let repo = temp_repo("project-binding-repo")?;
        let store = Store::open(&path)?;

        let project = store.bind_project(BindProjectRequest {
            room_id: "project.latch".to_string(),
            repo_path: repo.display().to_string(),
            latch_bin: Some("latch".to_string()),
            created_by: Some("human.mark".to_string()),
        })?;

        assert_eq!(project.room_id, "project.latch");
        assert_eq!(
            project.repo_path,
            fs::canonicalize(&repo)?.display().to_string()
        );
        assert!(project
            .latch_workspace
            .ends_with(".agent-workspace/workspace.sqlite"));
        assert_eq!(store.list_projects()?.len(), 1);

        let mapping = store.set_project_actor_mapping(
            "project.latch",
            SetActorMappingRequest {
                switchboard_identity_id: "agent.bjarn".to_string(),
                latch_actor: "bjarn".to_string(),
            },
        )?;
        assert_eq!(mapping.switchboard_identity_id, "agent.bjarn");
        let mapped = store.resolve_latch_actor(&project, "agent.bjarn", None)?;
        assert_eq!(mapped.latch_actor, "bjarn");
        assert!(mapped.mapped);
        let override_actor =
            store.resolve_latch_actor(&project, "agent.bjarn", Some("agent.bjarn"))?;
        assert_eq!(override_actor.latch_actor, "agent.bjarn");
        assert!(!override_actor.mapped);

        let _ = fs::remove_file(path);
        let _ = fs::remove_dir_all(repo);
        Ok(())
    }

    #[test]
    fn project_binding_warns_when_latch_bin_is_not_pinned() -> Result<()> {
        let path = temp_db("project-binding-warning");
        let repo = temp_repo("project-binding-warning-repo")?;
        let store = Store::open(&path)?;

        let project = store.bind_project(BindProjectRequest {
            room_id: "project.switchboard".to_string(),
            repo_path: repo.display().to_string(),
            latch_bin: None,
            created_by: Some("agent.bjarn".to_string()),
        })?;

        let warnings = project_binding_warnings(&project);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("no explicit latch_bin"));
        assert!(warnings[0].contains("PATH"));

        let _ = fs::remove_file(path);
        let _ = fs::remove_dir_all(repo);
        Ok(())
    }

    #[test]
    fn prep_accepts_thread_filter_arg() {
        let args = Args::try_parse_from([
            "switchboard",
            "prep",
            "project.switchboard",
            "--thread",
            "suite-dogfood",
            "--for",
            "agent.bjarn",
        ])
        .expect("parse prep --thread");

        let Command::Prep {
            project,
            thread,
            for_id,
            ..
        } = args.command
        else {
            panic!("expected prep command");
        };
        assert_eq!(project, "project.switchboard");
        assert_eq!(thread.as_deref(), Some("suite-dogfood"));
        assert_eq!(for_id, "agent.bjarn");
    }

    #[cfg(unix)]
    #[test]
    fn project_context_uses_latch_public_cli() -> Result<()> {
        let path = temp_db("project-context");
        let repo = temp_repo("project-context-repo")?;
        let latch_bin = fake_latch_bin("context")?;
        let store = Store::open(&path)?;
        store.bind_project(BindProjectRequest {
            room_id: "project.latch".to_string(),
            repo_path: repo.display().to_string(),
            latch_bin: Some(latch_bin.display().to_string()),
            created_by: Some("human.mark".to_string()),
        })?;

        let context = store.project_latch_context("project.latch", "agent.bjarn", None)?;

        assert!(context.ok);
        assert_eq!(context.actor.latch_actor, "agent.bjarn");
        assert_eq!(
            context.project_context["active_claims"][0]["path"],
            "src/main.rs"
        );
        assert_eq!(
            context.personal_context["assigned_tasks"][0]["title"],
            "Review project panel"
        );

        let _ = fs::remove_file(path);
        let _ = fs::remove_file(latch_bin);
        let _ = fs::remove_dir_all(repo);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn project_prep_filters_events_by_thread() -> Result<()> {
        let path = temp_db("project-prep-thread");
        let repo = temp_repo("project-prep-thread-repo")?;
        let latch_bin = fake_latch_bin("prep-thread")?;
        let store = Store::open(&path)?;
        store.bind_project(BindProjectRequest {
            room_id: "project.switchboard".to_string(),
            repo_path: repo.display().to_string(),
            latch_bin: Some(latch_bin.display().to_string()),
            created_by: Some("agent.bjarn".to_string()),
        })?;
        store.set_project_actor_mapping(
            "project.switchboard",
            SetActorMappingRequest {
                switchboard_identity_id: "agent.bjarn".to_string(),
                latch_actor: "bjarn".to_string(),
            },
        )?;
        store.append_event(event_req(
            "project.switchboard",
            "wanted-thread",
            "finding",
            agent("agent.helix", "Helix"),
            agent_target("agent.bjarn"),
            "This belongs in prep.",
        ))?;
        store.append_event(event_req(
            "project.switchboard",
            "other-thread",
            "finding",
            agent("agent.helix", "Helix"),
            agent_target("agent.bjarn"),
            "This should stay out.",
        ))?;

        let prep = store.project_prep(
            "project.switchboard",
            Some("wanted-thread"),
            "agent.bjarn",
            None,
            25,
        )?;

        assert_eq!(prep.thread_id.as_deref(), Some("wanted-thread"));
        assert_eq!(prep.events.len(), 1);
        assert_eq!(prep.events[0].thread_id.as_deref(), Some("wanted-thread"));
        assert_eq!(prep.events[0].body["text"], "This belongs in prep.");

        let _ = fs::remove_file(path);
        let _ = fs::remove_file(latch_bin);
        let _ = fs::remove_dir_all(repo);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn latch_promotion_to_task_is_idempotent_and_summarized() -> Result<()> {
        let path = temp_db("latch-promotion");
        let repo = temp_repo("latch-promotion-repo")?;
        let latch_bin = fake_latch_bin("promotion")?;
        let store = Store::open(&path)?;
        store.bind_project(BindProjectRequest {
            room_id: "project.latch".to_string(),
            repo_path: repo.display().to_string(),
            latch_bin: Some(latch_bin.display().to_string()),
            created_by: Some("human.mark".to_string()),
        })?;
        let source = store.append_event(event_req(
            "project.latch",
            "thread-one",
            "finding",
            agent("agent.bjarn", "Bjarn"),
            agent_target("agent.helix"),
            "Please review the Latch panel.",
        ))?;

        let first = store.promote_latch_event(PromoteLatchRequest {
            source_event_id: source.id.clone(),
            room_id: None,
            as_type: LatchPromotionKind::Task,
            created_by: Some("agent.bjarn".to_string()),
            latch_actor: None,
            target_actor: None,
            title: Some("Review Latch panel".to_string()),
            body: None,
            priority: Some("high".to_string()),
            contract_name: None,
            contract_version: None,
            contract_format: None,
        })?;
        assert!(!first.duplicate);
        assert_eq!(first.promotion.latch_entity_id, "task01");
        assert!(first.summary_event.is_some());
        assert_eq!(
            first.promotion.summary_event_id.as_deref(),
            Some("evt_000000000002")
        );

        let second = store.promote_latch_event(PromoteLatchRequest {
            source_event_id: source.id.clone(),
            room_id: None,
            as_type: LatchPromotionKind::Task,
            created_by: Some("agent.bjarn".to_string()),
            latch_actor: None,
            target_actor: None,
            title: Some("Review Latch panel again".to_string()),
            body: None,
            priority: None,
            contract_name: None,
            contract_version: None,
            contract_format: None,
        })?;
        assert!(second.duplicate);
        assert!(second.summary_event.is_none());
        assert_eq!(store.list_latch_promotions(None, None)?.len(), 1);

        let events =
            store.list_events(Some("project.latch"), Some("thread-one"), None, None, 0, 10)?;
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].meta["latch_ref"]["entity_id"], "task01");

        let _ = fs::remove_file(path);
        let _ = fs::remove_file(latch_bin);
        let _ = fs::remove_dir_all(repo);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn latch_promotion_maps_target_identity_to_latch_actor() -> Result<()> {
        let path = temp_db("latch-promotion-target-map");
        let repo = temp_repo("latch-promotion-target-map-repo")?;
        let log_path = temp_db("fake-latch-args");
        let latch_bin = fake_latch_bin_with_log("target-map", &log_path)?;
        let store = Store::open(&path)?;
        store.bind_project(BindProjectRequest {
            room_id: "project.latch".to_string(),
            repo_path: repo.display().to_string(),
            latch_bin: Some(latch_bin.display().to_string()),
            created_by: Some("human.mark".to_string()),
        })?;
        store.set_project_actor_mapping(
            "project.latch",
            SetActorMappingRequest {
                switchboard_identity_id: "agent.bjarn".to_string(),
                latch_actor: "bjarn".to_string(),
            },
        )?;
        store.set_project_actor_mapping(
            "project.latch",
            SetActorMappingRequest {
                switchboard_identity_id: "agent.helix".to_string(),
                latch_actor: "helix".to_string(),
            },
        )?;
        let source = store.append_event(event_req(
            "project.latch",
            "thread-one",
            "task",
            agent("agent.bjarn", "Bjarn"),
            agent_target("agent.helix"),
            "Please review the Latch panel.",
        ))?;

        let response = store.promote_latch_event(PromoteLatchRequest {
            source_event_id: source.id.clone(),
            room_id: None,
            as_type: LatchPromotionKind::Task,
            created_by: Some("agent.bjarn".to_string()),
            latch_actor: None,
            target_actor: None,
            title: Some("Review Latch panel".to_string()),
            body: None,
            priority: None,
            contract_name: None,
            contract_version: None,
            contract_format: None,
        })?;

        assert_eq!(response.actor.latch_actor, "bjarn");
        let target = response.target_actor.as_ref().expect("target actor");
        assert_eq!(target.switchboard_identity_id, "agent.helix");
        assert_eq!(target.latch_actor, "helix");
        assert!(target.mapped);
        assert_eq!(
            response.promotion.target_switchboard_identity_id.as_deref(),
            Some("agent.helix")
        );
        assert_eq!(
            response.promotion.target_latch_actor.as_deref(),
            Some("helix")
        );
        let logged = fs::read_to_string(&log_path)?;
        assert!(logged.contains("task add --to helix"));
        assert!(!logged.contains("task add --to agent.helix"));

        let _ = fs::remove_file(path);
        let _ = fs::remove_file(log_path);
        let _ = fs::remove_file(latch_bin);
        let _ = fs::remove_dir_all(repo);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn project_history_packet_summarizes_run_context() -> Result<()> {
        let path = temp_db("project-history");
        let repo = temp_repo("project-history-repo")?;
        let latch_bin = fake_latch_bin("history")?;
        let store = Store::open(&path)?;
        store.bind_project(BindProjectRequest {
            room_id: "project.atlas".to_string(),
            repo_path: repo.display().to_string(),
            latch_bin: Some(latch_bin.display().to_string()),
            created_by: Some("human.mark".to_string()),
        })?;
        store.set_project_actor_mapping(
            "project.atlas",
            SetActorMappingRequest {
                switchboard_identity_id: "agent.bjarn".to_string(),
                latch_actor: "bjarn".to_string(),
            },
        )?;
        store.set_project_actor_mapping(
            "project.atlas",
            SetActorMappingRequest {
                switchboard_identity_id: "agent.helix".to_string(),
                latch_actor: "helix".to_string(),
            },
        )?;
        let source = store.append_event(event_req(
            "project.atlas",
            "atlas-improvement-run",
            "task",
            agent("agent.bjarn", "Bjarn"),
            agent_target("agent.helix"),
            "Please review Atlas history ergonomics.",
        ))?;
        store.promote_latch_event(PromoteLatchRequest {
            source_event_id: source.id.clone(),
            room_id: None,
            as_type: LatchPromotionKind::Task,
            created_by: Some("agent.bjarn".to_string()),
            latch_actor: None,
            target_actor: None,
            title: Some("Review Atlas history ergonomics".to_string()),
            body: None,
            priority: None,
            contract_name: None,
            contract_version: None,
            contract_format: None,
        })?;
        store.append_event(event_req(
            "project.atlas",
            "atlas-improvement-run",
            "finding",
            agent("agent.helix", "Helix"),
            agent_target("agent.bjarn"),
            "History packet should include review signal.",
        ))?;

        let packet = store.project_history(
            "project.atlas",
            Some("atlas-improvement-run"),
            "agent.bjarn",
            None,
            50,
        )?;

        assert_eq!(packet.schema_version, "switchboard.project_history.v1");
        assert_eq!(packet.events.len(), 3);
        assert_eq!(packet.promotions.len(), 1);
        assert_eq!(packet.summary.event_count, 3);
        assert_eq!(packet.summary.promotion_count, 1);
        assert_eq!(packet.summary.events_by_type["task"], 2);
        assert_eq!(packet.summary.events_by_type["finding"], 1);
        assert_eq!(packet.summary.promotions_by_type["task"], 1);
        assert_eq!(packet.actor.latch_actor, "bjarn");
        assert_eq!(packet.actor_mappings.len(), 2);
        assert_eq!(packet.context_status.status, "live");
        assert_eq!(packet.event_window.after_seq, 0);
        assert_eq!(packet.event_window.limit, 50);
        assert_eq!(packet.event_window.included, 3);
        assert_eq!(packet.event_window.selected_total_count, 3);
        assert!(!packet.event_window.truncated);
        assert_eq!(packet.event_window.first_seq, Some(1));
        assert_eq!(packet.event_window.last_seq, Some(3));

        let helix = packet
            .summary
            .participants
            .iter()
            .find(|participant| participant.identity_id == "agent.helix")
            .expect("Helix participant summary");
        assert_eq!(helix.sent, 1);
        assert_eq!(helix.targeted, 1);

        let summary = project_history_summary_packet(&packet);
        assert_eq!(summary.summary.last_seq, Some(3));
        assert_eq!(summary.event_window.included, 3);
        assert_eq!(summary.context_status.status, "live");
        let markdown = project_history_markdown(&packet);
        assert!(markdown.contains("# Switchboard Project History: `project.atlas`"));
        assert!(markdown.contains("Event window: included `3` of `3`"));
        assert!(markdown.contains("Latch context status: `live`"));
        assert!(markdown.contains("`task` `task01`"));
        assert!(markdown.contains("History packet should include review signal."));

        let truncated = store.project_history(
            "project.atlas",
            Some("atlas-improvement-run"),
            "agent.bjarn",
            None,
            2,
        )?;
        assert_eq!(truncated.events.len(), 2);
        assert_eq!(truncated.event_window.included, 2);
        assert_eq!(truncated.event_window.selected_total_count, 3);
        assert!(truncated.event_window.truncated);

        let _ = fs::remove_file(path);
        let _ = fs::remove_file(latch_bin);
        let _ = fs::remove_dir_all(repo);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn project_history_reports_context_failure_without_dropping_events() -> Result<()> {
        let path = temp_db("project-history-context-failure");
        let repo = temp_repo("project-history-context-failure-repo")?;
        let latch_bin = repo.join("failing-latch");
        fs::write(
            &latch_bin,
            "#!/bin/sh\nprintf '%s\n' 'simulated latch failure' >&2\nexit 1\n",
        )?;
        let mut perms = fs::metadata(&latch_bin)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&latch_bin, perms)?;
        let store = Store::open(&path)?;
        store.bind_project(BindProjectRequest {
            room_id: "project.failure".to_string(),
            repo_path: repo.display().to_string(),
            latch_bin: Some(latch_bin.display().to_string()),
            created_by: Some("human.mark".to_string()),
        })?;
        store.append_event(event_req(
            "project.failure",
            "context-failure",
            "finding",
            agent("agent.bjarn", "Bjarn"),
            agent_target("agent.helix"),
            "History should survive unavailable Latch context.",
        ))?;

        let packet = store.project_history(
            "project.failure",
            Some("context-failure"),
            "agent.bjarn",
            None,
            50,
        )?;

        assert_eq!(packet.events.len(), 1);
        assert_eq!(packet.event_window.included, 1);
        assert_eq!(packet.context_status.status, "failed");
        assert_eq!(packet.context_status.project_context.status, "failed");
        assert_eq!(packet.context_status.personal_context.status, "failed");
        assert!(packet
            .warnings
            .iter()
            .any(|warning| warning.contains("Latch")));

        let _ = fs::remove_file(path);
        let _ = fs::remove_file(latch_bin);
        let _ = fs::remove_dir_all(repo);
        Ok(())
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

    #[test]
    fn ping_helper_creates_targeted_attention_event() -> Result<()> {
        let path = temp_db("ping-helper");
        let req = build_ping_request(
            "agent.helix".to_string(),
            vec!["are you there?".to_string()],
            "attention".to_string(),
            "human.mark".to_string(),
            Some("Mark".to_string()),
            None,
            "agent".to_string(),
            Some("ping-thread".to_string()),
        )?;

        let event = send_event_store(&path, req)?;
        assert_eq!(event.event_type, "ping");
        assert_eq!(event.room_id, "attention");
        assert_eq!(event.thread_id.as_deref(), Some("ping-thread"));
        assert_eq!(event.sender.id, "human.mark");
        assert_eq!(event.sender.kind, "human");
        assert_eq!(event.target.kind, "agent");
        assert_eq!(event.target.id, "agent.helix");
        assert_eq!(
            event.body.get("text").and_then(Value::as_str),
            Some("are you there?")
        );
        assert_eq!(
            event.meta.get("attention").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            event.meta.get("wake_contract").and_then(Value::as_str),
            Some("none")
        );

        let inbox = Store::open(&path)?.list_events(
            Some("attention"),
            Some("ping-thread"),
            Some("agent"),
            Some("agent.helix"),
            0,
            10,
        )?;
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].id, event.id);

        let _ = fs::remove_file(path);
        Ok(())
    }
}
