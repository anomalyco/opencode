//! Worker-side prepared tool SSE payloads (`session.tool.called`, `session.tool.progress`,
//! `session.tool.success`, `session.tool.failed`): streaming `content` / `error` parsing,
//! `wire_scan` summary extraction, dead-member splicing, and `ColdStr` compression (`zstd --fast=1`
//! native / `flate2` `wasm32`) run off the UI poll loop so the UI thread installs [`ToolPayload`]
//! in O(1) without `json_or_null` re-serialization, UI-thread `wire_scan`, or UI-thread
//! compression.

use std::fmt;
use std::sync::Arc;

use serde::de::{self, Deserializer as _, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

use super::output_scan::OutputFacts;
use super::summary::{InputScanResult, MetaSummaryBuilder};
use super::{ColdStr, PayloadTail, ToolPayload, ToolPayloadInner, calls_scan, wire_scan};
use crate::model::Attachment;
use crate::model::attachment::{WireOptFileFields, parse_attachment_fields};
use crate::model::parse::lenient::{Atom, KeyStr, drain_seq, hash64_tool_parts};

/// Worker-prepared `session.tool.called` payload: `input` already scanned and `ColdStr`-compressed
/// off the UI poll loop so `Transcript::apply_tool_event_prepared` installs it without re-encoding.
pub struct PreparedToolCalled {
    /// Tool name carried on the wire event (absent when `session.tool.input.started` named it).
    pub wire_name: Option<Box<str>>,
    /// Tool name used when running `calls_scan::scan_input_json` on the SSE worker (`None` if unknown).
    pub(crate) scanned_name: Option<Box<str>>,
    pub(crate) input_scan: InputScanResult,
    pub(crate) input_cold: ColdStr,
}

/// Worker-prepared `session.tool.success` / `session.tool.failed` payload: `content`, `error`,
/// and `metadata` already scanned, spliced (when `tool_name` is known), and `ColdStr`-compressed
/// off the UI poll loop.
pub struct PreparedToolFinish {
    pub ok: bool,
    /// Tool name carried on the wire event (if present).
    pub wire_name: Option<Box<str>>,
    /// Tool name used when scanning `metadata` on the SSE worker (`None` if unknown).
    pub(crate) scanned_name: Option<Box<str>>,
    /// Whether the wire event carried a JSON object `metadata` field.
    pub(crate) has_wire_meta: bool,
    /// Whether the wire event carried non-empty `type == "text"` items in `content[]`.
    pub(crate) has_wire_content: bool,
    /// Whether raw wire `metadata` had an object `"filediff"` or array `"files"`
    /// (preserves `files::watch::tool_may_mutate_files` parity after dead-member splicing).
    pub mutates_files_meta: bool,
    /// Pre-built settled `ToolPayload` (with placeholder `input` and `ran = None`;
    /// `ToolPayload::apply_prepared_finish` rebinds `input` and `ran` on the UI thread).
    pub(crate) prepared: ToolPayload,
    /// Parsed file attachments from `content[]`.
    pub files: Vec<Attachment>,
}

/// Worker-prepared `session.tool.progress` payload: `metadata` already scanned and spliced
/// (with `compress: false` so streaming progress updates pay zero compression overhead) before UI
/// delivery (off the UI thread on native SSE workers) so [`ToolPayload::apply_prepared_progress`]
/// rebinds `input` and `ran` without re-scanning output.
pub struct PreparedToolProgress {
    /// Tool name used when scanning `metadata` on the SSE worker (`None` if unknown).
    pub(crate) scanned_name: Option<Box<str>>,
    /// Pre-built plain (uncompressed) `ToolPayload` with placeholder `input` and `ran = None`.
    pub(crate) prepared: ToolPayload,
}

impl PreparedToolProgress {
    /// Scans and splices `clean_meta` (`keep_meta_out: true`, `compress: false`) so
    /// [`ToolPayload::apply_prepared_progress`] can rebind `input` and `ran` directly.
    pub fn build(known_name: Option<&str>, clean_meta: &str) -> Self {
        Self::build_shared(known_name, clean_meta, None)
    }

    /// Like [`Self::build`], reusing `shared_raw` via [`ColdStr::from_arc`] when `clean_meta` is
    /// stored verbatim without splicing (avoiding a second `Arc<str>` copy).
    pub fn build_shared(
        known_name: Option<&str>,
        clean_meta: &str,
        shared_raw: Option<&Arc<str>>,
    ) -> Self {
        let scan_name = known_name.unwrap_or("");
        // Set `has_code = true` so `scan_output_facts` computes `clean_output_lines` while
        // uncompressed output text is hot in cache; `rebind_from_running` clears it if unneeded.
        #[allow(clippy::field_reassign_with_default)]
        let placeholder_input = {
            let mut res = InputScanResult::default();
            res.has_code = true;
            res
        };
        let (inner, _) = wire_scan::scan_metadata_with_filediff(
            scan_name,
            ColdStr::Empty,
            placeholder_input,
            clean_meta,
            shared_raw,
            None,
            None,
            None,
            None,
            true,
            false,
        );
        Self {
            scanned_name: known_name.map(Box::from),
            prepared: ToolPayload(Arc::new(inner)),
        }
    }

    pub fn heap_bytes(&self) -> usize {
        self.scanned_name
            .as_deref()
            .map_or(0, str::len)
            .saturating_add(self.prepared.heap_bytes())
    }
}

/// Worker-prepared tool lifecycle SSE payload (`session.tool.input.started`,
/// `session.tool.called`, `session.tool.success`, `session.tool.failed`).
pub enum PreparedToolPayload {
    InputStarted(PreparedToolCalled),
    Called(PreparedToolCalled),
    Finished(PreparedToolFinish),
}

impl PreparedToolPayload {
    #[inline]
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::InputStarted(_) => "session.tool.input.started",
            Self::Called(_) => "session.tool.called",
            Self::Finished(f) if f.ok => "session.tool.success",
            Self::Finished(_) => "session.tool.failed",
        }
    }

    #[inline]
    pub fn wire_name(&self) -> Option<&str> {
        match self {
            Self::InputStarted(c) | Self::Called(c) => c.wire_name.as_deref(),
            Self::Finished(f) => f.wire_name.as_deref(),
        }
    }

    pub fn heap_bytes(&self) -> usize {
        match self {
            Self::InputStarted(c) | Self::Called(c) => c.heap_bytes(),
            Self::Finished(f) => f.heap_bytes(),
        }
    }
}

