//! Advisory receiver presence. Leases never enter the event stream or identity registry.
use crate::{print_json, trim_server, validate_id, validate_optional_id, AppState, TransportMode};
use anyhow::{anyhow, bail, ensure, Result};
use axum::{
    extract::{Query, State},
    http::{header::CACHE_CONTROL, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, SecondsFormat, Utc};
use reqwest::blocking::Client;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::{path::Path, time::Duration};

pub(crate) const RENEW_INTERVAL: Duration = Duration::from_secs(15);
pub(crate) const LEASE_TTL: Duration = Duration::from_secs(45);
const TTL_MS: i64 = LEASE_TTL.as_millis() as i64;
const SCHEMA: &str = "switchboard.reachable.v1";

pub(crate) const INIT: &str = "
    CREATE TABLE IF NOT EXISTS receiver_leases_v1 (
        lease_id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
        agent_id TEXT NOT NULL,
        room_id TEXT,
        thread_id TEXT,
        state TEXT NOT NULL CHECK(state IN ('ready', 'busy')),
        revision INTEGER NOT NULL CHECK(revision > 0),
        expires_at_ms INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX IF NOT EXISTS idx_receiver_agent_expiry
        ON receiver_leases_v1(agent_id, expires_at_ms);
    CREATE INDEX IF NOT EXISTS idx_receiver_expiry
        ON receiver_leases_v1(expires_at_ms);
";

fn connect(path: &Path, flags: OpenFlags) -> Result<Connection> {
    // Do not call Store::open here: it creates paths, runs DDL and seeds identities.
    let db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_secs(1))?;
    Ok(db)
}

fn http_client() -> Result<Client> {
    Ok(Client::builder()
        .timeout(Duration::from_secs(2))
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LeaseState {
    Ready,
    Busy,
}

impl LeaseState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Busy => "busy",
        }
    }
}

// Credentials belong only to the registering process, never to the public query.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Token {
    lease_id: String,
    revision: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Mutation {
    Register {
        agent_id: String,
        room_id: Option<String>,
        thread_id: Option<String>,
        state: LeaseState,
    },
    Update {
        lease_id: String,
        revision: i64,
        state: LeaseState,
    },
    Withdraw {
        lease_id: String,
        revision: i64,
    },
}

impl Mutation {
    fn validate(&self) -> Result<()> {
        match self {
            Self::Register {
                agent_id,
                room_id,
                thread_id,
                ..
            } => {
                validate_id(agent_id, "agent id")?;
                validate_optional_id(room_id.as_deref(), "room id")?;
                validate_optional_id(thread_id.as_deref(), "thread id")?;
            }
            Self::Update {
                lease_id, revision, ..
            }
            | Self::Withdraw { lease_id, revision } => {
                ensure!(
                    lease_id.len() == 32
                        && lease_id.bytes().all(|b| b.is_ascii_hexdigit())
                        && *revision > 0,
                    "invalid lease credentials"
                );
            }
        }
        Ok(())
    }
}

enum Outcome {
    Active(Token),
    Withdrawn,
    Stale,
}

