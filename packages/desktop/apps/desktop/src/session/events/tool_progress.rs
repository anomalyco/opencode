//! Zero-DOM `session.tool.progress` and worker-prepared `session.tool.{called,success,failed}`
//! shared application, deferred lossless cross-window `Value` materialization, fallback metadata
//! stripping, and deduplicated `Heard` heap accounting for `memory.breakdown`.

use std::borrow::Cow;
use std::cell::Cell;
#[cfg(feature = "perf-monitor")]
use std::collections::HashSet;
#[cfg(feature = "perf-monitor")]
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

#[cfg(feature = "perf-monitor")]
use opencode_kit::client::{Incoming, StreamPartLifecycle, StreamUsageUpdated};
use opencode_kit::client::{EventLocation, PreparedToolEvent, StreamDelta, StreamStep};
use opencode_kit::model::PreparedToolProgress;
use serde_json::{Map, Value};

use super::{Done, Heard, StreamEvent};
#[cfg(feature = "perf-monitor")]
use crate::pickers;
use crate::{App, Source};

pub(super) const LARGE_RAW_META_DROP_BYTES: usize = 64 * 1024;

static NULL_EVENT_DATA: OnceLock<Arc<Value>> = OnceLock::new();

#[inline]
pub(super) fn null_event_data() -> Arc<Value> {
    Arc::clone(NULL_EVENT_DATA.get_or_init(|| Arc::new(Value::Null)))
}

#[inline]
pub(super) fn is_null_event_data(data: &Arc<Value>) -> bool {
    NULL_EVENT_DATA
        .get()
        .is_some_and(|shared| Arc::ptr_eq(data, shared))
}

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

    #[cfg(feature = "perf-monitor")]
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

    #[cfg(feature = "perf-monitor")]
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
            && (ev.raw_data.as_ref().is_some_and(|r| r.len() >= LARGE_RAW_META_DROP_BYTES)
                || ev.payload.as_ref().is_some_and(|p| p.heap_bytes() >= LARGE_RAW_META_DROP_BYTES))
        {
            opencode_ui::drop_off_ui(ev);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ToolWantsKey {
    plugins_id: u64,
    plugins_ver: u64,
    contrib_epoch: u64,
    plugin_epoch: u64,
    running_vms: u32,
    running_events_len: usize,
    source_id: u64,
    checkout_ver: u64,
    route_ver: u64,
    tabs_ver: u64,
    settings_screen_ver: u64,
    settings_pages_ver: u64,
    home_state_ver: u64,
    servers_ver: u64,
}

/// Per-window cached flags for whether a running/dormant plugin or fixture recorder wants full
/// JSON `Value` payloads materialized for zero-DOM SSE event families.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EventDataWants {
    pub tool_progress_meta: bool,
    pub tool_event_data: bool,
    pub delta_data: bool,
    pub step_data: bool,
    pub part_lifecycle_data: bool,
    pub usage_data: bool,
}

impl EventDataWants {
    pub(crate) const ALL: Self = Self {
        tool_progress_meta: true,
        tool_event_data: true,
        delta_data: true,
        step_data: true,
        part_lifecycle_data: true,
        usage_data: true,
    };

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) const fn raw_stream_mask(self) -> u8 {
        use opencode_kit::client::SseStreamFilter;
        (if self.tool_progress_meta { SseStreamFilter::TOOL_PROGRESS_META } else { 0 })
            | (if self.tool_event_data { SseStreamFilter::TOOL_EVENT_DATA } else { 0 })
            | (if self.part_lifecycle_data { SseStreamFilter::PART_LIFECYCLE_DATA } else { 0 })
    }
}

/// Server-checkout-independent plugin listener stamp for propagating `SseStreamFilter` raw-data
/// wants to parked servers only when plugins or the desired server change.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct PluginWantsStamp(ToolWantsKey);

#[cfg(not(target_arch = "wasm32"))]
impl PluginWantsStamp {
    #[inline]
    pub(crate) fn capture(app: &App) -> Self {
        let mut key = ToolWantsKey::capture(app);
        key.source_id = 0;
        Self(key)
    }
}

