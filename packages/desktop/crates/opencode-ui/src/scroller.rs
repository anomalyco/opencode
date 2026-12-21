//! A vertical scroll container with the bar `@opencode/ui` gives its Desktop counterpart. Desktop
//! styles every plain `overflow: auto` box with `scrollbar.css` (`packages/ui/src/styles/scrollbar.css:25-63`),
//! so [`scroller`] gives that bar unless the box names another: [`Bar::ScrollView`] or
//! [`Bar::MenuScroll`] where Desktop wraps the box in that component, or [`Bar::Hidden`] where it
//! hides the bar (`no-scrollbar`, `[scrollbar-width:none]`) or the box has no counterpart that
//! scrolls. Build a scroll container here, not with `El::scroll`, so a new one gets Desktop's bar
//! by default and one without it says why.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune::{Color, El, KeyboardDismissMode, ScrollSpec, Tx, col};
use rune_kit::{ScrollBar, ScrollBarStyle};

use crate::palette::{Pal, kit};

/// The bar a scroll container has, as its Desktop counterpart does.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Bar {
    /// `scrollbar.css`, every plain `overflow: auto` box's: while the content overflows the bar
    /// takes an 8 point gutter from the box's width ([`GUTTER`]), and a 4 point `border-muted` pill
    /// shows in it only while the pointer is over the box, `border-strong` under the pointer or
    /// while dragged.
    #[default]
    Native,
    /// `ScrollView`'s overlay thumb (`scroll-view.css`): over the content, shown while the pointer
    /// is over the box or it scrolls, fading.
    ScrollView,
    /// `MenuScroll`'s thumb (`menu-scroll.css`), a menu's or dialog list's: shown only while the
    /// list scrolls or the thumb is under the pointer.
    MenuScroll,
    /// A `ScrollView` thumb in a track the page places (`thumbContainer`, `thumbHoverTarget`):
    /// [`ScrollBarStyle::scroll_view`] with its [`ScrollBarStyle::track_offset`] and
    /// [`ScrollBarStyle::hover_target`].
    Styled(ScrollBarStyle),
    /// `@pierre/trees`' own bar (its `style.js`: a file tree scrolls itself in its shadow root,
    /// where `scrollbar.css` doesn't reach): a [`TREE_GUTTER`] kept whether or not the rows
    /// overflow (`scrollbar-gutter: stable`), a 4 point pill inside a 1 point clear border with no
    /// track margin, 17 long at least, in `color-mix(in lab, fg 25%, bg)` (`--trees-scrollbar-thumb`
    /// from the tree's `--trees-fg` and `--trees-bg`), shown only while the pointer is over the tree.
    Tree { fg: Color, bg: Color },
    /// No bar, as Desktop hides it.
    Hidden,
}

/// The width `scrollbar.css`'s bar takes from layout while the content overflows (`--scrollbar-size`).
pub const GUTTER: f32 = 8.0;

/// The width [`Bar::Tree`]'s bar keeps at the tree's end (`--trees-scrollbar-gutter`).
pub const TREE_GUTTER: f32 = 6.0;

/// Hard upper bound on cached [`Bar::Native`] container measurements so dynamic per-message,
/// per-tool, and per-file scroll keys never grow unboundedly across long sessions.
const FITS_CAP: usize = 512;
/// Target entry count retained when evicting past [`FITS_CAP`] (amortizes eviction cost).
const FITS_EVICT_TO: usize = FITS_CAP - 64;
/// Most-recently-used measurements kept by [`trim_fits`] during maintenance / rest sweeps.
const FITS_TRIM_KEEP: usize = 128;

#[derive(Default)]
struct FitsCache {
    entries: HashMap<Rc<str>, ([f32; 2], u64)>,
    tick: u64,
}

impl FitsCache {
    #[inline]
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn is_overflowing_touch(&mut self, key: &str) -> bool {
        let tick = self.next_tick();
        if let Some((fit, last)) = self.entries.get_mut(key) {
            *last = tick;
            overflowing(*fit)
        } else {
            false
        }
    }

    fn evict_to(&mut self, keep: usize) {
        if self.entries.len() <= keep {
            return;
        }
        if keep == 0 {
            self.entries.clear();
            return;
        }
        let mut ticks: Vec<u64> = self.entries.values().map(|&(_, t)| t).collect();
        let cut = self.entries.len() - keep;
        let (_, &mut threshold, _) = ticks.select_nth_unstable(cut);
        self.entries.retain(|_, (_, t)| *t >= threshold);
        if self.entries.len() > keep {
            let drop_n = self.entries.len() - keep;
            let drop_keys: Vec<Rc<str>> = self
                .entries
                .iter()
                .filter(|&(_, &(_, t))| t == threshold)
                .take(drop_n)
                .map(|(k, _)| k.clone())
                .collect();
            for k in drop_keys {
                self.entries.remove(&k);
            }
        }
    }

