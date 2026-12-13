//! Resident heap byte accounting for [`ToolPayload`]: inline estimates, full export-time totals,
//! and deduplicated output-vs-overhead attribution.

use std::sync::Arc;

use super::{ColdStr, ToolPayload, ToolPayloadInner};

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

impl ToolPayload {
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
}
