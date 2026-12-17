//! Resting-height seeds are opt-in per row. Prose and settled user prompts dominate remount
//! cost; folding tool, footer and Working rows deliberately use Rune's estimate until laid out.
//! Never key a historical row on the transcript revision or another tab's disclosures.
mod summary;
mod text_scan;
mod text_scan_bytes;

use std::hash::{DefaultHasher, Hash, Hasher};
use opencode_kit::model::{Message, Part, Transcript};
use crate::{TimelineHost, palette::Pal};
use super::{RowContent, RowSpec};

pub(super) use text_scan::{
    FLAG_DISPLAY_MATH, FLAG_FENCE, FLAG_IMG, FLAG_INDENT_FENCE, FLAG_LINK, FLAG_MATH, FLAG_MERMAID, FLAG_PIPE,
    FLAG_SES, FLAG_SES_RAW, FLAG_TICK, FLAG_UI, FLAG_VIDEO, TextScan, reply_facts, with_reply, text_scan, text_scan_prefix, text_scan_prose,
};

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

#[derive(Clone, Copy)]
pub(super) struct LayoutInfo { pub(super) hash: u64, pub(super) widthless: u64, pub(super) col_w: Option<f32> }

/// Clamp to the reading column; narrower panes floor to 4 pt buckets, invalid widths to zero.
fn col_bucket(r: [f32; 4]) -> u32 {
    let (max_w, sides) = (crate::style::content_w(), crate::style::sides());
    if !r[2].is_finite() || !max_w.is_finite() || !sides.is_finite() || max_w <= 0.0 { return 0; }
    let raw = r[2] - sides;
    if raw <= 0.0 { return 0; }
    if opencode_ui::readability::table_width() != opencode_ui::readability::TableWidth::Column {
        return if raw >= max_w && (raw / 4.0).floor() * 4.0 <= max_w { u32::MAX } else { (raw / 4.0).floor() as u32 };
    }
    let w = raw.min(max_w);
    if w >= max_w { u32::MAX } else { (w / 4.0).floor() as u32 }
}

/// 4 pt bucketed column width for wrap-sensitive `Calls::Files` height-shape checks.
pub(super) fn files_col_bucket<S: TimelineHost>(s: &S) -> Option<u32> {
    rune::memo::layout_with("timeline-estimate-width", col_bucket)
        .or_else(|| rune::memo::layout_with("timeline", col_bucket))
        .or_else(|| s.timeline_frame().and_then(|f| rune::memo::layout_with(f, col_bucket)))
}

/// Upper bucket edge keeps settled wrap estimates conservative; skip sub-160 pt columns.
fn col_width_from_bucket(bucket: Option<u32>, max_w: f32) -> Option<f32> {
    if !max_w.is_finite() || max_w < MIN_ESTIMATE_COL_W { return None; }
    let w = match bucket {
        // Unmeasured first cold paint: every row is capped at `max_w` (`wrap.rs`).
        None | Some(u32::MAX) => max_w,
        Some(0) => return None,
        // Add a full 4 pt bucket so reconstructed width is always `>= actual_w`.
        Some(b) => ((b as f32) * 4.0 + 4.0).min(max_w),
    };
    (w.is_finite() && w >= MIN_ESTIMATE_COL_W).then_some(w)
}