    fn insert_expect(&mut self, key: Rc<str>) {
        let tick = self.next_tick();
        if let Some((_, last)) = self.entries.get_mut(&key) {
            *last = tick;
            return;
        }
        if self.entries.len() >= FITS_CAP {
            self.evict_to(FITS_EVICT_TO);
        }
        self.entries.insert(key, ([1.0, f32::INFINITY], tick));
    }

    fn measure(&mut self, key: &Rc<str>, slot: usize, height: f32) -> bool {
        let tick = self.next_tick();
        if let Some((fit, last)) = self.entries.get_mut(key) {
            *last = tick;
            let was = overflowing(*fit);
            fit[slot] = height;
            return was != overflowing(*fit);
        }
        if self.entries.len() >= FITS_CAP {
            self.evict_to(FITS_EVICT_TO);
        }
        let mut fit = [0.0; 2];
        fit[slot] = height;
        self.entries.insert(key.clone(), (fit, tick));
        overflowing(fit)
    }

    fn trim(&mut self) {
        self.evict_to(FITS_TRIM_KEEP);
        if self.entries.is_empty() && self.entries.capacity() > 0 {
            self.entries = HashMap::new();
        } else if self.entries.capacity() > self.entries.len().saturating_mul(2).saturating_add(16) {
            self.entries.shrink_to(self.entries.len());
        }
    }
}

thread_local! {
    /// Each [`Bar::Native`] container's last measured viewport and content heights, by key.
    static FITS: RefCell<FitsCache> = RefCell::default();
    /// The view's device pixels to a point, as of [`set_device_scale`].
    static SCALE: Cell<f32> = const { Cell::new(0.0) };
}

