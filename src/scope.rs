//! Local decision records. Not an authentication or permission mechanism.
use crate::{
    event_from_row, event_select_sql, print_json, validate_id, validate_optional_id, AppState,
    CreateEventRequest, SenderInfo, Store, SwitchEvent, TransportMode,
};
use anyhow::{ensure, Result};
use axum::{
    extract::{Query, State},
    http::header::CACHE_CONTROL,
    response::Response,
    routing::get,
    Json, Router,
};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{params, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

#[derive(Debug, clap::Args)]
pub(crate) struct Commands {
    #[command(subcommand)]
    command: Action,
    #[arg(long, global = true)]
    pretty: bool,
}

const RECORDER: &str = "service.scope";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, clap::ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Activity {
    Read,
    Review,
    Edit,
    Test,
}

fn validate_issue(agent: &str, actions: &[Activity]) -> Result<()> {
    validate_id(agent, "agent id")?;
    ensure!(!actions.is_empty(), "at least one action is required");
    for (index, activity) in actions.iter().enumerate() {
        ensure!(!actions[..index].contains(activity), "duplicate action");
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Decision {
    Issue {
        agent_id: String,
        actions: Vec<Activity>,
        expires_at: String,
    },
    Revoke {
        id: String,
    },
}

#[derive(Debug, clap::Subcommand)]
enum Action {
    /// Record a local operator decision, not a permission change.
    #[command(alias = "record")]
    Issue {
        room: String,
        #[arg(long)]
        thread: String,
        #[arg(long)]
        agent: String,
        #[arg(long, required = true, value_enum)]
        action: Vec<Activity>,
        #[arg(long)]
        expires_at: String,
    },
    /// Revoke by original issue event ID in the same room and thread.
    Revoke {
        room: String,
        #[arg(long)]
        thread: String,
        #[arg(long)]
        id: String,
    },
    /// List decision records, including expired and revoked records.
    List(Filter),
}

#[derive(Debug, clap::Args, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    #[arg(value_name = "ROOM")]
    room_id: String,
    #[arg(long = "thread")]
    thread_id: Option<String>,
    #[arg(long = "agent")]
    agent_id: Option<String>,
}

impl Filter {
    fn query(&self, store: &Store) -> Result<Vec<Value>> {
        validate_optional_id(self.agent_id.as_deref(), "agent id")?;
        let mut rows = list(store, &self.room_id, self.thread_id.as_deref())?;
        if let Some(agent) = &self.agent_id {
            rows.retain(|row| row["agent_id"] == agent.as_str());
        }
        Ok(rows)
    }
}

pub(crate) fn run(args: Commands, transport: TransportMode, server: &str, db: &Path) -> Result<()> {
    if !matches!(args.command, Action::List(_)) {
        ensure!(
            matches!(transport, TransportMode::Store),
            "scope writes require --transport store"
        );
    }
    let result = match args.command {
        Action::Issue {
            room,
            thread,
            agent,
            action,
            expires_at,
        } => {
            validate_issue(&agent, &action)?;
            let expires_at = DateTime::parse_from_rfc3339(&expires_at)?.to_utc();
            let store = Store::open(db)?;
            let tx = Transaction::new_unchecked(&store.conn, TransactionBehavior::Immediate)?;
            let is_agent = match store.identity_by_id(&agent) {
                Ok(identity) => identity.kind == "agent",
                Err(err) if crate::is_sqlite_not_found(&err) => {
                    crate::infer_identity_kind(&agent) == "agent"
                }
                Err(err) => return Err(err),
            };
            ensure!(
                is_agent && agent != RECORDER,
                "scope target must be an agent"
            );
            ensure!(expires_at > Utc::now(), "expiry must be in the future");
            let event = append(
                &store,
                room,
                thread,
                Decision::Issue {
                    agent_id: agent.clone(),
                    actions: action,
                    expires_at: expires_at.to_rfc3339_opts(SecondsFormat::AutoSi, true),
                },
                format!("Local scope record for {agent} (advisory only)"),
            )?;
            let summary = apply_event(&mut Records::new(), event, Utc::now())?.clone();
            tx.commit()?;
            summary
        }
        Action::Revoke { room, thread, id } => {
            let store = Store::open(db)?;
            let tx = Transaction::new_unchecked(&store.conn, TransactionBehavior::Immediate)?;
            let mut records = load(&store, &room, Some(&thread))?;
            let record = records
                .get(&id)
                .ok_or_else(|| anyhow::anyhow!("scope not found in that room and thread"))?;
            let result = if record["status"] == "revoked" {
                record.clone()
            } else {
                let event = append(
                    &store,
                    room,
                    thread,
                    Decision::Revoke { id: id.clone() },
                    format!("Revoked local scope record {id}"),
                )?;
                apply_event(&mut records, event, Utc::now())?.clone()
            };
            tx.commit()?;
            result
        }
        Action::List(filter) => Value::Array(match transport {
            TransportMode::Store => {
                // Store::open would silently initialize a mistyped DB path.
                let conn = rusqlite::Connection::open_with_flags(
                    db,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )?;
                filter.query(&Store { conn })?
            }
            TransportMode::Server => reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()?
                .get(format!("{}/scopes", crate::trim_server(server)))
                .query(&filter)
                .send()?
                .error_for_status()?
                .json()?,
        }),
    };
    print_json(&result, args.pretty)
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/scopes", get(get_scopes))
}

async fn get_scopes(State(state): State<AppState>, Query(filter): Query<Filter>) -> Response {
    crate::with_store(&state, |store| filter.query(store))
        .map(|rows| ([(CACHE_CONTROL, "no-store")], Json(rows)))
        .into_response()
}

fn append(
    store: &Store,
    room: String,
    thread: String,
    decision: Decision,
    text: String,
) -> Result<SwitchEvent> {
    // insert_event updates the sender registry. Never reclassify another identity.
    let display_name = match store.identity_by_id(RECORDER) {
        Ok(identity) => {
            ensure!(
                identity.kind == "service",
                "scope recorder ID already used by a non-service identity"
            );
            identity.display_name
        }
        Err(err) if crate::is_sqlite_not_found(&err) => "Local scope recorder".into(),
        Err(err) => return Err(err),
    };
    store.insert_event(CreateEventRequest {
        room_id: room,
        thread_id: Some(thread),
        event_type: Some("status".into()),
        sender: Some(SenderInfo {
            id: RECORDER.into(),
            kind: "service".into(),
            display_name,
        }),
        target: None,
        body: None,
        text: Some(text),
        meta: Some(json!({"scope_v1":decision})),
    })
}

type Records = std::collections::BTreeMap<String, Value>;

// Use the same projection for a new event and for replay of the append-only log.
fn apply_event(
    records: &mut Records,
    mut event: SwitchEvent,
    now: DateTime<Utc>,
) -> Result<&Value> {
    match serde_json::from_value(event.meta["scope_v1"].take())? {
        Decision::Issue {
            agent_id,
            actions,
            expires_at,
        } => {
            validate_issue(&agent_id, &actions)?;
            let expiry = DateTime::parse_from_rfc3339(&expires_at)?;
            let row = json!({
                "id":event.id, "event_id":event.id, "room_id":event.room_id, "thread_id":event.thread_id,
                "agent_id":agent_id, "actions":actions, "expires_at":expires_at,
                "status": if now < expiry {"active"} else {"expired"}
            });
            Ok(records.entry(event.id).or_insert(row))
        }
        Decision::Revoke { id } => {
            let record = records
                .get_mut(&id)
                .ok_or_else(|| anyhow::anyhow!("orphaned revocation"))?;
            ensure!(
                record["thread_id"].as_str() == event.thread_id.as_deref(),
                "revocation thread mismatch"
            );
            record["event_id"] = json!(event.id);
            record["status"] = json!("revoked");
            Ok(record)
        }
    }
}

pub(crate) fn list(store: &Store, room: &str, thread: Option<&str>) -> Result<Vec<Value>> {
    Ok(load(store, room, thread)?.into_values().collect())
}

fn load(store: &Store, room: &str, thread: Option<&str>) -> Result<Records> {
    validate_id(room, "room id")?;
    validate_optional_id(thread, "thread id")?;
    let sql = event_select_sql(
        "WHERE room_id=?1 AND thread_id IS NOT NULL AND (?2 IS NULL OR thread_id=?2)
        AND sender_id=?3 AND sender_kind='service' AND event_type='status'
        AND target_kind='room' AND target_id=room_id
        AND CASE WHEN json_valid(meta_json) THEN json_type(meta_json,'$.scope_v1') IS NOT NULL END
        ORDER BY seq",
    );
    let mut stmt = store.conn.prepare(&sql)?;
    let events = stmt.query_map(params![room, thread, RECORDER], event_from_row)?;
    let now = Utc::now();
    let mut records = Records::new();
    for event in events {
        apply_event(&mut records, event?, now)?;
    }
    Ok(records)
}
