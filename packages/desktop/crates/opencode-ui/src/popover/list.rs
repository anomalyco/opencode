//! Scrollable option lists for popovers and model dialogs: group headers (optionally sticky with
//! fade/reveal chrome), sliding highlight tracking, and quantized viewport windowing.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{Color, El, ScrollPos, Transition, col, el, row, text};
use rune_kit::ScrollBar as _;
use rune_knobs::Knobs;

use super::{HEADER, HEADER_H, Look, SLOT, slide};
use crate::palette::Pal;
use crate::virtual_key::format_index_key;

/// Quantized visible Y span (`[start, end)`, in content-local points) inside a scroll viewport,
/// read via `rune::memo::window_layout_with` so scrolling inside a band triggers zero view
/// rebuilds while crossing a band boundary wakes the view on the next frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewportWindow {
    pub start: f32,
    pub end: f32,
}

impl ViewportWindow {
    /// Quantization step in points (~5 rows); crossing a step boundary shifts the mounted band.
    pub const BAND_STEP: f32 = 160.0;
    /// Pre-mounted buffer past each edge of the active band, strictly larger than [`Self::BAND_STEP`]
    /// so scrolling never exposes an unmounted spacer before the next frame's band shift.
    pub const OVERSCAN: f32 = 256.0;
    /// Half-band quantization step for independent viewport/content top reads, keeping worst-case
    /// combined skew (`<= TOP_STEP = BAND_STEP / 2`, 80 pt) well inside [`Self::OVERSCAN`] (256 pt).
    const TOP_STEP: f32 = Self::BAND_STEP * 0.5;

    /// Zero-sized function item so `rune::memo::window_layout_with` stores a static (non-allocating)
    /// comparator instead of a heap-allocated `Rc` closure.
    fn quantize_top(rect: [f32; 4]) -> i32 {
        // Exact in f32; `±2^23 * 80 pt` covers `±671M pt` without `i32` overflow on subtraction.
        const MAX_BUCKET: f32 = 8_388_608.0;
        let y = rect[1];
        if !y.is_finite() {
            return 0;
        }
        (y / Self::TOP_STEP).round().clamp(-MAX_BUCKET, MAX_BUCKET) as i32
    }

    /// Computes the mounted Y span `[start, end)` for scroll viewport `scroll_key` and its direct
    /// content column `content_key`, covering up to `max_vp_h` points of viewport height.
    pub fn read(scroll_key: &str, content_key: &str, max_vp_h: f32) -> Self {
        // Register both reads unconditionally so first open populates both keys in one settle pass
        // instead of cascading `scroll_key` -> `content_key` across an extra pass.
        let vp_top = rune::memo::window_layout_with(scroll_key, Self::quantize_top);
        let content_top = rune::memo::window_layout_with(content_key, Self::quantize_top);
        let band = match (vp_top, content_top) {
            (Some(vp), Some(content)) => {
                let scroll_y = (vp.saturating_sub(content).max(0) as f32) * Self::TOP_STEP;
                (scroll_y / Self::BAND_STEP).floor() as i32
            }
            _ => 0,
        };
        let band_start = (band.max(0) as f32) * Self::BAND_STEP;
        let start = (band_start - Self::OVERSCAN).max(0.0);
        let end = band_start + Self::BAND_STEP + max_vp_h.max(0.0) + Self::OVERSCAN;
        Self { start, end }
    }

    /// Calls [`Self::read`] and clamps with [`Self::clamped`] only when `total_h > max_vp_h`.
    /// Returns `None` without registering layout reads when the list fits (or either bound is
    /// `NaN`), so callers can mount every row with no gap spacers and skip scroll-offset opt-outs.
    pub fn read_if_overflow(scroll_key: &str, content_key: &str, total_h: f32, max_vp_h: f32) -> Option<Self> {
        (total_h > max_vp_h).then(|| Self::read(scroll_key, content_key, max_vp_h).clamped(total_h, max_vp_h))
    }

    /// Clamps a stale scrolled window back into range when a filter shrinks `total_h` before the
    /// scroll reset commits, preventing a single-frame blank gap.
    pub fn clamped(self, total_h: f32, max_vp_h: f32) -> Self {
        let max_scroll = (total_h - max_vp_h).max(0.0);
        if self.start > max_scroll {
            let start = (max_scroll - Self::OVERSCAN).max(0.0);
            let end = max_scroll + Self::BAND_STEP + max_vp_h.max(0.0) + Self::OVERSCAN;
            return Self { start, end };
        }
        self
    }

