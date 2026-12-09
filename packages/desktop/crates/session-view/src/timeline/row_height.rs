//! Resting-height seeds are opt-in per row. Prose and settled user prompts dominate remount
//! cost; folding tool, footer and Working rows deliberately use Rune's estimate until laid out.
//! Never key a historical row on the transcript revision or another tab's disclosures.
use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU64;
use opencode_kit::model::{Message, Part, Transcript};
use crate::{TimelineHost, palette::Pal};
use super::lru::SessionLru;
use super::{RowContent, RowSpec};

pub(super) const FLAG_UI: u16 = 1 << 0;
pub(super) const FLAG_MERMAID: u16 = 1 << 1;
pub(super) const FLAG_FENCE: u16 = 1 << 2;
pub(super) const FLAG_MATH: u16 = 1 << 3;
pub(super) const FLAG_IMG: u16 = 1 << 4;
pub(super) const FLAG_LINK: u16 = 1 << 5;
pub(super) const FLAG_SES: u16 = 1 << 6;
pub(super) const FLAG_TICK: u16 = 1 << 7;
pub(super) const FLAG_VIDEO: u16 = 1 << 8;

/// Cached content-flag bitmask and full-body hash for a `Part::Text`.
#[derive(Clone, Copy)]
pub(super) struct TextScan {
    pub(super) flags: u16,
    pub(super) hash: u64,
}

impl TextScan {
    #[inline]
    pub(super) fn has(self, bit: u16) -> bool {
        self.flags & bit != 0
    }

    fn compute(body: &str) -> Self {
        let has_fence = body.contains("```") || body.contains("~~~");
        let mut flags = 0u16;
        if has_fence { flags |= FLAG_FENCE; }
        if has_fence && crate::genui::may_have_ui(body, false) { flags |= FLAG_UI; }
        if super::group_hash::has_mermaid_fence(body) { flags |= FLAG_MERMAID; }
        if rune_kit::math::may_have_math(body) { flags |= FLAG_MATH; }
        if body.contains("![") { flags |= FLAG_IMG; }
        if body.contains("://") { flags |= FLAG_LINK; }
        if body.contains("ses_") { flags |= FLAG_SES; }
        if body.contains('`') { flags |= FLAG_TICK; }
        if opencode_kit::path::mentions_video(body) { flags |= FLAG_VIDEO; }
        let mut h = DefaultHasher::new();
        body.hash(&mut h);
        Self { flags, hash: h.finish() }
    }
}

const TEXT_SCAN_KEPT: usize = 512;

thread_local! {
    static TEXT_SCANS: RefCell<SessionLru<NonZeroU64, TextScan, TEXT_SCAN_KEPT>> = RefCell::new(SessionLru::new());
    static LIVE_SCAN: Cell<Option<(NonZeroU64, TextScan)>> = const { Cell::new(None) };
}

/// Returns cached content flags and body hash keyed by authoritative `Assistant::part_gen`.
/// Streaming (`live`) updates stay in a single-slot cell so per-token writes never evict settled
/// rows from the 512-entry LRU, then promote once the part stops streaming.
pub(super) fn text_scan(part_gen: Option<NonZeroU64>, body: &str, live: bool) -> TextScan {
    let Some(g) = part_gen else { return TextScan::compute(body) };
    if live {
        if let Some((prev, scan)) = LIVE_SCAN.get() && prev == g {
            return scan;
        }
        let scan = TextScan::compute(body);
        LIVE_SCAN.set(Some((g, scan)));
        return scan;
    }
    if let Some((prev, scan)) = LIVE_SCAN.get() && prev == g {
        LIVE_SCAN.set(None);
        TEXT_SCANS.with_borrow_mut(|m| { m.insert_or_evict(g, scan); });
        return scan;
    }
    TEXT_SCANS.with_borrow_mut(|m| *m.get_or_insert_with(g, || TextScan::compute(body)).0)
}

/// Minimum column width (pt) below which cold estimation bails out rather than clamping upward.
const MIN_ESTIMATE_COL_W: f32 = 160.0;
const MIN_ROW_ESTIMATE: f32 = PROSE_LINE_H;
const MAX_ESTIMATE: f32 = 4096.0;
/// Hard O(1) prefix byte cap scanned per cold row before any trimming or splitting.
const ESTIMATE_MAX_BYTES: usize = 16_384;
// Conservative per-line floors (pt), strictly below actual typography:
// prose `MD` 22.4 / `MD_H` 21.0..25.5 (>= 19.0 pt after `prose_bottom_trim`),
// code `CODE` 20.0 (+24 pad omitted), table header 34.0 / body 36.0, bubble `BUBBLE` 21.0 (+16 pad).
const PROSE_LINE_H: f32 = 18.0;
const CODE_LINE_H: f32 = 18.0;
const TABLE_ROW_H: f32 = 18.0;
const USER_LINE_H: f32 = 19.0;
const USER_PAD_Y: f32 = 12.0;
/// Strictly below the real folded user-bubble height (`8 * 21 + 26 toggle + 16 pad = 210 pt`).
const USER_FOLDED_CAP: f32 = (crate::fold::SHOW as f32) * USER_LINE_H + 20.0;

/// Layout fingerprint and quantized upper-bound column width from one `memo::layout_with` read.
#[derive(Clone, Copy)]
pub(super) struct LayoutInfo {
    pub(super) hash: u64,
    pub(super) col_w: Option<f32>,
}

/// Clamps and buckets a timeline viewport width inside `layout_with` so resizing side chrome
/// while the chat pane stays at least `content_w + sides` wide produces zero region rebuilds.
/// Narrower panes round to 4 pt buckets; zero, negative, or non-finite widths map to bucket `0`.
fn col_bucket(r: [f32; 4]) -> u32 {
    let (max_w, sides) = (crate::style::content_w(), crate::style::sides());
    if !r[2].is_finite() || !max_w.is_finite() || !sides.is_finite() || max_w <= 0.0 { return 0; }
    let raw = r[2] - sides;
    if raw <= 0.0 { return 0; }
    if opencode_ui::readability::table_width() != opencode_ui::readability::TableWidth::Column {
        return (raw / 4.0).round().max(1.0) as u32;
    }
    let w = raw.min(max_w);
    if w >= max_w { u32::MAX } else { (w / 4.0).round() as u32 }
}

