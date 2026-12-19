//! Zero-DOM shared application for `session.{text,reasoning}.{started,ended}` (`Incoming::PartLifecycle`)
//! and `session.usage.updated` (`Incoming::UsageUpdated`), keeping deferred typed payloads only when
//! at least one peer window listens.

use std::borrow::Cow;
use std::cell::Cell;

use opencode_kit::client::{StreamPartLifecycle, StreamUsageUpdated};

use super::tool_progress::{LARGE_RAW_META_DROP_BYTES, null_event_data};
use super::{Done, Heard, StreamEvent};
use crate::App;

impl App {
    /// Applies a zero-DOM `Incoming::PartLifecycle` frame directly against `Transcript` without
    /// constructing a `serde_json::Value` DOM. Retains `lc` in `raw_part_lifecycle` ONLY when
    /// `keep_data` is true for at least one peer window; otherwise drops large final bodies or
    /// encrypted `native` slices off the UI thread.
    pub(super) fn apply_part_lifecycle_shared(
        &mut self,
        lc: StreamPartLifecycle,
        keep_data: bool,
    ) -> Heard {
        let ty = lc.event_type();
        let now = *self.now_ms;
        let is_running = rune::Tracked::untracked(&self.running).contains(&lc.session_id);
        let is_text = lc.kind.is_text();
        let is_ended = lc.kind.is_ended();
        let ordinal = lc.ordinal.map(|o| o as usize);
        let (transcript, child_summary, missed_text) = self
            .transcript_edits
            .edit_part_lifecycle(&mut self.transcripts, &lc, is_running, |t| {
                if lc.text_omitted && is_ended {
                    return (None, (false, true));
                }
                let dirty = t.apply_part_lifecycle_direct(
                    &lc.session_id,
                    &lc.assistant_message_id,
                    is_text,
                    is_ended,
                    ordinal,
                    lc.text.as_deref(),
                    lc.text_phase,
                    now,
                );
                (dirty, (dirty.is_some(), false))
            })
            .map_or((false, false, false), |((applied, missed), cs)| (applied, cs, missed));
        if missed_text && !self.pages.is_fetching_newest(&lc.session_id) {
            self.reload_session(&lc.session_id);
        }
        let (session_id, raw_part_lifecycle) = if keep_data && !lc.text_omitted && !lc.native_omitted {
            (Box::from(lc.session_id.as_str()), Some(Box::new(lc)))
        } else {
            let StreamPartLifecycle {
                session_id,
                text,
                raw_native,
                ..
            } = lc;
            if let Some(body) = text
                && body.len() >= LARGE_RAW_META_DROP_BYTES
            {
                opencode_ui::drop_off_ui(body);
            }
            if let Some(native) = raw_native
                && native.len() >= LARGE_RAW_META_DROP_BYTES
            {
                opencode_ui::drop_off_ui(native);
            }
            (session_id.into_boxed_str(), None)
        };
        Heard::Event(StreamEvent {
            ty: Cow::Borrowed(ty),
            session_id,
            hub_at: None,
            data: null_event_data(),
            raw_progress: None,
            prepared_tool: None,
            raw_delta: None,
            raw_step: None,
            raw_part_lifecycle,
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

    /// Applies a zero-DOM `Incoming::UsageUpdated` frame directly to `SessionInfo.cost` without
    /// constructing a `serde_json::Value` DOM. Retains `usage` in `raw_usage` ONLY when
    /// `keep_data` is true for at least one peer window.
    pub(super) fn apply_usage_updated_shared(
        &mut self,
        usage: StreamUsageUpdated,
        keep_data: bool,
    ) -> Heard {
        let ty = usage.event_type();
        let usage_only = self.usage_updated(&usage.session_id, usage.cost_f64());
        let (session_id, raw_usage) = if keep_data {
            (Box::from(usage.session_id.as_str()), Some(Box::new(usage)))
        } else {
            (usage.session_id.into_boxed_str(), None)
        };
        Heard::Event(StreamEvent {
            ty: Cow::Borrowed(ty),
            session_id,
            hub_at: None,
            data: null_event_data(),
            raw_progress: None,
            prepared_tool: None,
            raw_delta: None,
            raw_step: None,
            raw_part_lifecycle: None,
            raw_usage,
            done: Done {
                usage_only,
                ..Done::default()
            },
            notice: Cell::default(),
            sound: Cell::default(),
        })
    }
}