    /// Whether a vertical span `[top, top + height]` intersects this mounted window.
    #[inline]
    pub fn contains(self, top: f32, height: f32) -> bool {
        top < self.end && top + height > self.start
    }
}

/// Accumulated run of consecutive skipped option rows collapsed into one exact-height spacer.
#[derive(Clone, Copy, Debug)]
struct SkippedRun {
    first_index: usize,
    count: usize,
    total_row_h: f32,
}

/// What [`List::stuck_headers`] paints with.
struct Stuck {
    fill: Color,
    lit: Color,
    bar: rune_kit::ScrollBarStyle,
}

/// The rows, with group headers between them, in a scroll that shrinks to the room the popover
/// has. It counts its own height as rows go in.
pub struct List {
    look: Look,
    key: String,
    role: Option<&'static str>,
    label: Option<String>,
    rows: Vec<El>,
    /// Total logical child count (mounted rows + skipped rows) for gap and spacer indexing.
    logical_count: usize,
    h: f32,
    /// Where the lit row starts, for the sliding highlight.
    lit: Option<f32>,
    under: Option<El>,
    /// The model dialog's list ([`List::stuck_headers`]).
    stuck: Option<Stuck>,
    /// Above the first row or header: the look's inset, or none under the model dialog's
    /// search, whose first header starts right under the hairline.
    top: f32,
    scroll_watch: Option<Rc<dyn Fn(ScrollPos)>>,
    /// Active viewport window for lazy option rows ([`List::windowed`]).
    window: Option<ViewportWindow>,
    /// Consecutive offscreen option rows awaiting a single collapsed spacer.
    skipped: Option<SkippedRun>,
}

impl List {
    pub fn new(key: &str, look: Look) -> List {
        List {
            look,
            key: key.to_owned(),
            role: None,
            label: None,
            rows: Vec::new(),
            logical_count: 0,
            h: 2.0 * look.inset,
            lit: None,
            under: None,
            stuck: None,
            top: look.inset,
            scroll_watch: None,
            window: None,
            skipped: None,
        }
    }

    /// Sets an explicit ARIA role on the list container (for example `"listbox"` when rows carry
    /// `role("option")`; menu lists keep their enclosing `role("menu")` without one).
    pub fn role(mut self, role: &'static str) -> Self {
        self.role = Some(role);
        self
    }

    /// Sets an accessible name on the list container (for example when paired with
    /// [`Self::role`]`("listbox")`, which does not inherit its combobox's or dialog's label).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Enables viewport windowing for options added with [`Self::option_lazy`]: offscreen
    /// unpinned option rows collapse into exact-height spacers while headers and pinned/lit rows
    /// stay mounted.
    pub fn windowed(mut self, window: ViewportWindow) -> Self {
        self.window = Some(window);
        self
    }

    /// Observes scroll-offset changes on the list's scroll viewport.
    pub fn on_scroll_offset(&mut self, f: impl Fn(ScrollPos) + 'static) {
        self.scroll_watch = Some(Rc::new(f));
    }

    /// Content-local Y coordinate where the next pushed child will land.
    #[inline]
    fn next_top(&self) -> f32 {
        if self.logical_count == 0 {
            self.top
        } else {
            self.h - self.look.inset + self.look.row_gap
        }
    }

    fn flush_skipped(&mut self) {
        let Some(run) = self.skipped.take() else { return };
        let internal_gaps = run.count.saturating_sub(1) as f32 * self.look.row_gap;
        let spacer_h = run.total_row_h + internal_gaps;
        let mut key_buf = [0u8; 32];
        let key = format_index_key(b"gap-", run.first_index, &mut key_buf);
        self.rows.push(el().key(key).w_full().h(spacer_h).transition(Transition::none()));
    }

    fn push(&mut self, e: El, h: f32) {
        self.flush_skipped();
        self.h += h + if self.logical_count == 0 { 0.0 } else { self.look.row_gap };
        self.logical_count += 1;
        self.rows.push(e);
    }

    fn skip_row(&mut self, h: f32) {
        let idx = self.logical_count;
        self.h += h + if idx == 0 { 0.0 } else { self.look.row_gap };
        self.logical_count += 1;
        match &mut self.skipped {
            Some(run) => {
                run.count += 1;
                run.total_row_h += h;
            }
            None => {
                self.skipped = Some(SkippedRun { first_index: idx, count: 1, total_row_h: h });
            }
        }
    }

