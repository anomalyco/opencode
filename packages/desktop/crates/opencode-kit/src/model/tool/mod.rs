//! Tool-call payload storage (`ToolPayload`: compact raw JSON + pre-extracted [`ToolSummary`],
//! materializing `serde_json::Value` on demand without retaining parsed `Value` caches) and
//! OpenCode metadata conventions (`opencode-kit.error`, `opencode-kit.ran`, `opencode-kit.output`,
//! `opencode-kit.shellMessage`).

pub(crate) mod calls_scan;
pub mod codemode;
mod cold_str;
mod input;
mod output_scan;
pub mod summary;
pub(crate) mod wire_scan;

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

use serde_json::{Map, Value, json};

use super::ToolStatus;
pub use codemode::{
    CODEMODE_LLM_TOOL, CODEMODE_SEARCH_TOOL, CollapsedCallStatus, CollapsedCallSummary,
    ExecuteGroupFacts, ExecuteScriptCounts, ExecuteSummary, FLATTEN_THRESHOLD, current_tool_name,
    normalize_codemode_tool_name, split_tool_namespace,
};
pub(crate) use cold_str::ColdStr;
pub use cold_str::release_tls_zstd_contexts;
pub use summary::{
    CustomInputSummary, FileChangeStatus, InputScanResult, JobIdField, ToolDiagnosticSummary,
    ToolFileSummary, ToolSummary, is_chainable_patch, one_line_prefix,
};

/// Where a failed tool call's error message is kept in its `metadata`.
pub(super) const TOOL_ERROR: &str = "opencode-kit.error";

/// Where a tool call's start, in Unix milliseconds, is kept in its `metadata`.
pub(super) const TOOL_RAN: &str = "opencode-kit.ran";

/// Where a finished tool call's text result is kept in its `metadata`.
pub(super) const TOOL_OUTPUT: &str = "opencode-kit.output";

/// Where a composer shell command's call is marked in its `metadata`.
pub(super) const SHELL_MESSAGE: &str = "opencode-kit.shellMessage";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PayloadTailFull {
    pub(crate) content_output: Option<ColdStr>,
    pub(crate) meta_output: Option<ColdStr>,
    pub(crate) wire_error: Option<Box<str>>,
}

/// Compact inline storage for `(content_output, meta_output, wire_error)` (`32 B` on 64-bit).
/// Single-field common cases stay inline without extra heap allocation; multi-field combinations
/// spill canonically into [`PayloadTailFull`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PayloadTail {
    Empty,
    Content(ColdStr),
    Meta(ColdStr),
    Error(Box<str>),
    Full(Box<PayloadTailFull>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<PayloadTail>() <= 32);

impl PayloadTail {
    pub(crate) fn pack(
        content_output: Option<ColdStr>,
        meta_output: Option<ColdStr>,
        wire_error: Option<Box<str>>,
    ) -> Self {
        match (content_output, meta_output, wire_error) {
            (None, None, None) => Self::Empty,
            (Some(c), None, None) => Self::Content(c),
            (None, Some(m), None) => Self::Meta(m),
            (None, None, Some(e)) => Self::Error(e),
            (content_output, meta_output, wire_error) => Self::Full(Box::new(PayloadTailFull {
                content_output,
                meta_output,
                wire_error,
            })),
        }
    }

    #[inline]
    pub(crate) fn content_output(&self) -> Option<&ColdStr> {
        match self {
            Self::Content(c) => Some(c),
            Self::Full(f) => f.content_output.as_ref(),
            Self::Empty | Self::Meta(_) | Self::Error(_) => None,
        }
    }

    #[inline]
    pub(crate) fn meta_output(&self) -> Option<&ColdStr> {
        match self {
            Self::Meta(m) => Some(m),
            Self::Full(f) => f.meta_output.as_ref(),
            Self::Empty | Self::Content(_) | Self::Error(_) => None,
        }
    }

