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
        if body.contains("mermaid") { flags |= FLAG_MERMAID; }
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

/// Clamps and buckets a timeline viewport width inside `layout_with` so resizing side chrome
/// while the chat pane stays at least `content_w + sides` wide produces zero region rebuilds.
/// Narrower panes round to 4 pt buckets to keep resting-height seeds close while cutting drag churn.
fn col_bucket(r: [f32; 4]) -> u32 {
    let max_w = crate::style::content_w().max(0.0);
    let w = (r[2] - crate::style::sides()).clamp(0.0, max_w);
    if w >= max_w { u32::MAX } else { (w / 4.0).round() as u32 }
}

pub(super) fn layout<S: TimelineHost>(s: &S, p: &Pal, scroll_key: &str) -> u64 {
    let max_w = crate::style::content_w();
    let sides = crate::style::sides();
    // Read the persistent host frame when provided (e.g. `"session"`, which matches
    // `scroll-{id}`'s width via full-width ancestors and overlay scrollbars) so switching tabs
    // never registers an uncached per-session `scroll-{id}` key that forces a second view pass.
    // Fall back to `scroll_key` only for embedders with no `timeline_frame`.
    let col_w = match s.timeline_frame() {
        Some(frame) => rune::memo::layout_with(frame, col_bucket),
        None => rune::memo::layout_with(scroll_key, col_bucket),
    };
    let mut h = DefaultHasher::new();
    (
        s.transcript_source_id(),
        s.content_width().to_bits(),
        max_w.to_bits(),
        sides.to_bits(),
        col_w,
        crate::scroller::device_scale().to_bits(),
        p.generation,
        p.readable,
        opencode_ui::readability::stamp(),
        opencode_i18n::locale().id(),
        s.timeline_detail(),
        s.wrap_code_blocks(),
    )
        .hash(&mut h);
    for (key, value) in &s.knobs().values { (key, value.to_bits()).hash(&mut h); }
    h.finish()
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

/// Version stamp for `El::virtual_row_heights_version`.
///
/// Pauses `Tracked` recording so reading version inputs never subscribes the enclosing
/// `timeline-fade` region to extra cells (`media_store`, `speech`, etc.). Covers every
/// non-`Tracked` / session-wide input read inside `.virtual_row_heights(...)`,
/// `Marks::height_for`, `layout`, and `shape` so steady-state commits (composer keystrokes,
/// `plugin:perf` ticks, warm tab returns) skip scanning `0..specs.len()`.
///
/// `Tracked` cells read by `shape` (`expanded`, `code_wrap_overrides`, `working_state`,
/// `line_hold`, `diagrams`, `media_store`, `user_status_version`, `model_name`, `user_glow_at`,
/// and `MATH_GEN`) are captured per-scan by Rune's `tracked_reads` inside
/// `sync_known_heights_checked` (including across warm `RecentVirtuals` restores), avoiding both
/// `timeline-fade` over-invalidation and `O(disclosures)` scans on streaming deltas.
pub(super) fn heights_version<S: TimelineHost>(
    s: &S,
    session: &str,
    transcript_ver: u64,
    specs: &super::Projection,
    marks: &crate::recall::Marks,
    layout: u64,
) -> u64 {
    let _paused = rune::tracked::Paused::new();
    let media = s.media_store();
    let mut h = DefaultHasher::new();
    (
        (session, transcript_ver, specs.generation, specs.content_generation, specs.len()),
        (layout, marks.resting_stamp(), [crate::style::narrow(), s.fold_user_messages(), s.assistive()]),
        (opencode_kit::model::prompt_extras_generation(), crate::diagram::shown_id()),
        (media.markdown.version(), media.videos.version(), math_version()),
    )
        .hash(&mut h);
    h.finish()
}

/// Stack-buffered lookup for `user-expanded:{id}` (`crate::fold::key`) without heap allocation
/// for typical message IDs.
fn with_fold_key<R>(id: &str, f: impl FnOnce(&str) -> R) -> R {
    const PREFIX: &str = "user-expanded:";
    let mut buf = [0u8; 96];
    if id.len() <= buf.len() - PREFIX.len() {
        let len = PREFIX.len() + id.len();
        buf[..PREFIX.len()].copy_from_slice(PREFIX.as_bytes());
        buf[PREFIX.len()..len].copy_from_slice(id.as_bytes());
        if let Ok(key) = std::str::from_utf8(&buf[..len]) {
            return f(key);
        }
    }
    f(&crate::fold::key(id))
}

/// Zero-alloc order-independent stamp of `quote-open:{id}:*` disclosures; `None` while any
/// matching quote card is still springing shut.
fn quote_open_stamp(expanded: &crate::disclosure::Disclosures, id: &str) -> Option<u64> {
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

/// Hashes the same inputs as `super::prompt_meta(s, t, Some(message))` without allocating a `Vec`,
/// cloning `ModelRef`s, or scanning earlier messages when the turn already carries a model.
fn hash_prompt_meta<S: TimelineHost>(s: &S, t: &Transcript, message: usize, h: &mut DefaultHasher) {
    fn model_of(m: &Message) -> Option<&opencode_kit::model::ModelRef> {
        match m {
            Message::Assistant(a) => a.model.as_ref().filter(|m| !m.id.is_empty() || !m.provider.is_empty()),
            _ => None,
        }
    }
    if crate::style::narrow() {
        false.hash(h);
        return;
    }
    let end = t.messages[message + 1..]
        .iter()
        .position(|m| matches!(m, Message::User { .. } | Message::Note { .. }))
        .map_or(t.messages.len(), |n| message + 1 + n);
    let found = t.messages[message + 1..end]
        .iter()
        .rev()
        .find_map(model_of)
        .or_else(|| t.messages[..message].iter().rev().find_map(model_of));
    match found {
        Some(m) => {
            let variant = (!m.variant.is_empty() && m.variant != "default").then_some(m.variant.as_str());
            (true, s.model_name(m), variant).hash(h);
        }
        None => false.hash(h),
    }
}

pub(super) fn shape<S: TimelineHost>(s: &S, t: &Transcript, r: &RowSpec, layout: u64) -> Option<u64> {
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
        let prompt_state = with_fold_key(id, |k| expanded.get(k));
        if matches!(prompt_state, Some(crate::disclosure::Disclosure::Shutting { .. })) {
            return None;
        }
        let open = prompt_state == Some(crate::disclosure::Disclosure::Open);
        let fold_user = s.fold_user_messages();
        // `fold::is_past` only selects the click-to-collapse scroll anchor (`fold::toggle`),
        // never rendered height; `row_build` still keys its row memo on it.
        let viewport = if fold_user && crate::fold::needs_viewport(text) {
            crate::fold::viewport(s, &t.session)
        } else {
            crate::fold::default_viewport()
        };
        let quotes = quote_open_stamp(expanded, id)?;
        let mut h = DefaultHasher::new();
        (
            layout, &t.session, &r.key, id.as_str(), text.as_str(),
            [*above, *below, fold_user, open, s.assistive()],
            [top.to_bits(), viewport.to_bits(), r.room_under(s).to_bits()],
            quotes, s.user_status_version(id),
        )
            .hash(&mut h);
        hash_prompt_meta(s, t, *message, &mut h);
        return Some(h.finish());
    }
    let RowContent::TurnText { message, part, live: false, pt } = &r.content else { return None };
    if r.streaming || crate::disclosure::is_shutting(s, &r.key) { return None; }
    let Message::Assistant(a) = t.messages.get(*message)? else { return None };
    if s.line_hold().paced(&t.session, &a.id, *part).is_some() { return None; }
    // The current turn may still be landing after the final token. Older turns keep
    // their seeds while it does so.
    if let Some(prompt) = t.messages[..*message].iter().rev().find(|m| matches!(m, Message::User { .. }))
        && s.working_state().is_settling(&t.session, prompt.id()) { return None; }
    let Part::Text { text: body } = a.parts.get(*part)? else { return None };
    let scan = text_scan(a.part_gen(*part), body, false);
    let mut h = DefaultHasher::new();
    (layout, &t.session, &r.key, &a.id, part, scan.hash, body.len(), pt.to_bits(), r.room_under(s).to_bits(),
        s.diagrams().hidden_in(body), s.expanded().stamp(&r.key)).hash(&mut h);
    // Same row-local keys as the Markdown element memo, without sorting/copying strings.
    let overrides = s.code_wrap_overrides().map_or(0u64, |overrides| {
        overrides.iter().filter(|(key, _)| key.strip_prefix(r.key.as_str()).is_some_and(|rest|
            rest.starts_with(':') || rest.starts_with("-md-") || rest.starts_with("-v-")))
            .fold(0u64, |sum, pair| {
                let mut one = DefaultHasher::new();
                pair.hash(&mut one);
                sum.wrapping_add(one.finish())
            })
    });
    overrides.hash(&mut h);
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
