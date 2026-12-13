//! A server's Auto-compaction threshold: its global config's `compaction.buffer`, the room kept
//! free below the context window, offered as how full the window gets
//! (`settings/general/controllers.ts` `createServerCompactionController`).

use opencode_i18n::t;
use serde_json::Value;

/// Room kept free for compacting at 50% to 95% full (`settings/general/behavior.ts`).
const LISTED: [&str; 8] = ["50%", "40%", "30%", "25%", "20%", "15%", "10%", "5%"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Buffer {
    /// None set, so the server's default applies.
    #[default]
    Default,
    /// A share of the window, as config writes it (`"20%"`).
    Percent(String),
    Tokens(u64),
}

impl Buffer {
    /// The one the global config sets: the last document's before the first folder's.
    pub fn global(entries: &[Value]) -> Buffer {
        let end = entries.iter().position(|e| e["type"] == "directory").unwrap_or(entries.len());
        entries[..end]
            .iter()
            .filter(|e| e["type"] == "document")
            .filter_map(|e| match &e["info"]["compaction"]["buffer"] {
                Value::String(share) => Some(Buffer::Percent(share.clone())),
                tokens => tokens.as_u64().map(Buffer::Tokens),
            })
            .next_back()
            .unwrap_or_default()
    }

    /// `compaction.buffer` in `PATCH /api/experimental/config`, where `null` removes it.
    pub fn wire(&self) -> Value {
        match self {
            Buffer::Default => Value::Null,
            Buffer::Percent(share) => Value::from(share.as_str()),
            Buffer::Tokens(n) => Value::from(*n),
        }
    }

    pub fn id(&self) -> String {
        match self {
            Buffer::Default => "default".to_owned(),
            Buffer::Percent(share) => share.clone(),
            Buffer::Tokens(n) => n.to_string(),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Buffer::Default => t!("rune.settings.server.row.compaction.default").to_owned(),
            Buffer::Tokens(n) => opencode_i18n::plural!("rune.settings.server.row.compaction.tokens", *n, tokens = opencode_i18n::integer(*n as i64)),
            Buffer::Percent(share) => share
                .strip_suffix('%')
                .and_then(|free| free.parse::<f64>().ok())
                .map_or_else(|| share.clone(), |free| t!("intl.percent", value = opencode_i18n::decimal(100.0 - free, 2))),
        }
    }
}

/// Default, the listed buffers, and the configured one when it isn't listed.
pub fn options(current: &Buffer) -> Vec<Buffer> {
    let mut out: Vec<Buffer> = std::iter::once(Buffer::Default).chain(LISTED.map(|share| Buffer::Percent(share.to_owned()))).collect();
    if !out.contains(current) {
        out.push(current.clone());
    }
    out
}