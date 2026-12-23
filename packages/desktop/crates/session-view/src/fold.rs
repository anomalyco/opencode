//! Folding long prompts, as Desktop's "Fold long messages" (`UserMessageFold`): a prompt past
//! 12 lines shows its first 8, its last lines fading out into a Read more / Show less toggle.
//! The text is laid out whole and clipped, so copy and select-all still get all of it.
//!
//! Opening grows the row down on the fold's spring (`Timeline disclosures`), with its top held
//! where it is, so a timeline pinned to its end doesn't scroll the prompt's start away. Closing a
//! prompt whose top is scrolled above the timeline holds the toggle where it was pressed instead.
//!
//! Opened, Show less never scrolls out under the composer: while the prompt runs on below the
//! timeline its toggle holds above the fade and any floating controls, on a band of the
//! bubble's colour, and lands back on the bubble's own bottom edge as that scrolls up to it.

mod viewport;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))] pub(crate) mod split_bridge;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))] #[doc(hidden)] pub use split_bridge::{PromptFoldsLoadState, has_deferred, has_request, install_split_hooks, register_host, set_load_state, take_deferred, take_requests};
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] use self::{compute_fold_bracket_impl as compute_fold_bracket, fold_bracket_cached_impl as fold_bracket_cached, lines_with_scan_impl as lines_with_scan};
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] pub(crate) use self::{cache_bytes_impl as cache_bytes, rest_trim_impl as rest_trim};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))] use split_bridge::{compute_fold_bracket, fold_bracket_cached, lines_with_scan};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))] pub(crate) use split_bridge::{cache_bytes, rest_trim};

use std::collections::HashMap;

use rune::{Color, El, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{CONTENT_W, UI_MED};

/// iOS's `UserBubbleFold`, as Desktop: past 12 lines a prompt shows 8, so a fold always hides
/// at least 5 lines and a prompt just past the limit never folds away a line or two.
pub const OVER: usize = 12;
pub const SHOW: usize = 8;
/// The fade at the folded edge (Desktop's mask: the last 40 px).
pub const FADE: f32 = 40.0;
/// The soft edge over an opened prompt's pinned Show less, so words slide under it.
const VEIL: f32 = 32.0;
/// How far a pinned band holds before its veil shows whole.
const SETTLE: f32 = 8.0;

thread_local! {
    static VIEWPORT_W: std::cell::Cell<f32> = const { std::cell::Cell::new(CONTENT_W + 48.0) };
}

/// Last measured timeline viewport width (in zoomed shell points).
pub fn viewport_width() -> f32 {
    VIEWPORT_W.get()
}

/// Timeline viewport width used to measure the prompt.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fold {
    pub viewport: f32,
}

/// Default timeline viewport width before narrow-pane folding measurement.
pub fn default_viewport() -> f32 {
    crate::style::content_w() + crate::style::sides()
}

/// Whether a user prompt with pre-scanned flags `scan` and byte length `len` can change fold
/// state with viewport width.
#[inline]
pub(crate) fn needs_viewport_scan(
    scan: crate::user_markdown::UserMarkdownScan,
    len: usize,
) -> bool {
    if len > crate::user_markdown::MAX_USER_MARKDOWN_BYTES {
        return false;
    }
    if scan.is_active() {
        return len > 80;
    }
    !scan.has_over_lines() && scan.plain_needs_viewport()
}

/// Whether `text` can change fold state with viewport width (`lines` skips measuring when
/// `text.len() <= 30 * OVER` or `hard > OVER` for plain text, or `< 80` bytes for Markdown).
pub fn needs_viewport(text: &str) -> bool {
    needs_viewport_scan(crate::user_markdown::scan_str(text), text.len())
}

/// Timeline viewport width for prompt folding (clamped to the content column so wide window
/// resizes don't invalidate row memos).
#[inline]
pub fn viewport<S: TimelineHost>(s: &S, session: &str) -> f32 {
    viewport::viewport(s, session)
}