/// Upper-bound column width from [`col_bucket`] so wrapped line counts stay conservative lower
/// bounds. Returns `None` for zero, negative, non-finite, or sub-160 pt panes.
fn col_width_from_bucket(bucket: Option<u32>, max_w: f32) -> Option<f32> {
    if !max_w.is_finite() || max_w < MIN_ESTIMATE_COL_W { return None; }
    let w = match bucket {
        // Unmeasured first cold paint: every row is capped at `max_w` (`wrap.rs`).
        None | Some(u32::MAX) => max_w,
        Some(0) => return None,
        // Add half a 4 pt bucket so reconstructed width is always `>= actual_w`.
        Some(b) => ((b as f32) * 4.0 + 2.0).min(max_w),
    };
    (w.is_finite() && w >= MIN_ESTIMATE_COL_W).then_some(w)
}

pub(super) fn layout<S: TimelineHost>(s: &S, p: &Pal, scroll_key: &str) -> LayoutInfo {
    let (max_w, sides) = (crate::style::content_w(), crate::style::sides());
    // Read the held `"timeline"` growth stack (`.hold_landing_width()`) so side-panel springs and
    // tab switches resolve the landing column width on Frame 0 without 4 pt seed churn; fall back
    // to `timeline_frame` or `scroll-{id}` only before `"timeline"` has laid out once.
    let bucket = rune::memo::layout_with("timeline", col_bucket).or_else(|| match s.timeline_frame() {
        Some(frame) => rune::memo::layout_with(frame, col_bucket),
        None => rune::memo::layout_with(scroll_key, col_bucket),
    });
    let mut h = DefaultHasher::new();
    (
        s.transcript_source_id(),
        [s.content_width().to_bits(), max_w.to_bits(), sides.to_bits(), crate::scroller::device_scale().to_bits()],
        bucket, p.generation, p.readable, opencode_ui::readability::stamp(), opencode_i18n::locale().id(),
        s.timeline_detail(), [s.wrap_code_blocks(), s.timeline_tiles()], s.knobs().get(&crate::compaction::DIVIDER_GAP).to_bits(),
    ).hash(&mut h);
    LayoutInfo { hash: h.finish(), col_w: col_width_from_bucket(bucket, max_w) }
}

thread_local! {
    /// UI-thread `Tracked` cell touched when `crate::poll_math` reports a finished LaTeX render,
    /// so `VirtualList::sync_known_heights_checked` invalidates cached scans for timelines with
    /// resting math rows even while the enclosing `timeline-fade` region is reused.
    static MATH_GEN: rune::Tracked<()> = rune::Tracked::new(());
}

/// Records that at least one background display-math render finished on this thread.
pub(crate) fn note_math_changed() {
    MATH_GEN.with(rune::Tracked::touch);
}

#[inline]
fn record_math_read() {
    MATH_GEN.with(|m| rune::Tracked::token(m).record());
}

#[inline]
fn math_version() -> u64 {
    MATH_GEN.with(rune::Tracked::version)
}

/// Reads and subscribes the active memo/region to `MATH_GEN`, bumped whenever `poll_math` lands a
/// finished background LaTeX rasterization.
#[inline]
pub(crate) fn math_version_tracked() -> u64 {
    record_math_read();
    math_version()
}

/// Subscribes the active memo/region to `MATH_GEN` and returns row `key`'s per-row math version.
#[inline]
pub(super) fn math_row_version_tracked(key: &str) -> u64 {
    record_math_read();
    rune_kit::math::version(key)
}

/// Version stamp for `El::virtual_row_heights_version`.
///
/// Pauses `Tracked` recording so reading version inputs never subscribes the enclosing
/// `timeline-fade` region to extra cells (`media_store`, `speech`, etc.). Covers every
/// non-`Tracked` / session-wide input read inside `.virtual_row_heights(...)`,
/// `Marks::height_for`, `layout`, and `shape` so steady-state commits (composer keystrokes,
/// `plugin:perf` ticks, warm tab returns) skip scanning `0..specs.len()`.
///
/// Tail content and appended row count deliberately do not enter the stamp: the newest span
/// of a busy turn has no supplied known heights, so Rune measures it while keeping the prefix. Edits
/// before that span and new turn boundaries advance `Projection::heights_generation`.
///
/// `Tracked` cells read by `shape` (`expanded`, `code_wrap_overrides`, `working_state`,
/// `diagrams`, `media_store`, `user_status_version`, `user_glow_at`,
/// and `MATH_GEN`) are captured per-scan by Rune's `tracked_reads` inside
/// `sync_known_heights_checked` (including across warm `RecentVirtuals` restores), avoiding both
/// `timeline-fade` over-invalidation and `O(disclosures)` scans on streaming deltas.
pub(super) fn heights_version<S: TimelineHost>(
    s: &S,
    session: &str,
    specs: &super::Projection,
    marks: &crate::recall::Marks,
    layout: u64,
) -> u64 {
    let _paused = rune::tracked::Paused::new();
    let media = s.media_store();
    let mut h = DefaultHasher::new();
    (
        (s.transcript_source_id(), session, specs.heights_generation),
        (layout, marks.resting_stamp(), [crate::style::narrow(), s.fold_user_messages(), s.assistive()]),
        (opencode_kit::model::prompt_extras_generation(), crate::diagram::shown_id()),
        (media.markdown.version(), media.videos.version(), math_version()),
    )
        .hash(&mut h);
    h.finish()
}

