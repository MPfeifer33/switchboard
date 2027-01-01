use serde_json::Value;
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "switchboard-tasks-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn cli(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_switchboard"));
        cmd.current_dir(&self.0)
            .args(["--transport", "store", "--db", "test.sqlite"]);
        cmd
    }
    fn run(&self, args: &[&str]) -> Value {
        parse(self.cli().args(args).output().unwrap())
    }
    fn assign(&self, id: &str, deps: &[&str]) -> Value {
        let mut cmd = self.cli();
        cmd.args([
            "task",
            "assign",
            "demo",
            id,
            "--thread",
            "pr",
            "--from",
            "agent.lead",
            "--owner",
            "agent.dev",
            "--title",
            "Build",
        ]);
        for dep in deps {
            cmd.args(["--depends-on", dep]);
        }
        parse(cmd.output().unwrap())
    }
}
fn parse(out: Output) -> Value {
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn assignment_is_a_room_event_and_lists_the_current_revision() {
    let f = Fixture::new();
    let task = f.assign("build", &[]);
    assert_eq!(task["status"], "assigned");
    assert_eq!(task["owner"], "agent.dev");
    assert_eq!(task["id"], "build");
    assert_eq!(
        f.run(&["task", "list", "demo", "--thread", "pr"]),
        serde_json::json!([task])
    );
    let events = f.run(&["events", "demo"]);
    assert_eq!(events.as_array().unwrap().len(), 1);
    assert_eq!(events[0]["id"], task["event_id"]);
    assert_eq!(events[0]["target"]["kind"], "room");
}

fn string<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap()
}
fn update_args<'a>(t: &'a Value, status: &'a str, from: &'a str) -> Vec<&'a str> {
    vec![
        "task",
        "update",
        string(t, "room_id"),
        string(t, "id"),
        "--thread",
        string(t, "thread_id"),
        "--from",
        from,
        "--expect",
        string(t, "event_id"),
        "--status",
        status,
    ]
}
impl Fixture {
    fn update(&self, t: &Value, status: &str, opts: &[&str]) -> Value {
        parse(
            self.cli()
                .args(update_args(t, status, string(t, "owner")))
                .args(opts)
                .output()
                .unwrap(),
        )
    }
    fn reject(&self, t: &Value, status: &str, from: &str, opts: &[&str]) {
        let out = self
            .cli()
            .args(update_args(t, status, from))
            .args(opts)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
    }
}

#[test]
fn only_the_owner_advances_a_fresh_revision_and_completion_requires_evidence() {
    let f = Fixture::new();
    let owner = "agent.dev";
    let first = f.assign("build", &[]);
    f.reject(&first, "accepted", "agent.lead", &[]);
    f.reject(&first, "working", owner, &[]);
    let accepted = f.update(&first, "accepted", &[]);
    f.reject(&first, "working", owner, &[]);
    f.reject(&accepted, "blocked", owner, &["--note", " "]);
    let blocked = f.update(&accepted, "blocked", &["--note", "waiting on fixture"]);
    assert_eq!(blocked["note"], "waiting on fixture");
    let working = f.update(&blocked, "working", &[]);
    assert_eq!(working["note"], Value::Null);
    f.reject(&working, "complete", owner, &["--evidence", "premature"]);
    let review = f.update(&working, "review", &[]);
    f.reject(&review, "complete", owner, &[]);
    f.reject(&review, "complete", owner, &["--evidence", "  "]);
    let finished = f.update(&review, "complete", &["--evidence", "suite passed"]);
    assert_eq!(finished["evidence"], "suite passed");
    assert_eq!(finished["status"], "complete");
    f.reject(&finished, "working", owner, &[]);
    assert_eq!(
        f.run(&["task", "list", "demo"]),
        serde_json::json!([finished])
    );
    assert_eq!(f.run(&["events", "demo"]).as_array().unwrap().len(), 6);
}

impl Fixture {
    fn reviewed(&self, id: &str) -> Value {
        let mut task = self.assign(id, &[]);
        for status in ["accepted", "working", "review"] {
            task = self.update(&task, status, &[]);
        }
        task
    }
    fn handoffs(&self) -> Vec<Value> {
        self.run(&["events", "demo"])
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["target"]["kind"] == "agent")
            .cloned()
            .collect()
    }
}

