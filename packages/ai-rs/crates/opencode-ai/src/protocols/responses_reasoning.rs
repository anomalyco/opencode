use std::collections::BTreeMap;

use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy)]
pub(super) enum Channel {
    Raw(u64),
    Summary(u64),
}

impl Channel {
    pub(super) fn from_event(kind: &str, event: &Map<String, Value>) -> Self {
        let index = |key: &str| event.get(key).and_then(Value::as_u64).unwrap_or(0);
        match kind {
            "response.reasoning_text.delta" | "response.reasoning_text.done" => {
                Self::Raw(index("content_index"))
            }
            _ => Self::Summary(index("summary_index")),
        }
    }

    // All raw parts share the first live block, independently of summary indexes.
    pub(super) fn fragment(self) -> u64 {
        match self {
            Self::Raw(_) => 0,
            Self::Summary(index) => index,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct ReasoningText {
    summary: String,
    raw: BTreeMap<u64, String>,
    finalized: Option<Channel>,
    corrected: bool,
}

impl ReasoningText {
    /// A final can correct a live fragment, but only emits a delta if
    /// neither this part nor the other channel supplied text.
    pub(super) fn push(&mut self, channel: Channel, text: &str, done: bool) -> bool {
        let (part, emit) = match channel {
            Channel::Raw(index) => {
                let missing = done && !self.raw.contains_key(&index);
                if missing && text.is_empty() {
                    return false;
                }
                let emit = !done || (missing && self.summary.is_empty());
                (self.raw.entry(index).or_default(), emit)
            }
            Channel::Summary(_) => {
                let emit = !done || (self.raw.is_empty() && self.summary.is_empty());
                (&mut self.summary, emit)
            }
        };
        if done {
            if !matches!(self.finalized, Some(Channel::Summary(_))) {
                self.finalized = Some(channel);
            }
            if part != text {
                self.corrected |= !emit;
                text.clone_into(part);
            }
        } else {
            part.push_str(text);
        }
        emit
    }

    /// A new summary fragment closes the previous one before output_item.done.
    /// Replace mixed text now, while the old fragment is still open.
    pub(super) fn split(&mut self) -> Option<String> {
        let previous = std::mem::take(self);
        (!previous.raw.is_empty() || previous.corrected).then_some(previous.summary)
    }

    pub(super) fn finish(&self, content: Option<String>) -> Option<String> {
        if content.is_some() {
            return content;
        }
        if self.raw.is_empty() {
            return self.corrected.then(|| self.summary.clone());
        }
        if !self.summary.is_empty() && !matches!(self.finalized, Some(Channel::Raw(_))) {
            return Some(self.summary.clone());
        }
        if self.summary.is_empty() && !self.corrected && self.raw.len() == 1 {
            return None;
        }
        Some(
            self.raw
                .values()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("\n\n"),
        )
    }
}
