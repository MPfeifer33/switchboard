//! Disposable fixtures only. No receiver or agent runtime is launched.
use reqwest::blocking::Client;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    fs,
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Output},
    sync::{Arc, Barrier},
    thread,
    time::{Duration, Instant},
};

struct Fixture {
    dir: PathBuf,
    db: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "switchboard-discovery-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir(&dir).unwrap();
        Self {
            db: dir.join("project #1.sqlite"),
            dir,
        }
    }

    fn cli(&self) -> Command {
        let mut cli = Command::new(env!("CARGO_BIN_EXE_switchboard"));
        cli.current_dir(&self.dir)
            .env("NO_PROXY", "*")
            .env("no_proxy", "*")
            .arg("--db")
            .arg(&self.db);
        cli
    }

    fn lookup(&self) -> Output {
        self.cli()
            .args([
                "--transport",
                "store",
                "reachable",
                "agent.test",
                "--room",
                "demo",
                "--thread",
                "review",
            ])
            .output()
            .unwrap()
    }

    fn server(&self, client: &Client) -> (Server, String) {
        let address = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let mut child = Server(
            self.cli()
                .args(["serve", "--bind", &address.to_string()])
                .spawn()
                .unwrap(),
        );
        let base = format!("http://{address}");
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(child.0.try_wait().unwrap().is_none());
            if let Ok(reply) = client.get(format!("{base}/health")).send() {
                assert_eq!(reply.json::<Value>().unwrap()["db_path"], json!(self.db));
                return (child, base);
            }
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(20));
        }
    }
}

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn cold_wal_query_never_initializes_or_creates_sidecars() {
    let fixture = Fixture::new();
    let db = Connection::open(&fixture.db).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE old_store(id INTEGER);")
        .unwrap();
    drop(db);
    for compatible in [false, true] {
        if compatible {
            assert!(fixture
                .cli()
                .args(["--transport", "store", "rooms"])
                .output()
                .unwrap()
                .status
                .success());
        }
        let before = fs::read(&fixture.db).unwrap();
        let result = fixture.lookup();
        assert_eq!(result.status.success(), compatible, "{result:?}");
        let snapshot: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(
            snapshot["status"],
            if compatible { "no_match" } else { "unknown" }
        );
        assert_eq!(fs::read_dir(&fixture.dir).unwrap().count(), 1);
        assert_eq!(fs::read(&fixture.db).unwrap(), before);
    }
}

#[test]
fn live_read_includes_wal_frames_and_never_rebuilds_an_incomplete_copy() {
    let fixture = Fixture::new();
    assert!(fixture
        .cli()
        .args(["--transport", "store", "rooms"])
        .output()
        .unwrap()
        .status
        .success());
    let db = Connection::open(&fixture.db).unwrap();
    db.execute_batch(
        "PRAGMA wal_autocheckpoint=0;
         INSERT INTO receiver_leases_v1(agent_id, state, revision, expires_at_ms)
         VALUES ('agent.test', 'ready', 1, (unixepoch() + 45) * 1000);",
    )
    .unwrap();
    // Only the WAL contains the lease. Ignoring it would report no_match.
    let result = fixture.lookup();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout).unwrap()["ready_count"],
        1
    );

    let copy = Fixture::new();
    fs::copy(&fixture.db, &copy.db).unwrap();
    fs::copy(
        fixture.db.with_extension("sqlite-wal"),
        copy.db.with_extension("sqlite-wal"),
    )
    .unwrap();
    let incomplete = copy.lookup();
    assert_eq!(incomplete.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&incomplete.stdout).unwrap()["status"],
        "unknown"
    );
    assert!(!copy.db.with_extension("sqlite-shm").exists());
}

