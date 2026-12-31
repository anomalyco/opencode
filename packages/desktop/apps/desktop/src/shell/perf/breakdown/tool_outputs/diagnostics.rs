//! Export-time tool-output diagnostics snapshot types and their strictly static-key
//! `rune.perf.v1` `"diagnostics"` JSON writer (split from `tool_outputs.rs`).

use std::io::{self, Write};

use crate::session_pages::cold_pack::{ColdPackTiming, IneligibleReason};

/// Exclusive byte partition of `app.transcripts` (mutually exclusive, collectively exhaustive).
///
/// Invariant: the seven exclusive slices sum exactly to `total_bytes`, which matches the single
/// `memory.breakdown["app.transcripts"]` row. Never added back into `memory.breakdown`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::shell::perf) struct ToolOutputPartition {
    pub(crate) total_bytes: u64,
    pub(crate) hot_tool_outputs_fg_bytes: u64,
    pub(crate) hot_tool_outputs_bg_eligible_ready_bytes: u64,
    pub(crate) hot_tool_outputs_bg_eligible_cooling_bytes: u64,
    pub(crate) hot_tool_outputs_bg_protected_tail_bytes: u64,
    pub(crate) hot_tool_outputs_bg_ineligible_bytes: u64,
    pub(crate) other_hot_and_overhead_bytes: u64,
    pub(crate) cold_stored_bytes: u64,
}

/// Separate cold-chunk storage and logical byte diagnostics (never added into parent byte totals).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::shell::perf) struct ColdChunkDiagnostics {
    pub(crate) stored_bytes: u64,
    pub(crate) raw_logical_bytes: u64,
    pub(crate) unique_chunks: u64,
    pub(crate) total_chunk_refs: u64,
    pub(crate) compressed_chunks: u64,
    pub(crate) raw_fallback_chunks: u64,
    pub(crate) cold_messages: u64,
}

/// Separate unique-vs-total tool payload and output string allocation counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::shell::perf) struct ToolPayloadDiagnostics {
    pub(crate) total_tool_parts: u64,
    pub(crate) unique_payloads: u64,
    pub(crate) shared_payload_refs: u64,
    pub(crate) shared_bridge_payload_refs: u64,
    pub(crate) unique_output_strings: u64,
    pub(crate) total_output_string_refs: u64,
    pub(crate) unique_output_bytes: u64,
    pub(crate) unique_output_raw_bytes: u64,
    pub(crate) total_output_bytes: u64,
    pub(crate) compressed_payload_fields: u64,
    pub(crate) content_output_strings: u64,
    pub(crate) meta_output_strings: u64,
    pub(crate) completed_tool_parts_with_output: u64,
    pub(crate) non_completed_tool_parts_with_output: u64,
}

/// Non-identifying counts of why background transcripts are currently ineligible for cold packing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::shell::perf) struct IneligibleReasonCounts {
    pub(crate) parked_server: u64,
    pub(crate) below_min_messages: u64,
    pub(crate) other_window: u64,
    pub(crate) blocked_live: u64,
    pub(crate) no_anchor: u64,
    pub(crate) protected_tail: u64,
    pub(crate) single_turn: u64,
    pub(crate) unsettled_work: u64,
}

/// Separate transcript-level foreground/background and cold-pack eligibility counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::shell::perf) struct EligibilityDiagnostics {
    pub(crate) transcripts_total: u64,
    pub(crate) active_server_transcripts: u64,
    pub(crate) parked_server_transcripts: u64,
    pub(crate) foreground: u64,
    pub(crate) bg_eligible_ready: u64,
    pub(crate) bg_eligible_cooling: u64,
    pub(crate) bg_ineligible: u64,
    pub(crate) bg_packable_messages: u64,
    pub(crate) bg_protected_tail_messages: u64,
    pub(crate) ineligible_reasons: IneligibleReasonCounts,
}

