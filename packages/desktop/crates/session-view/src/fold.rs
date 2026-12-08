//! Folding long prompts, as Desktop's "Fold long messages" (`UserMessageFold`): a prompt past
//! 12 lines shows its first 8, its last lines fading out into a Read more / Show less toggle.
//! The text is laid out whole and clipped, so copy and select-all still get all of it.
//!
//! Opening grows the row down on the fold's spring (`Timeline disclosures`), with its top held
//! where it is, so a timeline pinned to its end doesn't scroll the prompt's start away. Closing a
//! prompt whose top is scrolled above the timeline holds the toggle where it was pressed instead.

use rune::{El, Tx, col, icon, row, text};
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
const FADE: f32 = 40.0;

thread_local! {
    static VIEWPORT_W: std::cell::Cell<f32> = const { std::cell::Cell::new(CONTENT_W + 48.0) };
}

/// Last measured timeline viewport width (in zoomed shell points).
pub fn viewport_width() -> f32 {
    VIEWPORT_W.get()
}

/// Where a prompt's bubble is laid out, for folding it: the timeline viewport's width, and
/// whether the row's top is scrolled above it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fold {
    pub viewport: f32,
    pub past: bool,
}

/// Default timeline viewport width before narrow-pane folding measurement.
pub fn default_viewport() -> f32 {
    crate::style::content_w() + crate::style::sides()
}

/// Whether `text` can change fold state with viewport width (`lines` skips measuring when
/// `text.len() <= 30 * OVER` or `hard > OVER`).
pub fn needs_viewport(text: &str) -> bool {
    text.len() > 30 * OVER && text.trim_end().split('\n').count() <= OVER
}

fn clamped_viewport_bits(r: [f32; 4]) -> u32 {
    r[2].clamp(0.0, default_viewport()).to_bits()
}

/// Reads `f` from the held `"timeline"` growth stack (`.hold_landing_width()`) so opening or
/// closing a side panel resolves the landing wrap width on Frame 0 instead of an outer pane frame;
/// falls back to `timeline_frame` or `scroll-{session}` before `"timeline"` first lays out.
fn read_timeline_width<S: TimelineHost, T: PartialEq + 'static>(
    s: &S,
    session: &str,
    f: impl Fn([f32; 4]) -> T + Copy + 'static,
) -> Option<T> {
    rune::memo::layout_with("timeline", f).or_else(|| match s.timeline_frame() {
        Some(frame) => rune::memo::layout_with(frame, f),
        None => rune::memo::layout_with(&format!("scroll-{session}"), f),
    })
}

/// Timeline viewport width for prompt folding (clamped to the content column so wide window
/// resizes don't invalidate row memos). Reads the persistent held `"timeline"` stack so tab
/// switches and side-panel springs use the landing width without per-session cache misses.
pub fn viewport<S: TimelineHost>(s: &S, session: &str) -> f32 {
    let v = s
        .fold_user_messages()
        .then(|| read_timeline_width(s, session, clamped_viewport_bits))
        .flatten()
        .map_or_else(default_viewport, f32::from_bits);
    VIEWPORT_W.set(v);
    v
}

const FOLD_THRESHOLD_KEPT: usize = 256;
type FoldThresholdKey = (u64, usize, [u32; 3], u16, u64);

thread_local! {
    static FOLD_THRESHOLDS: std::cell::RefCell<crate::timeline::lru::SessionLru<FoldThresholdKey, Option<(f32, f32)>, FOLD_THRESHOLD_KEPT>> =
        std::cell::RefCell::new(crate::timeline::lru::SessionLru::new());
}

