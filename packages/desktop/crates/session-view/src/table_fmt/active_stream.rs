//! Per-slot streaming state and incremental output buffer for [`super::stream_cache`].
//!
//! Keeps either a zero-copy verified append-only epoch ([`PrefixCheck::Verified`]) or exact
//! retained prefix bytes ([`PrefixCheck::Unverified`]), pairs it with an optional [`OpenTable`]
//! checkpoint for an in-progress trailing GFM table, and maintains a reusable [`OutBuf`] so
//! verified streaming appends push only newly arrived bytes in `O(delta)` and preserve
//! `StreamSourceKey` prefix monotonicity whenever earlier rendered bytes remain untouched.

use std::cell::Cell;

use super::open_table::{OpenAdvance, OpenTable};
use super::{
    Edit, EnhancedView, FenceState, ScanArgs, ScanStep, StreamEditState, append_edited_slice,
    extra_bytes, line_end_nl, scan_from,
};

/// Hard ceiling on heap bytes retained by a single streaming table cache slot.
pub(super) const MAX_SLOT_BYTES: usize = 128 * 1024;

thread_local! {
    static NEXT_EDIT_EPOCH: Cell<u64> = const { Cell::new(1) };
}

fn next_edit_epoch() -> u64 {
    NEXT_EDIT_EPOCH.with(|e| {
        let cur = e.get().max(1);
        e.set(cur.wrapping_add(1).max(1));
        cur
    })
}

/// Geometric growth capped at `cap` so `String` doubling never prematurely overshoots
/// `MAX_SLOT_BYTES` when the requested slice still fits inside the slot budget.
fn reserve_capped(buf: &mut String, add: usize, cap: usize) {
    let needed = buf.len().saturating_add(add);
    if needed > buf.capacity() && needed <= cap {
        let target = buf.capacity().max(256).saturating_mul(2).max(needed).min(cap);
        buf.reserve_exact(target - buf.len());
    }
}

fn push_str_capped(buf: &mut String, s: &str, cap: usize) {
    reserve_capped(buf, s.len(), cap);
    buf.push_str(s);
}

fn append_edited_slice_capped(
    out: &mut String,
    src: &str,
    range_start: usize,
    range_end: usize,
    edits: &[Edit],
    cap: usize,
) {
    let add = range_end.saturating_sub(range_start).saturating_add(extra_bytes(edits));
    reserve_capped(out, add, cap);
    append_edited_slice(out, src, range_start, range_end, edits);
}

/// Prefix-identity proof retained by an [`ActiveStream`].
pub(super) enum PrefixCheck {
    /// Verified append-only lineage (`StreamSourceKey::epoch`); zero prefix bytes copied.
    Verified {
        epoch: u64,
        /// Minimum `src.len()` required before reusing settled/lookahead/open-table state.
        validated_len: usize,
        /// `src.len()` on the previous update (for `O(1)` same-length hits and raw-tail append).
        last_src_len: usize,
        /// `streaming` flag on the previous update.
        last_streaming: bool,
    },
    /// Unverified prefix verification retaining exact bytes `src[..bytes.len()]`.
    Unverified { bytes: String },
}

/// Explicit output buffer state for a cached streaming prefix.
enum OutBuf {
    /// No edits have been applied yet; zero bytes allocated.
    Unedited,
    /// Reusable output buffer holding the enhanced settled prefix in `buf[..settled_out_len]`,
    /// an optional enhanced open-table committed prefix in `buf[settled_out_len..open_out_len]`
    /// covering `src[settled_len..open_raw_end]` with `edits[settled_edits_len..open_edits_len]`,
    /// and (when `raw_tail_end` is `Some(end)` in verified mode) verbatim `src[open_raw_end..end]`
    /// with zero edits in `buf[open_out_len..]`.
    Buffered {
        buf: String,
        settled_out_len: usize,
        open_raw_end: usize,
        open_out_len: usize,
        open_edits_len: usize,
        raw_tail_end: Option<usize>,
    },
}

/// Explicit monotonicity state of a cached streaming output buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputLineage {
    /// Zero edits (`edit_epoch == 0`), or the emitted enhanced buffer is strictly prefix-monotonic
    /// under `edit_epoch > 0` for verified-append `StreamSourceKey` reuse.
    PrefixMonotonic { edit_epoch: u64 },
    /// At least one edit resides in an unverified or still-uncheckpointed tail.
    MutatingTail,
}

