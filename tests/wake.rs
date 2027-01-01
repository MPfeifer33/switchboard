use serde_json::Value;
use std::{
    fs,
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

struct Sandbox(PathBuf);

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "switchboard-wake-{name}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn cli(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_switchboard"));
        cmd.args(["--transport", "store"]);
        self.configure(cmd, args)
    }

    fn configure(&self, mut cmd: Command, args: &[&str]) -> Command {
        cmd.current_dir(&self.0)
            .env("SWITCHBOARD_IDENTITY", "agent.b")
            .env_remove("SWITCHBOARD_DISPLAY")
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        let result = finish(self.cli(args).spawn().unwrap());
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        result
    }

    fn send(&self, text: &str) -> Value {
        json(self.run(&[
            "send", "demo", "--from", "agent.a", "--to", "agent.b", "--thread", "pr", text,
        ]))
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn finish(mut child: Child) -> Output {
    let until = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > until {
            let _ = child.kill();
            panic!("timed out: {:?}", child.wait_with_output().unwrap());
        }
        sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

fn json(output: Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn wake_reuses_existing_lock_and_resumes_at_next_event() {
    let s = Sandbox::new("lock-reuse");
    let lock = s.0.join("progress.json.lock");
    fs::write(&lock, "existing lock file").unwrap();
    let first = s.send("first");
    let second = s.send("second");
    let args = [
        "wake",
        "demo",
        "--thread",
        "pr",
        "--once",
        "--cursor",
        "progress.json",
        "--after",
        "0",
        "--attempt-limit",
        "2",
    ];
    assert_eq!(json(s.run(&args)), first);
    assert_eq!(json(s.run(&args)), second);
    assert_eq!(fs::read_to_string(lock).unwrap(), "existing lock file");
}

#[test]
fn live_wake_ignores_old_room_self_and_wrong_targets() {
    let s = Sandbox::new("live");
    s.send("old");
    let args = [
        "wake", "demo", "--thread", "pr", "--once", "--cursor", "progress",
    ];
    let listener = s.cli(&args).spawn().unwrap();
    for _ in 0..200 {
        if s.0.join("progress").exists() {
            break;
        }
        sleep(Duration::from_millis(10));
    }
    assert!(s.0.join("progress").exists());
    assert_eq!(reachability(&s)["status"], "no_match");
    let duplicate = finish(s.cli(&args).spawn().unwrap());
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("lock wake cursor"));
    for args in [
        vec![
            "send",
            "demo",
            "--from",
            "agent.a",
            "--thread",
            "pr",
            "broadcast",
        ],
        vec!["send", "demo", "--to", "agent.b", "--thread", "pr", "self"],
        vec![
            "send", "demo", "--from", "agent.a", "--to", "agent.c", "--thread", "pr", "other",
        ],
        vec![
            "send", "demo", "--from", "agent.a", "--to", "agent.b", "--thread", "other", "other",
        ],
        vec![
            "send", "ops", "--from", "agent.a", "--to", "agent.b", "--thread", "pr", "other",
        ],
        vec![
            "ping",
            "agent.b",
            "--from",
            "agent.a",
            "--room",
            "demo",
            "--thread",
            "pr",
            "--target-kind",
            "human",
            "other",
        ],
    ] {
        s.run(&args);
    }
    let wanted = json(s.run(&[
        "ping", "agent.b", "--from", "agent.a", "--room", "demo", "--thread", "pr", "wake",
    ]));
    assert_eq!(json(finish(listener)), wanted);
    let next = s.send("while stopped");
    assert_eq!(json(s.run(&args)), next);
    let mismatch = finish(
        s.cli(&["wake", "ops", "--cursor", "progress", "--once"])
            .spawn()
            .unwrap(),
    );
    assert!(!mismatch.status.success());
}

#[test]
fn budget_stops_mid_page_and_restart_picks_up_next_event() {
    let s = Sandbox::new("budget");
    let events = [s.send("one"), s.send("two"), s.send("three")];
    let out = s.run(&[
        "wake",
        "--after",
        "0",
        "--cursor",
        "progress",
        "--max-wakes",
        "2",
    ]);
    let got: Vec<Value> = serde_json::Deserializer::from_slice(&out.stdout)
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(got, &events[..2]);
    assert_eq!(
        json(s.run(&["wake", "--cursor", "progress", "--once"])),
        events[2]
    );
}

#[cfg(unix)]
#[test]
fn uncertain_handler_requires_explicit_resolution_by_id() {
    let s = Sandbox::new("pending");
    let event = s.send("literal $(echo hello)\nsecond line");
    let next = s.send("next");
    let id = event["id"].as_str().unwrap();
    let mut wake = s.cli(&["wake", "--once", "--cursor", "state", "--after", "0"]);
    let failed = finish(wake.args(["--","sh","-c",r#"cat > seen; printf '%s %s' "$SWITCHBOARD_IDENTITY" "$SWITCHBOARD_EVENT_ID" > info; exit 1"#]).spawn().unwrap());
    assert!(!failed.status.success());
    assert_eq!(
        fs::read_to_string(s.0.join("info")).unwrap(),
        format!("agent.b {id}")
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(s.0.join("seen")).unwrap()).unwrap(),
        event
    );
    let mut restart = s.cli(&["wake", "--cursor", "state", "--once"]);
    let unresolved = finish(restart.spawn().unwrap());
    assert!(!unresolved.status.success() && unresolved.stdout.is_empty());
    assert!(String::from_utf8_lossy(&unresolved.stderr).contains(id));
    fs::copy(s.0.join("state"), s.0.join("backup")).unwrap();
    assert!(!finish(
        restart
            .args(["--retry-pending", "evt_000000000002"])
            .spawn()
            .unwrap()
    )
    .status
    .success());
    assert_eq!(
        json(s.run(&[
            "wake",
            "--cursor",
            "state",
            "--once",
            "--retry-pending",
            id,
            "--",
            "cat"
        ])),
        event
    );
    assert_eq!(
        json(s.run(&["wake", "--cursor", "backup", "--once", "--skip-pending", id])),
        next
    );
}

struct Running(Child);
impl Running {
    fn wait_success(&mut self) {
        let until = Instant::now() + Duration::from_secs(5);
        while self.0.try_wait().unwrap().is_none() {
            assert!(Instant::now() < until);
            sleep(Duration::from_millis(10));
        }
        assert!(self.0.wait().unwrap().success());
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_server(s: &Sandbox) -> (Running, String, reqwest::blocking::Client) {
    use std::net::TcpListener;
    let address = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let url = format!("http://{address}");
    let mut server = Running(
        Command::new(env!("CARGO_BIN_EXE_switchboard"))
            .current_dir(&s.0)
            .args(["serve", "--bind", &address.to_string()])
            .spawn()
            .unwrap(),
    );
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(1))
        .build()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while client.get(format!("{url}/health")).send().is_err() {
        assert!(server.0.try_wait().unwrap().is_none() && Instant::now() < until);
        sleep(Duration::from_millis(20));
    }
    (server, url, client)
}

fn reachability(s: &Sandbox) -> Value {
    json(s.run(&["reachable", "agent.b", "--room", "demo", "--thread", "pr"]))
}

fn wait_for_status(s: &Sandbox, listener: &mut Running, expected: &str) {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(listener.0.try_wait().unwrap().is_none(), "receiver exited");
        let snapshot = reachability(s);
        if snapshot["status"] == expected {
            return;
        }
        assert!(
            Instant::now() < until,
            "expected {expected}, got {snapshot}"
        );
        sleep(Duration::from_millis(20));
    }
}

#[test]
fn advertised_receiver_withdraws_at_its_attempt_limit() {
    let s = Sandbox::new("advertise");
    s.send("historical");
    let args = [
        "wake",
        "demo",
        "--thread",
        "pr",
        "--cursor",
        "state",
        "--attempt-limit",
        "1",
        "--advertise",
    ];
    let mut listener = Running(s.cli(&args).spawn().unwrap());
    // Let the receiver open the cold database and establish its WAL
    // before demanding a stable snapshot from a second process.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !s.0.join("state").exists() {
        assert!(listener.0.try_wait().unwrap().is_none() && Instant::now() < deadline);
        sleep(Duration::from_millis(10));
    }
    wait_for_status(&s, &mut listener, "ready");
    let first = s.send("wake");
    listener.wait_success();
    let received: Value = serde_json::from_reader(listener.0.stdout.take().unwrap()).unwrap();
    assert_eq!(received, first);
    assert_eq!(reachability(&s)["status"], "no_match");
    let next = s.send("keep for manual pickup");
    assert!(s.run(&args).stdout.is_empty());
    assert_eq!(reachability(&s)["status"], "no_match");
    assert_eq!(
        json(s.run(&[
            "wake",
            "demo",
            "--thread",
            "pr",
            "--cursor",
            "state",
            "--extend-to",
            "2"
        ])),
        next
    );
}

#[test]
fn server_delivers_a_store_write_to_a_waiting_agent() {
    let s = Sandbox::new("http");
    s.send("old");
    let (_server, url, _) = start_server(&s);
    let receiver = Command::new(env!("CARGO_BIN_EXE_switchboard"))
        .current_dir(&s.0)
        .env("NO_PROXY", "127.0.0.1")
        .args([
            "--server", &url, "wake", "--once", "--for", "agent.b", "--cursor", "progress",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    for _ in 0..200 {
        if s.0.join("progress").exists() {
            break;
        }
        sleep(Duration::from_millis(10));
    }
    sleep(Duration::from_millis(70));
    let event = s.send("live from store");
    assert_eq!(json(finish(receiver)), event);
}

#[cfg(unix)]
#[test]
fn http_receiver_is_busy_during_dispatch_and_late_seen_cannot_reopen_it() {
    let s = Sandbox::new("busy");
    let (_server, url, _) = start_server(&s);
    let mut cmd = s.configure(
        Command::new(env!("CARGO_BIN_EXE_switchboard")),
        &[
            "--server",
            &url,
            "wake",
            "demo",
            "--thread",
            "pr",
            "--advertise",
            "--max-wakes",
            "2",
            "--cursor",
            "state",
            "--",
            "sh",
            "-c",
            r#"cat >> queue
        n=0
        while [ ! -e release ]; do
            n=$((n+1))
            [ "$n" -lt 500 ] || exit 1
            sleep 0.02
        done
        echo 'resume warning' >&2"#,
        ],
    );
    cmd.env("NO_PROXY", "*").env("no_proxy", "*");
    let mut listener = Running(cmd.spawn().unwrap());
    wait_for_status(&s, &mut listener, "ready");
    // Send through HTTP so the SSE waiter is signaled immediately.
    let send = || {
        let mut cmd = s.configure(
            Command::new(env!("CARGO_BIN_EXE_switchboard")),
            &[
                "--server", &url, "send", "demo", "--thread", "pr", "--from", "agent.a", "--to",
                "agent.b", "hello",
            ],
        );
        json(finish(
            cmd.env("NO_PROXY", "*")
                .env("no_proxy", "*")
                .spawn()
                .unwrap(),
        ))
    };
    let first = send();
    wait_for_status(&s, &mut listener, "busy");
    fs::write(s.0.join("release"), "").unwrap();
    wait_for_status(&s, &mut listener, "ready");
    let second = send();
    listener.wait_success();
    assert_eq!(reachability(&s)["status"], "no_match");
    let id = first["id"].as_str().unwrap();
    assert_eq!(json(s.run(&["receipts", id]))["seen"], false);
    let checkpoint = fs::read(s.0.join("state")).unwrap();
    s.run(&["seen", id]);
    assert_eq!(json(s.run(&["receipts", id]))["seen"], true);
    assert_eq!(reachability(&s)["status"], "no_match");
    assert_eq!(fs::read(s.0.join("state")).unwrap(), checkpoint);
    let queued: Vec<Value> = fs::read_to_string(s.0.join("queue"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(queued, [first, second]);
}

#[cfg(unix)]
#[test]
fn failed_checkpoint_withdraws_and_keeps_delivery_uncertain() {
    let s = Sandbox::new("checkpoint");
    let event = s.send("one");
    let args = [
        "wake",
        "--advertise",
        "--cursor",
        "state",
        "--after",
        "0",
        "--subscription-limit",
        "1",
    ];
    // Occupy only the next atomic-save path, after the pending save and
    // successful local dispatch. Restart must still require manual review.
    let outcome = finish(
        s.cli(&args)
            .args([
                "--",
                "sh",
                "-c",
                r#"cat > delivered && : > "state.tmp-$PPID""#,
            ])
            .spawn()
            .unwrap(),
    );
    assert!(!outcome.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(s.0.join("delivered")).unwrap()).unwrap(),
        event
    );
    assert_eq!(reachability(&s)["status"], "no_match");
    let restart = finish(s.cli(&args).spawn().unwrap());
    assert!(!restart.status.success() && restart.stdout.is_empty());
    assert!(String::from_utf8_lossy(&restart.stderr).contains("uncertain"));
    assert_eq!(reachability(&s)["status"], "no_match");
}

#[cfg(unix)]
#[test]
fn last_attempt_stays_spent_after_uncertain_dispatch_and_skip() {
    let s = Sandbox::new("last-attempt");
    let first = s.send("one");
    let next = s.send("two");
    let id = first["id"].as_str().unwrap();
    let base = [
        "wake", "demo", "--thread", "pr", "--cursor", "state", "--after", "0", "--once",
    ];
    let failed = finish(
        s.cli(&base)
            .args([
                "--attempt-limit",
                "1",
                "--",
                "sh",
                "-c",
                r#"cat > delivered; "$1" --transport store seen "$SWITCHBOARD_EVENT_ID" > receipt; exit 1"#,
                "test-handler",
                env!("CARGO_BIN_EXE_switchboard"),
            ])
            .spawn()
            .unwrap(),
    );
    assert!(!failed.status.success());
    assert!(
        s.0.join("delivered").exists(),
        "{}",
        String::from_utf8_lossy(&failed.stderr)
    );
    let report = json(s.run(&["receipts", id]));
    assert_eq!(report["seen"], true, "{report}");
    let receipt: Value = serde_json::from_slice(&fs::read(s.0.join("receipt")).unwrap()).unwrap();
    assert_eq!(receipt, report["receipt"]);
    assert_eq!(receipt["target"]["kind"], "room");
    let blocked = finish(s.cli(&base).spawn().unwrap());
    assert!(!blocked.status.success() && String::from_utf8_lossy(&blocked.stderr).contains(id));
    let retry = finish(s.cli(&base).args(["--retry-pending", id]).spawn().unwrap());
    assert!(!retry.status.success() && retry.stdout.is_empty());
    let skip = finish(s.cli(&base).args(["--skip-pending", id]).spawn().unwrap());
    assert!(skip.status.success() && skip.stdout.is_empty());
    assert!(s.run(&base).stdout.is_empty());
    let extended = finish(s.cli(&base).args(["--extend-to", "2"]).spawn().unwrap());
    assert_eq!(json(extended), next);
}

#[test]
fn independent_cursors_keep_their_own_ceiling_across_restarts() {
    let s = Sandbox::new("scope");
    let first = s.send("first");
    let second = s.send("second");
    for path in ["left", "right"] {
        let base = [
            "wake", "demo", "--thread", "pr", "--after", "0", "--cursor", path,
        ];
        let start = finish(s.cli(&base).args(["--attempt-limit", "1"]).spawn().unwrap());
        assert_eq!(json(start), first);
        assert!(s.run(&base).stdout.is_empty());
        for flags in [
            ["--attempt-limit", "1"],
            ["--attempt-limit", "2"],
            ["--extend-to", "1"],
        ] {
            let restart = finish(s.cli(&base).args(flags).spawn().unwrap());
            assert!(restart.stdout.is_empty());
            assert_eq!(restart.status.success(), flags == ["--attempt-limit", "1"]);
        }
        let extended = finish(s.cli(&base).args(["--extend-to", "2"]).spawn().unwrap());
        assert_eq!(json(extended), second);
    }
}

#[test]
fn broad_receivers_require_subscription_scope_for_a_durable_limit() {
    let s = Sandbox::new("subscriptions");
    let first = s.send("first");
    let second = s.send("second");
    for args in [
        vec!["wake", "--cursor", "missing-room", "--thread", "pr"],
        vec!["wake", "demo", "--cursor", "missing-thread"],
        vec!["wake", "demo", "--thread", "pr"],
    ] {
        let out = finish(
            s.cli(&args)
                .args(["--after", "0", "--attempt-limit", "1"])
                .spawn()
                .unwrap(),
        );
        assert!(!out.status.success() && out.stdout.is_empty());
    }
    let live = ["wake", "--cursor", "sub", "--after", "0", "--once"];
    assert_eq!(json(s.run(&live)), first);
    let adopted = finish(
        s.cli(&live)
            .args(["--subscription-limit", "1"])
            .spawn()
            .unwrap(),
    );
    assert_eq!(json(adopted), second);
    s.send("still waiting");
    assert!(s.run(&live).stdout.is_empty());
}

#[cfg(unix)]
#[test]
fn retry_reserves_a_fresh_attempt_without_double_charging_restart() {
    let s = Sandbox::new("retry-slot");
    let first = s.send("first");
    let second = s.send("next");
    let base = ["wake", "--cursor", "progress", "--after", "0"];
    let failed = finish(
        s.cli(&base)
            .args([
                "--subscription-limit",
                "2",
                "--",
                "sh",
                "-c",
                "cat >/dev/null; exit 2",
            ])
            .spawn()
            .unwrap(),
    );
    assert!(!failed.status.success());
    let retry = finish(
        s.cli(&base)
            .args(["--retry-pending", first["id"].as_str().unwrap()])
            .spawn()
            .unwrap(),
    );
    assert_eq!(json(retry), first);
    assert!(s.run(&base).stdout.is_empty());
    let more = finish(s.cli(&base).args(["--extend-to", "3"]).spawn().unwrap());
    assert_eq!(json(more), second);
}

#[test]
fn only_target_can_report_seen_and_receipts_never_wake() {
    let s = Sandbox::new("seen");
    let original = s.send("please read");
    let id = original["id"].as_str().unwrap();
    let read = || json(s.run(&["receipts", id]));
    assert_eq!(read()["seen"], false);
    let room_post = json(s.run(&["send", "demo", "room"]));
    for args in [
        vec!["seen", id, "--from", "agent.c"],
        vec!["seen", room_post["id"].as_str().unwrap()],
        vec!["seen", "evt_000000999999"],
        vec!["seen", "1"],
    ] {
        assert!(!finish(s.cli(&args).spawn().unwrap()).status.success());
    }
    assert_eq!(read()["seen"], false);
    let receipt = json(s.run(&["seen", id]));
    assert_eq!(receipt["meta"]["seen_event_id"], id);
    assert_eq!(receipt["thread_id"], "pr");
    assert_eq!(receipt["sender"]["id"], "agent.b");
    assert_eq!(receipt["type"], "status");
    assert_eq!(
        receipt["target"],
        serde_json::json!({"kind":"room","id":"demo"})
    );
    assert_eq!(json(s.run(&["seen", id])), receipt);
    assert_eq!(read()["receipt"], receipt);
    assert!(!finish(
        s.cli(&["seen", receipt["id"].as_str().unwrap()])
            .spawn()
            .unwrap()
    )
    .status
    .success());
    let reply = json(s.run(&[
        "send",
        "demo",
        "--to",
        "agent.a",
        "--thread",
        "pr",
        "real reply",
    ]));
    let inbox = json(s.run(&[
        "wake", "demo", "--thread", "pr", "--for", "agent.a", "--after", "0", "--once",
    ]));
    assert_eq!(inbox, reply);
    assert_eq!(
        json(s.run(&["events", "demo"])).as_array().unwrap().len(),
        4
    );
}

#[test]
fn seen_is_idempotent_across_racing_transports() {
    let s = Sandbox::new("receipts-http");
    let source = s.send("check");
    let id = source["id"].as_str().unwrap();
    let (_server, url, client) = start_server(&s);
    let http = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_switchboard"));
        cmd.env("NO_PROXY", "127.0.0.1").args(["--server", &url]);
        s.configure(cmd, args)
    };
    let read = || json(finish(http(&["receipts", id]).spawn().unwrap()));
    assert_eq!(read()["seen"], false);
    let bad = client
        .post(format!("{url}/events"))
        .json(&serde_json::json!({
            "room_id":"demo","thread_id":"pr","type":"status",
            "target":{"kind":"agent","id":"agent.a"},"meta":{"seen_event_id":id}
        }))
        .send()
        .unwrap();
    assert_eq!(bad.status(), 400);
    assert!(
        !finish(http(&["seen", id, "--from", "agent.a"]).spawn().unwrap())
            .status
            .success()
    );
    let writers: Vec<_> = (0..8)
        .map(|i| {
            let args = ["seen", id];
            let mut cmd = if i % 2 == 0 {
                http(&args)
            } else {
                s.cli(&args)
            };
            cmd.spawn().unwrap()
        })
        .collect();
    let receipts: Vec<_> = writers
        .into_iter()
        .map(|child| {
            let result = finish(child);
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            json(result)
        })
        .collect();
    assert!(receipts.iter().all(|r| r == &receipts[0]));
    assert_eq!(read()["receipt"], receipts[0]);
    assert_eq!(read(), json(s.run(&["receipts", id])));
    assert_eq!(
        json(s.run(&["events", "demo"])).as_array().unwrap().len(),
        2
    );
    let next = s.send("second");
    let args = [
        "wake", "demo", "--thread", "pr", "--cursor", "http", "--after", "0",
    ];
    let first = finish(http(&args).args(["--attempt-limit", "1"]).spawn().unwrap());
    assert_eq!(json(first), source);
    let blocked = finish(http(&args).spawn().unwrap());
    assert!(blocked.status.success() && blocked.stdout.is_empty());
    assert_eq!(
        json(finish(
            http(&args).args(["--extend-to", "2"]).spawn().unwrap()
        )),
        next
    );
}

#[test]
fn seen_cannot_reclassify_a_registered_human() {
    let s = Sandbox::new("human");
    let person = json(s.run(&[
        "identity",
        "register",
        "human.desk",
        "--kind",
        "human",
        "--display",
        "Desk",
    ]));
    let event = json(s.run(&["send", "demo", "--to", "human.desk", "message"]));
    let id = event["id"].as_str().unwrap();
    let result = finish(
        s.cli(&["seen", id, "--from", "human.desk"])
            .spawn()
            .unwrap(),
    );
    assert!(
        !result.status.success(),
        "receipt allowed a human identity to be reclassified"
    );
    assert_eq!(json(s.run(&["whoami", "--from", "human.desk"])), person);
    assert_eq!(json(s.run(&["receipts", id]))["seen"], false);
}

// Simulate events written by an older server that did not reserve the receipt field.
#[test]
fn historical_receipts_are_scoped_and_never_wake() {
    let s = Sandbox::new("legacy");
    let original = s.send("first");
    let id = original["id"].as_str().unwrap();
    let replay = |from: &str, thread: &str, target: &str, room: &str| {
        let db = rusqlite::Connection::open(s.0.join(".switchboard/switchboard.sqlite")).unwrap();
        db.execute("INSERT INTO events (room_id,thread_id,event_type,sender_id,sender_kind,sender_display_name,target_kind,target_id,created_at,body_json,meta_json)
          VALUES (?1,?2,'status',?3,'agent','B',?4,?5,'2026-12-29T00:00:00Z','{}',?6)",
          rusqlite::params![room,thread,from,target,if target=="room" {room} else {"agent.a"},serde_json::json!({"seen_event_id":id}).to_string()]).unwrap();
        db.last_insert_rowid()
    };
    replay("agent.b", "wrong", "room", "demo");
    replay("agent.b", "pr", "room", "ops");
    replay("agent.c", "pr", "room", "demo");
    replay("agent.b", "pr", "agent", "demo");
    assert_eq!(json(s.run(&["receipts", id]))["seen"], false);
    let earliest = replay("agent.b", "pr", "room", "demo");
    replay("agent.b", "pr", "room", "demo");
    assert_eq!(json(s.run(&["receipts", id]))["receipt"]["seq"], earliest);
    let real = json(s.run(&[
        "send",
        "demo",
        "--thread",
        "pr",
        "--to",
        "agent.a",
        "actual reply",
    ]));
    let delivered = json(s.run(&[
        "wake",
        "demo",
        "--thread",
        "pr",
        "--for",
        "agent.a",
        "--cursor",
        "only-one",
        "--attempt-limit",
        "1",
        "--after",
        "0",
    ]));
    assert_eq!(delivered, real);
}

#[test]
fn upgrading_a_legacy_cursor_blocks_readers_that_ignore_budgets() {
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct LegacyCheckpoint {
        scope: Value,
        seq: i64,
        pending: Option<i64>,
    }
    let s = Sandbox::new("cursor-upgrade");
    let first = s.send("old");
    let second = s.send("new");
    let base = ["wake", "--after", "0", "--cursor", "state", "--once"];
    let legacy_reads = || {
        serde_json::from_slice::<LegacyCheckpoint>(&fs::read(s.0.join("state")).unwrap()).is_ok()
    };
    assert_eq!(json(s.run(&base)), first);
    assert!(legacy_reads());
    let capped = finish(
        s.cli(&base)
            .args(["--subscription-limit", "1"])
            .spawn()
            .unwrap(),
    );
    assert_eq!(json(capped), second);
    assert!(
        !legacy_reads(),
        "older listeners would silently drop the limit"
    );
    s.send("must wait");
    assert!(s.run(&base).stdout.is_empty());
}

#[test]
fn accepted_by_client_is_distinct_from_seen_and_late_reports_do_not_regress() {
    let s = Sandbox::new("delivery");
    let event = s.send("ack");
    let id = event["id"].as_str().unwrap();
    let read = || json(s.run(&["receipts", id]));
    assert_eq!(read()["state"], "queued");
    let (_server, url, client) = start_server(&s);
    let post = |from| {
        client
            .post(format!("{url}/events/{id}/delivered"))
            .json(&serde_json::json!({"from":from}))
            .send()
            .unwrap()
    };
    assert!(!post("agent.a").status().is_success());
    let delivery: Value = post("agent.b").error_for_status().unwrap().json().unwrap();
    assert_eq!(delivery, json(s.run(&["delivered", id])));
    assert_eq!(delivery["target"]["kind"], "room");
    assert_eq!(read()["state"], "delivered");
    assert_eq!(read()["seen"], false);
    s.run(&["seen", id]);
    assert_eq!(read()["state"], "seen");
    assert_eq!(read()["delivery"], delivery);
    let late = s.send("late");
    let id = late["id"].as_str().unwrap();
    s.run(&["seen", id]);
    assert_eq!(json(s.run(&["receipts", id]))["delivered"], false);
    s.run(&["delivered", id]);
    assert_eq!(json(s.run(&["receipts", id]))["state"], "seen");
    let bad = client
        .post(format!("{url}/events"))
        .json(&serde_json::json!({
            "room_id":"demo","meta":{"delivered_event_id":id}
        }))
        .send()
        .unwrap();
    assert_eq!(bad.status(), 400);
}

#[cfg(unix)]
#[test]
fn delivery_reporting_requires_explicit_client_success_and_never_reports_seen() {
    let s = Sandbox::new("client-delivery");
    let event = s.send("handoff");
    let id = event["id"].as_str().unwrap();
    let read = || json(s.run(&["receipts", id]));
    let (_hub, url, _) = start_server(&s);
    let run = |handler: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_switchboard"));
        cmd.env("NO_PROXY", "*").args(["--server", &url]);
        let mut cmd = s.configure(
            cmd,
            &[
                "wake",
                "demo",
                "--once",
                "--after",
                "0",
                "--report-delivered",
            ],
        );
        finish(cmd.args(handler).spawn().unwrap())
    };
    assert!(!run(&[]).status.success());
    assert!(!run(&["--", "sh", "-c", "cat >/dev/null; exit 1"])
        .status
        .success());
    assert_eq!(read()["state"], "queued");
    let ok = run(&["--", "cat"]);
    assert!(ok.status.success(), "{ok:?}");
    assert_eq!(json(ok), event);
    assert_eq!(read()["state"], "delivered");
    assert_eq!(read()["seen"], false);
}