const FOLD_THRESHOLD_KEPT: usize = 256;
type FoldThresholdKey = (u64, usize, [u32; 3], u16, u64, bool);

thread_local! {
    static FOLD_THRESHOLDS: std::cell::RefCell<crate::timeline::lru::SessionLru<FoldThresholdKey, Option<(f32, f32)>, FOLD_THRESHOLD_KEPT>> =
        std::cell::RefCell::new(crate::timeline::lru::SessionLru::new());
}

fn compute_fold_bracket_impl(
    text: &str,
    def: f32,
    wrap_code: bool,
    scan: crate::user_markdown::UserMarkdownScan,
) -> Option<(f32, f32)> {
    if lines_with_scan_impl(text, text_width(def, false), wrap_code, scan) > OVER {
        return None;
    }
    let mut lo = 48.0f32.min(def);
    if lines_with_scan_impl(text, text_width(lo, false), wrap_code, scan) <= OVER {
        return None;
    }
    let mut hi = def;
    for _ in 0..10 {
        if hi - lo <= 1.0 {
            break;
        }
        let mid = 0.5 * (lo + hi);
        if lines_with_scan_impl(text, text_width(mid, false), wrap_code, scan) > OVER {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Some((lo, hi))
}

/// Cached `(fold_vp, fit_vp)` bracket where `text` crosses [`OVER`] lines inside `[48.0, def]`,
/// or `None` when `text` has the same fold state across the entire range.
fn fold_bracket_cached_impl(
    hash: u64,
    len: usize,
    wrap_code: bool,
    compute: impl FnOnce() -> Option<(f32, f32)>,
) -> Option<(f32, f32)> {
    let geom = [
        crate::style::content_w().to_bits(),
        crate::style::sides().to_bits(),
        crate::style::bubble_max().to_bits(),
    ];
    let key = (
        hash,
        len,
        geom,
        opencode_ui::readability::stamp(),
        rune::text::font_epoch(),
        wrap_code,
    );
    if let Some(hit) = FOLD_THRESHOLDS.with_borrow_mut(|cache| cache.get_mut(&key).copied()) {
        return hit;
    }
    let bracket = compute();
    FOLD_THRESHOLDS.with_borrow_mut(|cache| {
        cache.insert_or_evict(key, bracket);
    });
    crate::user_markdown::register_rest_hook();
    bracket
}

pub(crate) fn rest_trim_impl(has_active: bool, full_rest: bool) {
    FOLD_THRESHOLDS.with(|c| {
        if let Ok(mut m) = c.try_borrow_mut() {
            m.trim_to(if !has_active {
                0
            } else if full_rest {
                32
            } else {
                64
            });
        }
    });
}

pub(crate) fn cache_bytes_impl() -> usize {
    FOLD_THRESHOLDS.with(|c| c.try_borrow().map_or(0, |m| m.table_bytes()))
        .saturating_add(crate::user_quotes::cache_bytes())
}

/// Like [`viewport_for`] for settled [`opencode_kit::model::ProseText`], avoiding `ColdStr`
/// decompression whenever `FOLD_THRESHOLDS` hits.
#[inline]
pub(crate) fn viewport_for_prose<S: TimelineHost>(
    s: &S,
    session: &str,
    text: &opencode_kit::model::ProseText,
    scan: crate::user_markdown::UserMarkdownScan,
) -> f32 {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if !split_bridge::is_loaded() { return viewport::viewport(s, session); }
    viewport::viewport_for_prose(s, session, text, scan)
}

#[inline]
pub(crate) fn viewport_for_scan<S: TimelineHost>(
    s: &S,
    session: &str,
    text: &str,
    scan: crate::user_markdown::UserMarkdownScan,
) -> f32 {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if !split_bridge::is_loaded() { return viewport::viewport(s, session); }
    viewport::viewport_for_scan(s, session, text, scan)
}

/// Like [`viewport()`] for plain user prompts without inline quotes: resolves a representative
/// viewport via a boolean `layout_with` comparison against the cached fold-crossing width so
/// long prompts rebuild only on the single pixel where they fold or unfold.
#[inline]
pub fn viewport_for<S: TimelineHost>(s: &S, session: &str, text: &str) -> f32 {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if !split_bridge::is_loaded() { return viewport::viewport(s, session); }
    viewport::viewport_for(s, session, text)
}

/// Resolve the fold width once for all prompts in this session.
#[inline]
pub fn place<'a, S: TimelineHost>(s: &'a S, session: &'a str) -> impl Fn(&str) -> Fold + 'a {
    viewport::place(s, session)
}

const FOLD_MASK_CAP: usize = 256;

#[derive(Clone, Debug)]
struct FoldMask {
    progress: rune::Live<f32>,
    seq: u64,
}

impl FoldMask {
    fn snap_shut(&self) {
        self.progress.snap(1.0);
    }
}

#[derive(Debug, Default)]
pub(crate) struct FoldMaskStore {
    entries: HashMap<String, FoldMask>,
    next_seq: u64,
}

pub(crate) type FoldMaskMap = std::sync::Arc<std::sync::Mutex<FoldMaskStore>>;

impl FoldMaskStore {
    pub(crate) fn get_or_insert(
        &mut self,
        disclosures: &std::collections::HashMap<String, crate::disclosure::Disclosure>,
        key: &str,
        shut: bool,
    ) -> rune::Live<f32> {
        self.next_seq = self.next_seq.wrapping_add(1);
        let seq = self.next_seq;
        let entry = self.entries.entry(key.to_owned()).or_insert_with(|| FoldMask {
            progress: rune::Live::new(if shut { 1.0 } else { 0.0 }),
            seq,
        });
        entry.seq = seq;
        let out = entry.progress.clone();
        while self.entries.len() > FOLD_MASK_CAP {
            let victim = self
                .entries
                .iter()
                .filter(|(k, _)| k.as_str() != key && matches!(disclosures.get(k.as_str()), None | Some(crate::disclosure::Disclosure::Shut)))
                .min_by(|(ka, a), (kb, b)| a.seq.cmp(&b.seq).then_with(|| ka.cmp(kb)))
                .map(|(k, _)| k.clone());
            let Some(victim) = victim else { break };
            self.entries.remove(&victim);
        }
        out
    }

    pub(crate) fn set(&mut self, key: &str, shut: bool, animate: bool) {
        let seq = self.next_seq.wrapping_add(1);
        if let Some(entry) = self.entries.get_mut(key) {
            entry.seq = seq;
            let target = if shut { 1.0 } else { 0.0 };
            if animate {
                entry.progress.set(target);
            } else {
                entry.progress.snap(target);
            }
            self.next_seq = seq;
        }
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&String) -> bool) {
        self.entries.retain(|k, entry| {
            let kept = keep(k);
            if !kept {
                entry.snap_shut();
            }
            kept
        });
    }

    pub(crate) fn has_prunable_settled(
        &self,
        disclosures: &std::collections::HashMap<String, crate::disclosure::Disclosure>,
        keep_owner: impl Fn(&str) -> bool,
    ) -> bool {
        let len = self.entries.len();
        let cap = self.entries.capacity();
        if (len == 0 && cap > 0) || cap > len.max(16).saturating_mul(2) {
            return true;
        }
        self.entries.keys().any(|k| {
            matches!(
                disclosures.get(k.as_str()),
                None | Some(crate::disclosure::Disclosure::Shut)
            ) && !keep_owner(k)
        })
    }

    pub(crate) fn prune_settled(
        &mut self,
        disclosures: &std::collections::HashMap<String, crate::disclosure::Disclosure>,
        keep_owner: impl Fn(&str) -> bool,
    ) -> bool {
        let before = self.entries.len();
        self.entries.retain(|k, entry| {
            let active = !matches!(
                disclosures.get(k.as_str()),
                None | Some(crate::disclosure::Disclosure::Shut)
            );
            let keep = active || keep_owner(k);
            if !keep {
                entry.snap_shut();
            }
            keep
        });
        if self.entries.is_empty() {
            if self.entries.capacity() > 0 {
                self.entries.shrink_to_fit();
            }
        } else if self.entries.capacity() > self.entries.len().max(16).saturating_mul(2) {
            let len = self.entries.len();
            self.entries.shrink_to(len);
        }
        self.entries.len() != before
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        let table = self
            .entries
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<FoldMask>() + 1);
        self.entries
            .keys()
            .fold(table, |acc, k| acc.saturating_add(k.capacity()))
    }

    pub(crate) fn clear(&mut self) {
        for entry in self.entries.values() {
            entry.snap_shut();
        }
        self.entries.clear();
    }
}

