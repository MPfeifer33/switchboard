//! Explicit, self-reported observations. Neither dispatch nor recovery writes receipts.
use crate::{
    default_display_name, event_from_row, event_id, event_select_sql, is_sqlite_not_found,
    print_json, seq_from_event_id, trim_server, with_store, AppState, CreateEventRequest,
    SenderInfo, Store, SwitchEvent, TransportMode,
};
use anyhow::{ensure, Result};
use axum::{
    extract::{Path, State},
    response::Response,
    Json,
};
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SeenRequest {
    from: String,
}

#[derive(Serialize, Deserialize)]
struct ReceiptReport {
    event_id: String,
    seen: bool,
    receipt: Option<SwitchEvent>,
}

pub(crate) fn has_marker(meta: &Value) -> bool {
    meta.get("seen_event_id").is_some()
}

impl Store {
    fn direct_source(&self, id: &str) -> Result<SwitchEvent> {
        let source = self.event_by_id(id)?;
        ensure!(
            source.id == id,
            "expected the canonical event ID {}",
            source.id
        );
        ensure!(!has_marker(&source.meta), "cannot acknowledge a receipt");
        ensure!(
            source.target.kind == "agent",
            "seen requires a direct agent target"
        );
        Ok(source)
    }

    // Keep append-only history intact. Older writers may have appended duplicate
    // or misrouted markers, so validate the complete envelope before taking one.
    fn first_seen(&self, source: &SwitchEvent) -> Result<Option<SwitchEvent>> {
        let sql = event_select_sql(
            "WHERE room_id = ?1 AND thread_id IS ?2 AND seq > ?3
               AND sender_kind = 'agent' AND sender_id = ?4
               AND target_kind = 'room' AND target_id = ?1 AND event_type = 'status'
               AND CASE WHEN json_valid(meta_json) THEN json_extract(meta_json, '$.seen_event_id') END = ?5
             ORDER BY seq LIMIT 1",
        );
        Ok(self
            .conn
            .query_row(
                &sql,
                params![
                    source.room_id,
                    source.thread_id,
                    source.seq,
                    source.target.id,
                    source.id
                ],
                event_from_row,
            )
            .optional()?)
    }

    fn receipts(&self, id: &str) -> Result<ReceiptReport> {
        let source = self.direct_source(id)?;
        let receipt = self.first_seen(&source)?;
        Ok(ReceiptReport {
            event_id: source.id,
            seen: receipt.is_some(),
            receipt,
        })
    }

    fn record_seen(&self, id: &str, from: &str) -> Result<SwitchEvent> {
        // Serialize the lookup and insert across both HTTP and direct SQLite writers.
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let source = self.direct_source(id)?;
        ensure!(
            source.target.id == from,
            "only the addressed agent can report seen"
        );
        if let Some(receipt) = self.first_seen(&source)? {
            tx.commit()?;
            return Ok(receipt);
        }
        let display_name = match self.identity_by_id(from) {
            Ok(identity) => {
                // A legacy send --to may label a registered human as an agent.
                // Inserting the receipt would otherwise change their registry kind.
                ensure!(
                    identity.kind == "agent",
                    "receipt sender is registered as a non-agent"
                );
                identity.display_name
            }
            Err(err) if is_sqlite_not_found(&err) => default_display_name(from),
            Err(err) => return Err(err),
        };
        let receipt = self.insert_event(CreateEventRequest {
            room_id: source.room_id,
            thread_id: source.thread_id,
            event_type: Some("status".into()),
            sender: Some(SenderInfo {
                id: from.into(),
                kind: "agent".into(),
                display_name,
            }),
            target: None, // Stored as a room event, outside every agent wake inbox.
            body: Some(json!({"text": format!("Reported seeing {id}")})),
            meta: Some(json!({"seen_event_id": id})),
            text: None,
        })?;
        tx.commit()?;
        Ok(receipt)
    }
}

pub(crate) async fn get(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    with_store(&state, |store| store.receipts(&id))
        .map(Json)
        .into_response()
}

pub(crate) async fn post(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SeenRequest>,
) -> Response {
    with_store(&state, |store| store.record_seen(&id, &req.from))
        .map(Json)
        .into_response()
}

pub(crate) fn cli(
    transport: TransportMode,
    server: &str,
    db: &std::path::Path,
    id: &str,
    from: Option<String>,
    pretty: bool,
) -> Result<()> {
    ensure!(
        id == event_id(seq_from_event_id(id)?),
        "expected a canonical evt_ ID"
    );
    if transport == TransportMode::Store {
        let store = Store::open(db)?;
        return match from {
            Some(from) => print_json(&store.record_seen(id, &from)?, pretty),
            None => print_json(&store.receipts(id)?, pretty),
        };
    }
    let url = format!("{}/events/{id}/seen", trim_server(server));
    let client = reqwest::blocking::Client::new();
    let response = match from {
        Some(from) => client.post(url).json(&SeenRequest { from }),
        None => client.get(url),
    }
    .send()?;
    if !response.status().is_success() {
        anyhow::bail!(
            "receipt request failed ({}): {}",
            response.status(),
            response.text()?
        );
    }
    print_json(&response.json::<Value>()?, pretty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_lookup_ignores_misrouted_markers_and_collapses_duplicates() -> Result<()> {
        let store = Store::open(std::path::Path::new(":memory:"))?;
        let source = store.append_event(serde_json::from_value(json!({
            "room_id": "demo", "target": {"kind": "agent", "id": "reviewer"}, "text": "test"
        }))?)?;
        // Recreate older writers that could append arbitrary metadata.
        let marker = json!({
            "room_id": "demo", "type": "status",
            "sender": {"kind": "agent", "id": "reviewer", "display_name": "Reviewer"},
            "target": {"kind": "room", "id": "demo"},
            "meta": {"seen_event_id": source.id}
        });
        for (key, wrong) in [
            ("thread_id", json!("other")),
            ("room_id", json!("elsewhere")),
            ("type", json!("chat")),
            ("target", json!({"kind":"agent","id":"demo"})),
            ("target", json!({"kind":"room","id":"elsewhere"})),
            (
                "sender",
                json!({"kind":"agent","id":"other","display_name":"Other"}),
            ),
        ] {
            let mut invalid = marker.clone();
            invalid[key] = wrong;
            store.insert_event(serde_json::from_value(invalid)?)?;
        }
        assert!(!store.receipts(&source.id)?.seen);
        let first = store.insert_event(serde_json::from_value(marker.clone())?)?;
        let second = store.insert_event(serde_json::from_value(marker)?)?;
        assert_eq!(store.receipts(&source.id)?.receipt.unwrap().id, first.id);
        assert_eq!(store.record_seen(&source.id, "reviewer")?.id, first.id);
        assert_eq!(store.latest_seq()?, second.seq);
        Ok(())
    }

    #[test]
    fn seen_cannot_reclassify_a_registered_non_agent() -> Result<()> {
        let store = Store::open(std::path::Path::new(":memory:"))?;
        store.seed_identity("reviewer", "human", "Reviewer", "available")?;
        let source = store.append_event(serde_json::from_value(json!({
            "room_id": "demo", "target": {"kind": "agent", "id": "reviewer"}, "text": "test"
        }))?)?;
        assert!(store.record_seen(&source.id, "reviewer").is_err());
        assert_eq!(store.identity_by_id("reviewer")?.kind, "human");
        assert!(!store.receipts(&source.id)?.seen);
        Ok(())
    }
}
