//! Read the inbox BEFORE the exact message: delivery can move it between the two reads.
//! A page can omit old prompts, and a timeout/5xx is never proof of absence.

use opencode_kit::model::{InboxRead, Message, parse_message};
use opencode_kit::wire_error::WireError;
use serde_json::Value;

pub enum Receipt {
    /// Prompt is still in the server's inbox; carries the live inbox list just fetched.
    Admitted(Vec<Value>),
    Delivered(Box<Message>),
    Missing,
}

pub fn read(fetch: &dyn Fn(&str) -> Result<Value, WireError>, session: &str, id: &str) -> Result<Receipt, WireError> {
    let inbox = fetch(&format!("/api/session/{session}/inbox"))?;
    let items = inbox["data"].as_array().or_else(|| inbox.as_array()).ok_or("Invalid inbox response")?;
    if items.iter().any(|item| item["id"] == id) {
        return Ok(Receipt::Admitted(items.clone()));
    }
    match fetch(&format!("/api/session/{session}/message/{id}")) {
        Ok(value) => parse_message(&value["data"]).filter(|m| m.id() == id).map(|m| Receipt::Delivered(Box::new(m))).ok_or_else(|| "Invalid message receipt".into()),
        Err(error) if error.status() == Some(404) => Ok(Receipt::Missing),
        Err(error) => Err(error),
    }
}

pub(super) struct Batch {
    pub read: InboxRead,
    pub results: Vec<(String, u64, Result<Receipt, WireError>)>,
}

/// One registration protects the whole batch, but each GET is a separate snapshot.
pub(super) fn read_batch(
    fetch: &dyn Fn(&str) -> Result<Value, WireError>,
    session: &str,
    ids: Vec<String>,
    pending: InboxRead,
) -> Batch {
    let mut results = Vec::new();
    for id in ids {
        let since = pending.stamp();
        let result = read(fetch, session, &id);
        let unavailable = result.is_err();
        results.push((id, since, result));
        if unavailable {
            break;
        }
    }
    Batch { read: pending, results }
}