/// Zero-alloc order-independent stamp of `quote-open:{id}:*` disclosures; `None` while any
/// matching quote card is still springing shut.
fn quote_open_stamp(expanded: &crate::disclosure::Disclosures, id: &str) -> Option<u64> {
    if expanded.none_touched() {
        return Some(0);
    }
    let mut sum = 0u64;
    for (k, _) in expanded.touched() {
        let matched = k
            .strip_prefix("quote-open:")
            .and_then(|rest| rest.strip_prefix(id))
            .is_some_and(|rest| rest.starts_with(':'));
        if !matched {
            continue;
        }
        let Some(state) = expanded.get(k) else { continue };
        if matches!(state, crate::disclosure::Disclosure::Shutting { .. }) {
            return None;
        }
        let mut h = DefaultHasher::new();
        (k, std::mem::discriminant(&state)).hash(&mut h);
        sum = sum.wrapping_add(h.finish());
    }
    Some(sum)
}

pub(super) fn shape<S: TimelineHost>(s: &S, t: &Transcript, r: &RowSpec, layout: u64) -> Option<u64> {
    shape_inner(s, t, r, layout, false)
}

/// Prefix edits have their own revision. Reading the active reveal/working cells here would
/// otherwise subscribe every historical height to each tail token, defeating the suffix cache.
pub(super) fn prefix_shape<S: TimelineHost>(s: &S, t: &Transcript, r: &RowSpec, layout: u64) -> Option<u64> {
    shape_inner(s, t, r, layout, true)
}

fn shape_inner<S: TimelineHost>(s: &S, t: &Transcript, r: &RowSpec, layout: u64, prefix: bool) -> Option<u64> {
    if let RowContent::User { message, above, below, top } = &r.content {
        let Message::User { id, text, .. } = t.messages.get(*message)? else { return None };
        if s.user_glow_at(id).is_some()
            || !opencode_kit::model::user_comments(id).is_empty()
            || !opencode_kit::mention::user_mentions(id).is_empty()
            || text.contains("ses_")
        {
            return None;
        }
        let expanded = s.expanded();
        let prompt_state = expanded.get_prefixed(crate::fold::KEY_PREFIX, id);
        if matches!(prompt_state, Some(crate::disclosure::Disclosure::Shutting { .. })) {
            return None;
        }
        let open = prompt_state == Some(crate::disclosure::Disclosure::Open);
        let fold_user = s.fold_user_messages();
        // `fold::is_past` only selects the click-to-collapse scroll anchor (`fold::toggle`),
        // never rendered height; `row_build` still keys its row memo on it.
        let viewport = if fold_user && crate::fold::needs_viewport(text) {
            crate::fold::viewport_for(s, &t.session, text)
        } else {
            crate::fold::default_viewport()
        };
        let quotes = quote_open_stamp(expanded, id)?;
        let mut h = DefaultHasher::new();
        let md_shape = crate::user_markdown::active_on(text).then(|| {
            let math_v = if rune_kit::math::may_have_math(text) { record_math_read(); rune_kit::math::version(&r.key) } else { 0 };
            (super::group_hash::code_wrap_stamp(s.code_wrap_overrides(), &r.key), s.diagrams().hidden_in(text), s.media_store().markdown.version(), math_v)
        });
        (
            layout, &t.session, &r.key, id.as_str(), text.as_str(),
            [*above, *below, fold_user, open, s.assistive()],
            [top.to_bits(), viewport.to_bits(), r.room_under(s).to_bits()],
            quotes, s.user_status_version(id), md_shape,
        )
            .hash(&mut h);
        return Some(h.finish());
    }
    let RowContent::TurnText { message, part, live: false, pt } = &r.content else { return None };
    if r.streaming || crate::disclosure::is_shutting(s, &r.key) { return None; }
    let Message::Assistant(a) = t.messages.get(*message)? else { return None };
    {
        let _paused = prefix.then(rune::tracked::Paused::new);
        if s.line_hold().paced(&t.session, &a.id, *part).is_some() { return None; }
        // Still refuse a measurement caught mid-motion. The mutable newest span never supplies
        // known heights; a historical edit advances the prefix revision before it can use one.
        if let Some(prompt) = t.messages[..*message].iter().rev().find(|m| matches!(m, Message::User { .. }))
            && s.working_state().is_settling(&t.session, prompt.id()) { return None; }
    }
    let Part::Text { text: body } = a.parts.get(*part)? else { return None };
    let scan = text_scan(a.part_gen(*part), body, false);
    let mut h = DefaultHasher::new();
    (layout, &t.session, &r.key, &a.id, part, scan.hash, body.len(), pt.to_bits(), r.room_under(s).to_bits(),
        s.diagrams().hidden_in(body), s.expanded().stamp(&r.key)).hash(&mut h);
    // Same row-local keys as the Markdown element memo, without sorting/copying strings.
    super::group_hash::code_wrap_stamp(s.code_wrap_overrides(), &r.key).hash(&mut h);
    // Async media/math can resize text without a transcript edit.
    let math_ver = if scan.has(FLAG_MATH) {
        record_math_read();
        rune_kit::math::version(&r.key)
    } else {
        0
    };
    (s.media_store().markdown.version(), s.media_store().videos.version(), math_ver).hash(&mut h);
    Some(h.finish())
}

/// Version stamp for `El::virtual_row_estimates_version`: omits `marks.resting_stamp()` and async
/// media/math versions so recalled writes, image decodes, and tail token deltas never trigger a
/// `0..specs.len()` scan. Rune skips already-measured rows even when this version bumps.
pub(super) fn estimates_version<S: TimelineHost>(s: &S, session: &str, specs: &super::Projection, layout: u64) -> u64 {
    let _paused = rune::tracked::Paused::new();
    let mut h = DefaultHasher::new();
    (s.transcript_source_id(), session, specs.heights_generation, layout,
        crate::style::narrow(), s.fold_user_messages(), s.wrap_code_blocks()).hash(&mut h);
    h.finish()
}