/// Prefix of [`key`], for allocation-free disclosure lookups.
pub const KEY_PREFIX: &str = "user-expanded:";

/// The `expanded` key of an opened prompt, Desktop's disclosure key.
pub fn key(id: &str) -> String {
    [KEY_PREFIX, id].concat()
}

/// The width a prompt's words wrap at in a timeline viewport `viewport` points wide: the row is
/// the content column inside the timeline's 24 pt sides, the bubble `min(82%, 64ch)` of it
/// with 12 pt sides. `quotes`: the bubble holds quote cards and is 342 wide.
pub fn text_width(viewport: f32, quotes: bool) -> f32 {
    if quotes {
        return 342.0 - 24.0;
    }
    (row_width(viewport) * 0.82).min(crate::style::bubble_max()) - 24.0
}

pub(crate) fn row_width(viewport: f32) -> f32 {
    let vp = if viewport.is_finite() { viewport } else { default_viewport() };
    (vp - crate::style::sides()).clamp(0.0, crate::style::content_w().max(0.0))
}

/// The size of prompt `text` wrapped at `width`, laid out as the bubble draws it: a long word
/// with no spaces (a link) breaks inside itself.
pub fn measure(text: &str, width: f32) -> (f32, f32) {
    measure_bubble(text, width, true)
}

