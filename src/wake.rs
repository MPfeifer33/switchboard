//! Receiver-owned delivery. Only the local command line selects a program.
use crate::{
    discovery::{Lease, LeaseState, LEASE_TTL, RENEW_INTERVAL},
    event_id, event_matches, trim_server, validate_id, validate_optional_id, Store, SwitchEvent,
    TransportMode,
};
use anyhow::{ensure, Context, Result};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, clap::Args)]
pub(crate) struct Wake {
    /// Only receive direct events in this room (default all rooms).
    room: Option<String>,
    /// Agent identity to wake. Self-addressed events are ignored.
    #[arg(long = "for", env = "SWITCHBOARD_IDENTITY")]
    identity: String,
    /// Only receive events in this thread.
    #[arg(long)]
    thread: Option<String>,
    /// Initial sequence, exclusive. Defaults to the current tip on first start.
    #[arg(long, visible_alias = "after-seq", value_parser = clap::value_parser!(i64).range(0..))]
    after: Option<i64>,
    /// Save successful delivery progress here and resume it on restart.
    #[arg(long)]
    cursor: Option<PathBuf>,
    /// Exit after delivering one matching event.
    #[arg(long)]
    once: bool,
    /// Publish temporary receiver availability while this wake loop is progressing.
    #[arg(long)]
    advertise: bool,
    /// Report client acceptance after a successful handler exit. Never reports seen.
    #[arg(long, requires = "command")]
    report_delivered: bool,
    /// Stop after N deliveries across this listener (including replays).
    #[arg(long, conflicts_with = "once", value_parser = clap::value_parser!(u64).range(1..))]
    max_wakes: Option<u64>,
    /// Persistent attempt ceiling for this receiver in one room and thread.
    #[arg(long, requires_all = ["cursor", "room", "thread"], value_parser = clap::value_parser!(u64).range(1..))]
    attempt_limit: Option<u64>,
    /// Persistent ceiling across this entire subscription, including all matching threads.
    #[arg(long, requires = "cursor", conflicts_with = "attempt_limit", value_parser = clap::value_parser!(u64).range(1..))]
    subscription_limit: Option<u64>,
    /// Explicitly raise an existing cursor ceiling to this absolute value.
    #[arg(long, requires = "cursor", conflicts_with_all = ["attempt_limit", "subscription_limit"], value_parser = clap::value_parser!(u64).range(1..))]
    extend_to: Option<u64>,
    /// Redeliver this unresolved event after checking the receiving session.
    #[arg(
        long,
        requires = "cursor",
        conflicts_with = "skip_pending",
        value_name = "EVENT_ID"
    )]
    retry_pending: Option<String>,
    /// Advance past this unresolved event without dispatching it again.
    #[arg(long, requires = "cursor", value_name = "EVENT_ID")]
    skip_pending: Option<String>,
    /// Local program and arguments after --. Reads one JSON event on stdin per invocation.
    #[arg(last = true, value_name = "COMMAND")]
    command: Vec<OsString>,
}

enum Source {
    Store(Store),
    Server { client: Client, url: String },
}

impl Source {
    fn open(transport: TransportMode, server: &str, db: &Path) -> Result<(Self, String)> {
        Ok(match transport {
            TransportMode::Store => (
                Source::Store(Store::open(db)?),
                fs::canonicalize(db)?.display().to_string(),
            ),
            TransportMode::Server => {
                let url = trim_server(server);
                let client = Client::builder().timeout(Duration::from_secs(35)).build()?;
                (
                    Source::Server {
                        client,
                        url: url.clone(),
                    },
                    url,
                )
            }
        })
    }

    fn report_delivery(&self, id: &str, from: &str) -> Result<()> {
        match self {
            Self::Store(store) => {
                store.record_receipt(id, from, crate::receipt::Kind::Delivered)?;
            }
            Self::Server { client, url } => {
                client
                    .post(format!("{url}/events/{id}/delivered"))
                    .timeout(Duration::from_secs(5))
                    .json(&serde_json::json!({"from":from}))
                    .send()?
                    .error_for_status()?;
            }
        }
        Ok(())
    }

    fn latest(&self) -> Result<i64> {
        #[derive(Deserialize)]
        struct Tip {
            latest_seq: i64,
        }
        match self {
            Self::Store(store) => store.latest_seq(),
            Self::Server { client, url } => Ok(client
                .get(format!("{url}/health"))
                .send()?
                .error_for_status()?
                .json::<Tip>()?
                .latest_seq),
        }
    }

