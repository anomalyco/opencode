use std::collections::BTreeMap;

use serde_json::{Map, Value};

#[derive(Clone, Copy)]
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
    corrected: bool,
}

impl ReasoningText {
    /// Emit deltas and done-only parts. A correction replaces the saved raw
    /// part at reasoning-end instead of appending its full text to the stream.
    pub(super) fn push(&mut self, channel: Channel, text: &str, done: bool) -> bool {
        let part = match channel {
            Channel::Raw(index) => self.raw.entry(index).or_default(),
            Channel::Summary(_) => &mut self.summary,
        };
        if done && !part.is_empty() {
            if matches!(channel, Channel::Raw(_)) && part != text {
                text.clone_into(part);
                self.corrected = true;
            }
            return false;
        }
        part.push_str(text);
        true
    }

    /// A new summary fragment closes the previous one before output_item.done.
    /// Replace mixed text now, while the old fragment is still open.
    pub(super) fn split(&mut self) -> Option<String> {
        let previous = std::mem::take(self);
        (!previous.raw.is_empty()).then_some(previous.summary)
    }

    pub(super) fn finish(&self, content: Option<String>) -> Option<String> {
        if self.raw.is_empty() {
            return content;
        }
        if !self.summary.is_empty() {
            return Some(self.summary.clone());
        }
        if content.is_some() || (!self.corrected && self.raw.len() == 1) {
            return content;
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