/// Per-window O(1) cache for [`EventDataWants`] so `peer::heard` and `apply_shared` read cached
/// booleans instead of scanning dormant/running plugin event prefixes on every frame.
#[derive(Default)]
struct ToolWantsCache {
    entry: Cell<Option<(ToolWantsKey, EventDataWants)>>,
}

static TOOL_WANTS_CACHE: opencode_kernel::Slot<ToolWantsCache> = opencode_kernel::Slot::new();

impl ToolWantsKey {
    #[inline]
    fn capture(app: &App) -> Self {
        let plugins_id = rune::Tracked::id(&app.plugins);
        let plugins_ver = rune::Tracked::version(&app.plugins);
        let contrib_epoch = crate::plugin_host::contrib::epoch();
        let plugin_epoch = crate::plugin_host::epoch();
        let running_vms = crate::plugin_host::runtime::lifecycle::running_vm_count(app);
        if running_vms == 0 {
            return Self {
                plugins_id,
                plugins_ver,
                contrib_epoch,
                plugin_epoch,
                running_vms: 0,
                running_events_len: 0,
                source_id: 0,
                checkout_ver: 0,
                route_ver: 0,
                tabs_ver: 0,
                settings_screen_ver: 0,
                settings_pages_ver: 0,
                home_state_ver: 0,
                servers_ver: 0,
            };
        }
        let running_events_len = rune::Tracked::untracked(&app.plugins)
            .running()
            .fold(0usize, |acc, (_, p)| acc.saturating_add(p.half.events.borrow().len()));
        Self {
            plugins_id,
            plugins_ver,
            contrib_epoch,
            plugin_epoch,
            running_vms,
            running_events_len,
            source_id: rune::Tracked::id(&app.source),
            checkout_ver: app.checkout.version(),
            route_ver: rune::Tracked::version(&app.route),
            tabs_ver: rune::Tracked::version(&app.tabs),
            settings_screen_ver: app.kernel.slots.version(&crate::settings::SETTINGS_SCREEN),
            settings_pages_ver: app.kernel.slots.version(&crate::settings::SETTINGS_PAGES),
            home_state_ver: app.kernel.slots.version(&crate::projects::HOME_STATE),
            servers_ver: crate::servers::runtime::version(),
        }
    }
}

fn compute_event_data_wants(app: &App) -> EventDataWants {
    let tool_progress_meta =
        crate::plugin_host::wants_event_for_active_server(app, "session.tool.progress");
    let tool_event_data = [
        "session.tool.input.started",
        "session.tool.called",
        "session.tool.success",
        "session.tool.failed",
    ]
    .into_iter()
    .any(|ty| crate::plugin_host::wants_event_for_active_server(app, ty));
    let delta_data = ["session.text.delta", "session.reasoning.delta"]
        .into_iter()
        .any(|ty| crate::plugin_host::wants_event_for_active_server(app, ty));
    let step_data =
        crate::plugin_host::wants_event_for_active_server(app, "session.step.streamed");
    let part_lifecycle_data = [
        "session.text.started",
        "session.text.ended",
        "session.reasoning.started",
        "session.reasoning.ended",
    ]
    .into_iter()
    .any(|ty| crate::plugin_host::wants_event_for_active_server(app, ty));
    let usage_data =
        crate::plugin_host::wants_event_for_active_server(app, "session.usage.updated");
    EventDataWants {
        tool_progress_meta,
        tool_event_data,
        delta_data,
        step_data,
        part_lifecycle_data,
        usage_data,
    }
}

impl App {
    /// O(1) cached [`EventDataWants`] for this window on the checked-out server; initializes the
    /// untracked per-window cache slot on first call.
    pub(crate) fn event_data_wants_cached(&mut self) -> EventDataWants {
        if matches!(rune::Tracked::untracked(&self.source), Source::Fixture) {
            return EventDataWants::ALL;
        }
        let key = ToolWantsKey::capture(self);
        if let Some((cached, wants)) = self
            .kernel
            .slots
            .try_untracked(&TOOL_WANTS_CACHE)
            .and_then(|slot| slot.entry.get())
            && cached == key
        {
            return wants;
        }
        let wants = compute_event_data_wants(self);
        self.kernel
            .slots
            .get_or_default_untracked(&TOOL_WANTS_CACHE)
            .entry
            .set(Some((key, wants)));
        wants
    }