impl PreparedToolCalled {
    /// Scans `raw_input` and compresses it via `ColdStr::compress_raw_json` off the UI poll loop.
    pub fn build(
        wire_name: Option<Box<str>>,
        known_name: Option<&str>,
        raw_input: Option<&str>,
    ) -> Self {
        let clean = crate::json::sanitize_str(raw_input.unwrap_or("null"));
        let scan_name = known_name.unwrap_or("");
        let input_scan = calls_scan::scan_input_json(scan_name, &clean);
        let input_cold = ColdStr::compress_raw_json(&clean);
        Self {
            wire_name,
            scanned_name: known_name.map(Box::from),
            input_scan,
            input_cold,
        }
    }

    /// Tiny synthetic `input` object containing only the short header scalars that UI-thread
    /// consumers (`agent_rows::step_of`, `speech::event`) read, without decompressing `input_cold`.
    pub fn lightweight_input_value(&self) -> Value {
        let s = &self.input_scan;
        let mut map = Map::new();
        if let Some(v) = s.description() {
            map.insert("description".to_owned(), Value::String(v.to_owned()));
        }
        if let Some(v) = s.command() {
            map.insert("command".to_owned(), Value::String(v.to_owned()));
        }
        if let Some(v) = s.file_path() {
            map.insert("filePath".to_owned(), Value::String(v.to_owned()));
        }
        if let Some(v) = s.raw_path() {
            map.insert("path".to_owned(), Value::String(v.to_owned()));
        }
        if let Some(v) = s.pattern() {
            map.insert("pattern".to_owned(), Value::String(v.to_owned()));
        }
        if let Some(v) = s.url() {
            map.insert("url".to_owned(), Value::String(v.to_owned()));
        }
        if let Some(v) = s.input_name() {
            map.insert("name".to_owned(), Value::String(v.to_owned()));
        }
        if map.is_empty() {
            Value::Null
        } else {
            Value::Object(map)
        }
    }