fn measure_bubble(text: &str, width: f32, dark: bool) -> (f32, f32) {
    rune::text::measure_with(text, &[], crate::style::bubble_font(dark), Some(width.max(1.0)), rune::text::RichLayoutOptions::new().wrap_anywhere())
}

/// Submission runs outside view construction. Readable mode uses different
/// weights in light and dark, so only fly text that fits in either palette.
pub(crate) fn one_line_bubble(text: &str, width: f32) -> Option<f32> {
    let measure = |dark| {
        let (w, h) = measure_bubble(text, width, dark);
        (w <= width && h <= crate::style::bubble_font(dark).line_px() + 0.5).then_some(w)
    };
    let w = measure(true)?;
    let widest = if opencode_ui::readability::active() { w.max(measure(false)?) } else { w };
    Some(widest + 24.0)
}

/// Single-pass plain-text fold check returning `(line_count, capped_height)` without shaping
/// huge pastes (`hard > OVER` or visible ASCII exceeding the `OVER`-line bound).
fn plain_fold_check(text: &str, width: f32, max_h: f32) -> (usize, f32) {
    let lh = crate::style::bubble_font(true).line_px().max(1.0);
    let trimmed = text.trim_end();
    // At 14 pt a line holds 30 characters or more in any bubble; shorter text can't pass 12.
    if trimmed.len() <= 30 * OVER {
        let hard = trimmed.split('\n').count();
        return (hard, (hard as f32 * lh).min(max_h));
    }
    if trimmed.len() > crate::user_markdown::MAX_USER_MARKDOWN_BYTES {
        return (OVER + 1, max_h);
    }
    let avail = width.max(1.0);
    let max_hard = ((max_h / lh).ceil() as usize).max(OVER + 1);
    let finite_w = width.is_finite();
    let per_line_min = if finite_w { (avail / 2.5).ceil() as usize } else { usize::MAX };
    let max_ascii_over = per_line_min.saturating_mul(OVER);
    let max_ascii_cap = per_line_min.saturating_mul(max_hard);
    // At 14 pt proportional sans every visible non-space ASCII glyph (including narrow `i`/`l`/`.`)
    // is wider than 2.5 pt, so a huge single-line paste (e.g. minified JSON) cannot fit in `OVER`
    // lines. Count newlines and visible non-space ASCII bytes in one early-exit pass over
    // `trim_end()` so multi-MB pastes stop immediately; bail out to normal shaping on non-ASCII.
    let (mut hard, mut visible, mut ascii) = (1usize, 0usize, finite_w);
    for &b in trimmed.as_bytes() {
        if b == b'\n' {
            hard += 1;
            if hard >= max_hard {
                return (hard, max_h);
            }
        } else if ascii {
            if b >= 0x80 {
                ascii = false;
            } else if b > 0x20 && b != 0x7f {
                visible += 1;
                if visible > max_ascii_cap {
                    return (hard.max(OVER + 1), max_h);
                }
            }
        }
    }
    if hard > OVER {
        let cols = (avail / 7.5).max(1.0) as usize;
        let mut est = 0usize;
        for line in trimmed.split('\n') {
            est = est.saturating_add(line.len().div_ceil(cols).max(1));
            if est >= max_hard {
                return (hard, max_h);
            }
        }
        return (hard, (est as f32 * lh).min(max_h));
    }
    if ascii && visible > max_ascii_over {
        let cols = (avail / 7.5).max(1.0) as usize;
        let est_h = (visible.div_ceil(cols).max(OVER + 1) as f32 * lh).min(max_h);
        return (OVER + 1, est_h);
    }
    let (_, h) = measure(text, width);
    let wrapped = hard.max((h / lh).round() as usize);
    (wrapped, h.max(hard as f32 * lh).min(max_h))
}