    /// A group's title, the look's `head` below the search row's hairline, or that plus the row
    /// gap below the group above. Plain headers stay mounted (preserving sticky push/fade behavior)
    /// and memoize by palette, label, and metrics so hover/arrow navigation skips rebuilding them.
    #[inline]
    pub fn header(&mut self, p: &Pal, key: impl Into<String>, label: &str) {
        self.header_inner(p, key.into(), label);
    }

    #[inline(never)]
    fn header_inner(&mut self, p: &Pal, key: String, label: &str) {
        let top = if self.logical_count == 0 { (self.look.head - self.top).max(0.0) } else { self.look.head };
        let mut h = DefaultHasher::new();
        (p.theme, p.generation, p.dark, p.forced, p.readable, crate::glass::stamp()).hash(&mut h);
        (self.key.as_str(), key.as_str(), label, top.to_bits(), self.stuck.is_some()).hash(&mut h);
        (
            self.look.inset.to_bits(),
            self.look.pad_l.to_bits(),
            self.look.pad_r.to_bits(),
            self.look.gap.to_bits(),
            self.look.head.to_bits(),
        )
            .hash(&mut h);
        // `rune::memo` assigns its ID as the root element's key, preserving `key` verbatim.
        let e = rune::memo(key, h.finish(), || {
            let content = text(label).font(HEADER).color(p.faint).shrink().truncate();
            self.build_header_el(None, content, HEADER_H, top)
        });
        self.push(e, top + HEADER_H);
    }

    /// A group header with custom content (`content_h` tall below `top`), keeping the same
    /// sticky band, opacity fade, and gradient shade as [`List::header`].
    #[inline]
    pub fn custom_header(&mut self, _p: &Pal, key: impl Into<String>, content: El, content_h: f32) {
        self.custom_header_inner(key.into(), content, content_h);
    }

    #[inline(never)]
    fn custom_header_inner(&mut self, key: String, content: El, content_h: f32) {
        let top = if self.logical_count == 0 { (self.look.head - self.top).max(0.0) } else { self.look.head };
        let e = self.build_header_el(Some(key), content, content_h, top);
        self.push(e, top + content_h);
    }

    fn build_header_el(&self, key: Option<String>, content: El, content_h: f32, top: f32) -> El {
        let base = match key {
            Some(k) => row().key(k),
            None => row(),
        };
        match &self.stuck {
            // Across the list's inset so rows scroll under an opaque band, its words where the
            // model names start (34 in, 6 from the end); the label fades out as the next one
            // comes up, gone just as it would touch it (`select-dialog.css:121-175`,
            // `select-dialog.tsx:785-818`).
            // Until it sticks it fills only behind its label (`background-clip: content-box`), so
            // sliding up over the stuck one its padding never covers that label as it fades.
            Some(stuck) => {
                let inset = self.look.inset;
                let glass = crate::glass::is_active();
                let band_color = if glass { stuck.fill.alpha(0.96) } else { stuck.fill };
                let band = rune::Shadow { inset: true, spread: 1.0e4, color: band_color, ..Default::default() };
                let mut label = row().key("label").grow(1.0).shrink().min_w(0.0).h_full().center_y();
                if !glass {
                    label = label.fill(stuck.fill);
                }
                let header = base.transition(Transition::none()).h(top + content_h).mx(-inset).pl(inset + self.look.pad_l + SLOT + self.look.gap).pr(inset).pt(top).pb(2.0)
                    .stuck_shadow(band).sticky_top(0.0).stuck_fade(top + content_h - 2.0 - self.look.head, 16.0)
                    .child(label.child(content));
                if glass {
                    header
                } else {
                    // `::after`: the home page's 16 pt eased fade under the stuck header, faded in by
                    // how far rows have scrolled beneath it, whole at 16 (`select-dialog.tsx:817`).
                    header.child(el().key("shade").absolute(0.0, top + content_h).w_full().h(16.0)
                        .linear_gradient(std::f32::consts::PI, crate::style::eased_fade(stuck.fill)).stuck_reveal(16.0))
                }
            }
            None => base.transition(Transition::none()).h(top + content_h).w_full().pl(self.look.label_x()).pr(self.look.pad_r).pt(top).pb(2.0).child(content),
        }
    }

