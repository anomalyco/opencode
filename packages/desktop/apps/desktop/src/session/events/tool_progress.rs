//! Zero-DOM `session.tool.progress` and worker-prepared `session.tool.{called,success,failed}`
//! shared application, deferred lossless cross-window `Value` materialization, fallback metadata
//! stripping, and deduplicated `Heard` heap accounting for `memory.breakdown`.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use opencode_kit::client::{EventLocation, Incoming, PreparedToolEvent};
use serde_json::{Map, Value};

use super::{Done, Heard, StreamEvent};
use crate::{App, Source, pickers};

const LARGE_RAW_META_DROP_BYTES: usize = 64 * 1024;

/// Deferred raw `session.tool.progress` payload carried on [`StreamEvent`] when at least one
/// window sharing the server peer may need full plugin or fixture event data. Each window
/// materializes a `serde_json::Value` lazily only if its own `plugin_host` (running on the active
/// server or dormant) or fixture recorder actually listens, avoiding `Value` DOM allocation or
/// retention inside `Heard`.
pub struct RawToolProgress {
    assistant_message_id: String,
    id: String,
    location: Option<EventLocation>,
    raw_metadata: Option<Arc<str>>,
}

impl RawToolProgress {
    /// Lazily constructs the full `session.tool.progress` `data` object for a listening window.
    /// Returns `None` instead of fabricating `"metadata": null` if `raw_metadata` cannot parse.
    pub(super) fn materialize_data(&self, session_id: &str) -> Option<Value> {
        let raw_metadata = self.raw_metadata.as_deref()?;
        let meta_val = opencode_kit::json::from_str::<Value>(raw_metadata).ok()?;
        let mut map = Map::with_capacity(4 + usize::from(self.location.is_some()));
        map.insert("sessionID".to_owned(), Value::String(session_id.to_owned()));
        map.insert(
            "assistantMessageID".to_owned(),
            Value::String(self.assistant_message_id.clone()),
        );
        map.insert("id".to_owned(), Value::String(self.id.clone()));
        map.insert("metadata".to_owned(), meta_val);
        if let Some(loc_in) = &self.location {
            let mut loc = Map::with_capacity(1 + usize::from(loc_in.workspace_id.is_some()));
            loc.insert(
                "directory".to_owned(),
                Value::String(loc_in.directory.clone()),
            );
            if let Some(ws) = &loc_in.workspace_id {
                loc.insert("workspaceID".to_owned(), Value::String(ws.clone()));
            }
            map.insert("eventLocation".to_owned(), Value::Object(loc));
        }
        Some(Value::Object(map))
    }

    fn heap_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        let meta = self.raw_metadata.as_ref().map_or(0, |arc| {
            if seen.insert(Arc::as_ptr(arc).cast::<()>() as usize) {
                arc.len()
            } else {
                0
            }
        });
        std::mem::size_of::<Self>()
            .saturating_add(self.assistant_message_id.capacity())
            .saturating_add(self.id.capacity())
            .saturating_add(self.location.as_ref().map_or(0, EventLocation::heap_bytes))
            .saturating_add(meta)
    }
}

impl Drop for RawToolProgress {
    fn drop(&mut self) {
        if let Some(raw) = self.raw_metadata.take()
            && raw.len() >= LARGE_RAW_META_DROP_BYTES
        {
            opencode_ui::drop_off_ui(raw);
        }
    }
}

/// Deferred lossless `PreparedToolEvent` wrapper carried on [`StreamEvent`] ONLY when at least one
/// peer window has a running/dormant plugin or fixture listener for tool lifecycle events; drops
/// large raw payloads off the UI thread.
pub struct RawPreparedTool(Option<Arc<PreparedToolEvent>>);

impl RawPreparedTool {
    fn new(ev: Arc<PreparedToolEvent>) -> Self {
        Self(Some(ev))
    }

    pub(super) fn materialize_full_data(&self) -> Option<Value> {
        self.0.as_ref()?.materialize_full_data()
    }