    pub fn heap_bytes(&self) -> usize {
        self.wire_name
            .as_deref()
            .map_or(0, str::len)
            .saturating_add(self.scanned_name.as_deref().map_or(0, str::len))
            .saturating_add(self.input_scan.heap_bytes())
            .saturating_add(self.input_cold.resident_bytes())
    }
}

impl PreparedToolFinish {
    /// Parses `content` / `error`, scans and splices `metadata` (skipping tool-specific dead-member
    /// splicing when `known_name` is `None` so reconnect fallbacks stay lossless), and compresses
    /// all settled `ColdStr` fields off the UI poll loop.
    pub fn build(
        ok: bool,
        wire_name: Option<Box<str>>,
        known_name: Option<&str>,
        raw_meta: Option<&str>,
        raw_content: Option<&str>,
        raw_error: Option<&str>,
    ) -> Self {
        let (content_out, files) = raw_content
            .map(parse_tool_content_raw)
            .unwrap_or_else(|| (None, Vec::new()));
        let has_wire_content = content_out.is_some();
        let error_msg = if ok { None } else { raw_error.and_then(parse_tool_error_raw) };
        let meta_obj = raw_meta.filter(|m| m.trim_start().starts_with('{'));
        let has_wire_meta = meta_obj.is_some();
        let scan_name = known_name.unwrap_or("");
        // Set `has_code = true` so `scan_output_facts` always computes `clean_output_lines` while
        // uncompressed text is hot in cache; `rebind_from_running` clears it if unneeded.
        #[allow(clippy::field_reassign_with_default)]
        let placeholder_input = {
            let mut res = InputScanResult::default();
            res.has_code = true;
            res
        };
        let (prepared, mutates_files_meta) = if let Some(rm) = meta_obj {
            let clean_meta = crate::json::sanitize_str(rm);
            let (inner, has_filediff_object) = wire_scan::scan_metadata_with_filediff(
                scan_name,
                ColdStr::Empty,
                placeholder_input,
                &clean_meta,
                None,
                content_out.as_deref(),
                None,
                error_msg,
                None,
                false,
                true,
            );
            let mutates = inner.summary.files_len().is_some() || has_filediff_object;
            (ToolPayload(Arc::new(inner)), mutates)
        } else {
            let inner = wire_scan::scan_metadata_with_input(
                scan_name,
                ColdStr::Empty,
                placeholder_input,
                "null",
                content_out.as_deref(),
                None,
                error_msg,
                None,
                false,
                true,
            );
            (ToolPayload(Arc::new(inner)), false)
        };
        Self {
            ok,
            wire_name,
            scanned_name: known_name.map(Box::from),
            has_wire_meta,
            has_wire_content,
            mutates_files_meta,
            prepared,
            files,
        }
    }

    pub fn heap_bytes(&self) -> usize {
        let files_bytes = self
            .files
            .capacity()
            .saturating_mul(std::mem::size_of::<Attachment>())
            .saturating_add(self.files.iter().fold(0usize, |a, f| {
                a.saturating_add(f.mime.capacity())
                    .saturating_add(f.name.capacity())
                    .saturating_add(f.bytes.len())
                    .saturating_add(f.media.as_ref().map_or(0, String::capacity))
            }));
        self.wire_name
            .as_deref()
            .map_or(0, str::len)
            .saturating_add(self.scanned_name.as_deref().map_or(0, str::len))
            .saturating_add(self.prepared.heap_bytes())
            .saturating_add(files_bytes)
    }
}