    #[inline]
    pub(crate) fn wire_error(&self) -> Option<&str> {
        match self {
            Self::Error(e) => Some(e),
            Self::Full(f) => f.wire_error.as_deref(),
            Self::Empty | Self::Content(_) | Self::Meta(_) => None,
        }
    }

    fn has_compressible(&self) -> bool {
        match self {
            Self::Content(c) | Self::Meta(c) => c.can_compress(),
            Self::Full(f) => {
                f.content_output.as_ref().is_some_and(ColdStr::can_compress)
                    || f.meta_output.as_ref().is_some_and(ColdStr::can_compress)
            }
            Self::Empty | Self::Error(_) => false,
        }
    }

    fn compress_in_place(&mut self) -> bool {
        match self {
            Self::Content(c) | Self::Meta(c) => c.compress_in_place(),
            Self::Full(f) => {
                let a = f.content_output.as_mut().is_some_and(ColdStr::compress_in_place);
                let b = f.meta_output.as_mut().is_some_and(ColdStr::compress_in_place);
                a || b
            }
            Self::Empty | Self::Error(_) => false,
        }
    }

    #[inline]
    fn boxed_overhead(&self) -> usize {
        match self {
            Self::Full(_) => std::mem::size_of::<PayloadTailFull>(),
            Self::Empty | Self::Content(_) | Self::Meta(_) | Self::Error(_) => 0,
        }
    }
}

pub(crate) struct ToolPayloadInner {
    pub(crate) summary: ToolSummary,
    pub(crate) input: ColdStr,
    pub(crate) metadata: ColdStr,
    pub(crate) tail: PayloadTail,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<ToolPayloadInner>() <= 192);

impl ToolPayloadInner {
    #[inline]
    fn wire_ran(&self) -> Option<i64> {
        self.summary.has_wire_ran().then(|| self.summary.ran()).flatten()
    }

    fn materialize_input(&self) -> Value {
        let raw = self.input.as_cow();
        crate::json::from_str(&raw).unwrap_or(Value::Null)
    }

    fn materialize_metadata(&self) -> Value {
        let raw_meta = self.metadata.as_cow();
        let mut m = crate::json::from_str(&raw_meta).unwrap_or(Value::Null);
        if let Some(err) = self.tail.wire_error() {
            object(&mut m)[TOOL_ERROR] = Value::String(err.to_owned());
        }
        if let Some(out) = self.tail.content_output() {
            object(&mut m)[TOOL_OUTPUT] = Value::String(out.as_cow().into_owned());
        }
        if let Some(out) = self.tail.meta_output() {
            object(&mut m)["output"] = Value::String(out.as_cow().into_owned());
        } else if self.tail.content_output().is_some()
            && let Some(map) = m.as_object_mut()
        {
            map.remove("output");
        }
        if let Some(ran) = self.wire_ran() {
            object(&mut m)[TOOL_RAN] = Value::from(ran);
        }
        m
    }
}

/// Read-only export-time byte attribution for one [`ToolPayload`] visit.
///
/// Separates unique resident tool-result output bytes (`content_output` + `meta_output`) from
/// structural/summary/input/metadata/error overhead, deduplicating shared `Arc<ToolPayloadInner>`,
/// `Arc<str>`, and `Arc<[u8]>` allocations without hashing or decompressing payload text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ToolPayloadBytes {
    /// `true` when this `Arc<ToolPayloadInner>` was already visited in `seen`.
    pub shared: bool,
    /// Unique resident heap bytes of `content_output` + `meta_output` (`data.len()` for
    /// `Compressed`, `s.len()` for `Plain`, deduplicated via `Arc::as_ptr`; `0` when `shared`).
    pub output_bytes: usize,
    /// Unique resident heap bytes of `ToolPayloadInner` + `ToolSummary` + `input` + `metadata` +
    /// tail box + `wire_error` (`0` when `shared`).
    pub other_bytes: usize,
    /// Resident byte length of `content_output` + `meta_output` on this visit (even when `shared`,
    /// for unique-vs-total reference diagnostics — never added into heap byte totals).
    pub total_output_bytes: usize,
    /// Uncompressed logical byte length of `content_output` + `meta_output` on unique payloads
    /// (`0` when `shared`, reported in diagnostics only).
    pub raw_output_bytes: usize,
    /// Number of compressed `ColdStr` fields on this unique payload (`0` when `shared`).
    pub compressed_fields: u8,
    /// Whether non-empty `content_output` is present on this payload.
    pub has_content_output: bool,
    /// Whether non-empty `meta_output` is present on this payload.
    pub has_meta_output: bool,
}

