//! Public-client checks only. Never open the operator's store or contact its daemon.
use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::{
    fs,
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command},
    thread::sleep,
    time::{Duration, Instant},
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "switchboard-contract-{}-{:?}-{}",
            std::process::id(),
            std::thread::current().id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn cli(&self) -> Command {
        self.cli_with_db("fixture.sqlite")
    }

    fn cli_with_db(&self, filename: &str) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_switchboard"));
        cmd.current_dir(&self.0)
            .arg("--db")
            .arg(self.0.join(filename))
            .env_remove("SWITCHBOARD_IDENTITY")
            .env_remove("SWITCHBOARD_DISPLAY")
            .env("NO_PROXY", "*")
            .env("no_proxy", "*");
        cmd
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const QUERY: [&str; 6] = ["reachable", "agent.a", "--room", "demo", "--thread", "pr"];

#[test]
fn missing_store_is_unknown_and_stays_missing() {
    let fixture = Fixture::new();
    let output = fixture
        .cli()
        .args(["--transport", "store"])
        .args(QUERY)
        .output()
        .unwrap();
    expect_unknown(output, "store_unavailable");
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 0);
}

#[test]
fn server_without_discovery_does_not_fall_back_to_empty_store() {
    let fixture = Fixture::new();
    let server = Server::start(&fixture);
    // A nonexistent route models a daemon that predates GET /reachable.
    let output = fixture
        .cli()
        .args([
            "--transport",
            "server",
            "--server",
            &format!("{}/old", server.url),
        ])
        .args(QUERY)
        .output()
        .unwrap();
    expect_unknown(output, "server_unavailable");
}

fn expect_unknown(output: std::process::Output, reason: &str) {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report,
        json!({
            "schema_version":"switchboard.reachable.v1", "agent_id":"agent.a",
            "room_id":"demo", "thread_id":"pr", "checked_at":null, "status":"unknown",
            "ready_count":null, "busy_count":null, "reason":reason
        })
    );
}

struct Server {
    child: Child,
    url: String,
    http: Client,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(fixture: &Fixture) -> Self {
        let addr = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let child = fixture
            .cli()
            .args(["serve", "--bind", &addr.to_string()])
            .spawn()
            .unwrap();
        let mut server = Self {
            child,
            url: format!("http://{addr}"),
            http,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(
                server.child.try_wait().unwrap().is_none(),
                "fixture server exited"
            );
            if let Ok(response) = server.http.get(format!("{}/health", server.url)).send() {
                let health: Value = response.json().unwrap();
                assert_eq!(health["db_path"], json!(fixture.0.join("fixture.sqlite")));
                return server;
            }
            assert!(Instant::now() < deadline, "fixture server did not start");
            sleep(Duration::from_millis(20));
        }
    }

    fn get(&self, path: &str) -> Value {
        let response = self.http.get(format!("{}{path}", self.url)).send().unwrap();
        assert_eq!(response.status(), 200);
        response.json().unwrap()
    }

    fn lease(&self, body: Value) -> Value {
        let response = self
            .http
            .post(format!("{}/receiver-leases", self.url))
            .json(&body)
            .send()
            .unwrap();
        if body["op"] == "withdraw" {
            assert_eq!(response.status(), 204);
            return Value::Null;
        }
        assert_eq!(response.status(), 200);
        response.json().unwrap()
    }