pub(super) fn layout<S: TimelineHost>(s: &S, p: &Pal, scroll_key: &str) -> LayoutInfo {
    let (max_w, sides) = (crate::style::content_w(), crate::style::sides());
    // Both horizontal dividers publish the same fixed estimate width during a drag.
    // Keep the live rect available for release/cancel without tracking its changes.
    let held = rune::memo::layout_with("timeline-estimate-width", col_bucket);
    if held.is_some() { let _ = rune::memo::layout_with("timeline", |_| ()); }
    let bucket = held.or_else(|| rune::memo::layout_with("timeline", col_bucket))
        .or_else(|| rune::memo::layout_with(s.timeline_frame().unwrap_or(scroll_key), col_bucket));
    let mut h = DefaultHasher::new();
    (
        s.transcript_source_id(), crate::scroller::device_scale().to_bits(),
        p.generation, p.readable, opencode_ui::readability::stamp(), opencode_i18n::locale().id(),
        s.timeline_detail(), [s.wrap_code_blocks(), s.timeline_tiles()],
    ).hash(&mut h);
    let widthless = h.finish();
    ([s.content_width().to_bits(), max_w.to_bits(), sides.to_bits()], held.is_some(), bucket).hash(&mut h);
    LayoutInfo { hash: h.finish(), widthless, col_w: col_width_from_bucket(bucket, max_w) }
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
/// `plugin:perf` ticks, live scrolling, warm tab returns) skip scanning `0..specs.len()`.
/// `marks.resting_stamp()` is decoupled from live layout rect updates, new mark insertions,
/// and LRU evictions so scrolling never triggers `invalidate_generation()` storms.
///
/// Tail content and appended row count deliberately do not enter the stamp: the newest span
/// of a busy turn has no supplied known heights, so Rune measures it while keeping the prefix. Edits
/// before that span and new turn boundaries advance `Projection::heights_generation`.
///
/// Includes per-session stamps for untracked `TimelineHost` accessors (`expanded`, `working_state`,
/// `line_hold`, `code_wrap_overrides`) so warm `RecentVirtuals` height scans stay reactive without
/// subscribing to global `Tracked` cells across unrelated tabs.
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
        (opencode_kit::model::prompt_extras_generation(), crate::diagram::shown_id(), rune_kit::mermaid::web_ready_generation()),
        (media.markdown.version(), media.videos.version(), math_version(), rune::text::font_epoch(), s.session_directory(session)),
        (s.expanded().session_stamp(session), s.working_state().settling_activity(session).is_some(), s.line_hold().session_stamp(session), s.code_wrap_overrides().filter(|m| !m.is_empty()).map_or(0u64, |m| m.iter().fold(m.len() as u64, |a, p| { let mut x = DefaultHasher::new(); p.hash(&mut x); a.wrapping_add(x.finish()) }))),
        s.transcript_media().then(|| s.reply_media_version(session)),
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

/// Whether `TurnText` row `row_key` on `session` is currently in `Handoff::Settling`.
/// Reads `working_state` tracked so `VirtualList::row_reads` invalidates on `Settling -> Settled`.
#[inline]
pub(super) fn is_turn_text_settling<S: TimelineHost>(s: &S, session: &str, row_key: &str) -> bool {
    s.working_state().is_settling_row_key(session, row_key)
}

pub(super) fn shape<S: TimelineHost>(s: &S, t: &Transcript, r: &RowSpec, layout: LayoutInfo) -> Option<u64> {
    shape_inner(s, t, r, layout, false)
}

/// Prefix edits have their own revision; pause reveal/working reads to keep the suffix cache hot.
pub(super) fn prefix_shape<S: TimelineHost>(s: &S, t: &Transcript, r: &RowSpec, layout: LayoutInfo) -> Option<u64> {
    shape_inner(s, t, r, layout, true)
}

fn shape_inner<S: TimelineHost>(s: &S, t: &Transcript, r: &RowSpec, layout: LayoutInfo, prefix: bool) -> Option<u64> {
    if let RowContent::User { message, above, below, top } = &r.content {
        let Message::User { id, text, .. } = t.messages.get(*message)? else { return None };
        if s.user_glow_at(id).is_some()
            || !opencode_kit::model::user_comments(id).is_empty()
            || !opencode_kit::mention::user_mentions(id).is_empty()
            || text.may_have_session_id()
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
        let user_md = crate::user_markdown::enabled();
        let quotes = quote_open_stamp(expanded, id)?;
        // `fold::is_past` only selects the click-to-collapse scroll anchor (`fold::toggle`),
        // never rendered height; `row_build` still keys its row memo on it.
        let (viewport, md_shape) = if fold_user || user_md {
            let scan = crate::user_markdown::scan_prose(text);
            let viewport = if fold_user && crate::fold::needs_viewport_scan(scan, text.len()) {
                crate::fold::viewport_for_prose(s, &t.session, text, scan)
            } else {
                crate::fold::default_viewport()
            };
            let md_shape = (user_md && scan.has_markdown()).then(|| {
                let math_v = if scan.has_math() { record_math_read(); rune_kit::math::version(&r.key) } else { 0 };
                let hidden = (scan.has_mermaid() && s.diagrams().is_open()).then(|| text.with_str(|b| s.diagrams().hidden_in(b))).flatten();
                (super::group_hash::code_wrap_stamp(s.code_wrap_overrides(), &r.key), hidden, scan.has_mermaid().then(rune_kit::mermaid::web_ready_generation), s.media_store().markdown.version(), math_v)
            });
            (viewport, md_shape)
        } else {
            (crate::fold::default_viewport(), None)
        };
        let mut h = DefaultHasher::new();
        (
            layout.hash, &t.session, &r.key, id.as_str(), text,
            [*above, *below, fold_user, open, s.assistive()],
            [top.to_bits(), viewport.to_bits()],
            quotes, s.user_status_version(id), md_shape,
        )
            .hash(&mut h);
        return Some(h.finish());
    }
    if let RowContent::Turn { start, pt, detail, .. } = &r.content {
        if r.streaming || detail.live { return None; }
        let super::TurnRowKind::Calls { kind: crate::turns::Calls::Files, after_changes, script_loc, group } = &detail.kind else { return None };
        let (script_diffs, flatten_cm) = (s.full_codemode(&t.session), s.flatten_code_mode());
        let eff_script = script_loc.filter(|_| script_diffs && !flatten_cm);
        let last_entry = group.last()?.entry;
        let hi_entry = eff_script.map_or(last_entry, |sl| sl.entry.max(last_entry));
        let slice = t.messages.get(*start..(*start + hi_entry as usize + 1).min(t.messages.len()))?;
        let steps = super::group_hash::steps_from_locs(group, slice, script_diffs)?;
        let expanded = s.expanded();
        if steps.iter().any(|st| st.tool_ref().is_some_and(|tp| *tp.status != opencode_kit::model::ToolStatus::Completed))
            || crate::tools::script::has_open_fallback(s, &t.session, &steps)
            || super::group_hash::steps_has_shutting_disclosure(expanded, &t.session, &steps)
        { return None; }
        let mut h = DefaultHasher::new();
        let mut script_step = None;
        if let Some(sl) = eff_script {
            let st = sl.step(slice, script_diffs)?;
            let tp = st.tool_ref()?;
            if *tp.status != opencode_kit::model::ToolStatus::Completed || expanded.any_shutting_parts("tool:", tp.id, "") { return None; }
            (tp.id, tp.summary().metadata_hash, tp.summary().input.input_hash, expanded.stamp_parts("tool:", tp.id, "")).hash(&mut h);
            script_step = Some(st);
        }
        let disc = super::group_hash::steps_disclosure_stamp(expanded, &t.session, &steps);
        let session_dir = s.session_directory(&t.session);
        let wraps = super::stamp_cache::files_steps_wrap(
            &steps, script_step.as_ref(), expanded, s.timeline_detail().expanded(crate::detail::Category::Edit), session_dir,
        );
        let (layout_h, col_w) = if wraps { (layout.hash, files_col_bucket(s)) } else { (layout.widthless, None) };
        ((layout_h, col_w, rune::text::font_epoch(), &t.session, &r.key, *start, pt.to_bits()),
            (*after_changes, eff_script, group.as_ref(), script_diffs, flatten_cm, session_dir, disc)).hash(&mut h);
        for st in &steps {
            if let Some(tp) = st.tool_ref() { (tp.summary().metadata_hash, tp.summary().input.input_hash).hash(&mut h); }
            else if let crate::turns::Step::Change { file, payload, .. } = st {
                (payload.summary().metadata_hash, payload.summary().input.input_hash, &*file.file, file.raw_index, file.is_card()).hash(&mut h);
            }
        }
        return Some(h.finish());
    }
    let RowContent::TurnText { message, part, live: false, pt } = &r.content else { return None };
    if r.streaming || crate::disclosure::is_shutting(s, &r.key) { return None; }
    let Message::Assistant(a) = t.messages.get(*message)? else { return None };
    {
        let _paused = prefix.then(rune::tracked::Paused::new);
        if !s.line_hold().is_empty() && s.line_hold().paced(&t.session, &a.id, *part).is_some() { return None; }
        if is_turn_text_settling(s, &t.session, &r.key) { return None; }
    }
    let Part::Text { text: body } = a.parts.get(*part)? else { return None };
    let scan = text_scan_prose(a.part_gen(*part), t.text_append_proof(*message, *part), body, false);
    let mut h = DefaultHasher::new();
    let hidden_diagram = scan.has(FLAG_FENCE).then(|| body.with_str(|b| s.diagrams().hidden_in(b))).flatten();
    let mermaid_gen = scan.has(FLAG_MERMAID).then(rune_kit::mermaid::web_ready_generation);
    (layout.hash, &t.session, &r.key, &a.id, part, scan.hash, body.len(), pt.to_bits(),
        hidden_diagram, mermaid_gen, s.expanded().stamp(&r.key)).hash(&mut h);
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
    // A clip's tile shows once its file is known to be there, which makes its row taller.
    (s.transcript_media() && (scan.has(FLAG_TICK) || s.reply_index(&t.session).is_some_and(|i| i.contains(&a.id)))).then(|| s.reply_media_version(&t.session)).hash(&mut h);
    Some(h.finish())
}

/// Version stamp for `El::virtual_row_estimates_version`: omits `marks.resting_stamp()` and async
/// media/math versions so recalled writes, image decodes, and tail token deltas never trigger a
/// `0..specs.len()` scan. Rune skips already-measured rows even when this version bumps.
pub(super) fn estimates_version<S: TimelineHost>(s: &S, session: &str, specs: &super::Projection, layout: u64, settling: Option<&str>) -> u64 {
    let _paused = rune::tracked::Paused::new();
    let mut h = DefaultHasher::new();
    (s.transcript_source_id(), session, specs.heights_generation, layout, s.session_directory(session),
        s.expanded().file_diff_stamp(), crate::style::narrow(), s.fold_user_messages(), s.wrap_code_blocks(), settling).hash(&mut h);
    h.finish()
}

/// Active `Handoff::Settling` `TurnText` row key on `session` (if any), snapshotted once per
/// timeline build under `Paused` so `estimate` skips only that settling row in O(1).
pub(super) fn settling_row<S: TimelineHost>(s: &S, session: &str) -> Option<Box<str>> {
    let _paused = rune::tracked::Paused::new();
    (!s.is_session_live(session)).then(|| s.working_state().settling_row_key(session).map(Box::from)).flatten()
}

pub(super) fn rest_trim(has_active: bool, full_rest: bool) {
    text_scan::rest_trim(has_active, full_rest); summary::rest_trim(has_active, full_rest);
    super::user_markdown::rest_trim(has_active, full_rest); crate::fold::rest_trim(has_active, full_rest);
}
pub(super) fn cache_bytes() -> usize {
    text_scan::cache_bytes().saturating_add(summary::cache_bytes()).saturating_add(super::user_markdown::cache_bytes()).saturating_add(crate::fold::cache_bytes())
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
    s: &S, t: &Transcript, r: &RowSpec, col_w: f32, fold_user: bool, wrap_code: bool, settling_row: Option<&str>,
) -> Option<f32> {
    if !col_w.is_finite() || col_w < MIN_ESTIMATE_COL_W { return None; }
    match &r.content {
        RowContent::User { message, .. } => match t.messages.get(*message)? {
            Message::User { id, text, .. } => summary::cached_user_estimate(id, text, col_w, fold_user),
            _ => None,
        },
        RowContent::TurnText { message, part, live: false, .. } => {
            if r.streaming || settling_row == Some(r.key.as_str()) { return None; }
            let Message::Assistant(a) = t.messages.get(*message)? else { return None };
            let Part::Text { text: body } = a.parts.get(*part)? else { return None };
            if body.is_empty() || crate::disclosure::is_shutting(s, &r.key) { return None; }
            let hold = s.line_hold();
            if !hold.is_empty() && hold.paced(&t.session, &a.id, *part).is_some() { return None; }
            let effective_wrap = wrap_code && !has_unwrap_override(s, &r.key);
            let col_w_tenths = (col_w * 10.0).ceil() as usize;
            (col_w_tenths > 0).then(|| summary::cached_markdown_estimate(a.part_gen(*part), body, col_w_tenths, effective_wrap)).flatten()
        }
        RowContent::Turn { start, detail, .. } if !r.streaming && !detail.live => {
            if detail.has_mcp_app && s.mcp_apps_enabled(&t.session) {
                let locs: &[crate::turns::Loc] = match &detail.kind {
                    super::TurnRowKind::Calls { group, .. } => group,
                    super::TurnRowKind::Group { group, .. } => group,
                    _ => return None,
                };
                let steps = super::group_hash::steps_from_locs(locs, t.messages.get(*start..)?, s.full_codemode(&t.session))?;
                let height = crate::turns::heights::app_height(s, &t.session, &steps);
                return (height > 0.0).then_some(height + 28.0).and_then(finalize_estimate);
            }
            let super::TurnRowKind::Calls { kind: crate::turns::Calls::Files, group, .. } = &detail.kind else { return None };
            let last = group.last()?;
            let slice = t.messages.get(*start..(*start + last.entry as usize + 1).min(t.messages.len()))?;
            let steps = super::group_hash::steps_from_locs(group, slice, s.full_codemode(&t.session))?;
            crate::tools::script::estimate_files_row_lower_bound(s, &t.session, &steps).and_then(finalize_estimate)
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

#[inline]
fn code_line_tenths(body: &str) -> usize {
    body.trim_end().chars().fold(0usize, |a, c| a.saturating_add(glyph_min_tenths(c, true)))
}

#[derive(Default)]
struct ProseAcc { prev_tenths: usize, last_tenths: usize, last_table_cells: usize, inline: InlineMode, in_list: bool, quote_depth: usize }
impl ProseAcc {
    #[inline]
    fn join(a: usize, b: usize) -> usize { if a > 0 && b > 0 { a.saturating_add(25).saturating_add(b) } else { a.saturating_add(b) } }
}

/// Explicit block-level state machine shared by [`estimate_markdown`] and [`summary`].
enum ScanMode { Idle, Prose(ProseAcc), Fence { marker: u8, len: usize, wrappable: bool, quote_depth: usize }, Table, HtmlBlock, HtmlComment, MathBlock }
enum ScanEffect { Continue, Bail }

trait MarkdownSink {
    fn push_prose(&mut self, tenths: usize);
    fn push_code(&mut self, wrappable: bool, body: &str);
    fn push_table_row(&mut self);
}

struct DirectTotals { col_w_tenths: usize, wrap_code: bool, prose_lines: usize, code_lines: usize, table_rows: usize }
impl MarkdownSink for DirectTotals {
    #[inline]
    fn push_prose(&mut self, tenths: usize) {
        if tenths > 0 { self.prose_lines = self.prose_lines.saturating_add(wrapped_lines(tenths, self.col_w_tenths)); }
    }
    #[inline]
    fn push_code(&mut self, wrappable: bool, body: &str) {
        let n = if self.wrap_code && wrappable { wrapped_lines(code_line_tenths(body), self.col_w_tenths) } else { 1 };
        self.code_lines = self.code_lines.saturating_add(n);
    }
    #[inline]
    fn push_table_row(&mut self) { self.table_rows = self.table_rows.saturating_add(1); }
}

fn flush_mode<K: MarkdownSink>(mode: &mut ScanMode, sink: &mut K) {
    if let ScanMode::Prose(acc) = std::mem::replace(mode, ScanMode::Idle) {
        sink.push_prose(ProseAcc::join(acc.prev_tenths, acc.last_tenths));
    }
}

fn step_markdown_line<K: MarkdownSink>(mode: &mut ScanMode, sink: &mut K, raw: &str) -> ScanEffect {
    let line = raw.strip_suffix('\r').unwrap_or(raw);
    // Inside a fence, strip AT MOST the fence's own `quote_depth` so literal `> ``` ` cannot close it.
    if let ScanMode::Fence { marker, len, wrappable, quote_depth: qd } = *mode {
        let (depth, body) = strip_blockquote_max(line, qd);
        if depth < qd { *mode = ScanMode::Idle; }
        else if is_fence_close(body, marker, len) { *mode = ScanMode::Idle; return ScanEffect::Continue; }
        else {
            sink.push_code(wrappable, body);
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
    if trimmed.is_empty() { flush_mode(mode, sink); return ScanEffect::Continue; }
    let (_, indent) = leading_indent(rest);
    // Bail on 4-space/tab indented blocks when `Idle` (indented code vs loose-list continuation).
    if matches!(mode, ScanMode::Idle) && indent >= 4 { return ScanEffect::Bail; }
    match parse_fence_open(rest) {
        FenceOpen::Bail => return ScanEffect::Bail,
        FenceOpen::Code { marker, len, wrappable } => {
            flush_mode(mode, sink);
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
        flush_mode(mode, sink); *mode = ScanMode::HtmlComment; return ScanEffect::Continue;
    }
    if is_unbounded_html_open(trimmed) { return ScanEffect::Bail; }
    if trimmed.starts_with('<') && trimmed.as_bytes().get(1).is_some_and(|&b| b.is_ascii_alphabetic() || matches!(b, b'/' | b'!' | b'?')) {
        flush_mode(mode, sink); *mode = ScanMode::HtmlBlock; return ScanEffect::Continue;
    }
    if trimmed == "$" || trimmed.starts_with("\\[") { return ScanEffect::Bail; }
    if let Some(after) = trimmed.strip_prefix("$$") {
        flush_mode(mode, sink); if !after.contains("$$") { *mode = ScanMode::MathBlock; } return ScanEffect::Continue;
    }
    if quote_depth == 0 && indent <= 3 && let ScanMode::Prose(acc) = mode && acc.last_table_cells > 0 && table_separator_cells(trimmed) == acc.last_table_cells {
        sink.push_prose(acc.prev_tenths);
        sink.push_table_row();
        *mode = ScanMode::Table;
        return ScanEffect::Continue;
    }
    if is_thematic_break(trimmed) || (matches!(mode, ScanMode::Prose(_)) && trimmed.bytes().all(|b| b == b'=')) {
        flush_mode(mode, sink); return ScanEffect::Continue;
    }
    if let Some(heading) = parse_atx_heading(trimmed) {
        flush_mode(mode, sink);
        sink.push_prose(prose_visible_tenths(heading, &mut InlineMode::default()));
        return ScanEffect::Continue;
    }
    // Bail on link reference definitions (`[id]: url` can hide multi-line invisible titles).
    if trimmed.starts_with('[') && !trimmed.starts_with("![") && trimmed.contains("]:") { return ScanEffect::Bail; }
    if matches!(mode, ScanMode::Table) {
        if quote_depth == 0 && trimmed.contains('|') && parse_list_item(trimmed, true).is_none() {
            if table_separator_cells(trimmed) == 0 { sink.push_table_row(); }
            return ScanEffect::Continue;
        }
        *mode = ScanMode::Idle;
    }
    let can_interrupt_ordered = match mode { ScanMode::Prose(acc) => acc.in_list, _ => true };
    if let Some(item) = parse_list_item(trimmed, can_interrupt_ordered) {
        if !matches!(parse_fence_open(item), FenceOpen::None) { return ScanEffect::Bail; }
        flush_mode(mode, sink);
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
    flush_mode(mode, sink);
    let mut inline = InlineMode::default();
    let last_tenths = prose_visible_tenths(trimmed, &mut inline);
    let last_table_cells = if quote_depth == 0 && indent <= 3 && matches!(inline, InlineMode::Text { .. }) { table_cell_count(trimmed) } else { 0 };
    *mode = ScanMode::Prose(ProseAcc { last_tenths, last_table_cells, inline, quote_depth, ..ProseAcc::default() });
    ScanEffect::Continue
}

fn scan_markdown<K: MarkdownSink>(body: &str, sink: &mut K) -> bool {
    let mut mode = ScanMode::Idle;
    for raw in cap_utf8(body, ESTIMATE_MAX_BYTES).split('\n') {
        if matches!(step_markdown_line(&mut mode, sink, raw), ScanEffect::Bail) { return false; }
    }
    flush_mode(&mut mode, sink);
    true
}

fn estimate_markdown(body: &str, col_w_tenths: usize, wrap_code: bool) -> Option<f32> {
    let mut totals = DirectTotals { col_w_tenths, wrap_code, prose_lines: 0, code_lines: 0, table_rows: 0 };
    if !scan_markdown(body, &mut totals) { return None; }
    finalize_estimate((totals.prose_lines as f32) * PROSE_LINE_H + (totals.code_lines as f32) * CODE_LINE_H + (totals.table_rows as f32) * TABLE_ROW_H)
}