    fn event_data_wants_ref(&self) -> EventDataWants {
        if matches!(rune::Tracked::untracked(&self.source), Source::Fixture) {
            return EventDataWants::ALL;
        }
        let key = ToolWantsKey::capture(self);
        if let Some(slot) = self.kernel.slots.try_untracked(&TOOL_WANTS_CACHE) {
            if let Some((cached, wants)) = slot.entry.get()
                && cached == key
            {
                return wants;
            }
            let wants = compute_event_data_wants(self);
            slot.entry.set(Some((key, wants)));
            return wants;
        }
        compute_event_data_wants(self)
    }

    /// Whether this window needs full `session.tool.progress` metadata (either fixture recording,
    /// a dormant plugin subscription, or a currently running plugin listening on the checked-out
    /// server).
    pub(crate) fn wants_tool_progress_meta(&self) -> bool {
        self.event_data_wants_ref().tool_progress_meta
    }

    /// Whether this window needs lossless raw wire JSON for `session.tool.{called,success,failed}`
    /// events (either fixture recording, a dormant plugin subscription, or a currently running
    /// plugin listening on the checked-out server).
    pub(crate) fn wants_tool_event_data(&self) -> bool {
        self.event_data_wants_ref().tool_event_data
    }

    /// Whether this window needs materialized wire JSON for `session.text.delta` or
    /// `session.reasoning.delta` events.
    pub(crate) fn wants_delta_data(&self) -> bool {
        self.event_data_wants_ref().delta_data
    }

    /// Whether this window needs materialized wire JSON for `session.step.streamed` events.
    pub(crate) fn wants_step_data(&self) -> bool {
        self.event_data_wants_ref().step_data
    }

    /// Whether this window needs materialized wire JSON for
    /// `session.{text,reasoning}.{started,ended}` events.
    pub(crate) fn wants_part_lifecycle_data(&self) -> bool {
        self.event_data_wants_ref().part_lifecycle_data
    }

    /// Whether this window needs materialized wire JSON for `session.usage.updated` events.
    pub(crate) fn wants_usage_data(&self) -> bool {
        self.event_data_wants_ref().usage_data
    }

    /// Applies a zero-DOM `Incoming::Delta` frame directly against `Transcript` without
    /// constructing a `serde_json::Value` tree. Retains `delta` in `raw_delta` ONLY when
    /// `keep_delta_data` is true for at least one peer window.
    pub(super) fn apply_delta_shared(
        &mut self,
        delta: StreamDelta,
        keep_delta_data: bool,
    ) -> Heard {
        let ty = delta.event_type();
        let now = *self.now_ms;
        let is_running = rune::Tracked::untracked(&self.running).contains(&delta.session_id);
        let want_text = delta.kind.is_text();
        let ordinal = delta.ordinal.map(|o| o as usize);
        let ((transcript, reread), child_summary) = self
            .transcript_edits
            .edit_delta_with_gap(&mut self.transcripts, &delta, is_running, |t, gapped| {
                let (dirty, reread) = match gapped {
                    Some(gapped) => t.apply_caught_delta_direct(
                        &delta.session_id,
                        &delta.assistant_message_id,
                        want_text,
                        ordinal,
                        &delta.delta,
                        now,
                        gapped,
                    ),
                    None => (
                        t.apply_delta_direct(
                            &delta.session_id,
                            &delta.assistant_message_id,
                            want_text,
                            ordinal,
                            &delta.delta,
                            now,
                        ),
                        false,
                    ),
                };
                (dirty, (dirty.is_some(), reread))
            })
            .unwrap_or(((false, false), false));
        if reread {
            self.reload_session(&delta.session_id);
        }
        let hub_at = want_text
            .then(|| delta.hub_at_us.and_then(opencode_kit::client::heard_at_us))
            .flatten();
        let (session_id, raw_delta) = if keep_delta_data {
            (Box::from(delta.session_id.as_str()), Some(Box::new(delta)))
        } else {
            let StreamDelta { session_id, delta: text, .. } = delta;
            if text.len() >= LARGE_RAW_META_DROP_BYTES {
                opencode_ui::drop_off_ui(text);
            }
            (session_id.into_boxed_str(), None)
        };
        Heard::Event(StreamEvent {
            ty: Cow::Borrowed(ty),
            session_id,
            hub_at,
            data: null_event_data(),
            raw_progress: None,
            prepared_tool: None,
            raw_delta,
            raw_step: None,
            raw_part_lifecycle: None,
            raw_usage: None,
            done: Done {
                transcript,
                child_summary,
                ..Done::default()
            },
            notice: Cell::default(),
            sound: Cell::default(),
        })
    }