impl ToolPayload {
    /// Installs an event-owned `session.tool.progress` payload by rebinding `input`,
    /// `summary.input`, `ran`, and `metadata_hash` onto the pre-scanned `ToolPayload`, moving
    /// `summary` / `metadata` / `tail` by value without cloning when `progress` is uniquely held,
    /// and falling back losslessly to [`Self::replace_metadata_raw`] on edge cases (e.g. reconnect
    /// mid-call for a spliced built-in tool or pre-existing `content_output` / `error`).
    pub(crate) fn apply_prepared_progress(
        &mut self,
        name: &str,
        progress: Arc<PreparedToolProgress>,
        meta_raw: Option<&str>,
    ) {
        let error_ok = self.0.summary.error().is_none();
        let content_ok = self.0.tail.content_output().is_none();
        let name_ok = progress.scanned_name.as_deref() == Some(name)
            || (progress.scanned_name.is_none()
                && !wire_scan::splices_file_diff_meta(name)
                && !wire_scan::splices_tool_calls_meta(name));
        if name_ok && error_ok && content_ok {
            let input = self.0.input.clone();
            let ran = self.0.summary.ran();
            let (mut summary, metadata, tail) = match Arc::try_unwrap(progress) {
                Ok(owned) => match Arc::try_unwrap(owned.prepared.0) {
                    Ok(inner) => (inner.summary, inner.metadata, inner.tail),
                    Err(shared) => (
                        shared.summary.clone(),
                        shared.metadata.clone(),
                        shared.tail.clone(),
                    ),
                },
                Err(shared) => (
                    shared.prepared.0.summary.clone(),
                    shared.prepared.0.metadata.clone(),
                    shared.prepared.0.tail.clone(),
                ),
            };
            let metadata_hash = wire_scan::mix_ran_hash(summary.metadata_hash, ran);
            let keep_lines = self.0.summary.input.has_code
                || summary.execute().is_some()
                || !summary.job_id_is_absent()
                || matches!(metadata.as_plain_str(), Some("{}" | "null"));
            summary.rebind_from_running(
                self.0.summary.input.clone(),
                ran,
                metadata_hash,
                keep_lines,
            );
            *self = Self(Arc::new(ToolPayloadInner {
                summary,
                input,
                metadata,
                tail,
            }));
            return;
        }
        if let Some(raw) = meta_raw {
            self.replace_metadata_raw(name, raw);
            return;
        }
        let content_out = self
            .0
            .tail
            .content_output()
            .or_else(|| progress.prepared.0.tail.content_output())
            .map(|c| c.as_cow().into_owned().into_boxed_str());
        let worker_meta_out = progress
            .prepared
            .0
            .tail
            .meta_output()
            .map(|c| c.as_cow().into_owned().into_boxed_str());
        let err = self.0.summary.error().map(Box::from);
        let ran = self.0.summary.ran();
        let meta_cow = progress.prepared.0.metadata.as_cow();
        self.rebuild_metadata(name, &meta_cow, content_out, worker_meta_out, err, ran, true, false);
    }

    /// Installs a worker-prepared `session.tool.input.started` payload for a pending `Part::Tool`
    /// (`ran = None`) with zero UI-thread `json_or_null` re-serialization or compression.
    pub(crate) fn from_prepared_input_started(name: &str, called: &PreparedToolCalled) -> Self {
        Self::from_prepared_start(name, called, None)
    }

    /// Installs a worker-prepared `session.tool.called` payload for a new `Part::Tool`, reusing
    /// pre-scanned `input_scan` and worker-compressed `input_cold` with zero UI-thread
    /// `json_or_null` re-serialization or zstd/deflate compression.
    pub(crate) fn from_prepared_called(name: &str, called: &PreparedToolCalled, now: i64) -> Self {
        Self::from_prepared_start(name, called, Some(now))
    }

    fn from_prepared_start(
        name: &str,
        called: &PreparedToolCalled,
        ran: Option<i64>,
    ) -> Self {
        let input_scan = if called.scanned_name.as_deref() == Some(name) {
            called.input_scan.clone()
        } else {
            let raw = called.input_cold.as_cow();
            calls_scan::scan_input_json(name, &raw)
        };
        let base_hash = hash64_tool_parts("null", None, None, None);
        let metadata_hash = wire_scan::mix_ran_hash(base_hash, ran);
        let summary = MetaSummaryBuilder::with_wire(None, ran).finish(
            input_scan,
            metadata_hash,
            OutputFacts::default(),
        );
        Self(Arc::new(ToolPayloadInner {
            summary,
            input: called.input_cold.clone(),
            metadata: ColdStr::from_raw_json_plain("null"),
            tail: PayloadTail::Empty,
        }))
    }

