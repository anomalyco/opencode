//! Retained heap-byte accounting, slack shrinking, and turn-safety queries for [`Transcript`].

use std::ops::Range;

use super::super::{
    Assistant, AssistantCold, Attachment, CompactionStatus, Message, Notice, NoticeKind, Part,
    TextPhase, ToolPart, ToolStatus, Transcript,
};

/// Shrinks `messages` with hysteresis so draining packed cold turns or settling a run never
/// retains 2×–4× empty `Message` slots (`168 B` each) while avoiding immediate reallocation
/// on the next append.
pub(in crate::model) fn shrink_messages_slack(messages: &mut Vec<Message>, cushion: usize) {
    let target = messages.len().saturating_add(cushion);
    let margin = cushion.max(8);
    if messages.capacity() > target.saturating_add(margin) {
        messages.shrink_to(target);
    }
}

impl Transcript {
    /// Fast read-only estimate of hot heap bytes held by `self.messages[..end]` (including
    /// inline `Message` slots, `Part::Text`/`Reasoning` buffers, and `ToolPayload::retained_bytes()`),
    /// with zero decompression and zero JSON parsing.
    pub fn prefix_retained_bytes(&self, end: usize) -> usize {
        let end = end.min(self.messages.len());
        let mut total = end.saturating_mul(size_of::<Message>());
        for m in &self.messages[..end] {
            total = total.saturating_add(message_heap_bytes(m));
        }
        total
    }

    /// Whether any message in `self.messages[range]` is still open or has pending/running tools
    /// or a running compaction.
    pub fn has_unsettled_work(&self, range: Range<usize>) -> bool {
        let len = self.messages.len();
        let start = range.start.min(len);
        let end = range.end.min(len);
        if start >= end {
            return false;
        }
        self.messages[start..end].iter().any(|m| match m {
            Message::Compaction(c) => c.status == CompactionStatus::Running,
            Message::Note { step, .. } => step.parts.iter().any(|p| {
                matches!(
                    p,
                    Part::Tool(t) if matches!(t.status, ToolStatus::Pending | ToolStatus::Running)
                )
            }),
            Message::Assistant(a) => {
                (a.completed.is_none() && !a.has_error())
                    || a.parts.iter().any(|p| {
                        matches!(
                            p,
                            Part::Tool(t)
                                if matches!(t.status, ToolStatus::Pending | ToolStatus::Running)
                        )
                    })
            }
            Message::User { .. } | Message::Notice(_) => false,
        })
    }

    /// If the transcript's latest completed `todowrite` call sits earlier than `base_keep_tail`
    /// and still has at least one pending/in-progress item, returns the `keep_tail` required to
    /// keep its turn hot (parsing JSON at most once, only when the call falls outside `base_keep_tail`).
    pub fn unfinished_todo_keep_tail(&self, base_keep_tail: usize) -> Option<usize> {
        let messages = &self.messages;
        let hot_start = messages.len().saturating_sub(base_keep_tail);
        let (idx, payload) = messages.iter().enumerate().rev().find_map(|(i, m)| match m {
            Message::Assistant(a) => a.parts.iter().rev().find_map(|p| match p {
                Part::Tool(t) if t.status == ToolStatus::Completed && t.name == "todowrite" => {
                    Some((i, &t.payload))
                }
                _ => None,
            }),
            _ => None,
        })?;
        if idx >= hot_start {
            return None;
        }
        let input = payload.input();
        let has_open = input["todos"].as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item["content"].as_str().is_some_and(|c| !c.is_empty())
                    && !matches!(item["status"].as_str(), Some("completed" | "cancelled"))
            })
        });
        if !has_open {
            return None;
        }
        let turn_start = messages[..=idx]
            .iter()
            .rposition(|m| matches!(m, Message::User { .. }))
            .unwrap_or(idx);
        Some(messages.len().saturating_sub(turn_start))
    }
}

fn opt_cap(s: Option<&String>) -> usize {
    s.map_or(0, String::capacity)
}