    /// Applies a zero-DOM `Incoming::StepStreamed` frame directly against `Transcript` without
    /// constructing a `serde_json::Value` tree. Retains `step` in `raw_step` ONLY when
    /// `keep_step_data` is true for at least one peer window.
    pub(super) fn apply_step_streamed_shared(
        &mut self,
        step: StreamStep,
        keep_step_data: bool,
    ) -> Heard {
        let ty = step.event_type();
        let streamed = step.event_created.unwrap_or(*self.now_ms);
        let is_running = rune::Tracked::untracked(&self.running).contains(&step.session_id);
        let (transcript, child_summary) = self
            .transcript_edits
            .edit_event(
                &mut self.transcripts,
                &step.session_id,
                ty,
                &Value::Null,
                is_running,
                |t| {
                    let dirty = t.apply_step_streamed_direct(
                        &step.session_id,
                        &step.assistant_message_id,
                        streamed,
                    );
                    (dirty, dirty.is_some())
                },
            )
            .unwrap_or((false, false));
        let hub_at = step.hub_at_us.and_then(opencode_kit::client::heard_at_us);
        let (session_id, raw_step) = if keep_step_data {
            (Box::from(step.session_id.as_str()), Some(Box::new(step)))
        } else {
            (step.session_id.into_boxed_str(), None)
        };
        Heard::Event(StreamEvent {
            ty: Cow::Borrowed(ty),
            session_id,
            hub_at,
            data: null_event_data(),
            raw_progress: None,
            prepared_tool: None,
            raw_delta: None,
            raw_step,
            raw_part_lifecycle: None,
            raw_usage: None,
            done: Done {
                transcript,
                child_summary,
                ..Done::default()
            },
            notice: Cell::default(),
            sound: Cell::default(),
        })
    }

