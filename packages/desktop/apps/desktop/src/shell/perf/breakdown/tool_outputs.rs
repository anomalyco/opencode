//! Export-time tool-output attribution, exclusive `app.transcripts` partition, and read-only
//! cold-pack diagnostics (`diagnostics.toolOutputs` in `rune.perf.v1`).
//!
//! - Runs strictly on demand inside `start_export` / `start_native_export` (zero per-frame cost,
//!   zero `Tracked` mutations, zero cold-chunk decompression, zero payload content hashing).
//! - Keeps `memory.breakdown["app.transcripts"]` unchanged as the single parent byte row while
//!   emitting an **exclusive partition** (`partition.*`) whose slices sum to `totalBytes` with
//!   zero double-counting. When `hotToolOutputsBgIneligibleBytes` is non-zero, an optional
//!   `ineligibleOutputBytesByReason` sub-breakdown subdivides those same charged hot output bytes
//!   by `IneligibleReason` without adding to `totalBytes` (charged bytes, not reclaimable bytes).
//! - Counts actual resident bytes for `ColdStr` fields (`data.len()` for `Compressed`, `s.len()`
//!   for `Plain`), deduplicating shared `Arc<ToolPayloadInner>`, `Arc<str>`, `Arc<[u8]>`,
//!   `Arc<ColdChunkInner>`, and `Arc<ModelRef>` identities via the shared `seen_bytes` pointer set.
//! - Emits strictly compile-time static JSON keys and numeric counters / static enum labels
//!   (zero output text, URLs, session IDs, file paths, or hashes).

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};

use opencode_kit::model::{
    Assistant, AssistantCold, Attachment, ColdChunk, Compaction, Message, Part, TextPhase,
    ToolPart, ToolStatus, Transcript,
};
use rune::time::Instant;