    fn page(&self, wake: &Wake, after: i64, on_idle: impl FnOnce()) -> Result<Vec<SwitchEvent>> {
        let room = wake.room.as_deref();
        let thread_id = wake.thread.as_deref();
        let id = wake.identity.as_str();
        match self {
            Self::Store(store) => {
                let events =
                    store.list_events(room, thread_id, Some("agent"), Some(id), after, 100)?;
                if events.is_empty() {
                    on_idle();
                    thread::sleep(Duration::from_millis(250));
                }
                Ok(events)
            }
            Self::Server { client, url } => {
                let mut query = vec![("target_kind", "agent"), ("target_id", id)];
                if let Some(room) = room {
                    query.push(("room_id", room));
                }
                if let Some(thread) = thread_id {
                    query.push(("thread_id", thread));
                }
                let seq = after.to_string();
                query.push(("after_seq", &seq));
                // Bound both halves of an idle cycle when advertising. A stream
                // normally yields a keepalive at 15s. A stalled read must not
                // keep a receiver advertising ready in the background.
                let mut request = client.get(format!("{url}/events")).query(&query);
                if wake.advertise {
                    request = request.timeout(Duration::from_secs(5));
                }
                let events: Vec<SwitchEvent> = request.send()?.error_for_status()?.json()?;
                if events.is_empty() {
                    on_idle();
                    // SSE replay closes the query/subscribe race. Treat the first
                    // frame (including a keepalive) only as a reason to recheck
                    // the durable cursor, even after a lagged broadcast or EOF.
                    let mut request = client.get(format!("{url}/stream")).query(&query);
                    if wake.advertise {
                        request = request.timeout(Duration::from_secs(20));
                    }
                    let stream = request.send()?.error_for_status()?;
                    let mut line = String::new();
                    if BufReader::new(stream).read_line(&mut line)? == 0 {
                        thread::sleep(Duration::from_secs(1));
                    }
                }
                Ok(events)
            }
        }
    }
}

// The receive loop exclusively owns this lease. Only a successful inbox
// check or an actual dispatch can publish state. Discovery is advisory, so
// a write failure cannot change the outcome of a delivery or a cursor save.
struct Advertisement<'a> {
    wake: &'a Wake,
    transport: TransportMode,
    server: &'a str,
    db: &'a Path,
    active: Option<(Lease, LeaseState, Instant)>,
    retry_after: Option<Instant>,
}

impl Advertisement<'_> {
    fn publish(&mut self, state: LeaseState) {
        if !self.wake.advertise {
            return;
        }
        let now = Instant::now();
        if self.retry_after.is_some_and(|until| now < until) {
            return;
        }
        if let Some((_, old, confirmed)) = &self.active {
            if *old == state && now.duration_since(*confirmed) < RENEW_INTERVAL {
                return;
            }
        }
        // A long-running handler can outlive its lease. Measure from the
        // response so the old row has expired before replacing it.
        let result = match self.active.take() {
            Some((mut lease, _, confirmed)) if now.duration_since(confirmed) < LEASE_TTL => {
                lease.update(state).map(|()| lease)
            }
            _ => Lease::register(
                self.transport,
                self.server,
                self.db,
                &self.wake.identity,
                self.wake.room.as_deref(),
                self.wake.thread.as_deref(),
                state,
            ),
        };
        match result {
            Ok(lease) => self.active = Some((lease, state, Instant::now())),
            Err(_) => self.degraded(),
        }
    }

    fn degraded(&mut self) {
        // A lost response may hide a committed write. Do not double-count
        // this receiver by immediately registering another instance.
        self.retry_after = Some(Instant::now() + LEASE_TTL);
        eprintln!("Receiver discovery degraded. An advertisement may persist until expiry.");
    }

    fn withdraw(&mut self) {
        if let Some((lease, _, confirmed)) = self.active.take() {
            if confirmed.elapsed() < LEASE_TTL && lease.withdraw().is_err() {
                self.degraded();
            }
        }
    }
}

impl Drop for Advertisement<'_> {
    fn drop(&mut self) {
        self.withdraw();
    }
}