    /// Applies a zero-DOM `Incoming::ToolProgress` frame directly against `Transcript` without
    /// constructing a `serde_json::Value` tree. When `keep_meta` is true (at least one window on
    /// this peer may listen), retains only the compact `Arc<str>` in `raw_progress` for lazy
    /// per-window materialization; otherwise drops `raw_metadata` immediately (off-UI if large).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_tool_progress_shared(
        &mut self,
        session_id: String,
        assistant_message_id: String,
        id: String,
        location: Option<EventLocation>,
        raw_metadata: Option<Arc<str>>,
        mut prepared: Option<Arc<PreparedToolProgress>>,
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
                    let (len_before, cold_before) = (t.messages.len(), t.cold_chunks().len());
                    let dirty = t.apply_tool_progress_prepared(
                        &session_id,
                        &assistant_message_id,
                        &id,
                        raw_metadata.as_deref(),
                        &mut prepared,
                    );
                    // `session.tool.progress` only updates a running tool's metadata; parent
                    // subagent cards read only message headers, tool status, and `summary.input`,
                    // so only structural edits (such as unpacking a cold chunk) can change them.
                    let structural =
                        t.messages.len() != len_before || t.cold_chunks().len() != cold_before;
                    (dirty, (dirty.is_some(), structural))
                },
            )
            .map_or((false, false), |((dirty, structural), cs)| (dirty, cs && structural));
        if let Some(leftover) = prepared
            && (raw_metadata.as_ref().is_some_and(|r| r.len() >= LARGE_RAW_META_DROP_BYTES)
                || leftover.heap_bytes() >= LARGE_RAW_META_DROP_BYTES)
        {
            opencode_ui::drop_off_ui(leftover);
        }
        let done = Done {
            transcript,
            child_summary,
            ..Done::default()
        };
        let raw_progress = match (keep_meta, raw_metadata) {
            (true, Some(raw_metadata)) => Some(Box::new(RawToolProgress {
                assistant_message_id,
                id,
                location,
                raw_metadata: Some(raw_metadata),
            })),
            (_, Some(raw_metadata)) => {
                if raw_metadata.len() >= LARGE_RAW_META_DROP_BYTES {
                    opencode_ui::drop_off_ui(raw_metadata);
                }
                None
            }
            (_, None) => None,
        };
        Heard::Event(StreamEvent {
            ty: Cow::Borrowed("session.tool.progress"),
            session_id: session_id.into_boxed_str(),
            hub_at: None,
            data: null_event_data(),
            raw_progress,
            prepared_tool: None,
            raw_delta: None,
            raw_step: None,
            raw_part_lifecycle: None,
            raw_usage: None,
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
        let (transcript, child_summary, missed_payload) = self
            .transcript_edits
            .edit_event(
                &mut self.transcripts,
                &ev.session_id,
                ty,
                &Value::Null,
                is_running,
                |t| match &ev.payload {
                    Some(payload) => {
                        let dirty = t.apply_tool_event_prepared(
                            &ev.session_id,
                            &ev.assistant_message_id,
                            &ev.id,
                            payload,
                            now,
                        );
                        (dirty, (dirty.is_some(), false))
                    }
                    None => (None, (false, true)),
                },
            )
            .map_or((false, false, false), |((applied, missed), cs)| (applied, cs, missed));
        if missed_payload && !self.pages.is_fetching_newest(&ev.session_id) {
            self.reload_session(&ev.session_id);
        }
        let done = Done {
            transcript,
            child_summary,
            ..Done::default()
        };
        let session_id = Box::from(ev.session_id.as_str());
        let data = Arc::new(ev.lightweight_event_data());
        let prepared_tool = if keep_tool_event_data {
            Some(Box::new(RawPreparedTool::new(ev)))
        } else {
            if ev.raw_data.as_ref().is_some_and(|r| r.len() >= LARGE_RAW_META_DROP_BYTES)
                || ev.payload.as_ref().is_some_and(|p| p.heap_bytes() >= LARGE_RAW_META_DROP_BYTES)
            {
                opencode_ui::drop_off_ui(ev);
            }
            None
        };
        Heard::Event(StreamEvent {
            ty: Cow::Borrowed(ty),
            session_id,
            hub_at: None,
            data,
            raw_progress: None,
            prepared_tool,
            raw_delta: None,
            raw_step: None,
            raw_part_lifecycle: None,
            raw_usage: None,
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

#[cfg(feature = "perf-monitor")]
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
                let ty_bytes = match &e.ty {
                    Cow::Owned(s) => s.capacity(),
                    Cow::Borrowed(_) => 0,
                };
                ty_bytes
                    .saturating_add(e.session_id.len())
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
                    .saturating_add(e.raw_delta.as_deref().map_or(0, |d| {
                        std::mem::size_of::<StreamDelta>().saturating_add(d.heap_bytes())
                    }))
                    .saturating_add(e.raw_step.as_deref().map_or(0, |s| {
                        std::mem::size_of::<StreamStep>().saturating_add(s.heap_bytes())
                    }))
                    .saturating_add(e.raw_part_lifecycle.as_deref().map_or(0, |lc| {
                        std::mem::size_of::<StreamPartLifecycle>()
                            .saturating_add(lc.heap_bytes_dedup(seen))
                    }))
                    .saturating_add(e.raw_usage.as_deref().map_or(0, |u| {
                        std::mem::size_of::<StreamUsageUpdated>().saturating_add(u.heap_bytes())
                    }))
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
#[cfg(feature = "perf-monitor")]
pub(crate) fn rc_heard_bytes(h: &Rc<Heard>, seen: &mut HashSet<usize>) -> usize {
    if seen.insert(Rc::as_ptr(h) as usize) {
        std::mem::size_of::<Heard>().saturating_add(h.heap_bytes_dedup(seen))
    } else {
        0
    }
}