/// First `User` message index of the active settling turn (if any), computed once per timeline
/// view under `Paused` so `estimate` skips settling rows in O(1). `last_activity` clears on
/// `Idle`/`Settled` and persists across `Handoff::Settling` (`working.rs:482-486`).
pub(super) fn settling_from<S: TimelineHost>(s: &S, t: &Transcript) -> Option<usize> {
    let _paused = rune::tracked::Paused::new();
    let w = s.working_state();
    if w.settling_activity(&t.session).is_none() || s.is_session_live(&t.session) { return None; }
    let vis = &t.messages[..t.visible_len(s.session_revert(&t.session))];
    let mut saw_body = false;
    for (i, m) in vis.iter().enumerate().rev() {
        match m {
            Message::Notice(n) if n.kind == opencode_kit::model::NoticeKind::Idle => if saw_body { break; },
            Message::User { id, .. } => { saw_body = true; if w.is_settling(&t.session, id) { return Some(i); } }
            _ => saw_body = true,
        }
    }
    None
}

/// Direct-mapped cache for settled `TurnText` cold estimates keyed by `(part_gen, col_w_tenths,
/// effective_wrap)` — O(1) lookup/eviction with zero re-scans on append.
const EST_CACHE_SLOTS: usize = 2048;
#[derive(Clone, Copy, Default)]
struct EstSlot { part_gen: u64, cfg: u32, height: f32 }
thread_local! { static EST_CACHE: RefCell<Vec<EstSlot>> = const { RefCell::new(Vec::new()) }; }

fn cached_markdown_estimate(part_gen: Option<NonZeroU64>, body: &str, col_w_tenths: usize, wrap_code: bool) -> Option<f32> {
    let Some(g) = part_gen else { return estimate_markdown(body, col_w_tenths, wrap_code) };
    let (raw_gen, cfg) = (g.get(), ((col_w_tenths.min(0x7fff_ffff) as u32) << 1) | u32::from(wrap_code));
    let idx = (raw_gen as usize) & (EST_CACHE_SLOTS - 1);
    if let Some(h) = EST_CACHE.with_borrow(|s| s.get(idx).filter(|e| e.part_gen == raw_gen && e.cfg == cfg).map(|e| e.height)) {
        return (h >= MIN_ROW_ESTIMATE).then_some(h);
    }
    let est = estimate_markdown(body, col_w_tenths, wrap_code);
    EST_CACHE.with_borrow_mut(|s| {
        if s.is_empty() { super::lru::ensure_rest_hook(); s.resize(EST_CACHE_SLOTS, EstSlot::default()); }
        s[idx] = EstSlot { part_gen: raw_gen, cfg, height: est.unwrap_or(0.0) };
    });
    est
}

pub(super) fn rest_trim(has_active: bool, full_rest: bool) {
    TEXT_SCANS.with(|c| if let Ok(mut m) = c.try_borrow_mut() { m.trim_to(if !has_active { 0 } else if full_rest { 64 } else { 128 }); });
    if full_rest || !has_active { EST_CACHE.with(|c| if let Ok(mut v) = c.try_borrow_mut() { v.clear(); v.shrink_to_fit(); }); }
}
pub(super) fn cache_bytes() -> usize {
    TEXT_SCANS.with(|c| c.try_borrow().map_or(0, |m| m.table_bytes()))
        .saturating_add(EST_CACHE.with(|c| c.try_borrow().map_or(0, |v| v.capacity().saturating_mul(std::mem::size_of::<EstSlot>()))))
}

fn has_unwrap_override<S: TimelineHost>(s: &S, row_key: &str) -> bool {
    s.code_wrap_overrides().filter(|m| !m.is_empty()).is_some_and(|m| m.iter().any(|(k, &w)| {
        !w && k.strip_prefix(row_key).is_some_and(|r| r.starts_with(':') || r.starts_with("-md-") || r.starts_with("-v-"))
    }))
}

/// Conservative unmeasured-only lower-bound row height estimate for `El::virtual_row_estimates`.
/// Only estimates `User` prompts and settled `TurnText` rows; collapsible/media rows return `None`.
/// Caller (`timeline/mod.rs`) holds `rune::tracked::Paused` around this call.
pub(super) fn estimate<S: TimelineHost>(
    s: &S, t: &Transcript, r: &RowSpec, col_w: f32, fold_user: bool, wrap_code: bool, settling_from: Option<usize>,
) -> Option<f32> {
    if !col_w.is_finite() || col_w < MIN_ESTIMATE_COL_W { return None; }
    match &r.content {
        RowContent::User { message, .. } => match t.messages.get(*message)? {
            Message::User { id, text, .. } => estimate_user(id, text, col_w, fold_user),
            _ => None,
        },
        RowContent::TurnText { message, part, live: false, .. } => {
            if r.streaming || settling_from.is_some_and(|from| *message > from) { return None; }
            let Message::Assistant(a) = t.messages.get(*message)? else { return None };
            let Part::Text { text: body } = a.parts.get(*part)? else { return None };
            if body.is_empty() || crate::disclosure::is_shutting(s, &r.key) { return None; }
            let hold = s.line_hold();
            if !hold.is_empty() && hold.paced(&t.session, &a.id, *part).is_some() { return None; }
            let effective_wrap = wrap_code && !has_unwrap_override(s, &r.key);
            let col_w_tenths = (col_w * 10.0).ceil() as usize;
            (col_w_tenths > 0).then(|| cached_markdown_estimate(a.part_gen(*part), body, col_w_tenths, effective_wrap)).flatten()
        }
        _ => None,
    }
}

/// Safe UTF-8 prefix slice capped at `max_bytes` BEFORE any scanning, trimming, or splitting.
#[inline]
fn cap_utf8(s: &str, max_bytes: usize) -> &str {
    let mut end = s.len().min(max_bytes);
    while end > 0 && !s.is_char_boundary(end) { end -= 1; }
    &s[..end]
}

