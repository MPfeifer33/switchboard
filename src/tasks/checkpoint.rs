//! Recovery evidence belongs to a working revision. Replacing evidence never
//! advances the owner state, consumes a notification or releases a dependency.
use super::*;

#[derive(Debug, clap::Args, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Save {
    #[arg(value_name = "ROOM")]
    room_id: String,
    id: String,
    #[arg(long = "thread")]
    thread_id: String,
    /// Task owner.
    #[arg(long)]
    from: String,
    #[command(flatten)]
    #[serde(flatten)]
    data: Data,
}

#[derive(Clone, Debug, clap::Args, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Data {
    /// Current working task revision, even when replacing a checkpoint.
    #[arg(long = "expect", value_name = "EVENT_ID")]
    #[serde(rename = "expect")]
    task_event_id: String,
    /// Required only to replace the current checkpoint.
    #[arg(long, value_name = "CHECKPOINT_EVENT_ID")]
    previous: Option<String>,
    /// Last durable result. Exclude speculative or scanned progress.
    #[arg(long)]
    committed: String,
    /// Explicit procedure for replaying or continuing after an interruption.
    #[arg(long)]
    replay_policy: String,
    /// Outstanding restrictions. A checkpoint never grants permission.
    #[arg(long)]
    holds: String,
    /// Optional evidence or check needed to validate recovery.
    #[arg(long)]
    verify_with: Option<String>,
}

#[derive(Clone)]
pub(super) struct Saved {
    event_id: String,
    data: Data,
}

impl Saved {
    fn reference(&self) -> Value {
        json!({"event_id":self.event_id, "task_event_id":self.data.task_event_id, "holds":self.data.holds})
    }

    fn summary(&self) -> Value {
        let mut value = self.reference();
        value["committed"] = json!(self.data.committed);
        value["replay_policy"] = json!(self.data.replay_policy);
        value["verify_with"] = json!(self.data.verify_with);
        value
    }

    pub(super) fn project(&self, task: &Task, row: &mut Value) {
        if self.data.task_event_id == task.event_id {
            row["checkpoint"] = self.summary();
        } else {
            // Preserve a pointer and possible holds, never stale restart instructions.
            row["prior_checkpoint"] = self.reference();
        }
    }
}

pub(super) fn current_id(task: &Task) -> Option<&str> {
    task.checkpoint
        .as_ref()
        .filter(|c| c.data.task_event_id == task.event_id)
        .map(|c| c.event_id.as_str())
}

fn check(task: &Task, from: &str, data: &Data) -> Result<()> {
    ensure!(
        task.record.owner == from,
        "only the owner can checkpoint a task"
    );
    ensure!(
        task.event_id == data.task_event_id,
        Conflict("stale task revision".into())
    );
    ensure!(
        task.record.status == "working",
        "checkpoint requires a working task"
    );
    ensure!(
        data.previous.as_deref() == current_id(task),
        Conflict("checkpoint changed, refresh task lifecycle before retrying".into())
    );
    for text in [&data.committed, &data.replay_policy, &data.holds]
        .into_iter()
        .chain(&data.verify_with)
    {
        ensure!(
            !text.trim().is_empty()
                && text.chars().count() <= 160
                && !text.chars().any(char::is_control),
            "checkpoint fields require a nonblank single line of at most 160 characters"
        );
    }
    Ok(())
}

pub(super) fn replay(tasks: &mut ThreadTasks, event: SwitchEvent) -> Result<()> {
    let meta = &event.meta["task_v1"];
    let task = meta["id"]
        .as_str()
        .and_then(|id| tasks.get_mut(id))
        .ok_or_else(|| anyhow!("checkpoint without a task"))?;
    let data = serde_json::from_value(meta["checkpoint"].clone())?;
    check(task, &event.sender.id, &data)?;
    task.checkpoint = Some(Saved {
        event_id: event.id,
        data,
    });
    Ok(())
}

pub(super) fn save(store: &Store, req: Save) -> Result<Value> {
    let tx = Transaction::new_unchecked(&store.conn, TransactionBehavior::Immediate)?;
    let tasks = in_thread(store, &req.room_id, &req.thread_id)?;
    let task = tasks
        .get(&req.id)
        .ok_or_else(|| anyhow!("unknown task in this thread"))?;
    check(task, &req.from, &req.data)?;
    let event = store.insert_event(CreateEventRequest {
        room_id: req.room_id,
        thread_id: Some(req.thread_id),
        event_type: Some("status".into()),
        sender: Some(sender(store, &req.from)?),
        target: None,
        text: Some(format!(
            "Checkpoint for task {} at {}",
            req.id, task.event_id
        )),
        body: None,
        meta: Some(json!({"task_v1":{"id":req.id, "checkpoint":req.data}})),
    })?;
    let saved = Saved {
        event_id: event.id,
        data: req.data,
    };
    tx.commit()?;
    Ok(saved.summary())
}