    fn expect_snapshot(&self, fixture: &Fixture, status: &str, ready: u64, busy: u64) {
        let check = |report: Value| {
            let time = chrono::DateTime::parse_from_rfc3339(report["checked_at"].as_str().unwrap())
                .unwrap();
            assert_eq!(time.offset().local_minus_utc(), 0);
            // Exact keys: no lease handles, cursor paths or runtime-specific fields.
            assert_eq!(
                report,
                json!({
                    "schema_version":"switchboard.reachable.v1", "agent_id":"agent.a",
                    "room_id":"demo", "thread_id":"pr", "checked_at":report["checked_at"],
                    "status":status, "ready_count":ready, "busy_count":busy
                })
            );
        };
        check(self.get("/reachable?agent_id=agent.a&room_id=demo&thread_id=pr"));
        // Disable the other path: identical answers alone would not prove
        // the CLI used the requested transport.
        for (transport, url, mut cli) in [
            (
                "server",
                self.url.as_str(),
                fixture.cli_with_db("unused.sqlite"),
            ),
            ("store", "invalid-url", fixture.cli()),
        ] {
            let output = cli
                .args(["--transport", transport, "--server", url])
                .args(QUERY)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(0), "{transport}: {output:?}");
            check(serde_json::from_slice(&output.stdout).unwrap());
        }
        assert!(!fixture.0.join("unused.sqlite").exists());
    }
}

#[test]
fn invalid_queries_are_usage_errors_not_empty_results() {
    let fixture = Fixture::new();
    let server = Server::start(&fixture);
    for query in [
        "agent_id=agent.a&room_id=demo",
        "agent_id=&room_id=demo&thread_id=pr",
        "agent_id=agent.a&room_id=*&thread_id=pr",
        "agent_id=agent.a&room_id=demo&thread_id=pr&thread_id=other",
    ] {
        let response = server
            .http
            .get(format!("{}/reachable?{query}", server.url))
            .send()
            .unwrap();
        assert_eq!(response.status(), 400, "{query}");
    }
    for args in [
        &QUERY[..4],
        &["reachable", "", "--room", "demo", "--thread", "pr"],
        &["reachable", "agent.a", "--room", "*", "--thread", "pr"],
        &[
            "reachable",
            "agent.a",
            "--room",
            "demo",
            "--thread",
            "pr",
            "--thread",
            "other",
        ],
    ] {
        let output = fixture
            .cli()
            .args(["--transport", "store"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn overlapping_receivers_agree_across_clients_without_changing_history() {
    check_overlap(false);
}

#[test]
#[ignore = "waits for the 45-second lease to expire on the real server clock"]
fn unrenewed_receiver_expires_without_another_write() {
    check_overlap(true);
}

fn check_overlap(expire_broad: bool) {
    let fixture = Fixture::new();
    let server = Server::start(&fixture);
    let identities = server.get("/identities");
    let seq = server.get("/health")["latest_seq"].clone();
    for (agent, room, thread) in [
        ("agent.b", "demo", "pr"),
        ("agent.a", "other", "pr"),
        ("agent.a", "demo", "other"),
    ] {
        server.lease(json!({"op":"register","state":"ready","agent_id":agent,
            "room_id":room,"thread_id":thread}));
    }
    server.expect_snapshot(&fixture, "no_match", 0, 0);
    let broad = server.lease(json!({"op":"register","state":"ready","agent_id":"agent.a"}));
    let exact = server.lease(json!({"op":"register","state":"ready","agent_id":"agent.a",
        "room_id":"demo","thread_id":"pr"}));
    server.expect_snapshot(&fixture, "ready", 2, 0);
    let busy = server.lease(json!({"op":"update","state":"busy",
        "lease_id":exact["lease_id"],"revision":exact["revision"]}));
    server.expect_snapshot(&fixture, "ready", 1, 1);
    let busy = if expire_broad {
        // Keep just the busy lease alive past the broad lease's expiry.
        sleep(Duration::from_secs(23));
        let renewed = server.lease(json!({"op":"update","state":"busy",
            "lease_id":busy["lease_id"],"revision":busy["revision"]}));
        sleep(Duration::from_secs(23));
        renewed
    } else {
        server.lease(
            json!({"op":"withdraw","lease_id":broad["lease_id"],"revision":broad["revision"]}),
        );
        busy
    };
    server.expect_snapshot(&fixture, "busy", 0, 1);
    server.lease(json!({"op":"withdraw","lease_id":busy["lease_id"],"revision":busy["revision"]}));
    server.expect_snapshot(&fixture, "no_match", 0, 0);
    assert_eq!(server.get("/health")["latest_seq"], seq);
    assert_eq!(server.get("/identities"), identities);
}