/// Shareable (`Arc`-backed) tool payload holding a pre-extracted [`ToolSummary`] alongside compact
/// raw JSON slices (`"output"` stored once and spliced out of `metadata`, settled large strings
/// zstd/deflate-compressed on demand). Keeping transcripts packed without retained `Value` trees
/// cuts collapsed heap while keeping every open tab resident for instant switching.
#[derive(Clone)]
pub struct ToolPayload(Arc<ToolPayloadInner>);

impl std::fmt::Debug for ToolPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolPayload")
            .field("input_hash", &self.0.summary.input.input_hash)
            .field("metadata_hash", &self.0.summary.metadata_hash)
            .finish()
    }
}

impl Default for ToolPayload {
    fn default() -> Self {
        static EMPTY: OnceLock<ToolPayload> = OnceLock::new();
        EMPTY
            .get_or_init(|| Self::from_preview("", "null", "null", None, None, None, None))
            .clone()
    }
}

impl PartialEq for ToolPayload {
    fn eq(&self, other: &Self) -> bool {
        if Arc::ptr_eq(&self.0, &other.0) {
            return true;
        }
        let (a, b) = (&*self.0, &*other.0);
        a.summary.input.input_hash == b.summary.input.input_hash
            && a.summary.metadata_hash == b.summary.metadata_hash
            && a.input == b.input
            && a.metadata == b.metadata
            && a.wire_ran() == b.wire_ran()
            && a.tail == b.tail
    }
}