    /// Updates an existing `Part::Tool` (`session.tool.input.started` -> `session.tool.called`)
    /// from a worker-prepared payload on the common empty-metadata path.
    pub(crate) fn set_prepared_called(&mut self, name: &str, called: &PreparedToolCalled, now: i64) {
        if self.0.metadata.as_plain_str() == Some("null")
            && matches!(self.0.tail, PayloadTail::Empty)
        {
            *self = Self::from_prepared_called(name, called, now);
            return;
        }
        let input_scan = if called.scanned_name.as_deref() == Some(name) {
            called.input_scan.clone()
        } else {
            let raw = called.input_cold.as_cow();
            calls_scan::scan_input_json(name, &raw)
        };
        let prev_meta = self.0.metadata.clone();
        let meta_cow = prev_meta.as_cow();
        let content_out = self
            .0
            .tail
            .content_output()
            .map(|c| c.as_cow().into_owned().into_boxed_str());
        let meta_out = self
            .0
            .tail
            .meta_output()
            .map(|c| c.as_cow().into_owned().into_boxed_str());
        let wire_error = self.0.tail.wire_error().map(Box::from);
        let keep_meta_out = meta_out.is_some();
        let inner = wire_scan::scan_metadata_with_input(
            name,
            called.input_cold.clone(),
            input_scan,
            &meta_cow,
            content_out.as_deref(),
            meta_out,
            wire_error,
            Some(now),
            keep_meta_out,
            false,
        );
        *self = Self(Arc::new(inner));
    }

    /// Installs a worker-prepared `session.tool.success` / `session.tool.failed` payload directly
    /// when invariants hold (zero UI-thread `wire_scan`, zero `json_or_null`, zero UI-thread
    /// zstd/deflate compression), falling back losslessly on edge cases (e.g. reconnect mid-call
    /// or prior `session.tool.progress` metadata without trailing `metadata`) while preserving
    /// extracted `metadata.output`.
    pub(crate) fn apply_prepared_finish(&mut self, name: &str, finish: &PreparedToolFinish) {
        let error_ok = self.0.summary.error().is_none()
            || finish.prepared.0.tail.wire_error().is_some();
        let content_ok = self.0.tail.content_output().is_none() || finish.has_wire_content;
        let can_fast_install = if finish.has_wire_meta {
            let name_ok = finish.scanned_name.as_deref() == Some(name)
                || (finish.scanned_name.is_none()
                    && !wire_scan::splices_file_diff_meta(name)
                    && !wire_scan::splices_tool_calls_meta(name));
            name_ok && error_ok && content_ok
        } else {
            finish.scanned_name.as_deref().is_none_or(|s| s == name)
                && self.0.metadata.as_plain_str() == Some("null")
                && self.0.tail.meta_output().is_none()
                && error_ok
                && content_ok
        };

        if can_fast_install {
            let mut input = self.0.input.clone();
            input.compress_in_place();
            let ran = self.0.summary.ran();
            let mut summary = finish.prepared.0.summary.clone();
            let metadata_hash = wire_scan::mix_ran_hash(summary.metadata_hash, ran);
            let keep_lines = self.0.summary.input.has_code
                || summary.execute().is_some()
                || !summary.job_id_is_absent()
                || matches!(
                    finish.prepared.0.metadata.as_plain_str(),
                    Some("{}" | "null")
                );
            summary.rebind_from_running(
                self.0.summary.input.clone(),
                ran,
                metadata_hash,
                keep_lines,
            );
            *self = Self(Arc::new(ToolPayloadInner {
                summary,
                input,
                metadata: finish.prepared.0.metadata.clone(),
                tail: finish.prepared.0.tail.clone(),
            }));
            return;
        }

        let err_box = finish
            .prepared
            .0
            .tail
            .wire_error()
            .map(Box::from)
            .or_else(|| self.0.summary.error().map(Box::from));
        let content_out = finish
            .prepared
            .0
            .tail
            .content_output()
            .or_else(|| self.0.tail.content_output())
            .map(|c| c.as_cow().into_owned().into_boxed_str());
        let ran = self.0.summary.ran();
        if finish.has_wire_meta {
            // Preserve `metadata.output` extracted on the worker before `cleaned_meta` spliced it
            // out so a `ToolNameCache` miss (e.g. reconnect mid-`execute`/`edit`) produces the
            // exact same transcript output, summary, and `metadata_hash`.
            let meta_cow = finish.prepared.0.metadata.as_cow();
            let worker_meta_out = finish
                .prepared
                .0
                .tail
                .meta_output()
                .map(|c| c.as_cow().into_owned().into_boxed_str());
            self.rebuild_metadata(
                name,
                &meta_cow,
                content_out,
                worker_meta_out,
                err_box,
                ran,
                false,
                true,
            );
        } else {
            let prev_meta = self.0.metadata.clone();
            let prev_meta_cow = prev_meta.as_cow();
            let prev_meta_out = self
                .0
                .tail
                .meta_output()
                .map(|c| c.as_cow().into_owned().into_boxed_str());
            self.rebuild_metadata(
                name,
                &prev_meta_cow,
                content_out,
                prev_meta_out,
                err_box,
                ran,
                false,
                true,
            );
        }
    }
}