#[inline]
fn finalize_estimate(h: f32) -> Option<f32> {
    (h.is_finite() && h > 0.0).then(|| h.clamp(MIN_ROW_ESTIMATE, MAX_ESTIMATE))
}

#[inline]
fn wrapped_lines(tenths: usize, width_tenths: usize) -> usize {
    if tenths == 0 || width_tenths == 0 { 1 } else { 1usize.saturating_add(tenths.saturating_sub(1) / width_tenths) }
}

/// Lower-bound advance width in tenths of a point (0 for control, combining marks including kana
/// `U+3099..=U+309A`, Arabic tatweel `U+0640`, ZWJ, format, and unknown symbols). Hebrew and
/// Arabic stay at `25` tenths even in mono blocks to match proportional fallback widths.
#[inline]
fn glyph_min_tenths(c: char, mono: bool) -> usize {
    match c as u32 {
        0x20 => if mono { 0 } else { 25 },
        0x21..=0x7E if mono => 60, // 13 pt IBM Plex Mono real advance ~7.8 pt
        0x21..=0x7E => match c {
            'i' | 'l' | 'I' | 'j' | 't' | 'f' | 'r' | '.' | ',' | ':' | ';' | '!' | '|'
            | '\'' | '"' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | '/' | '\\' | '-' | '^' => 25,
            _ => 50,
        },
        0x3099..=0x309A | 0x0640 => 0,
        0x3040..=0x30FF | 0x3400..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF01..=0xFF60 => 100,
        0x00C0..=0x024F | 0x0386..=0x03CE | 0x0400..=0x0481 | 0x048A..=0x052F | 0x0660..=0x0669 => if mono { 50 } else { 25 },
        0x05D0..=0x05EA | 0x0621..=0x064A => 25,
        _ => 0,
    }
}

fn plain_visible_tenths(line: &str) -> usize {
    let (mut tenths, mut prev_space) = (0usize, true);
    for c in line.trim_end().chars() {
        if matches!(c, ' ' | '\t') { if !prev_space { tenths = tenths.saturating_add(25); prev_space = true; } }
        else { prev_space = false; tenths = tenths.saturating_add(glyph_min_tenths(c, false)); }
    }
    tenths
}

fn estimate_user(id: &str, text: &str, col_w: f32, fold_user: bool) -> Option<f32> {
    if text.is_empty() || (crate::user_markdown::enabled() && (text.len() > ESTIMATE_MAX_BYTES || crate::user_markdown::has_markdown(text))) { return None; }
    let slice = cap_utf8(text, ESTIMATE_MAX_BYTES).trim_end();
    // Narrow comment-card bubbles use a fixed 342 pt width (`parts.rs`, > `col_w * 0.82` when `col_w < 417.1`).
    if slice.is_empty() || slice.contains("ses_") || !opencode_kit::mention::user_mentions(id).is_empty()
        || (col_w * 0.82 < 342.0 && !opencode_kit::model::user_comments(id).is_empty()) { return None; }
    let bubble_w = (col_w * 0.82).min(crate::style::bubble_max()) - 24.0;
    if !bubble_w.is_finite() || bubble_w <= 0.0 { return None; }
    let bubble_w_tenths = (bubble_w * 10.0).ceil() as usize;
    if bubble_w_tenths == 0 { return None; }
    let (cap, mut lines) = (if fold_user { USER_FOLDED_CAP } else { MAX_ESTIMATE }, 0usize);
    for raw in slice.split('\n') {
        lines = lines.saturating_add(wrapped_lines(plain_visible_tenths(raw.strip_suffix('\r').unwrap_or(raw)), bubble_w_tenths));
        if (lines as f32) * USER_LINE_H + USER_PAD_Y >= cap { return finalize_estimate(cap); }
    }
    finalize_estimate(((lines as f32) * USER_LINE_H + USER_PAD_Y).min(cap))
}

/// Explicit inline scanner mode carried across soft-joined prose lines, stripping link targets
/// `](...)`, reference labels `][...]`, image alt text `![...]`, inline HTML tags `<...>`,
/// entities `&...;` (0 tenths for `&zwj;`/`&#8203;`/`&shy;`), `ses_[A-Za-z0-9]+` chips, and syntax.
enum InlineMode { Text { prev_space: bool }, LinkDest { depth: usize }, BracketSkip { depth: usize }, HtmlTag }
impl Default for InlineMode { fn default() -> Self { Self::Text { prev_space: true } } }