/// Plain-text line count at `width`, ignoring `User message Markdown` (for callers that already
/// checked their own Markdown-enabled flag).
pub fn plain_lines(text: &str, width: f32) -> usize {
    let lh = crate::style::bubble_font(true).line_px().max(1.0);
    plain_fold_check(text, width, (OVER as f32 + 2.0) * lh).0
}

fn lines_with_scan_impl(
    text: &str,
    width: f32,
    wrap_code: bool,
    scan: crate::user_markdown::UserMarkdownScan,
) -> usize {
    if scan.is_active() {
        let lh = crate::style::bubble_font(true).line_px().max(1.0);
        let h = crate::user_markdown::visual_height_capped(text, width, wrap_code, (OVER as f32 + 2.0) * lh);
        return (h / lh).round() as usize;
    }
    plain_lines(text, width)
}

/// How many lines `text` lays out to at `width`: visual Markdown lines when `User message Markdown`
/// renders `text`, otherwise its hard line breaks at least and its wrapped height when long.
pub fn lines(text: &str, width: f32) -> usize {
    lines_with_scan(text, width, false, crate::user_markdown::scan_str(text))
}

/// `surface` fading in top to bottom on a smoothstep (`linear_gradient(PI, …)`).
fn smooth_down(surface: Color) -> [(f32, Color); 9] {
    std::array::from_fn(|i| {
        let t = i as f32 / 8.0;
        (t, surface.alpha(t * t * (3.0 - 2.0 * t)))
    })
}

/// Bottom-anchored 40 pt smoothstep fade scrim tied to `mask` (`0.0` expanded, `1.0` collapsed)
/// riding the presented clip bottom on the disclosure fold spring
/// (`instant` under Reduce Motion or `Instant` disclosures).
fn fade_scrim<S: TimelineHost>(
    s: &S,
    mask: &rune::Live<f32>,
    surface: Color,
) -> El {
    let scrim = el()
        .key("fold-fade")
        .inert()
        .a11y_hidden()
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .h(FADE)
        .origin(0.5, 1.0)
        .linear_gradient(std::f32::consts::PI, smooth_down(surface));
    if crate::disclosure::springing(s) {
        let spring = crate::disclosure::fold(s.knobs());
        // Shrink the ramp, not its coverage at the cut. A partly transparent
        // end stop leaves half a line visible against the moving button.
        scrim.live_h_frac(mask.smooth(spring))
    } else {
        scrim.live_h_frac(mask)
    }
}