    fn heap_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        std::mem::size_of::<Self>().saturating_add(
            self.0
                .as_ref()
                .map_or(0, |ev| PreparedToolEvent::heap_bytes_dedup(ev, seen)),
        )
    }
}

impl Drop for RawPreparedTool {
    fn drop(&mut self) {
        if let Some(ev) = self.0.take()
            && ev
                .raw_data
                .as_ref()
                .is_some_and(|r| r.len() >= LARGE_RAW_META_DROP_BYTES)
        {
            opencode_ui::drop_off_ui(ev);
        }
    }
}

impl App {
    /// Whether this window needs full `session.tool.progress` metadata (either fixture recording,
    /// a dormant plugin subscription, or a currently running plugin listening on the checked-out
    /// server).
    pub(crate) fn wants_tool_progress_meta(&self) -> bool {
        matches!(rune::Tracked::untracked(&self.source), Source::Fixture)
            || crate::plugin_host::wants_event_for_active_server(self, "session.tool.progress")
    }

    /// Whether this window needs lossless raw wire JSON for `session.tool.{called,success,failed}`
    /// events (either fixture recording, a dormant plugin subscription, or a currently running
    /// plugin listening on the checked-out server).
    pub(crate) fn wants_tool_event_data(&self) -> bool {
        matches!(rune::Tracked::untracked(&self.source), Source::Fixture)
            || [
                "session.tool.called",
                "session.tool.success",
                "session.tool.failed",
            ]
            .into_iter()
            .any(|ty| crate::plugin_host::wants_event_for_active_server(self, ty))
    }

    /// Applies a zero-DOM `Incoming::ToolProgress` frame directly against `Transcript` without
    /// constructing a `serde_json::Value` tree. When `keep_meta` is true (at least one window on
    /// this peer may listen), retains only the compact `Arc<str>` in `raw_progress` for lazy
    /// per-window materialization; otherwise drops `raw_metadata` immediately (off-UI if large).
    pub(super) fn apply_tool_progress_shared(
        &mut self,
        session_id: String,
        assistant_message_id: String,
        id: String,
        location: Option<EventLocation>,
        raw_metadata: Arc<str>,
        keep_meta: bool,
    ) -> Heard {
        let is_running = rune::Tracked::untracked(&self.running).contains(&session_id);
        let (transcript, child_summary) = self
            .transcript_edits
            .edit_event(
                &mut self.transcripts,
                &session_id,
                "session.tool.progress",
                &Value::Null,
                is_running,
                |t| {
                    let dirty = t.apply_tool_progress_raw(
                        &session_id,
                        &assistant_message_id,
                        &id,
                        &raw_metadata,
                    );
                    (dirty, dirty.is_some())
                },
            )
            .unwrap_or((false, false));
        let done = Done {
            transcript,
            child_summary,
            ..Done::default()
        };
        let mut map = Map::with_capacity(1);
        map.insert("sessionID".to_owned(), Value::String(session_id));
        let raw_progress = if keep_meta {
            Some(Box::new(RawToolProgress {
                assistant_message_id,
                id,
                location,
                raw_metadata: Some(raw_metadata),
            }))
        } else {
            if raw_metadata.len() >= LARGE_RAW_META_DROP_BYTES {
                opencode_ui::drop_off_ui(raw_metadata);
            }
            None
        };
        Heard::Event(StreamEvent {
            ty: "session.tool.progress".to_owned(),
            data: Arc::new(Value::Object(map)),
            raw_progress,
            prepared_tool: None,
            done,
            notice: Cell::default(),
            sound: Cell::default(),
        })
    }