/// Charged hot tool-output bytes attributed to `partition.hotToolOutputsBgIneligibleBytes`,
/// subdivided by the owning transcript's [`IneligibleReason`].
///
/// - Reuses the shared `seen_bytes` deduplication set and retention-priority walk order
///   (active foreground and earlier passes claim shared payloads first).
/// - Sums identically to `partition.hotToolOutputsBgIneligibleBytes` without adding to
///   `partition.totalBytes` or `memory.breakdown`.
/// - Reports **charged hot output bytes**, not reclaimable bytes (ineligible transcripts remain
///   hot due to live guards, turn/tail invariants, or parked-server ownership).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::shell::perf) struct IneligibleReasonBytes {
    pub(crate) parked_server: u64,
    pub(crate) below_min_messages: u64,
    pub(crate) other_window: u64,
    pub(crate) blocked_live: u64,
    pub(crate) no_anchor: u64,
    pub(crate) protected_tail: u64,
    pub(crate) single_turn: u64,
    pub(crate) unsettled_work: u64,
}

impl IneligibleReasonBytes {
    pub(super) fn add(&mut self, reason: IneligibleReason, bytes: u64) {
        let slot = match reason {
            IneligibleReason::ParkedServer => &mut self.parked_server,
            IneligibleReason::BelowMinMessages => &mut self.below_min_messages,
            IneligibleReason::OtherWindow => &mut self.other_window,
            IneligibleReason::BlockedLive => &mut self.blocked_live,
            IneligibleReason::NoAnchor => &mut self.no_anchor,
            IneligibleReason::ProtectedTail => &mut self.protected_tail,
            IneligibleReason::SingleTurn => &mut self.single_turn,
            IneligibleReason::UnsettledWork => &mut self.unsettled_work,
        };
        *slot = slot.saturating_add(bytes);
    }

    pub(super) fn total(&self) -> u64 {
        self.parked_server
            .saturating_add(self.below_min_messages)
            .saturating_add(self.other_window)
            .saturating_add(self.blocked_live)
            .saturating_add(self.no_anchor)
            .saturating_add(self.protected_tail)
            .saturating_add(self.single_turn)
            .saturating_add(self.unsettled_work)
    }

    fn is_zero(&self) -> bool {
        self.total() == 0
    }

    #[inline(never)]
    fn write_json(&self, out: &mut dyn Write) -> io::Result<()> {
        write!(
            out,
            "{{ \"parkedServer\": {}, \"belowMinMessages\": {}, \"otherWindow\": {}, \
             \"blockedLive\": {}, \"noAnchor\": {}, \"protectedTail\": {}, \
             \"singleTurn\": {}, \"unsettledWork\": {} }}",
            self.parked_server,
            self.below_min_messages,
            self.other_window,
            self.blocked_live,
            self.no_anchor,
            self.protected_tail,
            self.single_turn,
            self.unsettled_work,
        )
    }
}

/// Complete privacy-safe tool-output attribution and cold-pack diagnostics snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::shell::perf) struct ToolOutputDiagnostics {
    pub(crate) partition: ToolOutputPartition,
    pub(crate) cold: ColdChunkDiagnostics,
    pub(crate) payloads: ToolPayloadDiagnostics,
    pub(crate) eligibility: EligibilityDiagnostics,
    pub(crate) timing: ColdPackTiming,
    pub(crate) min_cooldown_remaining_ms: Option<u64>,
    pub(crate) ineligible_output_bytes_by_reason: IneligibleReasonBytes,
}

/// Export-time privacy-safe snapshot of `procwatch::alloc::heap()` counters and static thread
/// tags reconciled against additive Rust `GlobalAlloc` rows in `memory.breakdown`.
///
/// Every tag key is a compile-time `&'static str` (never runtime paths, IDs, or text), and zero-byte
/// tags are omitted on export. Signed tag net bytes reflect cross-thread allocation/free balance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::shell::perf) struct AllocatorDiagnostics {
    pub(crate) live_bytes: u64,
    pub(crate) peak_bytes: u64,
    pub(crate) allocation_requests: u64,
    pub(crate) largest_allocation_bytes: u64,
    pub(crate) accounted_breakdown_bytes: u64,
    pub(crate) unattributed_live_bytes: u64,
    pub(crate) tags: Vec<(&'static str, i64)>,
}