/// Shared with the floating controls. Opposite translations cancel in normal
/// flow. Rune clamps a sticky box *before* its own offset, so only the pinned
/// edge moves, by exactly the room the controls are taking.
#[derive(Clone)]
pub(crate) struct Footer {
    down: rune::Live<[f32; 2]>,
    up: rune::Live<[f32; 2]>,
}

impl Footer {
    pub(crate) fn new() -> Self {
        Self { down: rune::Live::new([0.0; 2]), up: rune::Live::new([0.0; 2]) }
    }

    pub(crate) fn sync(&self, clearance: f32, quiet: bool) {
        for (live, dy) in [(&self.down, clearance), (&self.up, -clearance)] {
            if quiet { live.snap([0.0, dy]); } else { live.set([0.0, dy]); }
        }
    }
}

#[inline(never)]
fn should_fold(shown: &str, viewport: f32, quotes: bool, wrap_code_blocks: &dyn Fn() -> bool) -> bool {
    let wrap_w = text_width(viewport, quotes);
    let lh = crate::style::bubble_font(true).line_px().max(1.0);
    let max_h = (OVER + 1) as f32 * lh;
    let scan = crate::user_markdown::scan_str(shown);
    let (count, _) = if scan.is_active() {
        let wrap_code = scan.has_code_block() && wrap_code_blocks();
        let h = crate::user_markdown::visual_height_capped(shown, wrap_w, wrap_code, max_h);
        ((h / lh).round() as usize, h)
    } else {
        plain_fold_check(shown, wrap_w, max_h)
    };
    count > OVER
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn view_inner(p: &Pal, words: El, scrim: El, toggle_btn: El, open: bool, shutting: bool, footer: Option<Footer>, surface: Color, bottom_pad: f32) -> El {
    // Split the toggle's 2 pt gap across the clip and band. The backing then
    // covers their antialiased seam without painting over the last open line.
    const OVERLAP: f32 = 1.0;
    let folded_h = SHOW as f32 * crate::style::bubble_font(p.dark).line_px() + OVERLAP;
    // A newly sent prompt already travels as one surface. Its row grows from
    // zero behind it; riding that height would pull Read more across line one.
    let edge = |part: El| if open || shutting {
        part.ride_bottom(0.0)
    } else {
        part.frame_motion(rune::Anim::INSTANT)
    };
    let mut clip = col()
        .key("fold")
        .pb(OVERLAP)
        .child(words)
        .child(edge(scrim));
    if open || shutting {
        // Clip the words at the same edge the toggle rides, including when
        // layout has already switched back to eight lines during collapse.
        clip = clip.stretch_bottom().clip_y();
    }
    if shutting {
        clip = clip.h(folded_h);
    } else if !open {
        clip = clip.max_h(folded_h).clip_soft(0.0);
    }
    // Keep the toggle band on the same moving edge as `fade_scrim` with a full-width opaque
    // `surface` backing through the bubble's bottom padding (`message/message-content.tsx`).
    let mut band = edge(col().key("fold-band"))
        .w_full()
        .pt(2.0 - OVERLAP)
        .pb(bottom_pad)
        .wheel_passes_below()
        .child(backing(surface).key("fold-backing").pin(Some(0.0), Some(-OVERLAP), Some(0.0), Some(0.0)))
        .child(toggle_btn);
    let mut body = col();
    if let Some(footer) = footer {
        let slide = rune::Spring::new(0.12, 0.0);
        body = body.live_offset(footer.down.smooth(slide));
        clip = clip.live_offset(footer.up.smooth(slide));
        band = band.live_offset(footer.up.smooth(slide));
        // One sticky transform: the skirt starts at the band's bottom even on the very
        // first point of travel. Only the veil fades; the mask must stay opaque.
        let cover = crate::jump::prompt_cover();
        let skirt = backing(surface)
            .key("fold-skirt")
            .pin(Some(0.0), None, Some(0.0), Some(-cover))
            .h(cover)
            .stuck_reveal(0.001);
        // The shrinking fold fade travels past the backing as soon as the band pins.
        // Cover just the cut on that first point; let the wider veil ease in as before.
        // Measure from the hit target; its bottom padding can sit in the fade.
        band = band.sticky_bottom(-bottom_pad)
            .child(veil(surface, VEIL, 0.0).key("fold-veil").stuck_reveal(SETTLE))
            .child(veil(surface, 6.0, OVERLAP).key("fold-edge").stuck_reveal(1.0))
            .child(skirt);
    }
    // Clip exactly at the toggle's natural bottom, before any separate quote cards.
    // While shutting, the growth row clips at its presented height (the layout box
    // is already eight lines tall and would cut off the riding band).
    let body = col().child(body.child(clip).child(band));
    if shutting { body } else { body.clip_y() }
}

/// A prompt's words and whether they have a toggle (past [`OVER`] lines).
/// `quotes`: the bubble holds quote cards. `surface`: the bubble's composited opaque background.
#[allow(clippy::too_many_arguments)]
pub fn view<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, shown: &str, words: El, fold: Fold, quotes: bool, surface: Color, bottom_pad: f32) -> (El, bool) {
    view_or_force(s, p, session, id, shown, words, fold, quotes, surface, bottom_pad, false)
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn view_or_force<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, shown: &str, words: El, fold: Fold, quotes: bool, surface: Color, bottom_pad: f32, force_overflow: bool) -> (El, bool) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { view_impl(s, p, session, id, shown, words, fold, quotes, surface, bottom_pad, force_overflow) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::view(s, p, session, id, shown, words, fold, quotes, surface, bottom_pad, force_overflow) }
}
#[allow(clippy::too_many_arguments)]
fn view_impl<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, shown: &str, words: El, fold: Fold, quotes: bool, surface: Color, bottom_pad: f32, force_overflow: bool) -> (El, bool) {
    if !s.fold_user_messages() || (!force_overflow && !should_fold(shown, fold.viewport, quotes, &|| s.wrap_code_blocks())) {
        return (words, false);
    }
    let fold_key = key(id);
    let open = s.expanded().contains(&fold_key);
    let shutting = !open && crate::disclosure::is_shutting(s, &fold_key);
    let mask = s.expanded().fold_mask(&fold_key, !open);
    let scrim = fade_scrim(s, &mask, surface);
    let toggle_btn = toggle::<S>(p, session, id, open);
    let footer = (open || shutting).then(|| crate::jump::footer(s, session));
    (view_inner(p, words, scrim, toggle_btn, open, shutting, footer, surface, bottom_pad), true)
}