fn reuse_or_next_epoch(prev: OutputLineage) -> OutputLineage {
    match prev {
        OutputLineage::PrefixMonotonic { edit_epoch } if edit_epoch > 0 => {
            OutputLineage::PrefixMonotonic { edit_epoch }
        }
        _ => OutputLineage::PrefixMonotonic { edit_epoch: next_edit_epoch() },
    }
}

/// Cached incremental table-enhancement state for one streaming document slot.
pub(super) struct ActiveStream {
    pub(super) prefix: PrefixCheck,
    /// Exclusive byte end (`pos + 2 >= 2`) of the first `"--"` observed in `src`. `None` is only
    /// cached for [`PrefixCheck::Verified`] slots containing `|` so subsequent tokens scan only
    /// `O(delta)` bytes until `"--"` appears.
    pub(super) double_dash_end: Option<usize>,
    settled_len: usize,
    settled_fence: FenceState,
    edits: Vec<Edit>,
    settled_edits_len: usize,
    open_table: Option<OpenTable>,
    out: OutBuf,
    lineage: OutputLineage,
    mutated_prior: bool,
    pub(super) lock_headers: bool,
}

impl ActiveStream {
    pub(super) fn new_waiting(epoch: u64, src_len: usize, streaming: bool) -> Box<Self> {
        Box::new(Self {
            prefix: PrefixCheck::Verified {
                epoch,
                validated_len: src_len,
                last_src_len: src_len,
                last_streaming: streaming,
            },
            double_dash_end: None,
            settled_len: 0,
            settled_fence: FenceState::Open,
            edits: Vec::new(),
            settled_edits_len: 0,
            open_table: None,
            out: OutBuf::Unedited,
            lineage: OutputLineage::PrefixMonotonic { edit_epoch: 0 },
            mutated_prior: false,
            lock_headers: super::lock_short_headers(),
        })
    }

    pub(super) fn new_active(
        src: &str,
        streaming: bool,
        verified_epoch: Option<u64>,
        double_dash_end: usize,
    ) -> Box<Self> {
        let verified = verified_epoch.is_some();
        let prefix = match verified_epoch {
            Some(epoch) => PrefixCheck::Verified {
                epoch,
                validated_len: 0,
                last_src_len: 0,
                last_streaming: streaming,
            },
            None => PrefixCheck::Unverified { bytes: String::new() },
        };
        let mut st = Box::new(Self {
            prefix,
            double_dash_end: Some(double_dash_end),
            settled_len: 0,
            settled_fence: FenceState::Open,
            edits: Vec::new(),
            settled_edits_len: 0,
            open_table: None,
            out: OutBuf::Unedited,
            lineage: OutputLineage::PrefixMonotonic { edit_epoch: 0 },
            mutated_prior: true,
            lock_headers: super::lock_short_headers(),
        });
        st.advance(src, streaming, verified, false, true);
        if !verified {
            st.sync_unverified_prefix(src);
        }
        st
    }

    fn fixed_bytes(&self) -> usize {
        let prefix_bytes = match &self.prefix {
            PrefixCheck::Verified { .. } => 0,
            PrefixCheck::Unverified { bytes } => bytes.capacity(),
        };
        let open_bytes = self.open_table.as_ref().map_or(0, OpenTable::heap_bytes);
        std::mem::size_of::<Self>()
            .saturating_add(prefix_bytes)
            .saturating_add(self.edits.capacity().saturating_mul(std::mem::size_of::<Edit>()))
            .saturating_add(open_bytes)
    }

    pub(super) fn heap_bytes(&self) -> usize {
        let out_bytes = match &self.out {
            OutBuf::Unedited => 0,
            OutBuf::Buffered { buf, .. } => buf.capacity(),
        };
        self.fixed_bytes().saturating_add(out_bytes)
    }

    fn out_cap(&self) -> usize {
        MAX_SLOT_BYTES.saturating_sub(self.fixed_bytes())
    }

    pub(super) fn prefix_match_len(&self) -> usize {
        match &self.prefix {
            PrefixCheck::Verified { .. } => 0,
            PrefixCheck::Unverified { bytes } => bytes.len(),
        }
    }

    fn verified_validated_len(&self) -> usize {
        match &self.prefix {
            PrefixCheck::Verified { validated_len, .. } => *validated_len,
            PrefixCheck::Unverified { .. } => 0,
        }
    }

    pub(super) fn verified_min_len(&self, validated_len: usize) -> usize {
        let min = self.double_dash_end.map_or(validated_len, |dd| validated_len.max(dd));
        self.open_table.as_ref().map_or(min, |t| min.max(t.min_src_len()))
    }