impl AllocatorDiagnostics {
    #[inline(never)]
    fn write_json(&self, out: &mut dyn Write) -> io::Result<()> {
        write!(
            out,
            "{{ \"liveBytes\": {}, \"peakBytes\": {}, \"allocationRequests\": {}, \
             \"largestAllocationBytes\": {}, \"accountedBreakdownBytes\": {}, \
             \"unattributedLiveBytes\": {}, \"tags\": {{",
            self.live_bytes,
            self.peak_bytes,
            self.allocation_requests,
            self.largest_allocation_bytes,
            self.accounted_breakdown_bytes,
            self.unattributed_live_bytes,
        )?;
        let mut first = true;
        for &(tag, live_bytes) in &self.tags {
            if live_bytes == 0 {
                continue;
            }
            if first {
                out.write_all(b" ")?;
                first = false;
            } else {
                out.write_all(b", ")?;
            }
            write_json_static_str(out, tag)?;
            write!(out, ": {{ \"liveBytes\": {live_bytes} }}")?;
        }
        if !first {
            out.write_all(b" ")?;
        }
        out.write_all(b"} }")
    }
}

/// Top-level `"diagnostics"` payload attached to exported `rune.perf.v1` JSON.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::shell::perf) struct ExportDiagnostics {
    pub(crate) tool_outputs: ToolOutputDiagnostics,
    pub(crate) pose_scroll: rune::present::PoseTelemetry,
    /// Optional: omitted until this window's perf panel has probed a timeline frame.
    pub(in crate::shell::perf) timeline_veto:
        Option<crate::shell::perf::timeline_veto::TimelineVetoReport>,
    /// Optional: omitted on `wasm32` or when `procwatch::alloc::Counting` is not installed.
    pub(in crate::shell::perf) allocator: Option<AllocatorDiagnostics>,
}

