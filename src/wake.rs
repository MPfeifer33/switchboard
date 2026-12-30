//! Receiver-owned delivery. Only the local command line selects a program.
use crate::{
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
    time::Duration,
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
    /// Stop after N deliveries across this listener (including replays).
    #[arg(long, conflicts_with = "once", value_parser = clap::value_parser!(u64).range(1..))]
    max_wakes: Option<u64>,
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

    fn page(&self, wake: &Wake, after: i64) -> Result<Vec<SwitchEvent>> {
        let room = wake.room.as_deref();
        let thread_id = wake.thread.as_deref();
        let id = wake.identity.as_str();
        match self {
            Self::Store(store) => {
                let events =
                    store.list_events(room, thread_id, Some("agent"), Some(id), after, 100)?;
                if events.is_empty() {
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
                let events: Vec<SwitchEvent> = client
                    .get(format!("{url}/events"))
                    .query(&query)
                    .send()?
                    .error_for_status()?
                    .json()?;
                if events.is_empty() {
                    // SSE replay closes the query/subscribe race. Treat the first
                    // frame (including a keepalive) only as a reason to recheck
                    // the durable cursor, even after a lagged broadcast or EOF.
                    let stream = client
                        .get(format!("{url}/stream"))
                        .query(&query)
                        .send()?
                        .error_for_status()?;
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
        let (mut after, mut pending) = self.resume(&source, &scope, cursor.as_ref())?;
        let limit = if self.once { Some(1) } else { self.max_wakes };
        let mut delivered = 0;
        eprintln!(
            "Listening for direct events for {} after seq {after}",
            self.identity
        );
        loop {
            let events = match source.page(self, after) {
                Ok(events) => events,
                Err(err) if retryable(&err) => {
                    eprintln!(
                        "Wake connection interrupted after seq {after}, retrying in 1s: {err}"
                    );
                    thread::sleep(Duration::from_secs(1));
                    continue;
                }
                Err(err) => return Err(err),
            };
            for event in events {
                ensure!(
                    event.seq > after
                        && event.id == event_id(event.seq)
                        && pending.is_none_or(|seq| seq == event.seq)
                        && event_matches(
                            &event,
                            self.room.as_deref(),
                            self.thread.as_deref(),
                            Some("agent"),
                            Some(&self.identity)
                        ),
                    "unexpected event in wake inbox after seq {after}"
                );
                if event.sender.id != self.identity {
                    // Record the attempt before crossing the process boundary. A
                    // crash or nonzero exit cannot prove whether the agent got it.
                    if let Some(file) = &cursor {
                        file.save(&scope, after, Some(event.seq))?;
                    }
                    self.deliver(&event).with_context(|| {
                        format!("failed to deliver {} (last cursor {after})", event.id)
                    })?;
                    delivered += 1;
                }
                pending = None;
                after = event.seq;
                if let Some(file) = &cursor {
                    file.save(&scope, after, None)?;
                }
                if limit == Some(delivered) {
                    return Ok(());
                }
            }
        }
    }

    fn resume(
        &self,
        source: &Source,
        scope: &Scope,
        cursor: Option<&Cursor<'_>>,
    ) -> Result<(i64, Option<i64>)> {
        let saved = cursor.map(|file| file.read(scope)).transpose()?.flatten();
        let mut after = match saved.as_ref().map(|c| c.seq).or(self.after) {
            Some(seq) => seq,
            None => source.latest()?,
        };
        let mut pending = saved.as_ref().and_then(|c| c.pending);
        if let Some(seq) = pending {
            let id = event_id(seq);
            if self.skip_pending.as_ref() == Some(&id) {
                after = seq;
                pending = None;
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
        if let Some(file) = cursor {
            if saved.is_none() || self.skip_pending.is_some() {
                file.save(scope, after, None)?;
            }
        }
        Ok((after, pending))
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
struct Checkpoint {
    scope: Scope,
    seq: i64,
    pending: Option<i64>,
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
        let lock = File::options()
            .create(true)
            .append(true)
            .open(path.with_added_extension("lock"))?;
        lock.try_lock()
            .with_context(|| format!("cannot lock wake cursor {}", path.display()))?;
        Ok(Self { path, _lock: lock })
    }

    fn read(&self, scope: &Scope) -> Result<Option<Checkpoint>> {
        if !self.path.try_exists()? {
            return Ok(None);
        }
        let saved: Checkpoint =
            serde_json::from_reader(File::open(self.path)?).context("invalid wake cursor")?;
        ensure!(
            &saved.scope == scope
                && saved.seq >= 0
                && saved.pending.is_none_or(|seq| seq > saved.seq),
            "wake cursor does not match this source, agent, room and thread"
        );
        Ok(Some(saved))
    }

    fn save(&self, scope: &Scope, seq: i64, pending: Option<i64>) -> Result<()> {
        let tmp = self
            .path
            .with_added_extension(format!("tmp-{}", std::process::id()));
        let mut file = File::create_new(&tmp)?;
        serde_json::to_writer(
            &mut file,
            &Checkpoint {
                scope: scope.clone(),
                seq,
                pending,
            },
        )?;
        file.sync_all()?;
        fs::rename(tmp, self.path)?;
        Ok(())
    }
}
