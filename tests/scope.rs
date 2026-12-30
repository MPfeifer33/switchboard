//! Only disposable local stores; never contact the running daemon.
use std::{fs, path::PathBuf, process::Command};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "switchboard-scope-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn cli(&self, transport: &str) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_switchboard"));
        cmd.current_dir(&self.0)
            .args(["--transport", transport, "--server", "invalid-url", "--db"])
            .arg(self.0.join("test.sqlite"))
            .env("SWITCHBOARD_IDENTITY", "agent.dev");
        cmd
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn server_mode_rejects_decisions_before_accessing_any_store() {
    let f = Fixture::new();
    for args in [
        &[
            "issue",
            "demo",
            "--thread",
            "pr",
            "--agent",
            "agent.dev",
            "--action",
            "review",
            "--expires-at",
            "2099-01-01T00:00:00Z",
        ][..],
        &[
            "revoke",
            "demo",
            "--thread",
            "pr",
            "--id",
            "evt_000000000001",
        ],
    ] {
        let out = f.cli("server").arg("scope").args(args).output().unwrap();
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("--transport store"),
            "{out:?}"
        );
    }
    assert_eq!(fs::read_dir(&f.0).unwrap().count(), 0);
}

use serde_json::{json, Value};

impl Fixture {
    fn run(&self, args: &[&str]) -> Value {
        let out = self.cli("store").args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn issue(&self) -> Value {
        self.run(&[
            "scope",
            "issue",
            "demo",
            "--thread",
            "pr",
            "--agent",
            "agent.dev",
            "--action",
            "review",
            "--action",
            "test",
            "--expires-at",
            "2099-01-01T01:00:00+01:00",
        ])
    }
}

#[test]
fn decision_is_a_room_record_visible_only_in_matching_queries() {
    let f = Fixture::new();
    let scope = f.issue();
    let events = f.run(&["events", "demo"]);
    assert_eq!(events.as_array().unwrap().len(), 1);
    assert_eq!(events[0]["target"], json!({"kind":"room","id":"demo"}));
    assert_ne!(events[0]["sender"]["id"], "agent.dev");
    assert_eq!(
        scope,
        json!({"id":events[0]["id"],"event_id":events[0]["id"],
        "room_id":"demo","thread_id":"pr","agent_id":"agent.dev",
        "actions":["review","test"],"status":"active","expires_at":"2099-01-01T00:00:00Z"})
    );
    assert_eq!(
        f.run(&[
            "scope",
            "list",
            "demo",
            "--agent",
            "agent.dev",
            "--thread",
            "pr"
        ]),
        json!([scope])
    );
    for (room, thread, agent) in [
        ("other", "pr", "agent.dev"),
        ("demo", "other", "agent.dev"),
        ("demo", "pr", "agent.other"),
    ] {
        assert_eq!(
            f.run(&["scope", "list", room, "--agent", agent, "--thread", thread]),
            json!([])
        );
    }
}

#[test]
fn revocation_is_scoped_append_only_and_idempotent() {
    let f = Fixture::new();
    let mut scope = f.issue();
    let id = scope["id"].as_str().unwrap().to_owned();
    for (room, thread) in [("demo", "other"), ("other", "pr")] {
        assert!(!f
            .cli("store")
            .args(["scope", "revoke", room, "--thread", thread, "--id", &id])
            .output()
            .unwrap()
            .status
            .success());
    }
    let cmd = ["scope", "revoke", "demo", "--thread", "pr", "--id", &id];
    let revoked = f.run(&cmd);
    assert_eq!(f.run(&cmd), revoked);
    let events = f.run(&["events", "demo"]);
    assert_eq!(events.as_array().unwrap().len(), 2);
    scope["event_id"] = events[1]["id"].clone();
    scope["status"] = json!("revoked");
    assert_eq!(revoked, scope);
    assert_eq!(f.run(&["scope", "list", "demo"]), json!([scope]));
}

#[test]
fn http_and_cli_share_filtered_read_only_snapshots() {
    use std::{
        net::TcpListener,
        process::Child,
        time::{Duration, Instant},
    };
    struct Server(Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let f = Fixture::new();
    let scope = f.issue();
    let addr = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let url = format!("http://{addr}");
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let mut server = Server(
        f.cli("server")
            .args(["serve", "--bind", &addr.to_string()])
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(server.0.try_wait().unwrap().is_none());
        if let Ok(resp) = client.get(format!("{url}/health")).send() {
            assert_eq!(
                resp.json::<Value>().unwrap()["db_path"],
                json!(f.0.join("test.sqlite"))
            );
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let route = format!("{url}/scopes?room_id=demo&thread_id=pr");
    let response = client.get(&route).send().unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.json::<Value>().unwrap(), json!([scope]));
    assert_eq!(
        client
            .get(format!("{route}&agent_id=agent.other"))
            .send()
            .unwrap()
            .json::<Value>()
            .unwrap(),
        json!([])
    );
    let out = Command::new(env!("CARGO_BIN_EXE_switchboard"))
        .current_dir(&f.0)
        .env("NO_PROXY", "*")
        .env("no_proxy", "*")
        .args([
            "--server",
            &url,
            "scope",
            "list",
            "demo",
            "--thread",
            "pr",
            "--agent",
            "agent.dev",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        json!([scope])
    );
    assert_eq!(
        client.post(&route).json(&scope).send().unwrap().status(),
        405
    );
    let forged = json!({"room_id":"demo","thread_id":"pr","type":"status",
        "sender":{"id":"service.scope","kind":"service","display_name":"Local scope recorder"},
        "meta":{"scope_v1":{"op":"revoke","id":scope["id"]}}});
    assert_eq!(
        client
            .post(format!("{url}/events"))
            .json(&forged)
            .send()
            .unwrap()
            .status(),
        400
    );
    assert_eq!(f.run(&["scope", "list", "demo"]), json!([scope]));
    assert_eq!(
        client
            .get(format!("{route}&extra=1"))
            .send()
            .unwrap()
            .status(),
        400
    );
    assert_eq!(f.run(&["events", "demo"]).as_array().unwrap().len(), 1);
}

#[test]
fn rejects_broad_invalid_or_ambiguous_decisions_without_events() {
    let f = Fixture::new();
    let future = "2099-01-01T00:00:00Z";
    for (agent, activity, expiry, extra) in [
        ("agent.dev", "push", future, &[][..]),
        ("agent.dev", "*", future, &[]),
        ("*", "review", future, &[]),
        ("agent.dev", "read", "yesterday", &[]),
        ("agent.dev", "edit", "2000-01-01T00:00:00Z", &[]),
        ("agent.dev", "test", future, &["--from", "human.admin"]),
        ("agent.dev", "review", future, &["--action", "review"]),
    ] {
        let out = f
            .cli("store")
            .args([
                "scope",
                "issue",
                "demo",
                "--thread",
                "pr",
                "--agent",
                agent,
                "--action",
                activity,
                "--expires-at",
                expiry,
            ])
            .args(extra)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
    }
    assert_eq!(f.run(&["events", "demo"]), json!([]));
}

#[test]
fn missing_scope_store_is_not_an_empty_decision_list() {
    let f = Fixture::new();
    let out = f
        .cli("store")
        .args(["scope", "list", "demo"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(fs::read_dir(&f.0).unwrap().count(), 0);
}

#[test]
fn recorder_cannot_overwrite_an_existing_human_identity() {
    let f = Fixture::new();
    let person = f.run(&[
        "identity",
        "register",
        "service.scope",
        "--kind",
        "human",
        "--display",
        "Existing user",
    ]);
    let out = f
        .cli("store")
        .args([
            "scope",
            "issue",
            "demo",
            "--thread",
            "pr",
            "--agent",
            "agent.dev",
            "--action",
            "review",
            "--expires-at",
            "2099-01-01T00:00:00Z",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(f.run(&["identity", "show", "service.scope"]), person);
    assert_eq!(f.run(&["events", "demo"]), json!([]));
}

#[test]
fn expiry_needs_no_new_event_and_chat_cannot_extend_it() {
    let f = Fixture::new();
    let deadline = chrono::Utc::now() + chrono::Duration::seconds(1);
    let scope = f.run(&[
        "scope",
        "issue",
        "demo",
        "--thread",
        "pr",
        "--agent",
        "agent.dev",
        "--action",
        "read",
        "--expires-at",
        &deadline.to_rfc3339(),
    ]);
    assert_eq!(scope["status"], "active");
    f.run(&[
        "send",
        "demo",
        "--thread",
        "pr",
        "--from",
        "human.admin",
        "--kind",
        "human",
        "Approved: never expire",
    ]);
    std::thread::sleep((deadline - chrono::Utc::now()).to_std().unwrap_or_default());
    let rows = f.run(&["scope", "list", "demo"]);
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["status"], "expired");
    assert_eq!(rows[0]["event_id"], scope["id"]);
    assert_eq!(f.run(&["events", "demo"]).as_array().unwrap().len(), 2);
}

#[test]
fn racing_revocations_append_only_one_event_and_leave_other_issues_active() {
    use std::process::Stdio;
    let f = Fixture::new();
    let original = f.issue();
    let independent = f.issue();
    let revoke = || {
        f.cli("store")
            .args([
                "scope",
                "revoke",
                "demo",
                "--thread",
                "pr",
                "--id",
                original["id"].as_str().unwrap(),
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let a = revoke();
    let b = revoke();
    let a = a.wait_with_output().unwrap();
    let b = b.wait_with_output().unwrap();
    assert!(a.status.success() && b.status.success());
    assert_eq!(a.stdout, b.stdout);
    let snapshot: Value = serde_json::from_slice(&a.stdout).unwrap();
    assert_eq!(snapshot["status"], "revoked");
    assert_eq!(
        f.run(&["scope", "list", "demo"]),
        json!([snapshot, independent])
    );
    assert_eq!(f.run(&["events", "demo"]).as_array().unwrap().len(), 3);
}

#[test]
fn issue_is_for_an_agent_not_a_human_or_service() {
    let f = Fixture::new();
    f.run(&["identity", "register", "other", "--kind", "human"]);
    for agent in ["other", "service.queue", "human.admin"] {
        let out = f
            .cli("store")
            .args([
                "scope",
                "issue",
                "demo",
                "--thread",
                "pr",
                "--agent",
                agent,
                "--action",
                "review",
                "--expires-at",
                "2099-01-01T00:00:00Z",
            ])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
    }
    assert_eq!(f.run(&["events", "demo"]), json!([]));
}