fn prose_visible_tenths(line: &str, mode: &mut InlineMode) -> usize {
    let trimmed = line.trim();
    if let InlineMode::Text { prev_space } = mode { *prev_space = true; }
    let (mut tenths, mut chars) = (0usize, trimmed.char_indices().peekable());
    while let Some((idx, c)) = chars.next() {
        match mode {
            InlineMode::LinkDest { depth } => match c {
                '\\' => { let _ = chars.next(); }
                '(' => *depth = depth.saturating_add(1),
                ')' => { *depth = depth.saturating_sub(1); if *depth == 0 { *mode = InlineMode::Text { prev_space: false }; } }
                _ => {}
            },
            InlineMode::BracketSkip { depth } => match c {
                '\\' => { let _ = chars.next(); }
                '[' => *depth = depth.saturating_add(1),
                ']' => {
                    *depth = depth.saturating_sub(1);
                    if *depth == 0 {
                        *mode = match chars.peek().map(|&(_, n)| n) {
                            Some('(') => { let _ = chars.next(); InlineMode::LinkDest { depth: 1 } }
                            Some('[') => { let _ = chars.next(); InlineMode::BracketSkip { depth: 1 } }
                            _ => InlineMode::Text { prev_space: false },
                        };
                    }
                }
                _ => {}
            },
            InlineMode::HtmlTag => if c == '>' { *mode = InlineMode::Text { prev_space: false }; },
            InlineMode::Text { prev_space } => match c {
                '!' | ']' if chars.peek().is_some_and(|&(_, n)| n == '[') => { let _ = chars.next(); *mode = InlineMode::BracketSkip { depth: 1 }; }
                ']' if chars.peek().is_some_and(|&(_, n)| n == '(') => { let _ = chars.next(); *mode = InlineMode::LinkDest { depth: 1 }; }
                '<' if chars.peek().is_some_and(|&(_, n)| n.is_ascii_alphabetic() || matches!(n, '/' | '!' | '?')) => *mode = InlineMode::HtmlTag,
                '&' => {
                    let rest = &trimmed[idx + 1..];
                    if let Some(semi) = rest.bytes().take(32).position(|b| b == b';')
                        && semi > 0 && rest[..semi].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'#')
                    {
                        while chars.peek().is_some_and(|&(j, _)| j <= idx + 1 + semi) { let _ = chars.next(); }
                    } else { *prev_space = false; tenths = tenths.saturating_add(50); }
                }
                's' if trimmed[idx..].starts_with("ses_") && trimmed.as_bytes().get(idx + 4).is_some_and(u8::is_ascii_alphanumeric) => {
                    let end = idx + 4 + trimmed.as_bytes()[idx + 4..].iter().take_while(|b| b.is_ascii_alphanumeric()).count();
                    while chars.peek().is_some_and(|&(j, _)| j < end) { let _ = chars.next(); }
                }
                '*' | '_' | '~' | '`' | '\\' | '[' | ']' => {}
                ' ' | '\t' => if !*prev_space { tenths = tenths.saturating_add(25); *prev_space = true; },
                _ if c.is_ascii_whitespace() => {}
                _ => { *prev_space = false; tenths = tenths.saturating_add(glyph_min_tenths(c, false)); }
            },
        }
    }
    tenths
}

fn leading_indent(line: &str) -> (usize, usize) {
    let (bytes, mut i, mut indent) = (line.as_bytes(), 0usize, 0usize);
    while let Some(&b) = bytes.get(i) {
        match b { b' ' => indent = indent.saturating_add(1), b'\t' => indent = indent.saturating_add(4), _ => break }
        i += 1;
    }
    (i, indent)
}

enum FenceOpen { None, Bail, Code { marker: u8, len: usize, wrappable: bool } }

fn parse_fence_open(line: &str) -> FenceOpen {
    let bytes = line.as_bytes();
    let (mut i, indent) = leading_indent(line);
    let Some(&marker) = bytes.get(i).filter(|&&b| b == b'`' || b == b'~') else { return FenceOpen::None };
    let start = i;
    while bytes.get(i) == Some(&marker) { i += 1; }
    let (len, info) = (i - start, &line[i..]);
    if len < 3 || (marker == b'`' && info.contains('`')) { return FenceOpen::None; }
    // Bail on HTML entities/escapes in info strings (e.g. `merm&#97;id`) and compact card/math langs.
    if info.contains(['&', '\\']) { return FenceOpen::Bail; }
    let w = info.trim_start_matches([' ', '\t']).split([' ', '\t', ',', ';', '{', ':']).next().unwrap_or("");
    if w.eq_ignore_ascii_case("ui") || w.eq_ignore_ascii_case("mermaid") || w.eq_ignore_ascii_case("math") || w.eq_ignore_ascii_case("latex") {
        return FenceOpen::Bail;
    }
    if indent <= 3 { FenceOpen::Code { marker, len, wrappable: !(w.eq_ignore_ascii_case("diff") || w.eq_ignore_ascii_case("patch")) } }
    else { FenceOpen::None }
}

fn is_fence_close(line: &str, marker: u8, open_len: usize) -> bool {
    let bytes = line.as_bytes();
    let mut i = bytes.iter().take(3).take_while(|&&b| b == b' ').count();
    let start = i;
    while bytes.get(i) == Some(&marker) { i += 1; }
    i - start >= open_len && bytes[i..].iter().all(|&b| b == b' ' || b == b'\t')
}

fn strip_blockquote_max(mut line: &str, max: usize) -> (usize, &str) {
    let mut depth = 0usize;
    while depth < max && let Some(rest) = Some(line.trim_start_matches(' ')).filter(|t| line.len() - t.len() <= 3).and_then(|t| t.strip_prefix('>')) {
        depth = depth.saturating_add(1);
        line = rest.strip_prefix(' ').unwrap_or(rest);
    }
    (depth, line)
}

/// CommonMark Type 1 (`style`/`script`/`pre`/`textarea`), 3 (`<?`), 4 (`<!A`), 5 (`<![`) raw HTML.
fn is_unbounded_html_open(trimmed: &str) -> bool {
    let Some(a) = trimmed.strip_prefix('<') else { return false };
    if a.starts_with('?') || a.starts_with("![") || a.strip_prefix('!').and_then(|s| s.as_bytes().first()).is_some_and(u8::is_ascii_alphabetic) { return true; }
    let t = a.split(|c: char| c.is_ascii_whitespace() || matches!(c, '>' | '/')).next().unwrap_or("");
    t.eq_ignore_ascii_case("style") || t.eq_ignore_ascii_case("script") || t.eq_ignore_ascii_case("pre") || t.eq_ignore_ascii_case("textarea")
}

fn is_thematic_break(trimmed: &str) -> bool {
    let (mut marker, mut count) = (0u8, 0usize);
    for b in trimmed.bytes() {
        match b {
            b' ' | b'\t' => {}
            b'-' | b'*' | b'_' if marker == 0 || marker == b => { marker = b; count = count.saturating_add(1); }
            _ => return false,
        }
    }
    count >= 3
}

fn parse_atx_heading(trimmed: &str) -> Option<&str> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    let rest = (1..=6).contains(&hashes).then(|| &trimmed[hashes..])?;
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) { return None; }
    let body = rest.trim().trim_end_matches('#');
    Some(if body.ends_with([' ', '\t']) || body.is_empty() { body.trim_end() } else { rest.trim() })
}