fn json_or_null(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

impl ToolPayload {
    pub fn new(name: &str, input: Value, metadata: Value) -> Self {
        Self::from_values_settled(name, &input, &metadata, None, None, None, false)
    }

    pub(super) fn from_values(
        name: &str,
        input: &Value,
        metadata: &Value,
        content_output: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
    ) -> Self {
        Self::from_values_settled(name, input, metadata, content_output, error, ran, false)
    }

    pub(super) fn from_values_settled(
        name: &str,
        input: &Value,
        metadata: &Value,
        content_output: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
        settled: bool,
    ) -> Self {
        Self::from_preview_settled(
            name,
            &json_or_null(input),
            &json_or_null(metadata),
            content_output,
            None,
            error,
            ran,
            settled,
        )
    }

    pub(super) fn from_preview(
        name: &str,
        input_raw: &str,
        metadata_raw: &str,
        content_output: Option<Box<str>>,
        meta_output: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
    ) -> Self {
        Self::from_preview_settled(
            name,
            input_raw,
            metadata_raw,
            content_output,
            meta_output,
            error,
            ran,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_preview_settled(
        name: &str,
        input_raw: &str,
        metadata_raw: &str,
        content_output: Option<Box<str>>,
        meta_output: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
        settled: bool,
    ) -> Self {
        let in_scan = calls_scan::scan_input_json(name, input_raw);
        let keep_meta_out = meta_output.is_some();
        let input_cold = if settled {
            ColdStr::compress_raw_json(input_raw)
        } else {
            ColdStr::from_raw_json_plain(input_raw)
        };
        let inner = wire_scan::scan_metadata_with_input(
            name,
            input_cold,
            in_scan,
            metadata_raw,
            content_output,
            meta_output,
            error,
            ran,
            keep_meta_out,
            settled,
        );
        Self(Arc::new(inner))
    }

    pub fn from_synthetic(
        call: &CollapsedCallSummary,
        parent_id: &str,
        call_error: Option<String>,
    ) -> Self {
        let mut meta = if call.status == CollapsedCallStatus::Completed
            && let Some(raw) = call.metadata()
            && let Ok(Value::Object(map)) = crate::json::from_str::<Value>(&raw)
        {
            map
        } else {
            Map::with_capacity(4)
        };
        meta.insert("fromExecute".into(), Value::Bool(true));
        meta.insert("sourceCallID".into(), Value::String(parent_id.to_owned()));
        if call.count > 1 {
            meta.insert("repeatCount".into(), Value::Number(call.count.into()));
        }
        if call.tool.as_ref() == "subagent" && call.status == CollapsedCallStatus::Completed {
            meta.insert("status".into(), Value::String("completed".into()));
        }
        let meta_raw = serde_json::to_string(&Value::Object(meta)).unwrap_or_else(|_| "{}".into());
        let wire_error = call_error
            .or_else(|| (call.status == CollapsedCallStatus::Interrupted).then(|| "Tool execution interrupted".to_owned()))
            .map(String::into_boxed_str);
        let inner = wire_scan::scan_metadata_with_input(
            &call.tool,
            ColdStr::from_arc(Arc::clone(&call.norm_input)),
            call.input_summary.clone(),
            &meta_raw,
            None,
            None,
            wire_error,
            None,
            false,
            false,
        );
        Self(Arc::new(inner))
    }

    pub fn from_synthetic_script_error(parent_id: &str, error: &str) -> Self {
        Self::new(
            "execute",
            json!({}),
            json!({
                "fromExecute": true,
                "sourceCallID": parent_id,
                "scriptError": true,
                TOOL_ERROR: error,
            }),
        )
    }

    pub fn title(&self, name: &str) -> String {
        self.0.summary.title(name)
    }

    #[inline]
    pub fn summary(&self) -> &ToolSummary {
        &self.0.summary
    }

    pub fn output(&self, status: &ToolStatus) -> Option<Cow<'_, str>> {
        let slot = match status {
            ToolStatus::Running => self.0.tail.meta_output(),
            _ => self.0.tail.content_output().or_else(|| self.0.tail.meta_output()),
        };
        slot.map(ColdStr::as_cow)
    }

    /// Bounded UTF-8 prefix of [`Self::output`] (at most `max_bytes` bytes), streaming only the
    /// leading bytes when compressed instead of inflating multi-MB payloads.
    pub fn output_prefix(&self, status: &ToolStatus, max_bytes: usize) -> Option<Cow<'_, str>> {
        let slot = match status {
            ToolStatus::Running => self.0.tail.meta_output(),
            _ => self.0.tail.content_output().or_else(|| self.0.tail.meta_output()),
        };
        slot.map(|s| s.prefix(max_bytes))
    }

    /// Uncompressed byte length of [`Self::output`] in O(1) without decompressing.
    #[inline]
    pub fn output_len(&self, status: &ToolStatus) -> usize {
        let slot = match status {
            ToolStatus::Running => self.0.tail.meta_output(),
            _ => self.0.tail.content_output().or_else(|| self.0.tail.meta_output()),
        };
        slot.map_or(0, ColdStr::raw_len)
    }

    /// Raw stored metadata JSON slice, decompressing on demand if cold.
    ///
    /// `"output"` / `"opencode-kit.output"` are always spliced out into `PayloadTail`. For built-in
    /// file-mutation/script tools (`edit`, `multiedit`, `write`, `patch`, `apply_patch`,
    /// `notebook_edit`, `execute`) unread `"filediff"`, top-level `"diff"`, and
    /// `files[*].{"before", "after"}` are also spliced out; for Code Mode tools (`execute`,
    /// `codemode`) unread `toolCalls[*]."output"` and non-flattened `toolCalls[*]."metadata"` are
    /// spliced out. Custom / MCP tool metadata is retained losslessly.
    #[inline]
    pub fn raw_metadata(&self) -> Cow<'_, str> {
        self.0.metadata.as_cow()
    }

    /// Compresses settled `Plain` fields (`>= 2048 B`, ratio `< 7/8`) in place when uniquely owned,
    /// or replaces the inner `Arc` only when at least one field shrinks.
    pub(super) fn compress_settled(&mut self) {
        if !self.0.input.can_compress()
            && !self.0.metadata.can_compress()
            && !self.0.tail.has_compressible()
            && !self.0.summary.has_compressible()
        {
            return;
        }
        if let Some(inner) = Arc::get_mut(&mut self.0) {
            inner.input.compress_in_place();
            inner.metadata.compress_in_place();
            inner.tail.compress_in_place();
            inner.summary.compress_in_place();
        } else {
            let mut input = self.0.input.clone();
            let mut metadata = self.0.metadata.clone();
            let mut tail = self.0.tail.clone();
            let mut summary = self.0.summary.clone();
            // Bitwise `|` avoids short-circuiting so every field is compressed in one pass.
            let changed = input.compress_in_place()
                | metadata.compress_in_place()
                | tail.compress_in_place()
                | summary.compress_in_place();
            if changed {
                self.0 = Arc::new(ToolPayloadInner { summary, input, metadata, tail });
            }
        }
    }

    /// Approximate resident heap bytes retained by this payload's inline summary, boxed cold
    /// summary variants, raw JSON slices, and output/error strings.
    #[inline]
    pub fn retained_bytes(&self) -> usize {
        let i = &self.0;
        std::mem::size_of::<ToolPayloadInner>()
            .saturating_add(i.summary.boxed_bytes())
            .saturating_add(i.input.resident_bytes())
            .saturating_add(i.metadata.resident_bytes())
            .saturating_add(i.tail.boxed_overhead())
            .saturating_add(i.tail.content_output().map_or(0, ColdStr::resident_bytes))
            .saturating_add(i.tail.meta_output().map_or(0, ColdStr::resident_bytes))
            .saturating_add(i.tail.wire_error().map_or(0, str::len))
    }

    /// Full export-time resident heap bytes owned by this payload (including every owned `Box<str>`,
    /// `Vec`, `ExecuteSummary`, and `CollapsedCallSummary` slice inside `ToolSummary`), skipping
    /// shared global `"{}"` / `"null"` input and metadata singletons so breakdown export never
    /// over-counts.
    pub fn heap_bytes(&self) -> usize {
        let i = &self.0;
        std::mem::size_of::<ToolPayloadInner>()
            .saturating_add(i.summary.heap_bytes())
            .saturating_add(i.input.resident_bytes())
            .saturating_add(i.metadata.resident_bytes())
            .saturating_add(i.tail.boxed_overhead())
            .saturating_add(i.tail.content_output().map_or(0, ColdStr::resident_bytes))
            .saturating_add(i.tail.meta_output().map_or(0, ColdStr::resident_bytes))
            .saturating_add(i.tail.wire_error().map_or(0, str::len))
    }

    /// Export-time read-only attribution of this payload's resident heap bytes, deduplicating shared
    /// `Arc<ToolPayloadInner>`, `Arc<str>`, and `Arc<[u8]>` allocations through `seen` without
    /// hashing or decompressing payload contents.
    pub fn attributed_bytes(&self, seen: &mut std::collections::HashSet<usize>) -> ToolPayloadBytes {
        let i = &self.0;
        let content = i.tail.content_output();
        let meta_out = i.tail.meta_output();
        let content_raw = content.map_or(0, ColdStr::raw_len);
        let meta_raw = meta_out.map_or(0, ColdStr::raw_len);
        let total_output_bytes = content
            .map_or(0, ColdStr::resident_bytes)
            .saturating_add(meta_out.map_or(0, ColdStr::resident_bytes));
        let has_content_output = content_raw > 0;
        let has_meta_output = meta_raw > 0;
        if !seen.insert(Arc::as_ptr(&self.0) as usize) {
            return ToolPayloadBytes {
                shared: true,
                output_bytes: 0,
                other_bytes: 0,
                total_output_bytes,
                raw_output_bytes: 0,
                compressed_fields: 0,
                has_content_output,
                has_meta_output,
            };
        }
        let (c_res, c_raw) = content.map_or((0, 0), |c| c.resident_and_raw_bytes_dedup(seen));
        let (m_res, m_raw) = meta_out.map_or((0, 0), |m| m.resident_and_raw_bytes_dedup(seen));
        let output_bytes = c_res.saturating_add(m_res);
        let raw_output_bytes = c_raw.saturating_add(m_raw);
        let input_len = i.input.resident_bytes_dedup(seen);
        let meta_len_raw = i.metadata.resident_bytes_dedup(seen);
        let other_bytes = std::mem::size_of::<ToolPayloadInner>()
            .saturating_add(i.summary.heap_bytes_dedup(Some(seen)))
            .saturating_add(input_len)
            .saturating_add(meta_len_raw)
            .saturating_add(i.tail.boxed_overhead())
            .saturating_add(i.tail.wire_error().map_or(0, str::len));
        let compressed_fields = (u8::from(i.input.is_compressed())
            + u8::from(i.metadata.is_compressed())
            + u8::from(content.is_some_and(ColdStr::is_compressed))
            + u8::from(meta_out.is_some_and(ColdStr::is_compressed)))
        .saturating_add(i.summary.compressed_meta_count());
        ToolPayloadBytes {
            shared: false,
            output_bytes,
            other_bytes,
            total_output_bytes,
            raw_output_bytes,
            compressed_fields,
            has_content_output,
            has_meta_output,
        }
    }

    /// Materializes `input` as a `serde_json::Value` on demand without pinning it in a cache.
    pub fn input(&self) -> Value {
        self.0.materialize_input()
    }

    /// Materializes `metadata` as a `serde_json::Value` on demand without pinning it in a cache.
    /// Re-attaches `"output"` and `opencode-kit.*` virtual keys; built-in tools' unread wire blobs
    /// documented on [`Self::raw_metadata`] remain omitted, while custom / MCP tool metadata is
    /// returned losslessly.
    pub fn metadata(&self) -> Value {
        self.0.materialize_metadata()
    }

    /// Targeted streaming extraction of `metadata.files[raw_index].patch` without building `Value`.
    pub fn file_patch(&self, raw_index: usize) -> Option<String> {
        let raw = self.0.metadata.as_cow();
        wire_scan::extract_file_patch(&raw, raw_index)
    }

    pub(super) fn write_preview(&self, w: &mut super::preview::W) {
        // Encode and drop each field sequentially so peak transient decode memory is 1 field.
        w.s(&self.0.input.as_cow());
        w.s(&self.0.metadata.as_cow());
        w.os(self.0.tail.content_output().map(ColdStr::as_cow).as_deref());
        w.os(self.0.tail.meta_output().map(ColdStr::as_cow).as_deref());
        w.os(self.0.tail.wire_error());
        w.oi(self.0.wire_ran());
    }

    #[allow(clippy::too_many_arguments)]
    fn rebuild_metadata(
        &mut self,
        name: &str,
        meta_raw: &str,
        content_out: Option<Box<str>>,
        meta_out: Option<Box<str>>,
        error: Option<Box<str>>,
        ran: Option<i64>,
        keep_meta_out: bool,
        compress: bool,
    ) {
        let mut input = self.0.input.clone();
        if compress {
            input.compress_in_place();
        } else {
            // Preserve the unsettled/running plain invariant if a payload re-enters mutation.
            input.ensure_plain();
        }
        let inner = wire_scan::scan_metadata_with_input(
            name,
            input,
            self.0.summary.input.clone(),
            meta_raw,
            content_out,
            meta_out,
            error,
            ran,
            keep_meta_out,
            compress,
        );
        *self = Self(Arc::new(inner));
    }

    /// Mutates `metadata` without re-parsing or re-scanning `input`.
    pub fn update_metadata(&mut self, f: impl FnOnce(&mut Value)) {
        let mut meta = self.metadata();
        f(&mut meta);
        self.rebuild_metadata("", &json_or_null(&meta), None, None, None, None, true, false);
    }

    pub(super) fn set_called(&mut self, name: &str, new_input: &Value, now: i64) {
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
        *self = Self::from_preview_settled(
            name,
            &json_or_null(new_input),
            &meta_cow,
            content_out,
            meta_out,
            wire_error,
            Some(now),
            false,
        );
    }

    /// SSE `session.tool.progress` hot path: scans only the incoming `new_meta`, reusing the
    /// existing `input` slice, `InputScanResult`, and `opencode-kit.*` virtual fields while
    /// preserving any streamed `"output"` even if `content_output` was already set.
    /// Never compresses while running so streaming deltas pay zero compression overhead.
    pub(super) fn replace_metadata(&mut self, name: &str, new_meta: &Value) {
        let content_out = self
            .0
            .tail
            .content_output()
            .map(|c| c.as_cow().into_owned().into_boxed_str());
        let err = self.0.summary.error().map(Box::from);
        let ran = self.0.summary.ran();
        self.rebuild_metadata(name, &json_or_null(new_meta), content_out, None, err, ran, true, false);
    }

    pub(super) fn finish_call(
        &mut self,
        name: &str,
        new_meta: Option<&Value>,
        err: Option<&Value>,
        content: &Value,
    ) {
        let err_box = err
            .and_then(|e| e["message"].as_str().or_else(|| e.as_str()))
            .map(Box::from)
            .or_else(|| self.0.summary.error().map(Box::from));
        let content_out = extract_tool_output(content).or_else(|| {
            self.0
                .tail
                .content_output()
                .map(|c| c.as_cow().into_owned().into_boxed_str())
        });
        let ran = self.0.summary.ran();
        match new_meta {
            Some(nm) => self.rebuild_metadata(name, &json_or_null(nm), content_out, None, err_box, ran, false, true),
            None => {
                let prev_meta = self.0.metadata.clone();
                let prev_meta_cow = prev_meta.as_cow();
                let prev_meta_out = self
                    .0
                    .tail
                    .meta_output()
                    .map(|c| c.as_cow().into_owned().into_boxed_str());
                self.rebuild_metadata(name, &prev_meta_cow, content_out, prev_meta_out, err_box, ran, false, true);
            }
        }
    }
}

