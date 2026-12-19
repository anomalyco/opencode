//! Tool lifecycle SSE event application for [`super::Transcript`]: zero-DOM `session.tool.progress`,
//! worker-prepared O(1) [`PreparedToolPayload`] (`session.tool.called`, `session.tool.success`,
//! `session.tool.failed`), and lossless `serde_json::Value` fallback helpers.

use std::sync::Arc;

use serde_json::Value;

use super::Transcript;
use super::super::tool::PreparedToolProgress;
use super::super::{Part, PreparedToolPayload, ToolPayload, ToolStatus, parse_attachments};

impl Transcript {
    /// Zero-DOM fast path for `session.tool.progress` carrying a raw JSON object `meta_raw`
    /// (matches [`Self::apply_from`]'s `"session.tool.progress"` arm, including cold-chunk unpack
    /// and the running-only guard).
    pub fn apply_tool_progress_raw(
        &mut self,
        sid: &str,
        mid: &str,
        id: &str,
        meta_raw: &str,
    ) -> Option<usize> {
        if sid != self.session.as_str() || !meta_raw.trim_start().starts_with('{') {
            return None;
        }
        let unpacked = self.has_cold() && !mid.is_empty() && self.unpack_to_id(mid) > 0;
        let hit = self.assistant_at(mid).and_then(|(msg_at, a)| {
            let updated = a.parts.update_each(|_, p| {
                if let Part::Tool(tool) = p
                    && &*tool.id == id
                    && tool.status == ToolStatus::Running
                {
                    tool.payload.replace_metadata_raw(&tool.name, meta_raw);
                    return true;
                }
                false
            });
            updated.then_some(msg_at)
        });
        if unpacked { Some(0) } else { hit }
    }

    /// Event-owned prepared fast path for `session.tool.progress` carrying a raw JSON object
    /// `meta_raw` and optional pre-scanned [`PreparedToolProgress`]. Consumes `prepared` by value
    /// when a matching running tool call is updated (rebinding `input`, `summary.input`, `ran`,
    /// and `metadata_hash` without re-running `wire_scan` or `scan_output_facts`), leaving
    /// `prepared` untouched for caller-side off-UI drop when no running tool matches, and falling
    /// back losslessly to [`ToolPayload::replace_metadata_raw`] when `prepared` is `None` or on
    /// edge cases.
    pub fn apply_tool_progress_prepared(
        &mut self,
        sid: &str,
        mid: &str,
        id: &str,
        meta_raw: Option<&str>,
        prepared: &mut Option<Arc<PreparedToolProgress>>,
    ) -> Option<usize> {
        if sid != self.session.as_str() {
            return None;
        }
        let has_obj = match meta_raw {
            Some(raw) => raw.trim_start().starts_with('{'),
            None => prepared.is_some(),
        };
        if !has_obj {
            return None;
        }
        let unpacked = self.has_cold() && !mid.is_empty() && self.unpack_to_id(mid) > 0;
        let hit = self.assistant_at(mid).and_then(|(msg_at, a)| {
            let updated = a.parts.update_each(|_, p| {
                if let Part::Tool(tool) = p
                    && &*tool.id == id
                    && tool.status == ToolStatus::Running
                {
                    match (prepared.take(), meta_raw) {
                        (Some(p), raw) => {
                            tool.payload.apply_prepared_progress(&tool.name, p, raw);
                            return true;
                        }
                        (None, Some(raw)) => {
                            tool.payload.replace_metadata_raw(&tool.name, raw);
                            return true;
                        }
                        (None, None) => {}
                    }
                }
                false
            });
            updated.then_some(msg_at)
        });
        if unpacked { Some(0) } else { hit }
    }