fn parse_list_item(trimmed: &str, can_interrupt_ordered: bool) -> Option<&str> {
    let bytes = trimmed.as_bytes();
    if bytes.first().is_some_and(|&b| matches!(b, b'-' | b'*' | b'+')) && bytes.get(1).is_some_and(|&b| b == b' ' || b == b'\t') {
        let r = trimmed[2..].trim_start_matches([' ', '\t']);
        let r = r.strip_prefix("[ ] ").or_else(|| r.strip_prefix("[x] ")).or_else(|| r.strip_prefix("[X] ")).unwrap_or(r);
        return (!r.is_empty()).then_some(r);
    }
    let d = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if (1..=9).contains(&d) && bytes.get(d).is_some_and(|&b| b == b'.' || b == b')')
        && bytes.get(d + 1).is_some_and(|&b| b == b' ' || b == b'\t') && (can_interrupt_ordered || &trimmed[..d] == "1")
    {
        let r = trimmed[d + 2..].trim_start_matches([' ', '\t']);
        return (!r.is_empty()).then_some(r);
    }
    None
}

fn table_cell_count(trimmed: &str) -> usize {
    if !trimmed.contains('|') || trimmed.contains("\\|") { return 0; }
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    if inner.trim().is_empty() { return 0; }
    let (mut in_code, mut cells) = (false, 1usize);
    for b in inner.bytes() {
        match b { b'`' => in_code = !in_code, b'|' if in_code => return 0, b'|' => cells = cells.saturating_add(1), _ => {} }
    }
    cells
}

fn table_separator_cells(trimmed: &str) -> usize {
    if !trimmed.contains('|') { return 0; }
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let mut count = 0usize;
    for seg in inner.split('|') {
        let s = seg.trim_matches([' ', '\t']);
        let s = s.strip_prefix(':').unwrap_or(s);
        let s = s.strip_suffix(':').unwrap_or(s);
        if s.is_empty() || !s.bytes().all(|b| b == b'-') { return 0; }
        count = count.saturating_add(1);
    }
    count
}

#[derive(Default)]
struct ProseAcc { prev_tenths: usize, last_tenths: usize, last_table_cells: usize, inline: InlineMode, in_list: bool, quote_depth: usize }
impl ProseAcc {
    #[inline]
    fn join(a: usize, b: usize) -> usize { if a > 0 && b > 0 { a.saturating_add(25).saturating_add(b) } else { a.saturating_add(b) } }
    fn flush(self, col_w_tenths: usize) -> usize {
        let total = Self::join(self.prev_tenths, self.last_tenths);
        if total > 0 { wrapped_lines(total, col_w_tenths) } else { 0 }
    }
}

/// Explicit block-level state machine for [`estimate_markdown`].
enum ScanMode { Idle, Prose(ProseAcc), Fence { marker: u8, len: usize, wrappable: bool, quote_depth: usize }, Table, HtmlBlock, HtmlComment, MathBlock }
#[derive(Default)]
struct ScanTotals { prose_lines: usize, code_lines: usize, table_rows: usize }
enum ScanEffect { Continue, Bail }

fn flush_mode(mode: &mut ScanMode, totals: &mut ScanTotals, col_w_tenths: usize) {
    if let ScanMode::Prose(acc) = std::mem::replace(mode, ScanMode::Idle) {
        totals.prose_lines = totals.prose_lines.saturating_add(acc.flush(col_w_tenths));
    }
}

