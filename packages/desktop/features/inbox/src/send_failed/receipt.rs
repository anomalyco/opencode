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

impl super::Log {
    /// Approximate heap bytes owned by this server's durable prompt outbox log, deduplicating
    /// shared inline attachment `Arc<[u8]>` buffers against `seen_bytes`.
    pub fn estimated_bytes(&self, seen_bytes: &mut std::collections::HashSet<usize>) -> usize {
        use std::sync::Arc;
        let mut total = self.sent.capacity().saturating_mul(size_of::<super::Sent>())
            .saturating_add(
                self.checks
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<super::ReceiptCheck>() + 1),
            )
            .saturating_add(self.restores.capacity().saturating_mul(size_of::<Arc<crate::queue::restore::RestoreFence>>()));
        for k in self.checks.keys() {
            total = total.saturating_add(k.capacity());
        }
        for s in &self.sent {
            total = total
                .saturating_add(s.session.capacity())
                .saturating_add(s.id.capacity())
                .saturating_add(s.draft.text.capacity())
                .saturating_add(s.draft.pills.capacity().saturating_mul(size_of::<(std::ops::Range<usize>, String)>()))
                .saturating_add(s.files.capacity().saturating_mul(size_of::<opencode_kit::model::Attachment>()))
                .saturating_add(s.paths.capacity().saturating_mul(size_of::<opencode_kit::client::PathAttachment>()));
            for (_, id) in &s.draft.pills {
                total = total.saturating_add(id.capacity());
            }
            for f in &s.files {
                total = total
                    .saturating_add(f.mime.capacity())
                    .saturating_add(f.name.capacity())
                    .saturating_add(f.media.as_ref().map_or(0, String::capacity));
                if !f.bytes.is_empty() && seen_bytes.insert(Arc::as_ptr(&f.bytes).cast::<()>().addr()) {
                    total = total.saturating_add(f.bytes.len());
                }
            }
            for p in &s.paths {
                total = total
                    .saturating_add(p.name.capacity())
                    .saturating_add(p.mime.capacity())
                    .saturating_add(p.path.capacity())
                    .saturating_add(p.mentions.capacity().saturating_mul(size_of::<opencode_kit::prompt::Mention>()));
                for m in &p.mentions {
                    total = total.saturating_add(m.text.capacity());
                }
            }
            if let super::LeftDraft::Pending { key, .. } = &s.left_draft {
                total = total.saturating_add(key.capacity());
            }
            if let Some(p) = &s.prompt {
                total = total
                    .saturating_add(p.id.as_ref().map_or(0, String::capacity))
                    .saturating_add(p.text.capacity())
                    .saturating_add(p.display_text.as_ref().map_or(0, String::capacity))
                    .saturating_add(p.command.as_ref().map_or(0, String::capacity))
                    .saturating_add(p.agent.as_ref().map_or(0, String::capacity))
                    .saturating_add(p.files.capacity().saturating_mul(size_of::<opencode_kit::client::FileInput>()));
                for f in &p.files {
                    total = total
                        .saturating_add(f.uri.capacity())
                        .saturating_add(f.name.capacity())
                        .saturating_add(f.mime.as_ref().map_or(0, String::capacity));
                    if let Some(inline) = &f.inline
                        && !inline.bytes.is_empty()
                        && seen_bytes.insert(Arc::as_ptr(&inline.bytes).cast::<()>().addr())
                    {
                        total = total.saturating_add(inline.bytes.len());
                    }
                }
            }
        }
        total
    }
}
