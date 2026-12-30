use serde_json::{json, Value};
use std::{fs, process::Command};

#[test]
fn brief_keeps_latest_evidence_in_scope_and_marks_truncation() {
    let temp = std::env::temp_dir().join(format!("switchboard-brief-{}", std::process::id()));
    fs::create_dir(&temp).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_switchboard"))
            .current_dir(&temp)
            .args(["--transport", "store"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let send = |room: &str, thread: &str, kind: &str, target: &str, text: &str| {
        run(&[
            "send", room, "--thread", thread, "--type", kind, "--from", "agent.a", "--to", target,
            text,
        ])
    };
    send("demo", "pr", "finding", "agent.b", "earlier");
    let last = send("demo", "pr", "handoff", "agent.b", &"🦀".repeat(400));
    send("demo", "other", "finding", "agent.b", "other thread");
    send("other", "pr", "finding", "agent.b", "other room");
    send("demo", "pr", "finding", "agent.c", "other target");
    send("demo", "pr", "chat", "agent.b", "chatter");
    let brief = run(&[
        "brief", "demo", "--thread", "pr", "--for", "agent.b", "--limit", "1",
    ]);
    fs::remove_dir_all(temp).unwrap();
    assert_eq!(brief["evidence"][0]["event_id"], last["id"]);
    assert!(
        brief["evidence"][0]["text"]
            .as_str()
            .unwrap()
            .chars()
            .count()
            <= 240
    );
    assert_eq!(brief["omitted"], json!({"tasks":0,"scopes":0,"evidence":1}));
    assert_eq!(brief["evidence"].as_array().unwrap().len(), 1);
    assert!(!brief.to_string().contains("other"));
}

#[test]
fn operator_snapshot_and_brief_agree_on_managed_records() {
    use std::{
        net::TcpListener,
        process::Child,
        thread,
        time::{Duration, Instant},
    };
    struct Fixture(Child, std::path::PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            let _ = fs::remove_dir_all(&self.1);
        }
    }
    let dir = std::env::temp_dir().join(format!(
        "switchboard-board-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    fs::create_dir(&dir).unwrap();
    let cli = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_switchboard"));
        cmd.current_dir(&dir)
            .env("NO_PROXY", "*")
            .env("no_proxy", "*");
        cmd
    };
    let addr = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let mut fixture = Fixture(
        cli()
            .args(["serve", "--bind", &addr.to_string()])
            .spawn()
            .unwrap(),
        dir.clone(),
    );
    let http = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let base = format!("http://{addr}");
    let until = Instant::now() + Duration::from_secs(5);
    while http.get(format!("{base}/health")).send().is_err() {
        assert!(Instant::now() < until && fixture.0.try_wait().unwrap().is_none());
        thread::sleep(Duration::from_millis(20));
    }
    let run = |mode: &str, args: &[&str]| {
        let out = cli()
            .args(["--transport", mode, "--server", &base])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    run(
        "store",
        &[
            "task", "assign", "demo", "verify", "--owner", "agent.b", "--from", "agent.a",
            "--thread", "pr", "--title", "Check",
        ],
    );
    let expiry = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    run(
        "store",
        &[
            "scope",
            "issue",
            "demo",
            "--thread",
            "pr",
            "--agent",
            "agent.b",
            "--action",
            "review",
            "--expires-at",
            &expiry,
        ],
    );
    run(
        "store",
        &[
            "send",
            "demo",
            "--thread",
            "pr",
            "--type",
            "approval_request",
            "--from",
            "agent.b",
            "Review release",
        ],
    );
    let get = |path: &str| http.get(format!("{base}{path}")).send().unwrap();
    let board: Value = get("/board?room_id=demo")
        .error_for_status()
        .unwrap()
        .json()
        .unwrap();
    let args = ["brief", "demo", "--thread", "pr"];
    let brief = run("store", &args);
    assert_eq!(brief, run("server", &args));
    assert_eq!(board["tasks"][0]["id"], "verify");
    assert_eq!(board["tasks"][0]["event_id"], brief["tasks"][0]["event_id"]);
    assert_eq!(board["scopes"], brief["scopes"]);
    assert_eq!(brief["scopes"][0]["status"], "active");
    assert_eq!(
        board["requests"][0]["event_id"],
        brief["evidence"][0]["event_id"]
    );
    assert_eq!(
        get("/brief?room_id=demo&thread_id=pr&limit=0").status(),
        400
    );
    assert_eq!(get("/board?room_id=").status(), 400);
    assert_eq!(get("/board?room_id=demo&thread_id=pr").status(), 400);
    let other: Value = get("/board?room_id=other").json().unwrap();
    for field in ["requests", "tasks", "scopes"] {
        assert_eq!(other[field], json!([]));
    }
    run(
        "server",
        &[
            "task",
            "assign",
            "demo",
            "report",
            "--owner",
            "agent.c",
            "--from",
            "agent.a",
            "--thread",
            "pr",
            "--title",
            "Write up",
            "--depends-on",
            "verify",
        ],
    );
    let filtered = [
        "brief", "demo", "--thread", "pr", "--for", "agent.c", "--limit", "1",
    ];
    let waiting = run("server", &filtered);
    assert_eq!(waiting["tasks"][0]["waiting_on"], json!(["verify"]));
    assert_eq!(waiting["scopes"], json!([]));
    let mut current = board["tasks"][0].clone();
    for status in ["accepted", "working", "review", "complete"] {
        let mut args = vec![
            "task",
            "update",
            "demo",
            "verify",
            "--thread",
            "pr",
            "--from",
            "agent.b",
            "--expect",
            current["event_id"].as_str().unwrap(),
            "--status",
            status,
        ];
        if status == "complete" {
            args.extend(["--evidence", "All checks passed"]);
        }
        current = run("store", &args);
    }
    let ready = run("store", &filtered);
    assert_eq!(ready, run("server", &filtered));
    assert_eq!(ready["tasks"][0]["waiting_on"], json!([]));
    assert_eq!(ready["tasks"][0]["status"], "assigned");
    assert_eq!(ready["evidence"][0]["type"], "handoff");
}