/// The device pixels to a point of the view being built (its `Env::scale`), set once per view:
/// [`native_bar`]'s thumb lands on whole ones, as Chromium places a native thumb.
/// Last scale written by `set_device_scale` on any UI thread, so background page workers
/// (`prepare_images`) decode thumbnails at the real display scale instead of falling back to 1.0.
static LAST_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn set_device_scale(scale: f32) {
    SCALE.set(scale);
    if scale.is_finite() && scale > 0.0 {
        LAST_SCALE.store(scale.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }
}

/// The device pixels to a point of the view being built, 1 before [`set_device_scale`].
pub fn device_scale() -> f32 {
    let s = SCALE.get();
    if s > 0.0 {
        return s;
    }
    let last = f32::from_bits(LAST_SCALE.load(std::sync::atomic::Ordering::Relaxed));
    if last > 0.0 { last } else { 1.0 }
}

/// The points a `w` pt CSS border takes at the view's scale: Chromium lays it out on whole
/// device pixels, one at least, as `El::border_layout` does.
pub fn border_width(w: f32) -> f32 {
    let s = SCALE.get();
    if s <= 0.0 {
        return w;
    }
    (w * s + 1.0 / 64.0).floor().max(1.0) / s
}

/// `scrollbar.css`'s bar, in the room its box keeps for it: its thumb's length rounded and its
/// place truncated to the device pixels, as Chromium's (`ScrollbarTheme::ThumbPosition`).
pub fn native_bar(p: &Pal) -> ScrollBarStyle {
    ScrollBarStyle::native(p.border_muted, p.q.border_strong).inside().device_pixels(SCALE.get())
}

/// The gutter [`Bar::Native`] container `key` takes from its content's width now ([`GUTTER`] while it
/// overflows, as of its last layout), for content laid out at a set width.
pub fn gutter(key: &str) -> f32 {
    if FITS.with_borrow_mut(|f| f.is_overflowing_touch(key)) { GUTTER } else { 0.0 }
}

/// The [`Bar::Native`] containers whose content overflows now, by key, sorted: what a launch
/// hands to [`expect_overflow`] next time.
pub fn overflowing_keys() -> Vec<String> {
    let mut keys: Vec<String> = FITS.with_borrow(|f| {
        f.entries.iter().filter(|&(_, &(fit, _))| overflowing(fit)).map(|(key, _)| key.to_string()).collect()
    });
    // Map keys are unique, so an unstable sort gives the same order without its scratch buffer.
    keys.sort_unstable();
    keys
}

/// Evicts oldest dynamic scroll-container measurements and shrinks the thread-local cache on
/// maintenance / rest sweeps while keeping the most recently active containers warm.
pub fn trim_fits() {
    FITS.with_borrow_mut(FitsCache::trim);
}

/// Before a view's first frame: the [`Bar::Native`] containers `keys` overflowed when the app
/// last ran, so each starts with its gutter. A container learns whether it overflows from its
/// first layout and takes the gutter the frame after: every row of a long list narrowed by
/// [`GUTTER`] in the launch's second frame. Its first layout still decides: one that fits now
/// gives the gutter back.
pub fn expect_overflow(keys: impl IntoIterator<Item = String>) {
    FITS.with_borrow_mut(|f| {
        for key in keys {
            // A viewport of any height and content past it: each height, as it's measured,
            // replaces its half, and neither alone says it fits.
            f.insert_expect(Rc::from(key));
        }
    });
}

/// A scroll container keyed `key`, built by [`Scroller::build`].
pub struct Scroller {
    key: Rc<str>,
    spec: ScrollSpec,
    bar: Bar,
    stable: bool,
    always: bool,
    both_axes: bool,
    h_track_start: f32,
    keyboard_dismiss: Option<KeyboardDismissMode>,
}

/// A vertical scroll container keyed `key`, with `scrollbar.css`'s bar unless [`Scroller::bar`]
/// says otherwise.
#[inline]
pub fn scroller(key: impl Into<String>) -> Scroller {
    scroller_from_string(key.into())
}

#[inline(never)]
fn scroller_from_string(key: String) -> Scroller {
    Scroller {
        key: Rc::from(key),
        spec: ScrollSpec { stick_bottom: false },
        bar: Bar::Native,
        stable: false,
        always: false,
        both_axes: false,
        h_track_start: 0.0,
        keyboard_dismiss: None,
    }
}

impl Scroller {
    /// Keeps to its bottom while it's there, as a log does.
    pub fn stick_bottom(mut self) -> Self {
        self.spec.stick_bottom = true;
        self
    }

    /// [`Bar::Native`]'s gutter is there whether or not the content overflows
    /// (`scrollbar-gutter: stable`), so text doesn't rewrap when it starts to scroll.
    pub fn stable_gutter(mut self) -> Self {
        self.stable = true;
        self
    }

    /// Keeps the scroll bar visible whenever its content overflows, without waiting for hover or
    /// scrolling ([`ScrollBarStyle::always_visible`]).
    pub fn always_visible(mut self) -> Self {
        self.always = true;
        self
    }

    /// Scrolls on both axes ([`El::scroll_xy`]) and attaches a matching horizontal scroll bar
    /// along the bottom edge (leaving the bottom-end corner clear when both axes overflow).
    pub fn scroll_xy(mut self) -> Self {
        self.both_axes = true;
        self
    }

    /// Starts the horizontal scroll bar's track `start` points past the leading edge (for example
    /// past a sticky left line-number gutter; trailing corner clearance when both axes overflow is
    /// resolved automatically by `scroll_bars_xy_styled`).
    pub fn horizontal_track_offset(mut self, start: f32) -> Self {
        self.h_track_start = start;
        self
    }

    /// Desktop's counterpart has `bar`, not `scrollbar.css`'s.
    pub fn bar(mut self, bar: Bar) -> Self {
        self.bar = bar;
        self
    }

    /// Sets how touch scroll drags over this viewport interact with an open software keyboard
    /// ([`El::keyboard_dismiss_mode`]).
    pub fn keyboard_dismiss_mode(mut self, mode: KeyboardDismissMode) -> Self {
        self.keyboard_dismiss = Some(mode);
        self
    }

    /// Dismisses an open software keyboard as soon as a touch scroll drag begins on this viewport
    /// ([`KeyboardDismissMode::OnDrag`] when [`crate::style::touch_controls`] is true).
    pub fn dismiss_keyboard_on_drag(mut self) -> Self {
        self.keyboard_dismiss = Some(if crate::style::touch_controls() {
            KeyboardDismissMode::OnDrag
        } else {
            KeyboardDismissMode::None
        });
        self
    }

    fn prepare_viewport(&self, viewport: El) -> El {
        let viewport = viewport.key(self.key.to_string()).scroll(self.spec);
        let viewport = if self.both_axes { viewport.scroll_xy() } else { viewport };
        match self.keyboard_dismiss {
            Some(mode) => viewport.keyboard_dismiss_mode(mode),
            None => viewport,
        }
    }

    /// No bar, as Desktop hides it ([`Bar::Hidden`]), for a view without a palette.
    pub fn hidden(self, viewport: El, content: El) -> El {
        self.prepare_viewport(viewport).child(content)
    }

    /// `viewport` (sized and styled, its fades and handlers set; the key and the scroll are set
    /// here) scrolling `content`. A bar wraps the viewport in an area that takes its size and
    /// place, so set everything on `viewport` first.
    #[inline]
    pub fn build<S: 'static>(self, p: &Pal, viewport: El, content: El) -> El {
        self.build_inner(p, viewport, content)
    }

    #[inline(never)]
    fn build_inner(self, p: &Pal, viewport: El, content: El) -> El {
        let viewport = self.prepare_viewport(viewport);
        let h_start = self.h_track_start;
        let attach = |el: El, style: ScrollBarStyle| {
            let style = if self.always { style.always_visible() } else { style };
            if self.both_axes {
                let h_style = if h_start != 0.0 { style.horizontal().track_offset(h_start, 0.0) } else { style.horizontal() };
                el.scroll_bars_xy_styled(style, h_style)
            } else {
                el.scroll_bar_styled(style)
            }
        };
        match self.bar {
            Bar::Native => {
                let bar = if self.always { native_bar(p).always_visible() } else { native_bar(p) };
                native(bar, h_start, self.key, self.stable, self.both_axes, viewport, content)
            }
            Bar::ScrollView => attach(viewport.child(content), ScrollBarStyle::scroll_view(&kit(p))),
            Bar::MenuScroll => attach(viewport.child(content), ScrollBarStyle::menu_scroll(p.border_muted, p.q.border_strong)),
            Bar::Styled(style) => attach(viewport.child(content), style),
            Bar::Tree { fg, bg } => attach(viewport.child(col().w_full().pr(TREE_GUTTER).child(content)), tree_bar(fg, bg)),
            Bar::Hidden => viewport.child(content),
        }
    }
}