    /// The model dialog's list (`select-dialog.css:98-187`): no room above its first header,
    /// every header sticking for the whole list on `bg-base`, the next sliding over it, the rows
    /// fading in a 16 point band under the stuck one by how far they've scrolled beneath it and
    /// over 24 points at the list's bottom, the lit row on the hover overlay in both schemes (`select-dialog.css:221-224`), and
    /// `MenuScroll`'s thumb.
    pub fn stuck_headers(mut self, p: &Pal) -> Self {
        self.h -= self.top;
        self.top = 0.0;
        self.stuck = Some(Stuck { fill: p.bg_base, lit: p.hover, bar: rune_kit::ScrollBarStyle::menu_scroll(p.border_muted, p.q.border_strong) });
        self
    }

    pub fn row(&mut self, e: El) {
        let h = self.look.row_h;
        self.push(e, h);
    }

    /// An option row made with [`super::Opt::slides`]; when `lit`, the highlight goes under it.
    pub fn option(&mut self, e: El, lit: bool) {
        if lit {
            self.lit = Some(self.next_top());
        }
        self.row(e);
    }

    /// Lazily builds an option row only when `lit`, `pin`, or intersecting the active
    /// [`ViewportWindow`]. Offscreen unpinned rows collapse into exact-height spacers while
    /// preserving exact `lit` highlight coordinates and total list height.
    #[inline]
    pub fn option_lazy(&mut self, lit: bool, pin: bool, build: impl FnOnce() -> El) {
        if let Some(h) = self.option_lazy_inner(lit, pin) {
            let e = build();
            self.push(e, h);
        }
    }

    #[inline(never)]
    fn option_lazy_inner(&mut self, lit: bool, pin: bool) -> Option<f32> {
        let top = self.next_top();
        let h = self.look.row_h;
        if lit {
            self.lit = Some(top);
        }
        if lit || pin || self.window.is_none_or(|w| w.contains(top, h)) {
            Some(h)
        } else {
            self.skip_row(h);
            None
        }
    }

    /// Puts the highlight under the lit row, sliding there from the last one lit under the
    /// same `query`.
    pub fn slide(&mut self, k: &Knobs, p: &Pal, query: &str) {
        let fill = self.stuck.as_ref().map_or(p.row_active, |s| s.lit);
        self.under = self.lit.map(|y| slide::highlight(k, fill, self.look, y, query));
    }

    /// Anything else (an empty state), `h` tall.
    pub fn other(&mut self, e: El, h: f32) {
        self.push(e, h);
    }

    /// Its height with every row in, before the scroll caps it.
    pub fn height(&self) -> f32 {
        self.h
    }

    pub fn is_empty(&self) -> bool {
        self.logical_count == 0
    }

    /// The scroll keyed `key`, at most `max_h` tall.
    pub fn build(mut self, key: &str, max_h: f32) -> El {
        self.flush_skipped();
        let mut list = col().key(self.key).w_full().padding(self.look.inset).pt(self.top).gap(self.look.row_gap);
        if let Some(role) = self.role {
            list = list.role(role);
        }
        if let Some(label) = self.label {
            list = list.label(label);
        }
        let list = list.children(self.under).children(self.rows);
        // The list's 24 point linear mask at its bottom (`search-list.css`'s `--search-list-edge`);
        // under a stuck header its gradient fades the rows instead.
        let fade = if self.stuck.is_some() {
            let linear = rune::ScrollFade::strength(24.0).linear();
            if crate::glass::is_active() { linear } else { linear.end_only() }
        } else {
            rune::ScrollFade::strength(8.0)
        };
        let mut viewport = col().w_full().h(self.h.min(max_h)).shrink().min_h(0.0).clip_soft(0.0).scroll_fade(fade);
        if let Some(watch) = self.scroll_watch {
            viewport = viewport.chain_scroll_offset(move |at| watch(at));
        } else if self.window.is_some() {
            // Opt out of GPU pose-only scroll so `window_layout_with` wakes on band crossings.
            viewport = viewport.chain_scroll_offset(|_| {});
        }
        match self.stuck {
            // The arrow keys keep the lit row clear of the stuck header (`scroll-padding-top: 36px`).
            // The model list's thumb (its own style), else no bar as the menus' lists here have none.
            Some(stuck) => crate::scroller::scroller(key).hidden(viewport.scroll_margin(36.0), list).scroll_bar_styled(stuck.bar),
            None => crate::scroller::scroller(key).hidden(viewport.scroll_margin(8.0), list),
        }
    }
}