/// Cached `(fold_vp, fit_vp)` bracket where `text` crosses [`OVER`] lines inside `[48.0, def]`,
/// or `None` when `text` has the same fold state across the entire range.
fn fold_bracket(text: &str, def: f32) -> Option<(f32, f32)> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    let geom = [
        crate::style::content_w().to_bits(),
        crate::style::sides().to_bits(),
        crate::style::bubble_max().to_bits(),
    ];
    let key = (h.finish(), text.len(), geom, opencode_ui::readability::stamp(), rune::text::font_epoch());
    FOLD_THRESHOLDS.with_borrow_mut(|cache| {
        *cache.get_or_insert_with(key, || {
            if lines(text, text_width(def, false)) > OVER {
                return None;
            }
            let mut lo = 48.0f32.min(def);
            if lines(text, text_width(lo, false)) <= OVER {
                return None;
            }
            let mut hi = def;
            for _ in 0..10 {
                if hi - lo <= 1.0 {
                    break;
                }
                let mid = 0.5 * (lo + hi);
                if lines(text, text_width(mid, false)) > OVER {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            Some((lo, hi))
        }).0
    })
}

/// Like [`viewport`] for plain user prompts without inline quotes: resolves a representative
/// viewport via a boolean `layout_with` comparison against the cached fold-crossing width so
/// long prompts rebuild only on the single pixel where they fold or unfold.
pub fn viewport_for<S: TimelineHost>(s: &S, session: &str, text: &str) -> f32 {
    let def = default_viewport();
    if !s.fold_user_messages() {
        return def;
    }
    let Some((lo, hi)) = fold_bracket(text, def) else {
        return def;
    };
    let pred = move |r: [f32; 4]| r[2].clamp(0.0, def) < hi;
    let folded = read_timeline_width(s, session, pred);
    if folded == Some(true) { lo } else { def }
}

/// Whether an opened prompt's top is scrolled above the timeline viewport (`scroll-{session}`).
/// Evaluated lazily at row build time only for mounted expanded prompts so session projections stay
/// cacheable regardless of `user-expanded:` disclosures.
pub fn is_past(session: &str, id: &str) -> bool {
    let Some(top) = rune::memo::window_layout_with(&format!("scroll-{session}"), |r| r[1]) else {
        return false;
    };
    rune::memo::window_layout_with(&format!("u-{id}"), move |r| r[1] < top - 0.5).unwrap_or(false)
}

/// Where prompts lay out, for folding them (`fold.rs`): the timeline's width (clamped to the
/// content column so wide window resizes don't invalidate row memos), and for an opened prompt
/// whether its top is scrolled above the timeline.
pub fn place<'a, S: TimelineHost>(s: &'a S, session: &'a str) -> impl Fn(&str) -> Fold + 'a {
    let fold_user = s.fold_user_messages();
    let vp = viewport(s, session);
    move |id| {
        let past = fold_user && s.expanded().contains(&key(id)) && is_past(session, id);
        Fold { viewport: vp, past }
    }
}

/// Prefix of [`key`], for allocation-free disclosure lookups.
pub const KEY_PREFIX: &str = "user-expanded:";

/// The `expanded` key of an opened prompt, Desktop's disclosure key.
pub fn key(id: &str) -> String {
    format!("{KEY_PREFIX}{id}")
}

/// The width a prompt's words wrap at in a timeline viewport `viewport` points wide: the row is
/// the content column inside the timeline's 24 pt sides, the bubble `min(82%, 64ch)` of it
/// with 12 pt sides. `quotes`: the bubble holds quote cards and is 342 wide.
pub fn text_width(viewport: f32, quotes: bool) -> f32 {
    if quotes {
        return 342.0 - 24.0;
    }
    let vp = if viewport.is_finite() { viewport } else { default_viewport() };
    let max_w = crate::style::content_w().max(0.0);
    let row = (vp - crate::style::sides()).clamp(0.0, max_w);
    (row * 0.82).min(crate::style::bubble_max()) - 24.0
}

/// The size of prompt `text` wrapped at `width`, laid out as the bubble draws it: a long word
/// with no spaces (a link) breaks inside itself.
pub fn measure(text: &str, width: f32) -> (f32, f32) {
    rune::text::measure_with(text, &[], crate::style::bubble_font(true), Some(width.max(1.0)), rune::text::RichLayoutOptions::new().wrap_anywhere())
}

/// How many lines `text` lays out to at `width`: its hard line breaks at least, and its wrapped
/// height when it could be long.
pub fn lines(text: &str, width: f32) -> usize {
    let hard = text.trim_end().split('\n').count();
    // At 14 pt a line holds 30 characters or more in any bubble; shorter text can't pass 12.
    if hard > OVER || text.len() <= 30 * OVER {
        return hard;
    }
    // At 14 pt proportional sans every visible non-space ASCII glyph (including narrow `i`/`l`/`.`)
    // is wider than 2.5 pt, so a huge single-line paste (e.g. minified JSON) cannot fit in `OVER`
    // lines. Count visible non-space ASCII bytes in one early-exit pass over `trim_end()` so
    // hanging spaces never cause false folds and multi-MB pastes stop as soon as they pass the
    // bound; bail out to normal shaping on any non-ASCII byte.
    let trimmed = text.trim_end();
    if width.is_finite() {
        let max_ascii = ((width.max(1.0) / 2.5).ceil() as usize).saturating_mul(OVER);
        if trimmed.len() > max_ascii {
            let mut visible = 0usize;
            for &b in trimmed.as_bytes() {
                if b >= 0x80 {
                    break;
                }
                if b > 0x20 && b != 0x7f {
                    visible += 1;
                    if visible > max_ascii {
                        return OVER + 1;
                    }
                }
            }
        }
    }
    let (_, h) = measure(text, width);
    hard.max((h / crate::style::bubble_font(true).line_px()).round() as usize)
}

/// A prompt's words, folded with the toggle under them when they run past [`OVER`] lines.
/// `quotes`: the bubble holds quote cards.
pub fn view<S: TimelineHost>(s: &S, p: &Pal, id: &str, shown: &str, words: El, fold: Fold, quotes: bool) -> Vec<El> {
    if !s.fold_user_messages() || lines(shown, text_width(fold.viewport, quotes)) <= OVER {
        return vec![words];
    }
    let fold_key = key(id);
    let open = s.expanded().contains(&fold_key);
    // Shutting, the text takes the eight lines' height on the press frame and nothing else: every
    // line stays painted, unfaded, under the row's clip (`timeline::wrap` clips the row while
    // `is_shutting` holds), so the row's fold spring folds lines 9..N away smoothly instead of
    // this container cutting them at once. Settled shut, the container clips and fades them.
    let closing = !open && crate::disclosure::is_shutting(s, &fold_key);
    let mut clip = col().key("fold").child(words);
    if closing {
        clip = clip.max_h(SHOW as f32 * crate::style::bubble_font(true).line_px()).clip_soft(0.0);
    } else if !open {
        clip = clip.max_h(SHOW as f32 * crate::style::bubble_font(true).line_px()).clip_fade(0.0, 0.0, 0.0, FADE);
    }
    vec![clip, toggle::<S>(p, id, open, fold.past)]
}

fn toggle<S: TimelineHost>(p: &Pal, id: &str, open: bool, past: bool) -> El {
    let (id, label) = (id.to_owned(), if open { opencode_i18n::t!("ui.message.showLess") } else { opencode_i18n::t!("ui.message.readMore") });
    row()
        .key("fold-toggle")
        .role("button")
        .label(label)
        .expanded(open)
        .self_start()
        .h(24.0)
        .mt(2.0)
        .gap(2.0)
        .center_y()
        .radius(4.0)
        .cursor(rune::Cursor::Pointer)
        .focus_default(p)
        .hover_group_focus()
        .hover_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
        // The label and the chevron flip in the press's frame.
        .instant_changes()
        .on_press_tx(move |s: &mut S, tx: &mut Tx| flip(s, &id, past, tx))
        .child(text(label).font(UI_MED).color(p.muted).group_color(p.text))
        .child(icon(&ic::CHEVRON_DOWN, 16.0).color(p.icon_muted).icon_rotation(if open { std::f32::consts::PI } else { 0.0 }).motion(rune::Spring::NONE))
}

/// Opens or closes prompt `id`'s fold on the fold's spring (`Timeline disclosures`); what holds
/// still is its top, or, closing one whose top is above the timeline, the toggle. The timeline's
/// follow state goes through `disclosure::anchor` (and `disclosure::anchor_grow` when opening at
/// the pinned end so the prompt's first line stays put).
pub fn flip<S: TimelineHost>(s: &mut S, id: &str, past: bool, tx: &mut Tx) {
    let k = key(id);
    let row = format!("u-{id}");
    let header = if s.expanded().contains(&k) && past { format!("{row}/fold-toggle") } else { row.clone() };
    let opening = crate::disclosure::press_fold(s, tx, &k, &row, &header, 0.0);
    if opening {
        // Opening at the timeline's end holds the prompt's top too: its start stays where the
        // reader pressed while its words grow below it.
        crate::disclosure::anchor_grow(s, tx, true, &row, &header);
    }
}
