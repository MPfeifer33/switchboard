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
        cmd.current_dir(&self.0)
            .env("SWITCHBOARD_IDENTITY", "agent.b")
            .env_remove("SWITCHBOARD_DISPLAY")
            .args(["--transport", "store"])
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

#[test]
fn server_delivers_a_store_write_to_a_waiting_agent() {
    use std::net::TcpListener;
    struct Server(Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let s = Sandbox::new("http");
    s.send("old");
    let address = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let url = format!("http://{address}");
    let mut server = Server(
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