fn step_markdown_line(mode: &mut ScanMode, totals: &mut ScanTotals, raw: &str, col_w_tenths: usize, wrap_code: bool) -> ScanEffect {
    let line = raw.strip_suffix('\r').unwrap_or(raw);
    // Inside a fence, strip AT MOST the fence's own `quote_depth` so literal `> ``` ` cannot close it.
    if let ScanMode::Fence { marker, len, wrappable, quote_depth: qd } = *mode {
        let (depth, body) = strip_blockquote_max(line, qd);
        if depth < qd { *mode = ScanMode::Idle; }
        else if is_fence_close(body, marker, len) { *mode = ScanMode::Idle; return ScanEffect::Continue; }
        else {
            let n = if wrap_code && wrappable { wrapped_lines(body.trim_end().chars().fold(0usize, |a, c| a.saturating_add(glyph_min_tenths(c, true))), col_w_tenths) } else { 1 };
            totals.code_lines = totals.code_lines.saturating_add(n);
            return ScanEffect::Continue;
        }
    }
    let (quote_depth, rest) = strip_blockquote_max(line, usize::MAX);
    // Bail on any fence marker inside skip modes to prevent fence desync.
    match mode {
        ScanMode::HtmlComment => { if rest.contains("```") || rest.contains("~~~") { return ScanEffect::Bail; } else if line.contains("-->") { *mode = ScanMode::Idle; } return ScanEffect::Continue; }
        ScanMode::MathBlock => { if rest.contains("```") || rest.contains("~~~") { return ScanEffect::Bail; } else if rest.contains("$$") { *mode = ScanMode::Idle; } return ScanEffect::Continue; }
        ScanMode::HtmlBlock => { if rest.trim().is_empty() { *mode = ScanMode::Idle; } else if rest.contains("```") || rest.contains("~~~") { return ScanEffect::Bail; } return ScanEffect::Continue; }
        ScanMode::Idle | ScanMode::Prose(_) | ScanMode::Table | ScanMode::Fence { .. } => {}
    }
    let trimmed = rest.trim();
    if trimmed.is_empty() { flush_mode(mode, totals, col_w_tenths); return ScanEffect::Continue; }
    let (_, indent) = leading_indent(rest);
    // Bail on 4-space/tab indented blocks when `Idle` (indented code vs loose-list continuation).
    if matches!(mode, ScanMode::Idle) && indent >= 4 { return ScanEffect::Bail; }
    match parse_fence_open(rest) {
        FenceOpen::Bail => return ScanEffect::Bail,
        FenceOpen::Code { marker, len, wrappable } => {
            flush_mode(mode, totals, col_w_tenths);
            *mode = ScanMode::Fence { marker, len, wrappable, quote_depth };
            return ScanEffect::Continue;
        }
        FenceOpen::None => {}
    }
    // Bail on list-indented fence openers (`indent >= 4` inside a list continuation).
    if indent >= 4 && matches!(mode, ScanMode::Prose(acc) if acc.in_list) && !matches!(parse_fence_open(trimmed), FenceOpen::None) {
        return ScanEffect::Bail;
    }
    if let Some(pos) = trimmed.rfind("<!--") && !trimmed[pos + 4..].contains("-->") {
        flush_mode(mode, totals, col_w_tenths); *mode = ScanMode::HtmlComment; return ScanEffect::Continue;
    }
    if is_unbounded_html_open(trimmed) { return ScanEffect::Bail; }
    if trimmed.starts_with('<') && trimmed.as_bytes().get(1).is_some_and(|&b| b.is_ascii_alphabetic() || matches!(b, b'/' | b'!' | b'?')) {
        flush_mode(mode, totals, col_w_tenths); *mode = ScanMode::HtmlBlock; return ScanEffect::Continue;
    }
    if trimmed == "$" || trimmed.starts_with("\\[") { return ScanEffect::Bail; }
    if let Some(after) = trimmed.strip_prefix("$$") {
        flush_mode(mode, totals, col_w_tenths); if !after.contains("$$") { *mode = ScanMode::MathBlock; } return ScanEffect::Continue;
    }
    if quote_depth == 0 && indent <= 3 && let ScanMode::Prose(acc) = mode && acc.last_table_cells > 0 && table_separator_cells(trimmed) == acc.last_table_cells {
        if acc.prev_tenths > 0 { totals.prose_lines = totals.prose_lines.saturating_add(wrapped_lines(acc.prev_tenths, col_w_tenths)); }
        totals.table_rows = totals.table_rows.saturating_add(1);
        *mode = ScanMode::Table;
        return ScanEffect::Continue;
    }
    if is_thematic_break(trimmed) || (matches!(mode, ScanMode::Prose(_)) && trimmed.bytes().all(|b| b == b'=')) {
        flush_mode(mode, totals, col_w_tenths); return ScanEffect::Continue;
    }
    if let Some(heading) = parse_atx_heading(trimmed) {
        flush_mode(mode, totals, col_w_tenths);
        let tenths = prose_visible_tenths(heading, &mut InlineMode::default());
        if tenths > 0 { totals.prose_lines = totals.prose_lines.saturating_add(wrapped_lines(tenths, col_w_tenths)); }
        return ScanEffect::Continue;
    }
    // Bail on link reference definitions (`[id]: url` can hide multi-line invisible titles).
    if trimmed.starts_with('[') && !trimmed.starts_with("![") && trimmed.contains("]:") { return ScanEffect::Bail; }
    if matches!(mode, ScanMode::Table) {
        if quote_depth == 0 && trimmed.contains('|') && parse_list_item(trimmed, true).is_none() {
            if table_separator_cells(trimmed) == 0 { totals.table_rows = totals.table_rows.saturating_add(1); }
            return ScanEffect::Continue;
        }
        *mode = ScanMode::Idle;
    }
    let can_interrupt_ordered = match mode { ScanMode::Prose(acc) => acc.in_list, _ => true };
    if let Some(item) = parse_list_item(trimmed, can_interrupt_ordered) {
        if !matches!(parse_fence_open(item), FenceOpen::None) { return ScanEffect::Bail; }
        flush_mode(mode, totals, col_w_tenths);
        let mut inline = InlineMode::default();
        let last_tenths = prose_visible_tenths(item, &mut inline);
        *mode = ScanMode::Prose(ProseAcc { last_tenths, inline, in_list: true, quote_depth, ..ProseAcc::default() });
        return ScanEffect::Continue;
    }
    if let ScanMode::Prose(acc) = mode && quote_depth <= acc.quote_depth {
        let tenths = prose_visible_tenths(trimmed, &mut acc.inline);
        acc.prev_tenths = ProseAcc::join(acc.prev_tenths, acc.last_tenths);
        acc.last_tenths = tenths;
        acc.last_table_cells = if quote_depth == 0 && indent <= 3 && matches!(acc.inline, InlineMode::Text { .. }) { table_cell_count(trimmed) } else { 0 };
        acc.quote_depth = quote_depth;
        return ScanEffect::Continue;
    }
    flush_mode(mode, totals, col_w_tenths);
    let mut inline = InlineMode::default();
    let last_tenths = prose_visible_tenths(trimmed, &mut inline);
    let last_table_cells = if quote_depth == 0 && indent <= 3 && matches!(inline, InlineMode::Text { .. }) { table_cell_count(trimmed) } else { 0 };
    *mode = ScanMode::Prose(ProseAcc { last_tenths, last_table_cells, inline, quote_depth, ..ProseAcc::default() });
    ScanEffect::Continue
}

fn estimate_markdown(body: &str, col_w_tenths: usize, wrap_code: bool) -> Option<f32> {
    let (mut mode, mut totals) = (ScanMode::Idle, ScanTotals::default());
    for raw in cap_utf8(body, ESTIMATE_MAX_BYTES).split('\n') {
        if matches!(step_markdown_line(&mut mode, &mut totals, raw, col_w_tenths, wrap_code), ScanEffect::Bail) { return None; }
    }
    flush_mode(&mut mode, &mut totals, col_w_tenths);
    finalize_estimate((totals.prose_lines as f32) * PROSE_LINE_H + (totals.code_lines as f32) * CODE_LINE_H + (totals.table_rows as f32) * TABLE_ROW_H)
}