    /// Applies a worker-prepared `Incoming::ToolEvent` (`session.tool.called`,
    /// `session.tool.success`, `session.tool.failed`) directly against `Transcript` without
    /// building a full `serde_json::Value` tree or compressing `ColdStr` on the UI thread.
    /// Retains the lossless wire `raw_data` ONLY when `keep_tool_event_data` is true for at least
    /// one peer window; otherwise drops `ev` immediately (off-UI if large).
    pub(super) fn apply_tool_event_shared(
        &mut self,
        ev: Arc<PreparedToolEvent>,
        keep_tool_event_data: bool,
    ) -> Heard {
        let ty = ev.event_type();
        let now = *self.now_ms;
        let is_running = rune::Tracked::untracked(&self.running).contains(&ev.session_id);
        let (transcript, child_summary) = self
            .transcript_edits
            .edit_event(
                &mut self.transcripts,
                &ev.session_id,
                ty,
                &Value::Null,
                is_running,
                |t| {
                    let dirty = t.apply_tool_event_prepared(
                        &ev.session_id,
                        &ev.assistant_message_id,
                        &ev.id,
                        &ev.payload,
                        now,
                    );
                    (dirty, dirty.is_some())
                },
            )
            .unwrap_or((false, false));
        let done = Done {
            transcript,
            child_summary,
            ..Done::default()
        };
        let data = Arc::new(ev.lightweight_event_data());
        let prepared_tool = if keep_tool_event_data {
            Some(Box::new(RawPreparedTool::new(ev)))
        } else {
            if ev
                .raw_data
                .as_ref()
                .is_some_and(|r| r.len() >= LARGE_RAW_META_DROP_BYTES)
            {
                opencode_ui::drop_off_ui(ev);
            }
            None
        };
        Heard::Event(StreamEvent {
            ty: ty.to_owned(),
            data,
            raw_progress: None,
            prepared_tool,
            done,
            notice: Cell::default(),
            sound: Cell::default(),
        })
    }
}

/// Strips the large `metadata` subtree out of a fallback `Incoming::Event`
/// `session.tool.progress` payload after `apply_event_shared` when no window on the peer
/// needs it, offloading the dropped `Value` off the UI thread.
pub(super) fn strip_tool_progress_metadata(data: &mut Value, keep_meta: bool) {
    if keep_meta {
        return;
    }
    if let Some(map) = data.as_object_mut()
        && let Some(old_meta) = map.remove("metadata")
        && !old_meta.is_null()
    {
        opencode_ui::drop_off_ui(old_meta);
    }
}

impl Heard {
    /// Approximate heap bytes owned by this applied stream item (excluding `Rc` header).
    fn heap_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        match self {
            Self::Event(e) => {
                let data_bytes = if seen.insert(Arc::as_ptr(&e.data) as usize) {
                    std::mem::size_of::<Value>()
                        .saturating_add(opencode_kit::json::value_heap_bytes_capped(&e.data, 65_536))
                } else {
                    0
                };
                e.ty.capacity()
                    .saturating_add(data_bytes)
                    .saturating_add(
                        e.raw_progress
                            .as_deref()
                            .map_or(0, |raw| raw.heap_bytes_dedup(seen)),
                    )
                    .saturating_add(
                        e.prepared_tool
                            .as_deref()
                            .map_or(0, |ev| ev.heap_bytes_dedup(seen)),
                    )
                    .saturating_add(
                        e.done
                            .deleted
                            .capacity()
                            .saturating_mul(std::mem::size_of::<String>()),
                    )
                    .saturating_add(
                        e.done
                            .deleted
                            .iter()
                            .fold(0usize, |a, s| a.saturating_add(s.capacity())),
                    )
                    .saturating_add(
                        e.done
                            .deleted_parent
                            .as_ref()
                            .map_or(0, String::capacity),
                    )
                    .saturating_add(
                        e.done
                            .selected
                            .as_ref()
                            .map_or(0, |_| std::mem::size_of::<pickers::SelectedEvent>()),
                    )
            }
            Self::Message(m) => {
                std::mem::size_of::<Incoming>().saturating_add(m.heap_bytes_dedup(seen))
            }
        }
    }
}

/// Deduplicated heap bytes for one `Rc<Heard>` across `Member::heard` and `STREAM_BACKLOG`.
pub(crate) fn rc_heard_bytes(h: &Rc<Heard>, seen: &mut HashSet<usize>) -> usize {
    if seen.insert(Rc::as_ptr(h) as usize) {
        std::mem::size_of::<Heard>().saturating_add(h.heap_bytes_dedup(seen))
    } else {
        0
    }
}