// Acquire the write lock before sampling time. A queued renewal cannot backdate itself.
fn mutate(db: &mut Connection, op: &Mutation, clock: impl FnOnce() -> i64) -> Result<Outcome> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = clock();
    let expires = now + TTL_MS;
    tx.execute(
        "DELETE FROM receiver_leases_v1 WHERE rowid IN
           (SELECT rowid FROM receiver_leases_v1 WHERE expires_at_ms <= ?1
            ORDER BY expires_at_ms LIMIT 32)",
        [now],
    )?;
    let outcome = match op {
        Mutation::Register {
            agent_id,
            room_id,
            thread_id,
            state,
        } => {
            let key = tx.query_row(
                "INSERT INTO receiver_leases_v1(agent_id, room_id, thread_id, state, revision, expires_at_ms)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5) RETURNING lease_id",
                params![agent_id, room_id, thread_id, state.as_str(), expires],
                |r| r.get(0))?;
            Outcome::Active(Token {
                lease_id: key,
                revision: 1,
            })
        }
        Mutation::Update {
            lease_id,
            revision,
            state,
        } => {
            let next = tx.query_row(
                "UPDATE receiver_leases_v1 SET state = ?1, revision = revision + 1, expires_at_ms = ?2
                 WHERE lease_id = ?3 AND revision = ?4 AND expires_at_ms > ?5 RETURNING revision",
                params![state.as_str(), expires, lease_id, revision, now], |r| r.get(0)).optional()?;
            match next {
                Some(revision) => Outcome::Active(Token {
                    lease_id: lease_id.clone(),
                    revision,
                }),
                None => Outcome::Stale,
            }
        }
        Mutation::Withdraw { lease_id, revision } => {
            let changed = tx.execute(
                "DELETE FROM receiver_leases_v1 WHERE lease_id = ?1 AND revision = ?2 AND expires_at_ms > ?3",
                params![lease_id, revision, now])?;
            if changed == 1 {
                Outcome::Withdrawn
            } else {
                Outcome::Stale
            }
        }
    };
    tx.commit()?;
    Ok(outcome)
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