    pub(super) fn matches_unverified_prefix(&self, src: &str) -> bool {
        let PrefixCheck::Unverified { bytes } = &self.prefix else {
            return false;
        };
        let Some(dd_end) = self.double_dash_end else {
            return false;
        };
        let Some(dd_start) = dd_end.checked_sub(2) else {
            return false;
        };
        let min_len = self
            .open_table
            .as_ref()
            .map_or(bytes.len(), |t| bytes.len().max(t.min_src_len()))
            .max(dd_end);
        !bytes.is_empty()
            && src.len() >= min_len
            && src.as_bytes().get(dd_start..dd_end) == Some(b"--".as_slice())
            && src.as_bytes().starts_with(bytes.as_bytes())
    }

    pub(super) fn set_verified_bounds(
        &mut self,
        validated_len: usize,
        last_src_len: usize,
        last_streaming: bool,
    ) {
        if let PrefixCheck::Verified {
            validated_len: v,
            last_src_len: l,
            last_streaming: s,
            ..
        } = &mut self.prefix
        {
            *v = validated_len;
            *l = last_src_len;
            *s = last_streaming;
        }
    }

    pub(super) fn mark_mutating_tail(&mut self) {
        self.lineage = OutputLineage::MutatingTail;
    }

    fn clear_raw_tail(&mut self) {
        if let OutBuf::Buffered { raw_tail_end, .. } = &mut self.out {
            *raw_tail_end = None;
        }
    }

    fn invalidate_open_out(&mut self) {
        if let OutBuf::Buffered {
            settled_out_len,
            open_raw_end,
            open_out_len,
            open_edits_len,
            raw_tail_end,
            ..
        } = &mut self.out
        {
            *open_raw_end = self.settled_len;
            *open_out_len = *settled_out_len;
            *open_edits_len = self.settled_edits_len;
            *raw_tail_end = None;
        }
    }

    pub(super) fn sync_unverified_prefix(&mut self, src: &str) {
        let target = self
            .open_table
            .as_ref()
            .map_or(self.settled_len, |t| t.scan_pos().max(self.settled_len));
        if let PrefixCheck::Unverified { bytes } = &mut self.prefix {
            if bytes.len() > target {
                bytes.truncate(target);
            } else if target > bytes.len() {
                let old = bytes.len();
                push_str_capped(bytes, &src[old..target], MAX_SLOT_BYTES);
            }
        }
    }

    fn advance_settled(
        &mut self,
        src: &str,
        new_settled: usize,
        new_fence: FenceState,
        new_settled_edits: usize,
        can_reuse_tail: bool,
    ) {
        let old_settled = self.settled_len;
        if new_settled <= old_settled {
            return;
        }
        let old_settled_edits = self.settled_edits_len;
        let cap = self.out_cap();
        let mut mutated = false;
        match &mut self.out {
            OutBuf::Unedited if new_settled_edits > 0 => {
                let new_edits = &self.edits[old_settled_edits..new_settled_edits];
                let mut buf = String::new();
                reserve_capped(&mut buf, src.len().saturating_add(extra_bytes(&self.edits)), cap);
                buf.push_str(&src[..old_settled]);
                append_edited_slice(&mut buf, src, old_settled, new_settled, new_edits);
                let settled_out_len = buf.len();
                self.out = OutBuf::Buffered {
                    buf,
                    settled_out_len,
                    open_raw_end: new_settled,
                    open_out_len: settled_out_len,
                    open_edits_len: new_settled_edits,
                    raw_tail_end: None,
                };
                mutated = true;
            }
            OutBuf::Buffered {
                buf,
                settled_out_len,
                open_raw_end,
                open_out_len,
                open_edits_len,
                raw_tail_end,
            } => {
                let (start_raw, start_out, start_edits, kept_open) = if *open_raw_end > old_settled
                    && *open_raw_end <= new_settled
                    && *open_edits_len <= new_settled_edits
                {
                    (*open_raw_end, *open_out_len, *open_edits_len, true)
                } else {
                    if *open_raw_end > old_settled {
                        *raw_tail_end = None;
                    }
                    (old_settled, *settled_out_len, old_settled_edits, *open_raw_end == old_settled)
                };
                let new_edits = &self.edits[start_edits..new_settled_edits];
                if can_reuse_tail
                    && kept_open
                    && new_edits.is_empty()
                    && let Some(prev_end) = *raw_tail_end
                {
                    if new_settled <= prev_end {
                        *settled_out_len = start_out + (new_settled - start_raw);
                    } else {
                        push_str_capped(buf, &src[prev_end..new_settled], cap);
                        *settled_out_len = buf.len();
                        *raw_tail_end = Some(new_settled);
                    }
                } else {
                    buf.truncate(start_out);
                    append_edited_slice_capped(buf, src, start_raw, new_settled, new_edits, cap);
                    *settled_out_len = buf.len();
                    *raw_tail_end = None;
                    mutated = true;
                }
                *open_raw_end = new_settled;
                *open_out_len = *settled_out_len;
                *open_edits_len = new_settled_edits;
            }
            OutBuf::Unedited => {}
        }
        if mutated {
            self.mutated_prior = true;
        }
        self.settled_len = new_settled;
        self.settled_fence = new_fence;
        self.settled_edits_len = new_settled_edits;
    }