/// Single-pass zero-DOM streaming parser for `content[]` on `session.tool.success` /
/// `session.tool.failed`: extracts `type == "text"` strings and file attachments directly without
/// building `serde_json::Value` DOMs.
fn parse_tool_content_raw(raw: &str) -> (Option<Box<str>>, Vec<Attachment>) {
    struct ContentSeq;
    impl<'de> Visitor<'de> for ContentSeq {
        type Value = (Option<Box<str>>, Vec<Attachment>);
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a tool content array")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut texts: Vec<std::borrow::Cow<'de, str>> = Vec::new();
            let mut files: Vec<Attachment> = Vec::new();
            while let Some(WireOptFileFields(item)) = seq.next_element()? {
                let Some(f) = item else { continue };
                match f.ty.as_deref() {
                    Some("text") => {
                        if let Some(t) = f.text {
                            texts.push(t);
                        }
                    }
                    None | Some("file") => {
                        if let Some(att) = parse_attachment_fields(&f) {
                            files.push(att);
                        }
                    }
                    _ => {}
                }
            }
            files.shrink_to_fit();
            let output = match texts.len() {
                0 => None,
                1 => texts.pop().map(|t| t.into_owned().into_boxed_str()),
                _ => Some(texts.join("\n").into_boxed_str()),
            };
            Ok((output, files))
        }
    }
    let clean = crate::json::sanitize_str(raw);
    let mut de = serde_json::Deserializer::from_str(&clean);
    de.deserialize_seq(ContentSeq).unwrap_or_else(|_| (None, Vec::new()))
}

/// Streaming parser for `error` on `session.tool.failed` matching `e["message"].as_str().or(e.as_str())`.
fn parse_tool_error_raw(raw: &str) -> Option<Box<str>> {
    struct ErrVisitor;
    impl<'de> Visitor<'de> for ErrVisitor {
        type Value = Option<Box<str>>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a tool error string or object")
        }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            Ok(Some(Box::from(v)))
        }
        fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
            Ok(Some(v.into_boxed_str()))
        }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(None) }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(None) }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(None) }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(None) }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut msg: Option<Box<str>> = None;
            while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                if &*k == "message" {
                    msg = map.next_value::<Atom<'de>>()?.into_boxed_str();
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(msg)
        }
    }
    let clean = crate::json::sanitize_str(raw);
    let mut de = serde_json::Deserializer::from_str(&clean);
    de.deserialize_any(ErrVisitor).ok().flatten()
}