impl Wake {
    pub(crate) fn run(&self, transport: TransportMode, server: &str, db: &Path) -> Result<()> {
        validate_id(&self.identity, "agent identity")?;
        validate_optional_id(self.room.as_deref(), "room id")?;
        validate_optional_id(self.thread.as_deref(), "thread id")?;
        let (source, origin) = Source::open(transport, server, db)?;
        let scope = Scope {
            origin,
            identity: self.identity.clone(),
            room: self.room.clone(),
            thread: self.thread.clone(),
        };
        let cursor = self.cursor.as_deref().map(Cursor::open).transpose()?;
        let mut progress = self.resume(&source, scope, cursor.as_ref())?;
        if progress.exhausted() {
            ensure!(
                progress.pending.is_none(),
                "attempt limit exhausted, use --extend-to before retrying"
            );
            eprintln!("Attempt limit exhausted. Use --extend-to to raise it.");
            return Ok(());
        }
        let limit = if self.once { Some(1) } else { self.max_wakes };
        let mut delivered = 0;
        let mut advertisement = Advertisement {
            wake: self,
            transport,
            server,
            db,
            active: None,
            retry_after: None,
        };
        eprintln!(
            "Listening for direct events for {} after seq {}",
            self.identity, progress.seq
        );
        loop {
            let after = progress.seq;
            let events = match source.page(self, after, || {
                if progress.pending.is_none() {
                    advertisement.publish(LeaseState::Ready);
                }
            }) {
                Ok(events) => events,
                Err(err) if retryable(&err) => {
                    advertisement.withdraw();
                    eprintln!(
                        "Wake connection interrupted after seq {after}, retrying in 1s: {err}"
                    );
                    thread::sleep(Duration::from_secs(1));
                    continue;
                }
                Err(err) => return Err(err),
            };
            for event in events {
                let after = progress.seq;
                ensure!(
                    event.seq > progress.seq
                        && event.id == event_id(event.seq)
                        && progress.pending.is_none_or(|seq| seq == event.seq)
                        && event_matches(
                            &event,
                            self.room.as_deref(),
                            self.thread.as_deref(),
                            Some("agent"),
                            Some(&self.identity)
                        ),
                    "unexpected event in wake inbox after seq {after}"
                );
                // Old servers could put the reserved marker on a direct event.
                // Never wake for receipts, including malformed historical ones.
                let dispatch =
                    event.sender.id != self.identity && !crate::receipt::has_marker(&event.meta);
                ensure!(
                    dispatch || progress.pending.is_none(),
                    "pending event is no longer eligible for dispatch"
                );
                if dispatch {
                    advertisement.publish(LeaseState::Busy);
                    // Record the attempt before crossing the process boundary. A
                    // crash or nonzero exit cannot prove whether the agent got it.
                    if let Some(file) = &cursor {
                        progress.pending = Some(event.seq);
                        if let Some(budget) = &mut progress.budget {
                            budget.spent += 1;
                        }
                        file.save(&progress)?;
                    }
                    self.deliver(&event).with_context(|| {
                        format!("failed to deliver {} (last cursor {after})", event.id)
                    })?;
                    delivered += 1;
                }
                progress.pending = None;
                progress.seq = event.seq;
                if let Some(file) = &cursor {
                    file.save(&progress)?;
                }
                // Never retry a successful dispatch just because its receipt was lost.
                if dispatch && self.report_delivered {
                    if let Err(err) = source.report_delivery(&event.id, &self.identity) {
                        eprintln!(
                            "Handler accepted {} but delivery receipt is unconfirmed: {err}",
                            event.id
                        );
                    }
                }
                if progress.exhausted() || limit == Some(delivered) {
                    return Ok(());
                }
            }
        }
    }

    fn resume(
        &self,
        source: &Source,
        scope: Scope,
        cursor: Option<&Cursor<'_>>,
    ) -> Result<Checkpoint> {
        let saved = cursor.map(|file| file.read(&scope)).transpose()?.flatten();
        let mut changed = saved.is_none();
        let mut progress = match saved {
            Some(checkpoint) => checkpoint,
            None => Checkpoint {
                scope,
                seq: match self.after {
                    Some(seq) => seq,
                    None => source.latest()?,
                },
                pending: None,
                budget: None,
            },
        };
        if let Some(seq) = progress.pending {
            let id = event_id(seq);
            if self.skip_pending.as_ref() == Some(&id) {
                progress.seq = seq;
                progress.pending = None;
                changed = true;
            } else {
                ensure!(self.retry_pending.as_ref() == Some(&id),
                    "delivery of {id} is uncertain. Check the receiving session, then use --retry-pending {id} or --skip-pending {id}");
            }
        } else {
            ensure!(
                self.retry_pending.is_none() && self.skip_pending.is_none(),
                "no unresolved event in this cursor"
            );
        }
        if let Some(limit) = self.attempt_limit.or(self.subscription_limit) {
            if let Some(budget) = &progress.budget {
                ensure!(
                    budget.limit == limit,
                    "saved attempt limit is {}, omit the flag or use --extend-to",
                    budget.limit
                );
            } else {
                progress.budget = Some(Budget { limit, spent: 0 });
                changed = true;
            }
        }
        if let Some(limit) = self.extend_to {
            let budget = progress
                .budget
                .as_mut()
                .context("no saved attempt limit to extend")?;
            ensure!(
                limit > budget.limit,
                "--extend-to must exceed the saved ceiling of {}",
                budget.limit
            );
            budget.limit = limit;
            changed = true;
        }
        if let Some(file) = cursor {
            if changed {
                file.save(&progress)?;
            }
        }
        Ok(progress)
    }