    fn finish_scan_step(
        &mut self,
        src: &str,
        streaming: bool,
        verified: bool,
        can_reuse_tail: bool,
        step: ScanStep,
    ) {
        self.advance_settled(
            src,
            step.settled_cursor,
            step.settled_fence,
            step.settled_edits_len,
            can_reuse_tail,
        );
        self.open_table = step.open_table;
        if verified {
            let next_validated = self
                .verified_validated_len()
                .max(step.validated_through)
                .max(step.settled_cursor);
            self.set_verified_bounds(next_validated, src.len(), streaming);
        }
    }

    fn sync_out(
        &mut self,
        src: &str,
        verified: bool,
        can_reuse_tail: bool,
        old_settled_edits: usize,
    ) {
        if self.edits.is_empty() {
            self.out = OutBuf::Unedited;
            self.lineage = OutputLineage::PrefixMonotonic { edit_epoch: 0 };
            return;
        }
        let target_open_raw =
            self.open_table.as_ref().map_or(self.settled_len, OpenTable::committed_raw_end);
        let cap = self.out_cap();
        let mut mutated = false;
        let has_raw_tail = match &mut self.out {
            OutBuf::Unedited => {
                let mut buf = String::new();
                reserve_capped(&mut buf, src.len().saturating_add(extra_bytes(&self.edits)), cap);
                buf.push_str(&src[..self.settled_len]);
                let settled_out_len = buf.len();
                let open_edits_len = if target_open_raw > self.settled_len {
                    append_edited_slice(
                        &mut buf,
                        src,
                        self.settled_len,
                        target_open_raw,
                        &self.edits,
                    );
                    self.edits.len()
                } else {
                    0
                };
                let open_out_len = buf.len();
                let tail_edits = &self.edits[open_edits_len..];
                append_edited_slice(&mut buf, src, target_open_raw, src.len(), tail_edits);
                let raw_tail_end = (verified && tail_edits.is_empty()).then_some(src.len());
                let raw = raw_tail_end.is_some();
                self.out = OutBuf::Buffered {
                    buf,
                    settled_out_len,
                    open_raw_end: target_open_raw,
                    open_out_len,
                    open_edits_len,
                    raw_tail_end,
                };
                mutated = true;
                raw
            }
            OutBuf::Buffered {
                buf,
                settled_out_len,
                open_raw_end,
                open_out_len,
                open_edits_len,
                raw_tail_end,
            } => {
                let mut prev_raw_tail = if can_reuse_tail { *raw_tail_end } else { None };
                if target_open_raw > *open_raw_end {
                    let new_open_edits = &self.edits[*open_edits_len..];
                    if let Some(prev_end) = prev_raw_tail
                        && new_open_edits.is_empty()
                    {
                        if target_open_raw <= prev_end {
                            *open_out_len += target_open_raw - *open_raw_end;
                        } else {
                            push_str_capped(buf, &src[prev_end..target_open_raw], cap);
                            *open_out_len = buf.len();
                            prev_raw_tail = Some(target_open_raw);
                        }
                        *open_raw_end = target_open_raw;
                    } else {
                        buf.truncate(*open_out_len);
                        append_edited_slice_capped(
                            buf,
                            src,
                            *open_raw_end,
                            target_open_raw,
                            new_open_edits,
                            cap,
                        );
                        *open_raw_end = target_open_raw;
                        *open_out_len = buf.len();
                        *open_edits_len = self.edits.len();
                        prev_raw_tail = None;
                        mutated = true;
                    }
                } else if target_open_raw < *open_raw_end {
                    *open_raw_end = self.settled_len;
                    *open_out_len = *settled_out_len;
                    *open_edits_len = self.settled_edits_len;
                    prev_raw_tail = None;
                    mutated = true;
                }
                let tail_edits = &self.edits[*open_edits_len..];
                if let Some(prev_end) = prev_raw_tail
                    && tail_edits.is_empty()
                    && prev_end >= *open_raw_end
                    && src.len() >= prev_end
                {
                    if src.len() > prev_end {
                        push_str_capped(buf, &src[prev_end..], cap);
                    }
                    *raw_tail_end = Some(src.len());
                } else {
                    buf.truncate(*open_out_len);
                    append_edited_slice_capped(buf, src, *open_raw_end, src.len(), tail_edits, cap);
                    *raw_tail_end = (verified && tail_edits.is_empty()).then_some(src.len());
                    mutated = true;
                }
                raw_tail_end.is_some()
            }
        };
        if mutated {
            self.mutated_prior = true;
        }
        self.lineage = if verified {
            if !has_raw_tail {
                OutputLineage::MutatingTail
            } else if self.mutated_prior {
                OutputLineage::PrefixMonotonic { edit_epoch: next_edit_epoch() }
            } else {
                reuse_or_next_epoch(self.lineage)
            }
        } else if self.open_table.is_some() || self.edits.len() > self.settled_edits_len {
            OutputLineage::MutatingTail
        } else if self.settled_edits_len > old_settled_edits {
            OutputLineage::PrefixMonotonic { edit_epoch: next_edit_epoch() }
        } else {
            reuse_or_next_epoch(self.lineage)
        };
    }