/// [`Bar::Tree`]'s look. Its least thumb is Chromium's for that bar, as measured in Desktop.
fn tree_bar(fg: Color, bg: Color) -> ScrollBarStyle {
    let thumb = crate::palette::mix_lab(bg, fg, 0.25);
    ScrollBarStyle::native(thumb, thumb).inside().webkit_parts(TREE_GUTTER, 1.0, 0.0).min_thumb(17.0).device_pixels(SCALE.get())
}

/// `scrollbar.css`'s bar: the content's 8 point gutter while it overflows, measured from both
/// heights, and the bar in it. Only a change in whether it overflows runs the view again.
fn native(bar: ScrollBarStyle, h_start: f32, key: Rc<str>, stable: bool, both_axes: bool, viewport: El, content: El) -> El {
    let attach = |el: El| {
        if both_axes {
            let h_bar = if h_start != 0.0 { bar.horizontal().track_offset(h_start, 0.0) } else { bar.horizontal() };
            el.scroll_bars_xy_styled(bar, h_bar)
        } else {
            el.scroll_bar_styled(bar)
        }
    };
    if stable {
        return attach(viewport.child(col().w_full().pr(GUTTER).child(content)));
    }
    let overflows = FITS.with_borrow_mut(|f| f.is_overflowing_touch(&key));
    attach(
        viewport
            .on_layout_any(measure(key.clone(), 0))
            .child(col().w_full().pr(if overflows { GUTTER } else { 0.0 }).on_layout_any(measure(key, 1)).child(content)),
    )
}

/// Notes height `slot` (0 the viewport's, 1 the content's) of container `key`; a layout that
/// doesn't change whether it overflows is live only (inside a viewport, that's every scroll frame).
fn measure(key: Rc<str>, slot: usize) -> impl Fn([f32; 4], &mut Tx) + 'static {
    move |r, tx| {
        let flipped = FITS.with_borrow_mut(|f| f.measure(&key, slot, r[3]));
        if !flipped {
            tx.live_only();
        }
    }
}

fn overflowing([view, content]: [f32; 2]) -> bool {
    view > 0.0 && content - view > 0.5
}

/// Where a timeline stood, to keep across a restart: its session, the first row showing and how
/// far below the viewport's top that row's top stood, and whether that was more than a screen up.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub session: String,
    pub row: String,
    pub at: f32,
    pub far: bool,
}

/// Whether legacy explicit `El::retained_layer` (`PoseOnly`) scroll layers should be attached.
///
/// Matches Rune's `RUNE_SPATIAL_NODES` gate: returns `false` on native targets by default so
/// scrollports run on `SpatialNode` (with instant `RUNE_SPATIAL_NODES=0` rollback), and `true`
/// on `wasm32` where `SpatialNode` remains opt-in during soak.
#[inline]
pub fn use_legacy_retained_layer() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        true
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        static LEGACY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *LEGACY.get_or_init(|| {
            std::env::var_os("RUNE_SPATIAL_NODES")
                .is_some_and(|v| matches!(v.to_str(), Some("0" | "false" | "FALSE" | "no" | "NO")))
        })
    }
}