#[test]
fn final_dependency_emits_one_direct_handoff_without_starting_the_task() {
    let f = Fixture::new();
    let a = f.reviewed("a");
    let b = f.reviewed("b");
    let dependent = f.assign("ship", &["a", "b"]);
    let accepted = f.update(&dependent, "accepted", &[]);
    f.update(&a, "complete", &["--evidence", "passed"]);
    assert!(f.handoffs().is_empty());
    f.reject(&accepted, "working", "agent.dev", &[]);
    let done = f.update(&b, "complete", &["--evidence", "passed"]);
    f.reject(&b, "complete", "agent.dev", &["--evidence", "retry"]);
    let direct = f.handoffs();
    assert_eq!(direct.len(), 1);
    let h = &direct[0];
    assert_eq!(h["type"], "handoff");
    assert_eq!(h["sender"]["id"], "system.switchboard");
    assert_eq!(h["target"]["id"], "agent.dev");
    assert_eq!(h["thread_id"], "pr");
    assert_eq!(h["meta"]["task_v1"]["id"], "ship");
    assert_eq!(
        h["meta"]["task_v1"]["completion_event_id"],
        done["event_id"]
    );
    assert!(f
        .run(&["task", "list", "demo"])
        .as_array()
        .unwrap()
        .contains(&accepted));
    assert_eq!(f.update(&accepted, "working", &[])["status"], "working");
    f.assign("late", &["a", "b"]);
    assert_eq!(f.handoffs().len(), 1);
}

