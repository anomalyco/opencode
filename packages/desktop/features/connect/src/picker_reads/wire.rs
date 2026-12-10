//! Wire transport, JSON envelope extraction, and retry classification for [`super::PickerReads`].

use std::time::Duration;

use opencode_kit::client::Server;
use rune::machine::Attempt;
use serde_json::Value;

use super::PickerList;
use crate::ConnectReply;

/// Backoff matching `retryCatalog` (`packages/app/src/providers/catalog/retry.ts:3-5,54`, `opencode#68102`):
/// 500 ms -> 1 s -> 2 s -> 4 s -> 5 s (capped at 5 s while connected).
const FIRST_RETRY_MS: u64 = 500;
const MAX_RETRY_MS: u64 = 5_000;

/// Retry schedule for one picker catalog read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerRead {
    Fresh,
    Retry(u8),
}

impl PickerRead {
    pub(super) fn delay(self) -> Duration {
        match self {
            Self::Fresh => Duration::ZERO,
            Self::Retry(n) => Duration::from_millis(FIRST_RETRY_MS.saturating_mul(1u64 << n.min(4)).min(MAX_RETRY_MS)),
        }
    }

    pub(super) fn failed(self) -> Self {
        match self {
            Self::Fresh => Self::Retry(0),
            Self::Retry(n) => Self::Retry(n.saturating_add(1).min(4)),
        }
    }
}

pub(super) fn extract_list(reply: Option<&Value>) -> Option<&Value> {
    reply.map(|v| v.get("data").unwrap_or(v)).filter(|v| v.is_array())
}

/// Takes ownership of the array payload (unwrapping `data`) and canonical dir without cloning.
pub(super) fn extract_list_owned(reply: Option<Value>) -> Option<(Value, Option<String>)> {
    let v = reply?;
    let canon = canonical_dir(Some(&v)).map(str::to_owned);
    let list = match v {
        Value::Object(mut map) => map.remove("data")?,
        other => other,
    };
    list.is_array().then_some((list, canon))
}

pub(crate) fn canonical_dir(reply: Option<&Value>) -> Option<&str> {
    reply.and_then(|v| v.get("location")?.get("directory")?.as_str()).filter(|d| !d.is_empty())
}

/// Classifies whether a failed catalog read should be retried
/// (`isRetryableCatalogError`, `packages/app/src/providers/catalog/retry.ts:11-31`, `opencode#68102`):
/// retries timeouts, transport failures, 429, and 5xx faults; stops on 4xx or malformed responses.
fn is_retryable_catalog_error(err: &opencode_kit::wire_error::WireError) -> bool {
    use opencode_kit::wire_error::WireKind;
    match &err.kind {
        WireKind::Unreachable(_) | WireKind::TimedOut | WireKind::Dropped(_) | WireKind::Tls(_) | WireKind::Other(_) => true,
        WireKind::Status { status, .. } => *status >= 500 || *status == 429,
        WireKind::Redirected { .. } | WireKind::NotOpenCode { .. } | WireKind::Shape(_) | WireKind::TooLarge { .. } | WireKind::PartialOutput { .. } => false,
    }
}

pub(crate) fn execute(server: &Server, generation: Attempt, list: PickerList, dir: Option<String>, read: PickerRead) -> ConnectReply {
    let path = list.path(dir.as_deref());
    let (value, client_error) = match server.get(&path) {
        Ok(v) => (Some(v), false),
        Err(e) => (None, !is_retryable_catalog_error(&e)),
    };
    ConnectReply::PickerRead { generation, list, dir, read, value, client_error }
}

pub(crate) struct PickerReadReply {
    pub generation: Attempt,
    pub list: PickerList,
    pub dir: Option<String>,
    pub read: PickerRead,
    pub value: Option<Value>,
    pub client_error: bool,
}