/// The `metadata` of a call that failed with `message`, for a failed call made up to show an
/// error card.
pub fn tool_error_metadata(message: &str) -> Value {
    json!({ TOOL_ERROR: message })
}

pub(super) fn extract_tool_output(content: &Value) -> Option<Box<str>> {
    let texts: Vec<&str> = content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["type"] == "text")
        .filter_map(|c| c["text"].as_str())
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n").into_boxed_str())
}

/// A `shell` message (`SessionMessageShell`) as the one-call step Desktop's
/// `SessionShellMessage` renders.
pub(super) fn shell_step(id: &str, m: &Value) -> super::Assistant {
    let status_str = m["status"].as_str().unwrap_or("running");
    let mut metadata = json!({
        "shellID": m["shellID"],
        "status": status_str,
        "exit": m["exit"],
        "truncated": m["output"]["truncated"],
        "output": m["output"]["output"].as_str().unwrap_or(""),
        SHELL_MESSAGE: true,
    });
    if status_str == "timeout" {
        metadata["timeout"] = true.into();
    }
    let input = json!({ "command": m["command"].as_str().unwrap_or("") });
    let status = if status_str == "running" { ToolStatus::Running } else { ToolStatus::Completed };
    let settled = status != ToolStatus::Running;
    let payload = ToolPayload::from_values_settled("shell", &input, &metadata, None, None, None, settled);
    super::Assistant {
        id: id.to_owned(),
        completed: super::OptTimestamp::from_option(m["time"]["completed"].as_i64()),
        created: m["time"]["created"].as_i64().unwrap_or(0),
        parts: vec![super::Part::tool(id, "shell", status, Vec::new(), payload)].into(),
        ..Default::default()
    }
}

fn object(metadata: &mut Value) -> &mut Value {
    if !metadata.is_object() {
        *metadata = Value::Object(Default::default());
    }
    metadata
}