fn message_heap_bytes(m: &Message) -> usize {
    match m {
        Message::User { id, text } => id.capacity().saturating_add(text.heap_bytes()),
        Message::Assistant(a) => assistant_heap_bytes(a),
        Message::Note { id, text, step, .. } => id
            .capacity()
            .saturating_add(text.capacity())
            .saturating_add(size_of::<Assistant>())
            .saturating_add(assistant_heap_bytes(step)),
        Message::Compaction(c) => c
            .id
            .capacity()
            .saturating_add(c.summary.capacity())
            .saturating_add(
                c.error
                    .as_ref()
                    .map_or(0, |(k, msg)| k.capacity().saturating_add(msg.capacity())),
            ),
        Message::Notice(n) => notice_heap_bytes(n),
    }
}

fn assistant_heap_bytes(a: &Assistant) -> usize {
    let mut total = a.id.capacity().saturating_add(a.parts.heap_bytes());
    if let Some(c) = a.cold.as_deref() {
        total = total
            .saturating_add(size_of::<AssistantCold>())
            .saturating_add(opt_cap(c.error.as_ref()))
            .saturating_add(
                c.text_phases
                    .capacity()
                    .saturating_mul(size_of::<(usize, TextPhase)>()),
            )
            .saturating_add(c.changed.capacity().saturating_mul(size_of::<String>()));
        if let Some(f) = &c.failure {
            total = total
                .saturating_add(f.kind.capacity())
                .saturating_add(f.message.capacity())
                .saturating_add(opt_cap(f.body.as_ref()));
        }
        if let Some(r) = &c.retry {
            total = total.saturating_add(r.message.capacity());
        }
        for path in &c.changed {
            total = total.saturating_add(path.capacity());
        }
    }
    for part in &a.parts {
        total = total.saturating_add(match part {
            Part::Text { text } => text.heap_bytes(),
            Part::Reasoning { text, .. } => text.retained_bytes(),
            Part::Tool(tool) => tool_part_heap_bytes(tool),
        });
    }
    total
}

fn tool_part_heap_bytes(tool: &ToolPart) -> usize {
    size_of::<ToolPart>()
        .saturating_add(tool.id.len())
        .saturating_add(tool.payload.retained_bytes())
        .saturating_add(tool.files.as_deref().map_or(0, |files| {
            files.len().saturating_mul(size_of::<Attachment>()).saturating_add(
                files.iter().fold(0usize, |acc, f| acc.saturating_add(attachment_heap_bytes(f))),
            )
        }))
}

fn attachment_heap_bytes(a: &Attachment) -> usize {
    a.mime
        .capacity()
        .saturating_add(a.name.capacity())
        .saturating_add(a.bytes.len())
        .saturating_add(opt_cap(a.media.as_ref()))
}

fn notice_heap_bytes(n: &Notice) -> usize {
    let body = match &n.kind {
        NoticeKind::Agent { agent, previous } => {
            agent.capacity().saturating_add(opt_cap(previous.as_ref()))
        }
        NoticeKind::Model { .. } | NoticeKind::Restart => 0,
        NoticeKind::Idle(pair) => pair.as_deref().map_or(0, |pair| {
            std::mem::size_of_val(pair)
                .saturating_add(pair.0.kind.capacity())
                .saturating_add(pair.0.message.capacity())
                .saturating_add(opt_cap(pair.0.body.as_ref()))
        }),
        NoticeKind::Moved { directory, previous } => {
            directory.capacity().saturating_add(opt_cap(previous.as_ref()))
        }
        NoticeKind::Instructions { sources } => sources
            .capacity()
            .saturating_mul(size_of::<String>())
            .saturating_add(
                sources.iter().fold(0usize, |acc, s| acc.saturating_add(s.capacity())),
            ),
        NoticeKind::Finished(f) => opt_cap(f.agent.as_ref())
            .saturating_add(opt_cap(f.data.as_ref()))
            .saturating_add(opt_cap(f.shell.as_ref()))
            .saturating_add(opt_cap(f.child.as_ref())),
        NoticeKind::Job { id, description, body, .. } => id
            .capacity()
            .saturating_add(description.capacity())
            .saturating_add(body.as_deref().map_or(0, str::len)),
        NoticeKind::Text(t) => t.capacity(),
    };
    n.id.capacity().saturating_add(body)
}