    fn deliver(&self, event: &SwitchEvent) -> Result<()> {
        let mut data = serde_json::to_vec(event)?;
        data.push(b'\n');
        let Some((program, args)) = self.command.split_first() else {
            let mut out = io::stdout().lock();
            out.write_all(&data)?;
            return Ok(out.flush()?);
        };
        let mut child = Command::new(program)
            .args(args)
            .env("SWITCHBOARD_IDENTITY", &self.identity)
            .env("SWITCHBOARD_EVENT_ID", &event.id)
            .stdin(Stdio::piped())
            .spawn()
            .with_context(|| format!("starting {program:?}"))?;
        let written = child.stdin.take().unwrap().write_all(&data);
        let status = child.wait()?;
        ensure!(status.success(), "{program:?} exited with {status}");
        written.context("writing wake event to handler")
    }
}

fn retryable(err: &anyhow::Error) -> bool {
    if let Some(err) = err.downcast_ref::<reqwest::Error>() {
        return err.is_connect()
            || err.is_timeout()
            || err.is_body()
            || (err.is_request() && !err.is_builder())
            || err.status().is_some_and(|s| s.is_server_error());
    }
    err.is::<io::Error>()
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct Scope {
    origin: String,
    identity: String,
    room: Option<String>,
    thread: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Budget {
    limit: u64,
    spent: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    scope: Scope,
    seq: i64,
    pending: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    budget: Option<Budget>,
}

impl Checkpoint {
    fn exhausted(&self) -> bool {
        self.budget.as_ref().is_some_and(|b| b.spent >= b.limit)
    }
}

// Legacy readers ignore extra JSON fields. Wrapping capped checkpoints
// removes the required top-level seq/scope, so an older listener fails
// before dispatch instead of silently discarding a saved ceiling.
#[derive(Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum CursorFormat<T> {
    Capped { wake_v2: T },
    Legacy(T),
}

struct Cursor<'a> {
    path: &'a Path,
    _lock: File,
}

impl<'a> Cursor<'a> {
    fn open(path: &'a Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        // Windows cannot lock an append-only handle. Keep the lock file intact.
        let lock = File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path.with_added_extension("lock"))?;
        lock.try_lock()
            .with_context(|| format!("cannot lock wake cursor {}", path.display()))?;
        Ok(Self { path, _lock: lock })
    }

    fn read(&self, scope: &Scope) -> Result<Option<Checkpoint>> {
        if !self.path.try_exists()? {
            return Ok(None);
        }
        let stored: CursorFormat<Checkpoint> =
            serde_json::from_reader(File::open(self.path)?).context("invalid wake cursor")?;
        let (saved, capped) = match stored {
            CursorFormat::Capped { wake_v2 } => (wake_v2, true),
            CursorFormat::Legacy(saved) => (saved, false),
        };
        ensure!(
            saved.budget.is_some() == capped,
            "invalid wake cursor budget format"
        );
        ensure!(
            &saved.scope == scope
                && saved.seq >= 0
                && saved.pending.is_none_or(|seq| seq > saved.seq),
            "wake cursor does not match this source, agent, room and thread"
        );
        if let Some(budget) = &saved.budget {
            ensure!(
                budget.limit > 0 && budget.spent <= budget.limit,
                "invalid wake attempt budget"
            );
        }
        Ok(Some(saved))
    }

    fn save(&self, progress: &Checkpoint) -> Result<()> {
        let tmp = self
            .path
            .with_added_extension(format!("tmp-{}", std::process::id()));
        let mut file = File::create_new(&tmp)?;
        let stored = if progress.budget.is_some() {
            CursorFormat::Capped { wake_v2: progress }
        } else {
            CursorFormat::Legacy(progress)
        };
        serde_json::to_writer(&mut file, &stored)?;
        file.sync_all()?;
        fs::rename(tmp, self.path)?;
        // Persist the directory entry before the handler can consume the event.
        #[cfg(unix)]
        {
            let parent = self
                .path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            File::open(parent)?.sync_all()?;
        }
        Ok(())
    }
}