pub(crate) async fn change(
    State(app): State<AppState>,
    request: Result<Json<Mutation>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(Json(op)) = request else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if op.validate().is_err() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let result = tokio::task::spawn_blocking(move || {
        let mut db = connect(&app.db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        mutate(&mut db, &op, now_ms)
    })
    .await;
    match result {
        Ok(Ok(Outcome::Active(token))) => {
            ([(CACHE_CONTROL, "no-store")], Json(token)).into_response()
        }
        Ok(Ok(Outcome::Withdrawn)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(Outcome::Stale)) => StatusCode::CONFLICT.into_response(),
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

enum Writer {
    Store(Connection),
    Server(Client, String),
}

impl Writer {
    fn apply(&mut self, op: Mutation) -> Result<Option<Token>> {
        op.validate()?;
        let outcome = match self {
            Self::Store(db) => mutate(db, &op, now_ms)?,
            Self::Server(client, endpoint) => {
                let response = client
                    .post(endpoint.as_str())
                    .json(&op)
                    .send()
                    .map_err(|_| anyhow!("lease service unavailable"))?;
                match response.status() {
                    StatusCode::OK => Outcome::Active(
                        response
                            .json()
                            .map_err(|_| anyhow!("invalid lease response"))?,
                    ),
                    StatusCode::NO_CONTENT => Outcome::Withdrawn,
                    StatusCode::CONFLICT => Outcome::Stale,
                    status => bail!("lease service returned {status}"),
                }
            }
        };
        match outcome {
            Outcome::Active(token) => Ok(Some(token)),
            Outcome::Withdrawn => Ok(None),
            Outcome::Stale => bail!("stale or expired receiver lease"),
        }
    }
}

pub(crate) struct Lease {
    writer: Writer,
    token: Token,
}

impl Lease {
    pub(crate) fn register(
        transport: TransportMode,
        server: &str,
        db: &Path,
        agent_id: &str,
        room_id: Option<&str>,
        thread_id: Option<&str>,
        state: LeaseState,
    ) -> Result<Self> {
        let mut writer = match transport {
            TransportMode::Store => Writer::Store(connect(db, OpenFlags::SQLITE_OPEN_READ_WRITE)?),
            TransportMode::Server => Writer::Server(
                http_client()?,
                format!("{}/receiver-leases", trim_server(server)),
            ),
        };
        let token = writer
            .apply(Mutation::Register {
                agent_id: agent_id.to_owned(),
                room_id: room_id.map(str::to_owned),
                thread_id: thread_id.map(str::to_owned),
                state,
            })?
            .ok_or_else(|| anyhow!("missing registration token"))?;
        Ok(Self { writer, token })
    }

    pub(crate) fn update(&mut self, state: LeaseState) -> Result<()> {
        let next = self
            .writer
            .apply(Mutation::Update {
                lease_id: self.token.lease_id.clone(),
                revision: self.token.revision,
                state,
            })?
            .ok_or_else(|| anyhow!("missing renewal token"))?;
        ensure!(
            next.lease_id == self.token.lease_id
                && Some(next.revision) == self.token.revision.checked_add(1),
            "invalid renewal token"
        );
        self.token = next;
        Ok(())
    }

    pub(crate) fn withdraw(mut self) -> Result<()> {
        let response = self.writer.apply(Mutation::Withdraw {
            lease_id: self.token.lease_id,
            revision: self.token.revision,
        })?;
        ensure!(response.is_none(), "unexpected withdrawal response");
        Ok(())
    }
}

fn id(value: &str) -> Result<String, String> {
    validate_id(value, "discovery id").map_err(|e| e.to_string())?;
    Ok(value.to_owned())
}

#[derive(Debug, Clone, PartialEq, clap::Args, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Lookup {
    #[arg(value_name = "AGENT", value_parser = id)]
    agent_id: String,
    #[arg(long = "room", value_name = "ROOM", value_parser = id)]
    room_id: String,
    #[arg(long = "thread", value_name = "THREAD", value_parser = id)]
    thread_id: String,
}

#[derive(Serialize, Deserialize)]
struct Report {
    schema_version: String,
    #[serde(flatten)]
    query: Lookup,
    checked_at: Option<String>,
    status: String,
    ready_count: Option<i64>,
    busy_count: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

fn status(ready: i64, busy: i64) -> &'static str {
    if ready > 0 {
        "ready"
    } else if busy > 0 {
        "busy"
    } else {
        "no_match"
    }
}

impl Lookup {
    fn unknown(&self, reason: &str) -> Report {
        Report {
            schema_version: SCHEMA.into(),
            query: self.clone(),
            checked_at: None,
            status: "unknown".into(),
            ready_count: None,
            busy_count: None,
            reason: Some(reason.into()),
        }
    }

    fn snapshot(&self, db: &Connection, now: i64) -> Result<Report> {
        let (ready, busy) = db.query_row(
            "SELECT count(*) FILTER (WHERE state = 'ready'), count(*) FILTER (WHERE state = 'busy')
             FROM receiver_leases_v1 WHERE agent_id = ?1
             AND (room_id IS NULL OR room_id = ?2)
             AND (thread_id IS NULL OR thread_id = ?3) AND expires_at_ms > ?4",
            params![self.agent_id, self.room_id, self.thread_id, now],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let checked_at = DateTime::<Utc>::from_timestamp_millis(now)
            .ok_or_else(|| anyhow!("invalid discovery time"))?
            .to_rfc3339_opts(SecondsFormat::Millis, true);
        Ok(Report {
            schema_version: SCHEMA.into(),
            query: self.clone(),
            checked_at: Some(checked_at),
            status: status(ready, busy).into(),
            ready_count: Some(ready),
            busy_count: Some(busy),
            reason: None,
        })
    }

    fn read(&self, path: &Path) -> Result<Report> {
        let path = path.canonicalize()?;
        let sidecar = |suffix: &str| {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            Path::new(&name).try_exists()
        };
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
        if sidecar("-wal")? {
            // SQLite can rebuild the WAL index even on a read-only open.
            ensure!(sidecar("-shm")?, "missing WAL index");
            // Normal SQLite locking and visibility of live WAL frames are essential.
            return self.snapshot(&connect(&path, flags)?, now_ms());
        }
        ensure!(!sidecar("-journal")?, "store has a rollback journal");

        // Even mode=ro can create -wal and -shm for a cold WAL database.
        // Only use immutable for a quiescent file. Reject the snapshot if a
        // writer appeared while we read it. URL encoding keeps paths as data.
        let modified = path.metadata()?.modified()?;
        let mut uri =
            reqwest::Url::from_file_path(&path).map_err(|_| anyhow!("invalid store path"))?;
        uri.set_query(Some("immutable=1"));
        let db = connect(Path::new(uri.as_str()), flags | OpenFlags::SQLITE_OPEN_URI)?;
        let report = self.snapshot(&db, now_ms())?;
        ensure!(
            !sidecar("-wal")?
                && !sidecar("-journal")?
                && modified == path.metadata()?.modified()?,
            "store changed during discovery"
        );
        Ok(report)
    }

    fn fetch(&self, server: &str) -> Result<Report> {
        let response = http_client()?
            .get(format!("{}/reachable", trim_server(server)))
            .query(self)
            .send()?;
        if response.status() == StatusCode::SERVICE_UNAVAILABLE {
            return Ok(self.unknown("store_unavailable"));
        }
        ensure!(
            response.status() == StatusCode::OK,
            "discovery service unavailable"
        );
        let report: Report = response.json()?;
        let (Some(ready), Some(busy), Some(time)) =
            (report.ready_count, report.busy_count, &report.checked_at)
        else {
            bail!("incomplete discovery response")
        };
        ensure!(
            report.schema_version == SCHEMA
                && report.query == *self
                && ready >= 0
                && busy >= 0
                && report.reason.is_none()
                && report.status == status(ready, busy)
                && DateTime::parse_from_rfc3339(time)?
                    .offset()
                    .local_minus_utc()
                    == 0,
            "invalid discovery response"
        );
        Ok(report)
    }

    pub(crate) fn run(
        &self,
        transport: TransportMode,
        server: &str,
        db: &Path,
        pretty: bool,
    ) -> Result<()> {
        let report = match transport {
            TransportMode::Store => self
                .read(db)
                .unwrap_or_else(|_| self.unknown("store_unavailable")),
            TransportMode::Server => self
                .fetch(server)
                .unwrap_or_else(|_| self.unknown("server_unavailable")),
        };
        print_json(&report, pretty)?;
        if let Some(reason) = report.reason {
            bail!("discovery unavailable ({reason})");
        }
        Ok(())
    }
}

pub(crate) async fn reachable(
    State(app): State<AppState>,
    Query(query): Query<Lookup>,
) -> Response {
    if [&query.agent_id, &query.room_id, &query.thread_id]
        .iter()
        .any(|v| validate_id(v, "discovery id").is_err())
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let lookup = query.clone();
    let result = tokio::task::spawn_blocking(move || lookup.read(&app.db_path)).await;
    let (code, report) = match result {
        Ok(Ok(report)) => (StatusCode::OK, report),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            query.unknown("store_unavailable"),
        ),
    };
    (code, [(CACHE_CONTROL, "no-store")], Json(report)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registration() -> Mutation {
        Mutation::Register {
            agent_id: "agent.review".into(),
            room_id: Some("demo".into()),
            thread_id: None,
            state: LeaseState::Ready,
        }
    }

    fn query() -> Lookup {
        Lookup {
            agent_id: "agent.review".into(),
            room_id: "demo".into(),
            thread_id: "pr".into(),
        }
    }

    fn active(outcome: Outcome) -> Token {
        match outcome {
            Outcome::Active(token) => token,
            _ => panic!("expected an active lease"),
        }
    }

    #[test]
    fn renewal_moves_expiry_and_old_revisions_cannot_reactivate_or_remove_busy() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(INIT)?;
        let original = active(mutate(&mut db, &registration(), || 0)?);
        let change = |revision, state| Mutation::Update {
            lease_id: original.lease_id.clone(),
            revision,
            state,
        };
        let busy = active(mutate(&mut db, &change(1, LeaseState::Busy), || 1000)?);
        assert_eq!(busy.revision, 2);
        let old_withdrawal = Mutation::Withdraw {
            lease_id: original.lease_id.clone(),
            revision: 1,
        };
        for old in [change(1, LeaseState::Ready), old_withdrawal] {
            assert!(matches!(mutate(&mut db, &old, || 2000)?, Outcome::Stale));
        }
        let renewed = active(mutate(&mut db, &change(2, LeaseState::Busy), || TTL_MS)?);
        assert_eq!(renewed.revision, 3);
        assert_eq!(query().snapshot(&db, 2 * TTL_MS - 1)?.status, "busy");
        let expired = query().snapshot(&db, 2 * TTL_MS)?;
        assert_eq!(expired.status, "no_match");
        assert_eq!(
            expired.checked_at.as_deref(),
            Some("1970-01-01T00:01:30.000Z")
        );
        assert!(matches!(
            mutate(&mut db, &change(3, LeaseState::Ready), || 2 * TTL_MS)?,
            Outcome::Stale
        ));
        let replacement = active(mutate(&mut db, &registration(), || 2 * TTL_MS)?);
        assert_ne!(replacement.lease_id, original.lease_id);
        let late = Mutation::Withdraw {
            lease_id: renewed.lease_id,
            revision: renewed.revision,
        };
        assert!(matches!(
            mutate(&mut db, &late, || 2 * TTL_MS)?,
            Outcome::Stale
        ));
        assert_eq!(query().snapshot(&db, 2 * TTL_MS)?.ready_count, Some(1));
        Ok(())
    }

    #[test]
    fn reads_ignore_expired_rows_without_cleanup_and_writes_sweep_only_one_batch() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(INIT)?;
        let count = |db: &Connection| {
            db.query_row("SELECT COUNT(*) FROM receiver_leases_v1", [], |r| {
                r.get::<_, i64>(0)
            })
        };
        for _ in 0..40 {
            mutate(&mut db, &registration(), || 0)?;
        }
        let last = active(mutate(&mut db, &registration(), || 100)?);
        assert_eq!(query().snapshot(&db, TTL_MS + 100)?.ready_count, Some(0));
        assert_eq!(count(&db)?, 41);
        // The newest expired row is outside the 32-row sweep. Expiry must also
        // be checked by the update itself.
        let late = Mutation::Update {
            lease_id: last.lease_id,
            revision: 1,
            state: LeaseState::Ready,
        };
        assert!(matches!(
            mutate(&mut db, &late, || TTL_MS + 100)?,
            Outcome::Stale
        ));
        assert_eq!(count(&db)?, 9);
        Ok(())
    }

    #[tokio::test]
    async fn http_registration_and_direct_update_share_one_revision() -> Result<()> {
        use std::sync::{Arc, Mutex};
        let path = std::env::temp_dir().join(format!(
            "discovery-{}-{}.db",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let state = AppState {
            store: Arc::new(Mutex::new(crate::Store::open(&path)?)),
            tx: tokio::sync::broadcast::channel(1).0,
            db_path: path.clone(),
            bind_mode: "local".into(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/receiver-leases", listener.local_addr()?);
        let app = axum::Router::new()
            .route("/receiver-leases", axum::routing::post(change))
            .with_state(state);
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()?;
        let token: Token = client
            .post(&url)
            .json(&registration())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let stale = Mutation::Update {
            lease_id: token.lease_id.clone(),
            revision: token.revision,
            state: LeaseState::Ready,
        };
        let mut lease = Lease {
            writer: Writer::Store(connect(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?),
            token,
        };
        lease.update(LeaseState::Busy)?;
        assert_eq!(
            client.post(&url).json(&stale).send().await?.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(query().read(&path)?.status, "busy");
        lease.withdraw()?;
        assert_eq!(query().read(&path)?.status, "no_match");
        task.abort();
        let _ = task.await;
        std::fs::remove_file(path)?;
        Ok(())
    }
}
