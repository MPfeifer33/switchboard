//! Independent client and agent reports. A delivery never implies a read.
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
pub(crate) struct ReceiptRequest {
    from: String,
}

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Delivered,
    Seen,
}

impl Kind {
    fn endpoint(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Seen => "seen",
        }
    }
    fn marker(self) -> &'static str {
        match self {
            Self::Delivered => "delivered_event_id",
            Self::Seen => "seen_event_id",
        }
    }
}

#[derive(Serialize)]
pub(crate) struct ReceiptReport {
    event_id: String,
    pub(crate) state: &'static str,
    queued_at: String,
    delivered: bool,
    delivery: Option<SwitchEvent>,
    seen: bool,
    receipt: Option<SwitchEvent>,
}

impl ReceiptReport {
    // Keep dashboard and brief rows bounded even if legacy receipt bodies are large.
    pub(crate) fn summary(&self) -> Value {
        let stamp = |e: &SwitchEvent| json!({"event_id": e.id, "at": e.created_at});
        json!({
            "event_id": self.event_id, "queued_at": self.queued_at, "state": self.state,
            "delivered": self.delivered, "delivery": self.delivery.as_ref().map(stamp),
            "seen": self.seen, "receipt": self.receipt.as_ref().map(stamp),
        })
    }
}

pub(crate) fn has_marker(meta: &Value) -> bool {
    meta.get("seen_event_id").is_some() || meta.get("delivered_event_id").is_some()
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
            "receipt requires a direct agent target"
        );
        Ok(source)
    }

    // Keep append-only history intact. Older writers may have appended duplicate
    // or misrouted markers, so validate the complete envelope before taking one.
    fn first_receipt(&self, source: &SwitchEvent, kind: Kind) -> Result<Option<SwitchEvent>> {
        let sql = event_select_sql(
            "WHERE room_id = ?1 AND thread_id IS ?2 AND seq > ?3
               AND sender_kind = 'agent' AND sender_id = ?4
               AND target_kind = 'room' AND target_id = ?1 AND event_type = 'status'
               AND CASE WHEN json_valid(meta_json) THEN json_extract(meta_json, ?6) END = ?5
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
                    source.id,
                    format!("$.{}", kind.marker())
                ],
                event_from_row,
            )
            .optional()?)
    }

    fn receipts(&self, id: &str) -> Result<ReceiptReport> {
        let tx = self.conn.unchecked_transaction()?;
        let source = self.direct_source(id)?;
        let report = self.receipt_report(&source)?;
        tx.commit()?;
        Ok(report)
    }

    pub(crate) fn receipt_report(&self, source: &SwitchEvent) -> Result<ReceiptReport> {
        let receipt = self.first_receipt(source, Kind::Seen)?;
        let delivery = self.first_receipt(source, Kind::Delivered)?;
        Ok(ReceiptReport {
            event_id: source.id.clone(),
            queued_at: source.created_at.clone(),
            state: if receipt.is_some() {
                "seen"
            } else if delivery.is_some() {
                "delivered"
            } else {
                "queued"
            },
            delivered: delivery.is_some(),
            delivery,
            seen: receipt.is_some(),
            receipt,
        })
    }

    pub(crate) fn record_receipt(&self, id: &str, from: &str, kind: Kind) -> Result<SwitchEvent> {
        // Serialize the lookup and insert across both HTTP and direct SQLite writers.
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let source = self.direct_source(id)?;
        ensure!(
            source.target.id == from,
            "only the addressed agent can report a receipt"
        );
        if let Some(receipt) = self.first_receipt(&source, kind)? {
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
            body: None,
            meta: Some(json!({(kind.marker()): id})),
            text: Some(match kind {
                Kind::Seen => format!("Reported seeing {id}"),
                Kind::Delivered => format!("Client accepted {id}"),
            }),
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
    Json(req): Json<ReceiptRequest>,
) -> Response {
    with_store(&state, |store| {
        store.record_receipt(&id, &req.from, Kind::Seen)
    })
    .map(Json)
    .into_response()
}

pub(crate) async fn delivered(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ReceiptRequest>,
) -> Response {
    with_store(&state, |store| {
        store.record_receipt(&id, &req.from, Kind::Delivered)
    })
    .map(Json)
    .into_response()
}

pub(crate) fn cli(
    transport: TransportMode,
    server: &str,
    db: &std::path::Path,
    id: &str,
    report: Option<(String, Kind)>,
    pretty: bool,
) -> Result<()> {
    ensure!(
        id == event_id(seq_from_event_id(id)?),
        "expected a canonical evt_ ID"
    );
    if transport == TransportMode::Store {
        let store = Store::open(db)?;
        return match report {
            Some((from, kind)) => print_json(&store.record_receipt(id, &from, kind)?, pretty),
            None => print_json(&store.receipts(id)?, pretty),
        };
    }
    let endpoint = report.as_ref().map_or("seen", |(_, k)| k.endpoint());
    let url = format!("{}/events/{id}/{endpoint}", trim_server(server));
    let client = reqwest::blocking::Client::new();
    let response = match report {
        Some((from, _)) => client.post(url).json(&ReceiptRequest { from }),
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
        assert_eq!(
            store.record_receipt(&source.id, "reviewer", Kind::Seen)?.id,
            first.id
        );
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
        assert!(store
            .record_receipt(&source.id, "reviewer", Kind::Seen)
            .is_err());
        assert_eq!(store.identity_by_id("reviewer")?.kind, "human");
        assert!(!store.receipts(&source.id)?.seen);
        Ok(())
    }
}