    pub(super) fn advance(
        &mut self,
        src: &str,
        streaming: bool,
        verified: bool,
        can_reuse_tail: bool,
        keep_slot: bool,
    ) {
        if !can_reuse_tail {
            self.clear_raw_tail();
        }
        self.mutated_prior = !can_reuse_tail;
        let old_settled_edits = self.settled_edits_len;
        let prev_validated = if verified { self.verified_validated_len() } else { 0 };
        let capture_open = streaming && keep_slot;

        if let Some(mut tbl) = self.open_table.take() {
            match tbl.advance(src, streaming, &mut self.edits) {
                OpenAdvance::StillOpen { sep_changed } => {
                    if sep_changed {
                        self.invalidate_open_out();
                        self.mutated_prior = true;
                    }
                    let validated = prev_validated.max(self.settled_len).max(tbl.min_src_len());
                    self.open_table = Some(tbl);
                    if verified {
                        self.set_verified_bounds(validated, src.len(), streaming);
                    }
                }
                OpenAdvance::Closed { close_pos, sep_changed } => {
                    if sep_changed {
                        self.invalidate_open_out();
                        self.mutated_prior = true;
                    }
                    let term_end = if streaming {
                        line_end_nl(src, close_pos).unwrap_or(close_pos)
                    } else {
                        close_pos
                    };
                    let settle_closed = verified && term_end > close_pos;
                    let step = scan_from(
                        src,
                        ScanArgs {
                            streaming,
                            verified,
                            capture_open,
                            lock_headers: self.lock_headers,
                            start_cursor: close_pos,
                            start_settled: if settle_closed { close_pos } else { self.settled_len },
                            start_fence: FenceState::Open,
                            start_settled_edits: if settle_closed {
                                self.edits.len()
                            } else {
                                self.settled_edits_len
                            },
                            start_validated: term_end.max(prev_validated),
                        },
                        &mut self.edits,
                    );
                    if keep_slot {
                        self.finish_scan_step(src, streaming, verified, can_reuse_tail, step);
                    }
                }
            }
        } else {
            self.edits.truncate(self.settled_edits_len);
            let step = scan_from(
                src,
                ScanArgs {
                    streaming,
                    verified,
                    capture_open,
                    lock_headers: self.lock_headers,
                    start_cursor: self.settled_len,
                    start_settled: self.settled_len,
                    start_fence: self.settled_fence,
                    start_settled_edits: self.settled_edits_len,
                    start_validated: self.settled_len.max(prev_validated),
                },
                &mut self.edits,
            );
            if keep_slot {
                self.finish_scan_step(src, streaming, verified, can_reuse_tail, step);
            }
        }

        self.sync_out(src, verified && keep_slot, can_reuse_tail, old_settled_edits);
    }

    pub(super) fn view<'a>(&'a self, src: &'a str) -> EnhancedView<'a> {
        if self.edits.is_empty() {
            return EnhancedView::borrowed(src);
        }
        let state = match self.lineage {
            OutputLineage::PrefixMonotonic { edit_epoch } if edit_epoch > 0 => {
                StreamEditState::SettledPrefixOnly { edit_epoch }
            }
            _ => StreamEditState::UnsettledOrUncached,
        };
        match &self.out {
            OutBuf::Buffered { buf, .. } => EnhancedView::edited(buf.as_str(), &self.edits, state),
            OutBuf::Unedited => EnhancedView::borrowed(src),
        }
    }
}