/// A hit target behind the toggle, above covered links and inline quote buttons.
/// A plain fill (or `hit` alone) passes primary presses through in Rune.
fn backing(surface: Color) -> El {
    el()
        .fill(surface)
        .on_press(rune::TxHandler::any(|tx| tx.live_only()))
        .focusable(false)
        .a11y_hidden()
        .wheel_passes_below()
}

/// A soft edge over a pinned Show less, so words slide under it rather than cut off at it. Shows
/// only while the band holds, gone again before it lands on the bubble's bottom.
fn veil(surface: Color, height: f32, above: f32) -> El {
    el()
        .inert()
        .a11y_hidden()
        .pin(Some(0.0), Some(-height - above), Some(0.0), None)
        .h(height)
        .linear_gradient(std::f32::consts::PI, smooth_down(surface))
}

fn toggle<S: TimelineHost>(p: &Pal, session: &str, id: &str, open: bool) -> El {
    let session = session.to_owned();
    let id = id.to_owned();
    let more = opencode_i18n::t!("ui.message.readMore");
    let less = opencode_i18n::t!("ui.message.showLess");
    let label = if open { less } else { more };
    // Keep the instant flip from packages/session-ui/src/components/message-part.css,
    // but reserve both translations' advances so the chevron rotates in place.
    let width = |s: &str| rune::text::measure(s, &[], UI_MED, None).0;
    let label_w = width(more).max(width(less));
    row()
        .key("fold-toggle")
        .role("button")
        .label(label)
        .expanded(open)
        .self_start()
        .h(24.0)
        .gap(2.0)
        .center_y()
        .radius(4.0)
        .cursor(rune::Cursor::Pointer)
        .wheel_passes_below()
        .focus_default(p)
        .hover_group_focus()
        // The label and the chevron flip in the press's frame.
        .instant_changes()
        .on_press(move |s: &mut S, tx: &mut Tx| press_impl(s, &session, &id, tx))
        .child(text(label).font(UI_MED).min_w(label_w).color(p.muted).group_color(p.text))
        .child(icon(&ic::CHEVRON_DOWN, 16.0).color(p.icon_muted).icon_rotation(if open { std::f32::consts::PI } else { 0.0 }).motion(rune::Spring::NONE))
}