impl ExportDiagnostics {
    /// Writes strictly valid RFC 8259 JSON for the top-level `"diagnostics"` object.
    /// Every key and string value is a compile-time constant (zero runtime text/URLs/IDs).
    #[inline(never)]
    pub(in crate::shell::perf) fn write_json(&self, out: &mut dyn Write) -> io::Result<()> {
        let d = &self.tool_outputs;
        let p = &d.partition;
        let c = &d.cold;
        let pl = &d.payloads;
        let e = &d.eligibility;
        let r = &e.ineligible_reasons;
        let t = &d.timing;

        write!(
            out,
            "{{\n    \"toolOutputs\": {{\n      \"partition\": {{ \
             \"totalBytes\": {}, \
             \"hotToolOutputsFgBytes\": {}, \
             \"hotToolOutputsBgEligibleReadyBytes\": {}, \
             \"hotToolOutputsBgEligibleCoolingBytes\": {}, \
             \"hotToolOutputsBgProtectedTailBytes\": {}, \
             \"hotToolOutputsBgIneligibleBytes\": {}, \
             \"otherHotAndOverheadBytes\": {}, \
             \"coldStoredBytes\": {} }},\n      \"cold\": {{ \
             \"storedBytes\": {}, \
             \"rawLogicalBytes\": {}, \
             \"uniqueChunks\": {}, \
             \"totalChunkRefs\": {}, \
             \"compressedChunks\": {}, \
             \"rawFallbackChunks\": {}, \
             \"coldMessages\": {} }},\n      \"payloads\": {{ \
             \"totalToolParts\": {}, \
             \"uniquePayloads\": {}, \
             \"sharedPayloadRefs\": {}, \
             \"sharedBridgePayloadRefs\": {}, \
             \"uniqueOutputStrings\": {}, \
             \"totalOutputStringRefs\": {}, \
             \"uniqueOutputBytes\": {}, \
             \"uniqueOutputRawBytes\": {}, \
             \"totalOutputBytes\": {}, \
             \"compressedPayloadFields\": {}, \
             \"contentOutputStrings\": {}, \
             \"metaOutputStrings\": {}, \
             \"completedToolPartsWithOutput\": {}, \
             \"nonCompletedToolPartsWithOutput\": {} }},\n      \"eligibility\": {{ \
             \"transcriptsTotal\": {}, \
             \"activeServerTranscripts\": {}, \
             \"parkedServerTranscripts\": {}, \
             \"foreground\": {}, \
             \"bgEligibleReady\": {}, \
             \"bgEligibleCooling\": {}, \
             \"bgIneligible\": {}, \
             \"bgPackableMessages\": {}, \
             \"bgProtectedTailMessages\": {}, \
             \"ineligibleReasons\": {{ \
             \"parkedServer\": {}, \
             \"belowMinMessages\": {}, \
             \"otherWindow\": {}, \
             \"blockedLive\": {}, \
             \"noAnchor\": {}, \
             \"protectedTail\": {}, \
             \"singleTurn\": {}, \
             \"unsettledWork\": {} }} }},\n      \"coldPackTiming\": {{ \
             \"cooldownMs\": {}, \
             \"chunkPaceMs\": {}, \
             \"keepTailMessages\": {}, \
             \"minPackExtraMessages\": {}, \
             \"driverPhase\": \"{}\", \
             \"wakeSlot\": \"{}\", \
             \"nextDueInMs\": ",
            p.total_bytes,
            p.hot_tool_outputs_fg_bytes,
            p.hot_tool_outputs_bg_eligible_ready_bytes,
            p.hot_tool_outputs_bg_eligible_cooling_bytes,
            p.hot_tool_outputs_bg_protected_tail_bytes,
            p.hot_tool_outputs_bg_ineligible_bytes,
            p.other_hot_and_overhead_bytes,
            p.cold_stored_bytes,
            c.stored_bytes,
            c.raw_logical_bytes,
            c.unique_chunks,
            c.total_chunk_refs,
            c.compressed_chunks,
            c.raw_fallback_chunks,
            c.cold_messages,
            pl.total_tool_parts, pl.unique_payloads, pl.shared_payload_refs, pl.shared_bridge_payload_refs,
            pl.unique_output_strings, pl.total_output_string_refs,
            pl.unique_output_bytes, pl.unique_output_raw_bytes, pl.total_output_bytes, pl.compressed_payload_fields,
            pl.content_output_strings, pl.meta_output_strings,
            pl.completed_tool_parts_with_output, pl.non_completed_tool_parts_with_output,
            e.transcripts_total,
            e.active_server_transcripts,
            e.parked_server_transcripts,
            e.foreground,
            e.bg_eligible_ready,
            e.bg_eligible_cooling,
            e.bg_ineligible,
            e.bg_packable_messages,
            e.bg_protected_tail_messages,
            r.parked_server,
            r.below_min_messages,
            r.other_window,
            r.blocked_live,
            r.no_anchor,
            r.protected_tail,
            r.single_turn,
            r.unsettled_work,
            t.cooldown_ms,
            t.chunk_pace_ms,
            t.keep_tail_messages,
            t.min_pack_extra_messages,
            t.driver_phase,
            t.wake_slot,
        )?;
        write_opt_u64(out, t.next_due_in_ms)?;
        write!(
            out,
            ", \"coolingTrackedCount\": {}, \"coolingCooledCount\": {}, \"minCooldownRemainingMs\": ",
            t.cooling_tracked_count, t.cooling_cooled_count,
        )?;
        write_opt_u64(out, d.min_cooldown_remaining_ms)?;
        out.write_all(b", \"maxCooldownElapsedMs\": ")?;
        write_opt_u64(out, t.max_cooldown_elapsed_ms)?;
        out.write_all(b" }")?;
        if !d.ineligible_output_bytes_by_reason.is_zero() {
            out.write_all(b",\n      \"ineligibleOutputBytesByReason\": ")?;
            d.ineligible_output_bytes_by_reason.write_json(out)?;
        }
        out.write_all(b"\n    },\n    \"poseScroll\": ")?;
        crate::shell::perf::pose::write_json(&self.pose_scroll, out)?;
        crate::shell::perf::timeline_veto::write_field(self.timeline_veto.as_ref(), out)?;
        if let Some(alloc) = &self.allocator {
            out.write_all(b",\n    \"allocator\": ")?;
            alloc.write_json(out)?;
        }
        out.write_all(b"\n  }")
    }
}

#[inline(never)]
fn write_json_static_str(out: &mut dyn Write, s: &'static str) -> io::Result<()> {
    out.write_all(b"\"")?;
    for b in s.bytes() {
        match b {
            b'"' => out.write_all(b"\\\"")?,
            b'\\' => out.write_all(b"\\\\")?,
            b'\n' => out.write_all(b"\\n")?,
            b'\r' => out.write_all(b"\\r")?,
            b'\t' => out.write_all(b"\\t")?,
            0x00..=0x1f => write!(out, "\\u{b:04x}")?,
            _ => out.write_all(&[b])?,
        }
    }
    out.write_all(b"\"")
}

#[inline(never)]
fn write_opt_u64(out: &mut dyn Write, v: Option<u64>) -> io::Result<()> {
    match v {
        Some(n) => write!(out, "{n}"),
        None => out.write_all(b"null"),
    }
}
