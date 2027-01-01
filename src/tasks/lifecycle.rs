//! Read model for the task, its most recent direct notification, and independent review.
//! Receipts and verification never change the owner's revision or re-release dependencies.
use super::*;

#[derive(Debug, clap::Args, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Verify {
    #[arg(value_name = "ROOM")]
    room_id: String,
    id: String,
    #[arg(long = "thread")]
    thread_id: String,
    /// An agent or human other than the task owner.
    #[arg(long)]
    from: String,
    /// Exact completion event being verified.
    #[arg(long)]
    expect: String,
    /// Evidence from an independent check.
    #[arg(long)]
    evidence: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
    id: String,
    completion_event_id: String,
    evidence: String,
}

fn check(task: &Task, by: &SenderInfo, proof: &Confirmation) -> Result<()> {
    ensure!(
        task.record.status == "complete",
        "verification requires completion"
    );
    ensure!(
        task.event_id == proof.completion_event_id,
        Conflict("stale completion revision".into())
    );
    ensure!(
        matches!(by.kind.as_str(), "agent" | "human") && by.id != task.record.owner,
        "verification requires another agent or human"
    );
    ensure!(
        !proof.evidence.trim().is_empty(),
        "verification requires evidence"
    );
    Ok(())
}

pub(super) fn verify(store: &Store, v: Verify) -> Result<Value> {
    validate_id(&v.from, "verifier")?;
    let tx = Transaction::new_unchecked(&store.conn, TransactionBehavior::Immediate)?;
    let board = in_thread(store, &v.room_id, &v.thread_id)?;
    let task = board
        .get(&v.id)
        .ok_or_else(|| anyhow!("unknown task in this thread"))?;
    let verifier = sender(store, &v.from)?;
    let proof = Confirmation {
        id: v.id,
        completion_event_id: v.expect,
        evidence: v.evidence,
    };
    check(task, &verifier, &proof)?;
    let event = store.insert_event(CreateEventRequest {
        room_id: v.room_id.clone(),
        thread_id: Some(v.thread_id.clone()),
        sender: Some(verifier),
        target: None,
        event_type: Some("status".into()),
        text: Some(format!(
            "Verified task {} at {} — {}",
            proof.id, proof.completion_event_id, proof.evidence
        )),
        body: None,
        meta: Some(json!({"verification_v1":proof})),
    })?;
    // Replay under the same write lock. A second verification cannot replace the first.
    let row = list(store, &v.room_id, Some(&v.thread_id))?
        .into_iter()
        .find(|t| t["id"] == proof.id)
        .ok_or_else(|| anyhow!("missing verification task"))?;
    ensure!(
        row["verification"]["event_id"] == event.id,
        Conflict("already verified".into())
    );
    tx.commit()?;
    Ok(row)
}

pub(super) fn snapshot(store: &Store, f: &Filter) -> Result<Vec<Value>> {
    let tx = store.conn.unchecked_transaction()?;
    let rows = list(store, &f.room_id, f.thread_id.as_deref())?;
    tx.commit()?;
    Ok(rows)
}

// Call within a read snapshot or write transaction.
pub(crate) fn list(store: &Store, room: &str, thread: Option<&str>) -> Result<Vec<Value>> {
    let board = load(store, room, thread)?;
    let mut notices = BTreeMap::new();
    let mut confirmations = BTreeMap::new();
    let sql = event_select_sql(
        "WHERE room_id=?1 AND thread_id IS NOT NULL AND (?2 IS NULL OR thread_id=?2)
         AND CASE WHEN json_valid(meta_json) THEN (
            (event_type='handoff' AND sender_id='system.switchboard' AND target_kind='agent'
              AND json_type(meta_json,'$.task_v1')='object') OR
            (event_type='status' AND target_kind='room' AND target_id=room_id
              AND json_type(meta_json,'$.verification_v1')='object')) END ORDER BY seq",
    );
    let mut stmt = store.conn.prepare(&sql)?;
    for row in stmt.query_map(params![room, thread], event_from_row)? {
        let e = row?;
        let thread = e.thread_id.as_deref().unwrap_or_default();
        let Some(tasks) = board.get(thread) else {
            continue;
        };
        if e.event_type == "handoff" {
            let data = &e.meta["task_v1"];
            let Some(id) = data["id"].as_str() else {
                continue;
            };
            let Some(task) = tasks.get(id) else { continue };
            if e.target.id != task.record.owner
                || e.seq <= crate::seq_from_event_id(&task.assignment_event_id)?
            {
                continue;
            }
            let valid = if let Some(dep) = data["dependency_id"].as_str() {
                task.record.depends_on.iter().any(|name| name == dep)
                    && tasks.get(dep).is_some_and(|t| {
                        t.record.status == "complete" && data["completion_event_id"] == t.event_id
                    })
            } else {
                data["assignment_event_id"] == task.assignment_event_id
            };
            if valid {
                notices.insert((thread.to_owned(), id.to_owned()), e);
            }
        } else {
            let proof: Confirmation = serde_json::from_value(e.meta["verification_v1"].clone())?;
            let task = tasks
                .get(&proof.id)
                .ok_or_else(|| anyhow!("missing verified task"))?;
            check(task, &e.sender, &proof)?;
            ensure!(
                e.seq > crate::seq_from_event_id(&proof.completion_event_id)?,
                "verification predates completion"
            );
            confirmations
                .entry((thread.to_owned(), proof.id))
                .or_insert_with(|| {
                    json!({
                        "by":e.sender.id,"event_id":e.id,"at":e.created_at,
                        "completion_event_id":proof.completion_event_id,"evidence":proof.evidence
                    })
                });
        }
    }
    let mut rows = Vec::new();
    for (thread, tasks) in board {
        for (id, task) in tasks {
            let key = (thread.clone(), id);
            let mut row = serde_json::to_value(&task)?;
            if let Some(checkpoint) = &task.checkpoint {
                checkpoint.project(&task, &mut row);
            }
            let mut state = task.record.status.as_str();
            if let Some(event) = notices.remove(&key) {
                let receipt = store.receipt_report(&event)?;
                if state == "assigned" {
                    state = receipt.state;
                }
                row["notification"] = receipt.summary();
            }
            if state == "complete" {
                state = "completed";
            }
            if let Some(proof) = confirmations.remove(&key) {
                state = "verified";
                row["verification"] = proof;
            }
            row["lifecycle"] = json!(state);
            rows.push(row);
        }
    }
    Ok(rows)
}