use super::{attachment_heap_bytes, model_ref_arc_bytes, notice_heap_bytes};
use crate::session_pages::cold_pack::{
    ColdPackInspector, ColdPackTiming, IneligibleReason, TranscriptPackClass,
};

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
    fn add(&mut self, reason: IneligibleReason, bytes: u64) {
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

    fn total(&self) -> u64 {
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

    fn write_json(&self, out: &mut impl Write) -> io::Result<()> {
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

/// Top-level `"diagnostics"` payload attached to exported `rune.perf.v1` JSON.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::shell::perf) struct ExportDiagnostics {
    pub(crate) tool_outputs: ToolOutputDiagnostics,
    pub(crate) pose_scroll: rune::present::PoseTelemetry,
    /// Optional: omitted until this window's perf panel has probed a timeline frame.
    pub(in crate::shell::perf) timeline_veto:
        Option<crate::shell::perf::timeline_veto::TimelineVetoReport>,
}

impl ExportDiagnostics {
    /// Writes strictly valid RFC 8259 JSON for the top-level `"diagnostics"` object.
    /// Every key and string value is a compile-time constant (zero runtime text/URLs/IDs).
    pub(in crate::shell::perf) fn write_json(&self, out: &mut impl Write) -> io::Result<()> {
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
        out.write_all(b"\n  }")
    }
}

fn write_opt_u64(out: &mut impl Write, v: Option<u64>) -> io::Result<()> {
    match v {
        Some(n) => write!(out, "{n}"),
        None => out.write_all(b"null"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputBucket {
    Fg,
    BgEligibleReady,
    BgEligibleCooling,
    BgProtectedTail,
    BgIneligible(IneligibleReason),
}

#[derive(Default)]
pub(super) struct TranscriptAccumulator {
    partition: ToolOutputPartition,
    cold: ColdChunkDiagnostics,
    payloads: ToolPayloadDiagnostics,
    eligibility: EligibilityDiagnostics,
    min_cooldown_remaining_ms: Option<u64>,
    ineligible_output_bytes_by_reason: IneligibleReasonBytes,
}

impl TranscriptAccumulator {
    #[inline]
    pub(super) fn add_overhead(&mut self, bytes: usize) {
        self.partition.other_hot_and_overhead_bytes =
            self.partition.other_hot_and_overhead_bytes.saturating_add(bytes as u64);
    }

    fn add_output(&mut self, bucket: OutputBucket, bytes: usize) {
        let b = bytes as u64;
        match bucket {
            OutputBucket::Fg => {
                self.partition.hot_tool_outputs_fg_bytes =
                    self.partition.hot_tool_outputs_fg_bytes.saturating_add(b);
            }
            OutputBucket::BgEligibleReady => {
                self.partition.hot_tool_outputs_bg_eligible_ready_bytes =
                    self.partition.hot_tool_outputs_bg_eligible_ready_bytes.saturating_add(b);
            }
            OutputBucket::BgEligibleCooling => {
                self.partition.hot_tool_outputs_bg_eligible_cooling_bytes =
                    self.partition.hot_tool_outputs_bg_eligible_cooling_bytes.saturating_add(b);
            }
            OutputBucket::BgProtectedTail => {
                self.partition.hot_tool_outputs_bg_protected_tail_bytes =
                    self.partition.hot_tool_outputs_bg_protected_tail_bytes.saturating_add(b);
            }
            OutputBucket::BgIneligible(reason) => {
                self.partition.hot_tool_outputs_bg_ineligible_bytes =
                    self.partition.hot_tool_outputs_bg_ineligible_bytes.saturating_add(b);
                self.ineligible_output_bytes_by_reason.add(reason, b);
            }
        }
    }

    fn record_ineligible(&mut self, reason: IneligibleReason) {
        self.eligibility.bg_ineligible = self.eligibility.bg_ineligible.saturating_add(1);
        let r = &mut self.eligibility.ineligible_reasons;
        match reason {
            IneligibleReason::ParkedServer => r.parked_server = r.parked_server.saturating_add(1),
            IneligibleReason::BelowMinMessages => {
                r.below_min_messages = r.below_min_messages.saturating_add(1);
            }
            IneligibleReason::OtherWindow => r.other_window = r.other_window.saturating_add(1),
            IneligibleReason::BlockedLive => r.blocked_live = r.blocked_live.saturating_add(1),
            IneligibleReason::NoAnchor => r.no_anchor = r.no_anchor.saturating_add(1),
            IneligibleReason::ProtectedTail => {
                r.protected_tail = r.protected_tail.saturating_add(1);
            }
            IneligibleReason::SingleTurn => r.single_turn = r.single_turn.saturating_add(1),
            IneligibleReason::UnsettledWork => {
                r.unsettled_work = r.unsettled_work.saturating_add(1);
            }
        }
    }

    fn record_active_class(&mut self, t: &Transcript, class: TranscriptPackClass) {
        self.eligibility.transcripts_total = self.eligibility.transcripts_total.saturating_add(1);
        self.eligibility.active_server_transcripts =
            self.eligibility.active_server_transcripts.saturating_add(1);
        match class {
            TranscriptPackClass::Foreground => {
                self.eligibility.foreground = self.eligibility.foreground.saturating_add(1);
            }
            TranscriptPackClass::BgEligibleReady { avail } => {
                let split = avail.min(t.messages.len());
                self.eligibility.bg_eligible_ready = self.eligibility.bg_eligible_ready.saturating_add(1);
                self.eligibility.bg_packable_messages =
                    self.eligibility.bg_packable_messages.saturating_add(split as u64);
                self.eligibility.bg_protected_tail_messages = self
                    .eligibility
                    .bg_protected_tail_messages
                    .saturating_add((t.messages.len() - split) as u64);
            }
            TranscriptPackClass::BgEligibleCooling { avail, remaining_ms } => {
                let split = avail.min(t.messages.len());
                self.eligibility.bg_eligible_cooling =
                    self.eligibility.bg_eligible_cooling.saturating_add(1);
                self.eligibility.bg_packable_messages =
                    self.eligibility.bg_packable_messages.saturating_add(split as u64);
                self.eligibility.bg_protected_tail_messages = self
                    .eligibility
                    .bg_protected_tail_messages
                    .saturating_add((t.messages.len() - split) as u64);
                if let Some(rem) = remaining_ms {
                    self.min_cooldown_remaining_ms =
                        Some(self.min_cooldown_remaining_ms.map_or(rem, |prev| prev.min(rem)));
                }
            }
            TranscriptPackClass::BgIneligible(reason) => {
                self.record_ineligible(reason);
            }
        }
    }

    /// Walks all transcripts on the active server in deterministic retention-priority order
    /// (`Foreground` -> `BgIneligible` & `BgProtectedTail` -> `BgEligibleCooling` prefix ->
    /// `BgEligibleReady` prefix -> cold chunks) so shared `Arc<ToolPayloadInner>` handles are
    /// always attributed to their highest-retention owner and never double-counted.
    pub(super) fn walk_active_transcripts(
        &mut self,
        map: &HashMap<String, Transcript>,
        inspector: &ColdPackInspector<'_>,
        now: Instant,
        seen_bytes: &mut HashSet<usize>,
    ) {
        let bucket = size_of::<String>() + size_of::<Transcript>() + 1;
        self.add_overhead(map.capacity().saturating_mul(bucket));

        let mut planned: Vec<(&str, &Transcript, TranscriptPackClass)> =
            Vec::with_capacity(map.len());
        for (k, t) in map {
            self.add_overhead(
                k.capacity()
                    .saturating_add(t.session.capacity())
                    .saturating_add(t.messages.capacity().saturating_mul(size_of::<Message>()))
                    .saturating_add(t.append_proof_bytes()),
            );
            let class = inspector.classify_active(k.as_str(), t, now);
            self.record_active_class(t, class);
            planned.push((k.as_str(), t, class));
        }
        planned.sort_unstable_by(|a, b| a.0.cmp(b.0));

        // Pass 1: foreground session claims shared payloads first.
        for &(_, t, class) in &planned {
            if matches!(class, TranscriptPackClass::Foreground) {
                self.walk_messages(&t.messages, OutputBucket::Fg, seen_bytes);
            }
        }
        // Pass 2: ineligible background transcripts and protected hot tails claim next.
        for &(_, t, class) in &planned {
            match class {
                TranscriptPackClass::BgIneligible(reason) => {
                    self.walk_messages(&t.messages, OutputBucket::BgIneligible(reason), seen_bytes);
                }
                TranscriptPackClass::BgEligibleReady { avail }
                | TranscriptPackClass::BgEligibleCooling { avail, .. } => {
                    let split = avail.min(t.messages.len());
                    self.walk_messages(&t.messages[split..], OutputBucket::BgProtectedTail, seen_bytes);
                }
                TranscriptPackClass::Foreground => {}
            }
        }
        // Pass 3: cooling packable prefixes.
        for &(_, t, class) in &planned {
            if let TranscriptPackClass::BgEligibleCooling { avail, .. } = class {
                let split = avail.min(t.messages.len());
                self.walk_messages(&t.messages[..split], OutputBucket::BgEligibleCooling, seen_bytes);
            }
        }
        // Pass 4: ready-to-pack prefixes (strictly payloads not pinned by FG/tail/cooling).
        for &(_, t, class) in &planned {
            if let TranscriptPackClass::BgEligibleReady { avail } = class {
                let split = avail.min(t.messages.len());
                self.walk_messages(&t.messages[..split], OutputBucket::BgEligibleReady, seen_bytes);
            }
        }
        // Pass 5: stored cold chunks.
        for &(_, t, _) in &planned {
            self.walk_cold_chunks(t.cold_chunks(), seen_bytes);
        }
    }

    /// Walks transcripts owned by a parked server (which cool via their own per-server
    /// `cold_pack::Driver` during `poll.bg_servers`, while export attribution keeps their hot tail
    /// under `ParkedServer` without swapping checkouts), deduplicating shared payloads and cold
    /// chunks against `seen_bytes`.
    pub(super) fn walk_parked_transcripts(
        &mut self,
        map: &HashMap<String, Transcript>,
        seen_bytes: &mut HashSet<usize>,
    ) {
        let bucket = size_of::<String>() + size_of::<Transcript>() + 1;
        self.add_overhead(map.capacity().saturating_mul(bucket));

        let mut items: Vec<(&str, &Transcript)> = Vec::with_capacity(map.len());
        for (k, t) in map {
            self.add_overhead(
                k.capacity()
                    .saturating_add(t.session.capacity())
                    .saturating_add(t.messages.capacity().saturating_mul(size_of::<Message>()))
                    .saturating_add(t.append_proof_bytes()),
            );
            items.push((k.as_str(), t));
        }
        items.sort_unstable_by(|a, b| a.0.cmp(b.0));

        for (_, t) in items {
            self.eligibility.transcripts_total = self.eligibility.transcripts_total.saturating_add(1);
            self.eligibility.parked_server_transcripts =
                self.eligibility.parked_server_transcripts.saturating_add(1);
            self.record_ineligible(IneligibleReason::ParkedServer);
            self.walk_messages(
                &t.messages,
                OutputBucket::BgIneligible(IneligibleReason::ParkedServer),
                seen_bytes,
            );
            self.walk_cold_chunks(t.cold_chunks(), seen_bytes);
        }
    }

    /// Accounts for one reconnect-bridge message inside `app.pages` (never added into the
    /// `app.transcripts` partition), deduplicating shared `ToolPayload` allocations against
    /// `seen_bytes` and recording cross-owner bridge payload reuse in diagnostics.
    pub(super) fn bridge_message_bytes(
        &mut self,
        msg: &Message,
        seen_bytes: &mut HashSet<usize>,
    ) -> usize {
        match msg {
            Message::User { id, text } => id.capacity().saturating_add(text.resident_bytes_dedup(seen_bytes)),
            Message::Assistant(a) => self.bridge_assistant_bytes(a, seen_bytes),
            Message::Note { id, text, step, .. } => id
                .capacity()
                .saturating_add(text.capacity())
                .saturating_add(size_of::<Assistant>())
                .saturating_add(self.bridge_assistant_bytes(step, seen_bytes)),
            Message::Compaction(c) => compaction_heap_bytes(c),
            Message::Notice(n) => notice_heap_bytes(n, seen_bytes),
        }
    }

    pub(super) fn finish(mut self, timing: ColdPackTiming) -> (usize, ExportDiagnostics) {
        let p = &mut self.partition;
        p.total_bytes = p
            .hot_tool_outputs_fg_bytes
            .saturating_add(p.hot_tool_outputs_bg_eligible_ready_bytes)
            .saturating_add(p.hot_tool_outputs_bg_eligible_cooling_bytes)
            .saturating_add(p.hot_tool_outputs_bg_protected_tail_bytes)
            .saturating_add(p.hot_tool_outputs_bg_ineligible_bytes)
            .saturating_add(p.other_hot_and_overhead_bytes)
            .saturating_add(p.cold_stored_bytes);
        debug_assert_eq!(
            self.ineligible_output_bytes_by_reason.total(),
            p.hot_tool_outputs_bg_ineligible_bytes,
        );
        let total = usize::try_from(p.total_bytes).unwrap_or(usize::MAX);
        let diag = ExportDiagnostics {
            pose_scroll: rune::present::PoseTelemetry::default(),
            timeline_veto: None,
            tool_outputs: ToolOutputDiagnostics {
                partition: self.partition,
                cold: self.cold,
                payloads: self.payloads,
                eligibility: self.eligibility,
                timing,
                min_cooldown_remaining_ms: self.min_cooldown_remaining_ms,
                ineligible_output_bytes_by_reason: self.ineligible_output_bytes_by_reason,
            },
        };
        (total, diag)
    }

    fn walk_messages(
        &mut self,
        messages: &[Message],
        bucket: OutputBucket,
        seen_bytes: &mut HashSet<usize>,
    ) {
        for msg in messages {
            match msg {
                Message::User { id, text } => {
                    self.add_overhead(id.capacity().saturating_add(text.resident_bytes_dedup(seen_bytes)));
                }
                Message::Assistant(a) => self.walk_assistant(a, bucket, seen_bytes),
                Message::Note { id, text, step, .. } => {
                    self.add_overhead(
                        id.capacity()
                            .saturating_add(text.capacity())
                            .saturating_add(size_of::<Assistant>()),
                    );
                    self.walk_assistant(step, bucket, seen_bytes);
                }
                Message::Compaction(c) => self.add_overhead(compaction_heap_bytes(c)),
                Message::Notice(n) => self.add_overhead(notice_heap_bytes(n, seen_bytes)),
            }
        }
    }

    fn walk_assistant(
        &mut self,
        a: &Assistant,
        bucket: OutputBucket,
        seen_bytes: &mut HashSet<usize>,
    ) {
        self.add_overhead(assistant_base_bytes(a, seen_bytes));
        for part in &a.parts {
            match part {
                Part::Text { text } => self.add_overhead(text.resident_bytes_dedup(seen_bytes)),
                Part::Reasoning { text, .. } => self.add_overhead(text.resident_bytes_dedup(seen_bytes)),
                Part::Tool(tool) => {
                    self.add_overhead(tool_part_overhead_bytes(tool, seen_bytes));
                    let pb = tool.payload.attributed_bytes(seen_bytes);
                    self.add_overhead(pb.other_bytes);
                    self.add_output(bucket, pb.output_bytes);

                    let pl = &mut self.payloads;
                    pl.total_tool_parts = pl.total_tool_parts.saturating_add(1);
                    let slots = u64::from(pb.has_content_output) + u64::from(pb.has_meta_output);
                    pl.total_output_string_refs = pl.total_output_string_refs.saturating_add(slots);
                    pl.total_output_bytes =
                        pl.total_output_bytes.saturating_add(pb.total_output_bytes as u64);
                    if pb.shared {
                        pl.shared_payload_refs = pl.shared_payload_refs.saturating_add(1);
                    } else {
                        pl.unique_payloads = pl.unique_payloads.saturating_add(1);
                        pl.unique_output_strings = pl.unique_output_strings.saturating_add(slots);
                        pl.unique_output_bytes = pl.unique_output_bytes.saturating_add(pb.output_bytes as u64);
                        pl.unique_output_raw_bytes = pl.unique_output_raw_bytes.saturating_add(pb.raw_output_bytes as u64);
                        pl.compressed_payload_fields = pl.compressed_payload_fields.saturating_add(u64::from(pb.compressed_fields));
                        if pb.has_content_output { pl.content_output_strings = pl.content_output_strings.saturating_add(1); }
                        if pb.has_meta_output { pl.meta_output_strings = pl.meta_output_strings.saturating_add(1); }
                    }
                    if pb.total_output_bytes > 0 {
                        if tool.status == ToolStatus::Completed {
                            pl.completed_tool_parts_with_output =
                                pl.completed_tool_parts_with_output.saturating_add(1);
                        } else {
                            pl.non_completed_tool_parts_with_output =
                                pl.non_completed_tool_parts_with_output.saturating_add(1);
                        }
                    }
                }
            }
        }
    }

    fn bridge_assistant_bytes(
        &mut self,
        a: &Assistant,
        seen_bytes: &mut HashSet<usize>,
    ) -> usize {
        let mut total = assistant_base_bytes(a, seen_bytes);
        for part in &a.parts {
            total = total.saturating_add(match part {
                Part::Text { text } => text.resident_bytes_dedup(seen_bytes),
                Part::Reasoning { text, .. } => text.resident_bytes_dedup(seen_bytes),
                Part::Tool(tool) => {
                    let overhead = tool_part_overhead_bytes(tool, seen_bytes);
                    let pb = tool.payload.attributed_bytes(seen_bytes);
                    if pb.shared {
                        self.payloads.shared_bridge_payload_refs =
                            self.payloads.shared_bridge_payload_refs.saturating_add(1);
                    }
                    overhead
                        .saturating_add(pb.other_bytes)
                        .saturating_add(pb.output_bytes)
                }
            });
        }
        total
    }

    fn walk_cold_chunks(&mut self, cold: &[ColdChunk], seen_bytes: &mut HashSet<usize>) {
        if cold.is_empty() {
            return;
        }
        self.add_overhead(cold.len().saturating_mul(size_of::<ColdChunk>()));
        for chunk in cold {
            self.cold.total_chunk_refs = self.cold.total_chunk_refs.saturating_add(1);
            if !seen_bytes.insert(chunk.ptr_id()) {
                continue;
            }
            self.cold.unique_chunks = self.cold.unique_chunks.saturating_add(1);
            if chunk.is_compressed() {
                self.cold.compressed_chunks = self.cold.compressed_chunks.saturating_add(1);
            } else {
                self.cold.raw_fallback_chunks = self.cold.raw_fallback_chunks.saturating_add(1);
            }
            self.cold.cold_messages =
                self.cold.cold_messages.saturating_add(chunk.msg_count() as u64);
            // Raw logical encoded size is reported strictly in diagnostics (never in heap byte totals).
            self.cold.raw_logical_bytes =
                self.cold.raw_logical_bytes.saturating_add(chunk.raw_len() as u64);
            let stored = chunk.stored_bytes() as u64;
            self.cold.stored_bytes = self.cold.stored_bytes.saturating_add(stored);
            self.partition.cold_stored_bytes =
                self.partition.cold_stored_bytes.saturating_add(stored);
            let meta_overhead = chunk
                .first_id()
                .len()
                .saturating_add(chunk.last_id().len())
                .saturating_add(chunk.min_id().len())
                .saturating_add(chunk.max_id().len())
                .saturating_add(chunk.user_ids().len().saturating_mul(size_of::<Box<str>>()))
                .saturating_add(chunk.user_ids().iter().fold(0usize, |a, u| a.saturating_add(u.len())));
            self.add_overhead(meta_overhead);
        }
    }
}

fn assistant_base_bytes(a: &Assistant, seen_bytes: &mut HashSet<usize>) -> usize {
    let mut total = a
        .id
        .capacity()
        .saturating_add(a.agent.as_ref().map_or(0, |ag| ag.heap_bytes(seen_bytes)))
        .saturating_add(a.model.as_ref().map_or(0, |m| model_ref_arc_bytes(m, seen_bytes)))
        .saturating_add(a.parts.len().saturating_mul(size_of::<Part>() + size_of::<u64>()));
    if let Some(c) = a.cold.as_deref() {
        total = total
            .saturating_add(size_of::<AssistantCold>())
            .saturating_add(c.error.as_ref().map_or(0, String::capacity))
            .saturating_add(c.text_phases.capacity().saturating_mul(size_of::<(usize, TextPhase)>()))
            .saturating_add(c.changed.capacity().saturating_mul(size_of::<String>()));
        if let Some(f) = &c.failure {
            total = total
                .saturating_add(f.kind.capacity())
                .saturating_add(f.message.capacity())
                .saturating_add(f.body.as_ref().map_or(0, String::capacity));
        }
        if let Some(r) = &c.retry {
            total = total.saturating_add(r.message.capacity());
        }
        for path in &c.changed {
            total = total.saturating_add(path.capacity());
        }
    }
    total
}

fn tool_part_overhead_bytes(tool: &ToolPart, seen_bytes: &mut HashSet<usize>) -> usize {
    size_of::<ToolPart>()
        .saturating_add(tool.id.len())
        .saturating_add(tool.name.heap_bytes(seen_bytes))
        .saturating_add(tool.files.as_deref().map_or(0, |files| {
            files.len().saturating_mul(size_of::<Attachment>()).saturating_add(
                files
                    .iter()
                    .fold(0usize, |acc, f| acc.saturating_add(attachment_heap_bytes(f, seen_bytes))),
            )
        }))
}

fn compaction_heap_bytes(c: &Compaction) -> usize {
    c.id.capacity()
        .saturating_add(c.summary.capacity())
        .saturating_add(
            c.error
                .as_ref()
                .map_or(0, |(k, m)| k.capacity().saturating_add(m.capacity())),
        )
}