/// Choose the anchor from the last drawn frame. Reading both rectangles
/// here keeps scrolling from rebuilding an otherwise unchanged prompt.
#[inline]
pub fn press<S: TimelineHost>(s: &mut S, session: &str, id: &str, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { press_impl(s, session, id, tx); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::press(s, session, id, tx); }
}
fn press_impl<S: TimelineHost>(s: &mut S, session: &str, id: &str, tx: &mut Tx) {
    let past = s.expanded().contains(&key(id)) && viewport::row_past_top(&s.ends().recall, session, id);
    flip_impl(s, id, past, tx);
}

/// Opens or closes prompt `id`'s fold on the fold's spring (`Timeline disclosures`); what holds
/// still is its top, or, closing one whose top is above the timeline, the toggle where it's drawn
/// (pinned over the composer or not), so the folded prompt lands just above it. The timeline's
/// follow state goes through `disclosure::anchor` (and `disclosure::anchor_grow` when opening at
/// the pinned end so the prompt's first line stays put).
pub fn flip<S: TimelineHost>(s: &mut S, id: &str, past: bool, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { flip_impl(s, id, past, tx); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split_bridge::flip(s, id, past, tx); }
}
fn flip_impl<S: TimelineHost>(s: &mut S, id: &str, past: bool, tx: &mut Tx) {
    let k = key(id);
    let row = format!("u-{id}");
    // Rune matches a contiguous keyed suffix, skipping only unkeyed layout boxes.
    let header = if s.expanded().contains(&k) && past { format!("{row}/bubble/fold-band/fold-toggle") } else { row.clone() };
    let opening = crate::disclosure::press_fold(s, tx, &k, &row, &header, 0.0);
    if opening {
        // Opening at the timeline's end holds the prompt's top too: its start stays where the
        // reader pressed while its words grow below it.
        crate::disclosure::anchor_grow(s, tx, true, &row, &header);
    } else if crate::disclosure::is_shutting(s, &k) {
        // The sticky veil can unpin in one frame. Pass its coverage to the
        // moving fade even on a reversal, before the last line can flash.
        let height = std::rc::Rc::new(std::cell::Cell::new(0.0));
        let previous = height.clone();
        tx.read_presented(format!("{row}/bubble/fold/fold-fade"), move |_: &mut S, drawn, tx| {
            if let Some((rect, _)) = drawn { previous.set(rect[3]); }
            tx.live_only();
        });
        let veil = format!("{row}/bubble/fold-band/fold-veil");
        tx.read_presented(veil, move |s: &mut S, drawn, tx| {
            tx.live_only();
            let Some((_, opacity)) = drawn else { return };
            // A partial pin must never shorten a fade still opening.
            if opacity * FADE <= height.get() || !crate::disclosure::is_shutting(s, &k) { return; }
            let mask = s.expanded().fold_mask(&k, true);
            mask.snap(opacity);
            if opacity < 1.0 {
                // Start at the partial pin, then let the usual spring finish.
                tx.read_presented(row, move |s: &mut S, _, tx| {
                    tx.live_only();
                    if crate::disclosure::is_shutting(s, &k) { mask.set(1.0); }
                });
            }
        });
    }
}