struct Server {
    child: std::process::Child,
    base: String,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Server {
    fn start(f: &Fixture) -> Self {
        let address = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let child = f
            .cli()
            .args(["serve", "--bind", &address.to_string()])
            .spawn()
            .unwrap();
        let mut server = Server {
            child,
            base: format!("http://{address}"),
        };
        let client = Self::client();
        for _ in 0..150 {
            assert!(server.child.try_wait().unwrap().is_none());
            if let Ok(resp) = client.get(format!("{}/health", server.base)).send() {
                assert_eq!(resp.json::<Value>().unwrap()["db_path"], "test.sqlite");
                return server;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("disposable server did not start")
    }
    fn client() -> reqwest::blocking::Client {
        reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(3))
            .build()
            .unwrap()
    }
    fn cli(&self, f: &Fixture) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_switchboard"));
        cmd.current_dir(&f.0)
            .env("NO_PROXY", "*")
            .env("no_proxy", "*")
            .args([
                "--transport",
                "server",
                "--server",
                &self.base,
                "--db",
                "never.sqlite",
            ]);
        cmd
    }
}

#[test]
fn http_and_store_share_snapshots_and_reject_stale_or_forged_writes() {
    let f = Fixture::new();
    let server = Server::start(&f);
    let first = parse(
        server
            .cli(&f)
            .args([
                "task",
                "assign",
                "demo",
                "build",
                "--thread",
                "pr",
                "--owner",
                "agent.dev",
                "--from",
                "agent.lead",
                "--title",
                "Build",
            ])
            .output()
            .unwrap(),
    );
    let next = f.update(&first, "accepted", &[]);
    let work = parse(
        server
            .cli(&f)
            .args(update_args(&next, "working", "agent.dev"))
            .output()
            .unwrap(),
    );
    let list = ["task", "list", "demo", "--thread", "pr"];
    let view = f.run(&list);
    assert_eq!(view, serde_json::json!([work]));
    assert_eq!(parse(server.cli(&f).args(list).output().unwrap()), view);
    let client = Server::client();
    let url = format!("{}/tasks", server.base);
    let stale = serde_json::json!({"room_id":"demo","id":"build","thread_id":"pr","from":"agent.dev","status":"review","expect":next["event_id"]});
    let reply = client
        .post(format!("{url}/update"))
        .json(&stale)
        .send()
        .unwrap();
    assert_eq!(reply.status(), 409);
    let mut forged = stale;
    forged["expect"] = work["event_id"].clone();
    forged["owner"] = "agent.other".into();
    assert!(client
        .post(format!("{url}/update"))
        .json(&forged)
        .send()
        .unwrap()
        .status()
        .is_client_error());
    let raw = serde_json::json!({"room_id":"demo","thread_id":"pr","type":"task","meta":{"task_v1":next}});
    assert!(client
        .post(format!("{}/events", server.base))
        .json(&raw)
        .send()
        .unwrap()
        .status()
        .is_client_error());
    assert_eq!(f.run(&list), view);
    assert!(!f.0.join("never.sqlite").exists());
}

// Two final prerequisites and a duplicate completion compete across both
// transports. Either prerequisite may win the last slot.
#[test]
fn concurrent_completions_emit_one_handoff_per_dependent_owner() {
    let f = Fixture::new();
    let server = Server::start(&f);
    let a = f.reviewed("a");
    let b = f.reviewed("b");
    f.assign("ship", &["a", "b"]);
    f.run(&[
        "task",
        "assign",
        "demo",
        "sign",
        "--thread",
        "pr",
        "--from",
        "agent.lead",
        "--owner",
        "agent.release",
        "--title",
        "Sign",
        "--depends-on",
        "a",
        "--depends-on",
        "b",
    ]);
    let barrier = std::sync::Barrier::new(3);
    let finish = |mut cmd: Command, t: &Value| {
        cmd.args(update_args(t, "complete", "agent.dev"))
            .args(["--evidence", "test report"]);
        barrier.wait();
        cmd.output().unwrap()
    };
    let (first, second, last) = std::thread::scope(|s| {
        let x = s.spawn(|| finish(server.cli(&f), &a));
        let y = s.spawn(|| finish(f.cli(), &a));
        let z = finish(f.cli(), &b);
        (x.join().unwrap(), y.join().unwrap(), z)
    });
    let (ok, conflict) = if first.status.success() {
        (first, second)
    } else {
        (second, first)
    };
    let completions = [parse(ok), parse(last)];
    assert!(!conflict.status.success());
    assert!(
        String::from_utf8_lossy(&conflict.stderr).contains("stale task revision"),
        "{conflict:?}"
    );
    let direct = f.handoffs();
    assert_eq!(direct.len(), 2);
    let mut owners: Vec<_> = direct
        .iter()
        .map(|event| string(&event["target"], "id"))
        .collect();
    owners.sort();
    assert_eq!(owners, ["agent.dev", "agent.release"]);
    let final_id = completions
        .iter()
        .map(|task| string(task, "event_id"))
        .max()
        .unwrap();
    for event in direct {
        assert_eq!(event["meta"]["task_v1"]["completion_event_id"], final_id);
    }
}

#[test]
fn failed_handoff_rolls_back_completion_and_all_prior_notifications() {
    let f = Fixture::new();
    let a = f.reviewed("a");
    f.assign("first", &["a"]);
    f.assign("second", &["a"]);
    let db = rusqlite::Connection::open(f.0.join("test.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse_second BEFORE INSERT ON events
        WHEN NEW.event_type='handoff' AND json_extract(NEW.meta_json,'$.task_v1.id')='second'
        BEGIN SELECT RAISE(ABORT,'fixture refused handoff'); END;",
    )
    .unwrap();
    let before = f.run(&["events", "demo"]);
    f.reject(&a, "complete", "agent.dev", &["--evidence", "passed"]);
    assert_eq!(f.run(&["events", "demo"]), before);
    db.execute_batch("DROP TRIGGER refuse_second;").unwrap();
    f.update(&a, "complete", &["--evidence", "passed"]);
    assert_eq!(f.handoffs().len(), 2);
}

#[test]
fn assignment_requires_an_agent_and_unique_older_prerequisites_in_the_same_thread() {
    let f = Fixture::new();
    let assignment =
        |room: &str, thread: &str, id: &str, owner: &str, title: &str, deps: &[&str]| {
            let mut cmd = f.cli();
            cmd.args([
                "task",
                "assign",
                room,
                id,
                "--thread",
                thread,
                "--from",
                "human.operator",
                "--owner",
                owner,
                "--title",
                title,
            ]);
            for dep in deps {
                cmd.args(["--depends-on", dep]);
            }
            cmd.output().unwrap()
        };
    let owner = "agent.dev";
    parse(assignment("demo", "other", "base", owner, "title", &[]));
    parse(assignment("other", "pr", "base", owner, "title", &[]));
    f.run(&[
        "send",
        "demo",
        "--thread",
        "pr",
        "--type",
        "task",
        "--from",
        "agent.dev",
        "base",
    ]);
    assert!(f
        .run(&["task", "list", "demo", "--thread", "pr"])
        .as_array()
        .unwrap()
        .is_empty());
    for out in [
        assignment("demo", "pr", "build", owner, "title", &["base"]),
        assignment("demo", "pr", "build", owner, "title", &["build"]),
        assignment("demo", "pr", "build", owner, "title", &["future"]),
        assignment("demo", "pr", "bad id", owner, "title", &[]),
        assignment("demo", "pr", "build", owner, "  ", &[]),
        assignment("demo", "pr", "build", "human.operator", "title", &[]),
        assignment("demo", "pr", "build", "system.switchboard", "title", &[]),
    ] {
        assert!(!out.status.success(), "{out:?}");
    }
    let base = parse(assignment("demo", "pr", "base", owner, "title", &[]));
    assert!(!assignment("demo", "pr", "base", owner, "duplicate", &[])
        .status
        .success());
    assert!(
        !assignment("demo", "pr", "build", owner, "title", &["base", "base"])
            .status
            .success()
    );
    assert_eq!(
        f.run(&["task", "list", "demo"]).as_array().unwrap().len(),
        2
    );
    assert_eq!(
        f.run(&["task", "list", "demo", "--thread", "pr"]),
        serde_json::json!([base])
    );
}

// An older writer could have supplied metadata before task_v1 was reserved.
// A malformed completion must never unlock its dependents.
#[test]
fn inconsistent_legacy_snapshot_cannot_unlock_a_task() {
    let f = Fixture::new();
    f.assign("base", &[]);
    let child = f.assign("child", &["base"]);
    let accepted = f.update(&child, "accepted", &[]);
    let db = rusqlite::Connection::open(f.0.join("test.sqlite")).unwrap();
    db.execute_batch(
        "UPDATE events SET meta_json=json_set(meta_json,'$.task_v1.status','complete')
        WHERE json_extract(meta_json,'$.task_v1.id')='base';",
    )
    .unwrap();
    f.reject(&accepted, "working", "agent.dev", &[]);
    assert!(f.handoffs().is_empty());
}

#[test]
fn task_lifecycle_tracks_handoff_receipts_progress_and_independent_verification() {
    let f = Fixture::new();
    let server = Server::start(&f);
    let view = || {
        let args = ["task", "lifecycle", "demo", "--thread", "pr"];
        let rows = f.run(&args);
        assert_eq!(rows, parse(server.cli(&f).args(args).output().unwrap()));
        rows[0].clone()
    };
    let assigned = f.run(&[
        "task",
        "assign",
        "demo",
        "build",
        "--thread",
        "pr",
        "--from",
        "agent.lead",
        "--owner",
        "agent.dev",
        "--title",
        "Build",
        "--notify",
    ]);
    let msg = f.handoffs().pop().unwrap();
    let id = string(&msg, "id");
    assert_eq!(view()["lifecycle"], "queued");
    assert_eq!(view()["notification"]["event_id"], id);
    f.run(&["delivered", id, "--from", "agent.dev"]);
    assert_eq!(view()["lifecycle"], "delivered");
    assert_eq!(view()["status"], "assigned");
    f.run(&["seen", id, "--from", "agent.dev"]);
    assert_eq!(view()["lifecycle"], "seen");
    let mut task = assigned;
    for state in ["accepted", "working", "blocked", "working", "review"] {
        task = f.update(&task, state, &["--note", "fixture"]);
        assert_eq!(view()["lifecycle"], state);
        assert_eq!(view()["notification"]["state"], "seen");
    }
    let verify = |t: &Value, by: &str, evidence: &str| {
        server
            .cli(&f)
            .args([
                "task",
                "verify",
                "demo",
                "build",
                "--thread",
                "pr",
                "--from",
                by,
                "--expect",
                string(t, "event_id"),
                "--evidence",
                evidence,
            ])
            .output()
            .unwrap()
    };
    assert!(!verify(&task, "agent.qa", "premature").status.success());
    let done = f.update(&task, "complete", &["--evidence", "built"]);
    assert_eq!(view()["lifecycle"], "completed");
    for (t, by, evidence) in [
        (&task, "agent.qa", "stale"),
        (&done, "agent.dev", "self"),
        (&done, "agent.qa", " "),
    ] {
        assert!(!verify(t, by, evidence).status.success());
    }
    let verified = parse(verify(&done, "agent.qa", "independent smoke pass"));
    assert_eq!(verified, view());
    assert_eq!(verified["verification"]["by"], "agent.qa");
    assert_eq!(
        verified["verification"]["evidence"],
        "independent smoke pass"
    );
    assert_eq!(verified["evidence"], "built");
    assert_eq!(verified["lifecycle"], "verified");
    assert!(!verify(&done, "agent.qa", "again").status.success());
    assert_eq!(f.handoffs().len(), 1);
    let brief = f.run(&["brief", "demo", "--thread", "pr"]);
    assert_eq!(brief["tasks"][0]["lifecycle"], "verified");
}

#[test]
fn delayed_handoff_receipts_do_not_change_owner_progress() {
    let f = Fixture::new();
    let parent = f.reviewed("main");
    let child = f.run(&[
        "task",
        "assign",
        "demo",
        "child",
        "--thread",
        "pr",
        "--from",
        "agent.lead",
        "--owner",
        "agent.dev",
        "--title",
        "Dependent",
        "--depends-on",
        "main",
        "--notify",
    ]);
    let view = || f.run(&["task", "lifecycle", "demo"])[0].clone();
    assert_eq!(view()["lifecycle"], "assigned");
    assert!(f.handoffs().is_empty());
    let accepted = f.update(&child, "accepted", &[]);
    let completed = f.update(&parent, "complete", &["--evidence", "record"]);
    assert_eq!(f.handoffs().len(), 1);
    assert_eq!(view()["notification"]["state"], "queued");
    let working = f.update(&accepted, "working", &[]);
    let id = view()["notification"]["event_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let seen = f.run(&["seen", &id, "--from", "agent.dev"]);
    let delivered = f.run(&["delivered", &id, "--from", "agent.dev"]);
    let task = view();
    assert_eq!(task["event_id"], working["event_id"]);
    assert_eq!(task["lifecycle"], "working");
    assert_eq!(task["notification"]["state"], "seen");
    assert_eq!(
        task["notification"]["delivery"]["event_id"],
        delivered["id"]
    );
    assert_eq!(task["notification"]["receipt"]["event_id"], seen["id"]);
    f.run(&[
        "task",
        "verify",
        "demo",
        "main",
        "--thread",
        "pr",
        "--from",
        "human.operator",
        "--expect",
        string(&completed, "event_id"),
        "--evidence",
        "checked",
    ]);
    assert_eq!(f.handoffs().len(), 1);
}

#[test]
fn brief_requires_an_explicit_restart_rule_and_marks_incomplete_notes() {
    let f = Fixture::new();
    let t = f.update(&f.assign("export", &[]), "accepted", &[]);
    let note = "Committed through row 344. Scanned through 381.\nRelease HOLD.";
    let working = f.update(&t, "working", &["--note", note]);
    let args = ["brief", "demo", "--thread", "pr", "--for", "agent.dev"];
    let view = f.run(&args);
    assert_eq!(view["tasks"][0]["note_truncated"], true);
    assert_eq!(view["tasks"][0]["note"], note.lines().next().unwrap());
    let guard = view["recovery"].as_str().unwrap();
    for term in ["committed", "explicit replay policy", "UNKNOWN", "hold"] {
        assert!(guard.contains(term));
    }
    let server = Server::start(&f);
    assert_eq!(parse(server.cli(&f).args(args).output().unwrap()), view);
    assert_eq!(f.run(&["task", "lifecycle", "demo"])[0]["note"], note);
    let blocked = f.update(&working, "blocked", &["--note", &"🦀".repeat(161)]);
    assert_eq!(f.run(&args)["tasks"][0]["note_truncated"], true);
    f.update(&blocked, "working", &["--note", "Short note"]);
    assert_eq!(f.run(&args)["tasks"][0]["note_truncated"], false);
}

#[test]
fn checkpoints_are_owner_only_and_bound_to_one_working_revision() {
    let f = Fixture::new();
    let server = Server::start(&f);
    let t = f.update(&f.assign("export", &[]), "accepted", &[]);
    let save = |task: &Value, from: &str, policy: &str, previous: Option<&str>| {
        let mut cmd = server.cli(&f);
        cmd.args([
            "task",
            "checkpoint",
            "demo",
            "export",
            "--thread",
            "pr",
            "--from",
            from,
            "--expect",
            string(task, "event_id"),
            "--committed",
            "row 344",
            "--replay-policy",
            policy,
            "--holds",
            "Release HOLD",
            "--verify-with",
            "MULBERRY-91",
        ]);
        if let Some(id) = previous {
            cmd.args(["--previous", id]);
        }
        cmd.output().unwrap()
    };
    let policy = "Replay the last five committed rows inclusively";
    let owner = "agent.dev";
    assert!(!save(&t, owner, policy, None).status.success());
    let working = f.update(&t, "working", &[]);
    assert!(!save(&working, "agent.b", policy, None).status.success());
    assert!(!save(&working, owner, " ", None).status.success());
    assert!(!save(&working, owner, &"a".repeat(161), None)
        .status
        .success());
    let first = parse(save(&working, owner, policy, None));
    let brief = || f.run(&["brief", "demo", "--thread", "pr", "--for", owner]);
    let task = &brief()["tasks"][0];
    assert_eq!(task["checkpoint"], first);
    assert_eq!(first["committed"], "row 344");
    assert_eq!(first["replay_policy"], policy);
    assert_eq!(first["verify_with"], "MULBERRY-91");
    assert_eq!(first["task_event_id"], working["event_id"]);
    assert_eq!(task["event_id"], working["event_id"]);
    assert!(!save(&working, owner, policy, None).status.success());
    let prior = Some(string(&first, "event_id"));
    let second = parse(save(&working, owner, "Repeat last four rows", prior));
    assert!(!save(&working, owner, policy, prior).status.success());
    assert_eq!(brief()["tasks"][0]["checkpoint"], second);
    let blocked = f.update(&working, "blocked", &["--note", "Verifier offline"]);
    let resumed = f.update(&blocked, "working", &[]);
    let view = brief();
    let row = &view["tasks"][0];
    assert!(row.get("checkpoint").is_none());
    assert_eq!(row["prior_checkpoint"]["holds"], "Release HOLD");
    assert!(!view.to_string().contains("Repeat last four rows"));
    assert!(!save(&working, owner, policy, None).status.success());
    let fresh = parse(save(&resumed, owner, policy, None));
    assert_eq!(brief()["tasks"][0]["checkpoint"], fresh);
    assert_eq!(f.run(&["events", "demo"]).as_array().unwrap().len(), 8);
    assert!(f.handoffs().is_empty());
}

#[test]
fn racing_checkpoints_have_one_winner_and_review_must_match_it() {
    let f = Fixture::new();
    let server = Server::start(&f);
    let t = f.update(&f.assign("build", &[]), "accepted", &[]);
    let t = f.update(&t, "working", &[]);
    let args = [
        "task",
        "checkpoint",
        "demo",
        "build",
        "--thread",
        "pr",
        "--from",
        "agent.dev",
        "--expect",
        string(&t, "event_id"),
        "--committed",
        "artifacts A and B",
        "--replay-policy",
        "Validate B before continuing",
        "--holds",
        "No publishing",
    ];
    let barrier = std::sync::Barrier::new(2);
    let run = |mut cmd: Command| {
        barrier.wait();
        cmd.args(args).output().unwrap()
    };
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| run(server.cli(&f)));
        let b = run(f.cli());
        (a.join().unwrap(), b)
    });
    let (saved, rejected) = if a.status.success() {
        (parse(a), b)
    } else {
        (parse(b), a)
    };
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("checkpoint changed"));
    let first = string(&saved, "event_id");
    let latest = parse(
        f.cli()
            .args(args)
            .args(["--previous", first])
            .output()
            .unwrap(),
    );
    f.reject(&t, "review", "agent.dev", &[]);
    f.reject(&t, "review", "agent.dev", &["--checkpoint", first]);
    let next = parse(
        server
            .cli(&f)
            .args(update_args(&t, "review", "agent.dev"))
            .args(["--checkpoint", string(&latest, "event_id")])
            .output()
            .unwrap(),
    );
    assert_eq!(next["status"], "review");
    assert_eq!(f.run(&["events", "demo"]).as_array().unwrap().len(), 6);
}