    /// Zero-DOM O(1) fast path for worker-prepared `session.tool.input.started`,
    /// `session.tool.called`, `session.tool.success`, and `session.tool.failed` events carrying
    /// pre-scanned summaries, pre-compressed `ColdStr` fields, and pre-parsed file attachments.
    pub fn apply_tool_event_prepared(
        &mut self,
        sid: &str,
        mid: &str,
        id: &str,
        payload: &PreparedToolPayload,
        now: i64,
    ) -> Option<usize> {
        if sid != self.session.as_str() {
            return None;
        }
        let unpacked = self.has_cold() && !mid.is_empty() && self.unpack_to_id(mid) > 0;
        let hit = match payload {
            PreparedToolPayload::InputStarted(called) => self.with_assistant_mut(mid, |a| {
                if !a
                    .parts
                    .iter()
                    .any(|p| matches!(p, Part::Tool(t) if &*t.id == id))
                {
                    let name = called.wire_name.as_deref().unwrap_or("");
                    let tp = ToolPayload::from_prepared_input_started(name, called);
                    a.push_part(Part::tool(id, name, ToolStatus::Pending, Vec::new(), tp));
                }
            }),
            PreparedToolPayload::Called(called) => self.with_assistant_mut(mid, |a| {
                match a
                    .parts
                    .iter()
                    .position(|p| matches!(p, Part::Tool(t) if &*t.id == id))
                {
                    Some(pi) => {
                        a.parts.update(pi, |part| {
                            if let Part::Tool(tool) = part {
                                tool.status = ToolStatus::Running;
                                // `packages/client/src/solid/data.ts:1254-1261`: record when the tool began running.
                                tool.payload.set_prepared_called(&tool.name, called, now);
                            }
                        });
                    }
                    None => {
                        let name = called.wire_name.as_deref().unwrap_or("");
                        let tp = ToolPayload::from_prepared_called(name, called, now);
                        a.push_part(Part::tool(id, name, ToolStatus::Running, Vec::new(), tp));
                    }
                }
            }),
            PreparedToolPayload::Finished(finish) => self.with_assistant_mut(mid, |a| {
                a.parts.update_each(|_, p| {
                    if let Part::Tool(tool) = p
                        && &*tool.id == id
                    {
                        tool.status = if finish.ok {
                            ToolStatus::Completed
                        } else {
                            ToolStatus::Error
                        };
                        tool.payload.apply_prepared_finish(&tool.name, finish);
                        if !finish.files.is_empty() {
                            tool.set_files(finish.files.clone());
                        }
                        return true;
                    }
                    false
                });
            }),
        };
        if unpacked { Some(0) } else { hit }
    }

    pub(super) fn apply_tool_started_or_called(
        &mut self,
        mid: &str,
        ty: &str,
        d: &Value,
        now: i64,
    ) -> Option<usize> {
        self.with_assistant_mut(mid, |a| {
            let id = d["id"].as_str().unwrap_or("");
            let called = ty == "session.tool.called";
            match a
                .parts
                .iter()
                .position(|p| matches!(p, Part::Tool(t) if &*t.id == id))
            {
                Some(pi) if called => {
                    a.parts.update(pi, |part| {
                        if let Part::Tool(tool) = part {
                            tool.status = ToolStatus::Running;
                            // `packages/client/src/solid/data.ts:1254-1261`: record when the tool began running.
                            tool.payload.set_called(&tool.name, &d["input"], now);
                        }
                    });
                }
                Some(_) => {}
                None => {
                    let name = d["name"].as_str().unwrap_or("");
                    let payload = ToolPayload::from_values(
                        name,
                        &d["input"],
                        &Value::Null,
                        None,
                        None,
                        called.then_some(now),
                    );
                    a.push_part(Part::tool(
                        id,
                        name,
                        if called {
                            ToolStatus::Running
                        } else {
                            ToolStatus::Pending
                        },
                        Vec::new(),
                        payload,
                    ));
                }
            }
        })
    }

    pub(super) fn apply_tool_progress_value(&mut self, mid: &str, d: &Value) -> Option<usize> {
        let (msg_at, a) = self.assistant_at(mid)?;
        let id = d["id"].as_str().unwrap_or("");
        let hit = a.parts.update_each(|_, p| {
            // Progress counts only while the call runs, as the official reducer takes it:
            // a late report never rewrites a finished call (a completed script reading
            // as backgrounded).
            if let Part::Tool(tool) = p
                && &*tool.id == id
                && tool.status == ToolStatus::Running
                && d["metadata"].is_object()
            {
                tool.payload.replace_metadata(&tool.name, &d["metadata"]);
                return true;
            }
            false
        });
        hit.then_some(msg_at)
    }

    pub(super) fn apply_tool_finished_value(
        &mut self,
        mid: &str,
        ty: &str,
        d: &Value,
    ) -> Option<usize> {
        self.with_assistant_mut(mid, |a| {
            let id = d["id"].as_str().unwrap_or("");
            let ok = ty == "session.tool.success";
            a.parts.update_each(|_, p| {
                if let Part::Tool(tool) = p
                    && &*tool.id == id
                {
                    tool.status = if ok {
                        ToolStatus::Completed
                    } else {
                        ToolStatus::Error
                    };
                    tool.payload.finish_call(
                        &tool.name,
                        d["metadata"].is_object().then_some(&d["metadata"]),
                        (!ok).then_some(&d["error"]),
                        &d["content"],
                    );
                    let got = parse_attachments(&d["content"]);
                    if !got.is_empty() {
                        tool.set_files(got);
                    }
                    return true;
                }
                false
            });
        })
    }
}