#[test]
fn concurrent_updates_have_one_winner_and_no_ledger_side_effects() {
    let fixture = Fixture::new();
    let store = |args: &[&str]| {
        let out = fixture
            .cli()
            .args(["--transport", "store"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let source = store(&[
        "send",
        "demo",
        "--from",
        "agent.sender",
        "--to",
        "agent.test",
        "--thread",
        "review",
        "fixture",
    ]);
    let id = source["id"].as_str().unwrap();
    store(&["seen", id, "--from", "agent.test"]);
    let ledger = || {
        [
            store(&["events", "demo"]),
            store(&["receipts", id]),
            store(&["identity", "list"]),
        ]
    };
    let before = ledger();
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(4))
        .build()
        .unwrap();
    let (_server, base) = fixture.server(&client);
    let url = format!("{base}/receiver-leases");
    let register = json!({"op":"register","agent_id":"agent.test","state":"ready"});
    let post = |op: &Value| client.post(&url).json(op).send().unwrap();
    let registered: Value = post(&register).error_for_status().unwrap().json().unwrap();
    assert_eq!(registered["revision"], 1);
    let key = &registered["lease_id"];
    let barrier = Arc::new(Barrier::new(2));
    let update = json!({"op":"update","lease_id":key,"revision":1,"state":"busy"});
    let race = || {
        barrier.wait();
        post(&update).status().as_u16()
    };
    let mut results = thread::scope(|scope| {
        let other = scope.spawn(race);
        [race(), other.join().unwrap()]
    });
    results.sort();
    assert_eq!(results, [200, 409]);
    assert_eq!(
        post(&json!({"op":"withdraw","lease_id":key,"revision":1})).status(),
        409
    );
    let read = fixture.lookup();
    assert!(read.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&read.stdout).unwrap()["status"],
        "busy"
    );
    assert_eq!(
        post(&json!({"op":"withdraw","lease_id":key,"revision":2})).status(),
        204
    );
    let replacement: Value = post(&register).json().unwrap();
    assert_ne!(replacement["lease_id"], *key);
    assert_eq!(post(&update).status(), 409);
    assert_eq!(
        post(&json!({"op":"withdraw","lease_id":key,"revision":2})).status(),
        409
    );
    let read: Value = serde_json::from_slice(&fixture.lookup().stdout).unwrap();
    assert_eq!(
        (read["ready_count"].as_u64(), read["busy_count"].as_u64()),
        (Some(1), Some(0))
    );
    assert_eq!(ledger(), before);
}

#[test]
fn write_contract_rejects_client_clocks_and_unsupported_store_is_unknown() {
    let fixture = Fixture::new();
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let (_server, base) = fixture.server(&client);
    for invalid in [
        json!({"op":"register","agent_id":"agent.test","state":"ready","expires_at_ms":1234}),
        json!({"op":"register","agent_id":"agent.test","room_id":"","state":"ready"}),
        json!({"op":"register","agent_id":"agent.test","state":"online"}),
        json!({"op":"update","lease_id":"secret","revision":0,"state":"ready"}),
    ] {
        let reply = client
            .post(format!("{base}/receiver-leases"))
            .json(&invalid)
            .send()
            .unwrap();
        assert_eq!(reply.status(), 400);
        assert!(!reply.text().unwrap().contains("secret"));
    }
    // Only the disposable fixture is modified to simulate a missing schema.
    Connection::open(&fixture.db)
        .unwrap()
        .execute_batch("ALTER TABLE receiver_leases_v1 RENAME TO unsupported")
        .unwrap();
    let response = client
        .get(format!(
            "{base}/reachable?agent_id=agent.test&room_id=demo&thread_id=review"
        ))
        .send()
        .unwrap();
    assert_eq!(response.status(), 503);
    let expected: Value = response.json().unwrap();
    assert_eq!(expected["status"], "unknown");
    assert_eq!(expected["reason"], "store_unavailable");
    assert_eq!(expected.get("ready_count"), Some(&Value::Null));
    assert_eq!(expected.get("busy_count"), Some(&Value::Null));
    let http = fixture
        .cli()
        .args([
            "--server",
            &base,
            "reachable",
            "agent.test",
            "--room",
            "demo",
            "--thread",
            "review",
        ])
        .output()
        .unwrap();
    for output in [http, fixture.lookup()] {
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            expected
        );
        assert!(!String::from_utf8_lossy(&output.stderr).contains("project #1"));
    }
}
