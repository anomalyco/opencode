//! `ui.officePages`: a Word document's pages or a deck's slides as Desktop's `OfficePages` lays
//! them out (`pages.tsx`, `pages-machine.ts`, `document-surface.css`, `presentation.tsx`): a
//! scrolling column centred in the pane, each page on its paper surface fit to the pane's width
//! between the gutters, times the zoom, with a slide's Hidden badge and speaker notes under it,
//! and the zoom controls over the corner. Each page draws its Vello scene in an effect slot
//! (`compositor.rs`); only pages a viewport either side of the screen ask for theirs.

use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::virtual_key::{format_u64, with_u64_key};
use rune::{El, ScrollPos, TextStyle, Tx, col, el, row, text};

use super::registry;

pub const MIN_ZOOM: f32 = 0.25;
pub const MAX_ZOOM: f32 = 2.0;
pub const ZOOM_STEP: f32 = 1.25;

/// `document-surface.css`: the column's inline padding, 12 in a pane at most 600 wide.
fn gutter(width: f32) -> f32 {
    if width <= 600.0 { 12.0 } else { 20.0 }
}

/// The scrollbar's room the scrollport keeps at its end (`scrollbar-gutter: stable`).
const SCROLLBAR: f32 = 8.0;

/// A page's scale in a pane `width` wide (`pageFit`): it fits between the gutters, times the zoom.
pub fn fit(width: f32, zoom: f32, page_width: f64) -> f32 {
    ((width - SCROLLBAR - gutter(width) * 2.0).max(0.0) / page_width.max(1.0) as f32) * zoom
}

const NOTE: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const BADGE: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0);

/// The words a view shows, in the plugin's language.
#[derive(Clone, Default)]
pub struct Labels {
    /// `Page {{number}}` or `Slide {{number}}`.
    pub page: String,
    pub hidden: String,
    pub failed: String,
    pub notes: String,
    pub zoom_in: String,
    pub zoom_out: String,
    pub fit: String,
    pub controls: String,
}

pub fn view<H: 'static>(p: &Pal, id: u64, labels: &Labels) -> El {
    let snap = registry::snapshot(id).unwrap_or_default();
    let width = snap.width;
    let zoom = snap.zoom;
    let mut column = col()
        .key("office-column")
        .min_w(width.max(0.0))
        .pl(gutter(width))
        .pr(gutter(width) + SCROLLBAR)
        .pt(1.0)
        .pb(72.0)
        .gap(16.0)
        .items_center();
    if !snap.pages.is_empty() {
        let row_env = RowEnv::new(p, id, width, zoom, labels);
        column = column.children(snap.pages.iter().enumerate().map(|(i, page)| {
            // `Snapshot::failed_pages` is sorted ascending without duplicates by `registry::snapshot`.
            let is_failed = snap.failed_pages.binary_search(&i).is_ok();
            page_row(p, row_env, i, page, is_failed, labels)
        }));
    }
    let scroller = col()
        .key("office-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll_xy()
        .on_layout_tx(move |_: &mut H, rect: [f32; 4], tx: &mut Tx| {
            if !registry::measure(id, rect[2]) {
                tx.live_only();
            }
        })
        .on_scroll_offset(move |at: ScrollPos| {
            registry::scroll_pages(id, at.offset[1], at.viewport[1]);
        })
        .child(column);
    if width > 0.0 && !snap.pages.is_empty() {
        let (offset_y, viewport_h) = registry::page_scroll(id).unwrap_or((0.0, 0.0));
        if let Some((from, to)) = visible_window(&snap.pages, width, zoom, offset_y, viewport_h) {
            registry::show_pages(id, from, to);
        }
    }
    let disabled = width <= 0.0 || snap.pages.is_empty();
    let controls = row()
        .key("office-preview-controls")
        .role("group")
        .label(labels.controls.clone())
        .pin(None, None, Some(12.0), Some(12.0))
        .padding(4.0)
        .center_y()
        .radius(8.0)
        .fill(p.bg_base)
        .elevate(p.raised)
        .child(control::<H>(p, id, "office-zoom-in", &labels.zoom_in, &rune_theme_opencode::icons::OUTLINE_MAGNIFIER_PLUS, disabled || zoom >= MAX_ZOOM, |z| (z * ZOOM_STEP).min(MAX_ZOOM)))
        .child(divider(p))
        .child(control::<H>(p, id, "office-zoom-out", &labels.zoom_out, &rune_theme_opencode::icons::OUTLINE_MAGNIFIER_MINUS, disabled || zoom <= MIN_ZOOM, |z| (z / ZOOM_STEP).max(MIN_ZOOM)))
        .child(divider(p))
        .child(control::<H>(p, id, "office-zoom-fit", &labels.fit, &rune_theme_opencode::icons::OUTLINE_EXPAND, disabled, |_| 1.0));
    // `artifact-stage`: the pages sit on the layer under the pane.
    el().key("office-stage").w_full().grow(1.0).min_h(0.0).fill(p.layer1).child(scroller).child(controls)
}

/// Per-view inputs hashed once for every memoized `page_row` in `view`.
#[derive(Clone, Copy)]
struct RowEnv {
    id: u64,
    width: f32,
    zoom: f32,
    stamp: u64,
}

impl RowEnv {
    fn new(p: &Pal, id: u64, width: f32, zoom: f32, labels: &Labels) -> Self {
        let mut h = DefaultHasher::new();
        (p.theme, p.generation, p.dark, p.forced, p.readable).hash(&mut h);
        (opencode_ui::readability::stamp(), rune::text::font_epoch(), rune::theme::blends_srgb()).hash(&mut h);
        (opencode_ui::themes::raised_contrast(), opencode_ui::style::settled_software()).hash(&mut h);
        (opencode_i18n::direction() == opencode_i18n::Direction::Rtl, id, width.to_bits(), zoom.to_bits()).hash(&mut h);
        (&labels.page, &labels.hidden, &labels.failed, &labels.notes).hash(&mut h);
        Self { id, width, zoom, stamp: h.finish() }
    }
}

/// One page or slide: its surface, and under a slide its Hidden badge and notes.
fn page_row(p: &Pal, env: RowEnv, i: usize, page: &office_protocol::PageInfo, is_failed: bool, labels: &Labels) -> El {
    let scale = fit(env.width, env.zoom, page.width);
    // Resolve the effect-slot mark outside the memo so a recycled mark after wraparound busts it;
    // newly rasterized bitmaps repaint through `OfficeCompositor` reading `registry::bitmap(mark)`.
    let mark = registry::page_mark(env.id, i);
    let has_notes = !page.notes.is_empty();
    let notes_hash = if has_notes {
        let mut h = DefaultHasher::new();
        page.notes.hash(&mut h);
        h.finish()
    } else {
        0
    };
    let key = (
        env.stamp,
        (env.id, i, mark),
        (page.width.to_bits(), page.height.to_bits(), scale.to_bits()),
        (page.hidden, is_failed, has_notes, notes_hash),
    );
    with_u64_key("office-row-", i as u64, |k| {
        rune::memo(k, key, || {
            let (w, h) = (page.width as f32 * scale, page.height as f32 * scale);
            let mut num_buf = [0u8; 20];
            let label = labels.page.replace("{{number}}", format_u64((i + 1) as u64, &mut num_buf));
            let mut inner = el()
                .w_full()
                .h_full()
                .clip_rounded(8.0)
                .child(el().w_full().h_full().effect(mark));
            // A hidden slide fades the way paper over it would, in every theme.
            if page.hidden {
                inner = inner.child(el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).fill(rune::Color::WHITE.alpha(0.5)));
            }
            if is_failed {
                inner = inner.child(
                    row()
                        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .padding(16.0)
                        .center()
                        .child(text(labels.failed.as_str()).font(NOTE).color(p.muted).role("status").fill(p.bg_base).radius(6.0).px(12.0).py(6.0).elevate(p.raised)),
                );
            }
            // `p.raised` already draws the 0.5 pt outer ring around the clipped sheet; omit
            // `document-surface.css`'s inner `::after` border so the two 0.5 pt rings do not double up.
            let surface = with_u64_key("office-page-", i as u64, |pk| el().key(pk))
                .role("img")
                .label(label)
                .size(w, h)
                .radius(8.0)
                .fill(rune::Color::WHITE)
                .elevate(p.raised)
                .child(inner);
            // Omit `.key(...)`: `rune::memo` assigns `office-row-{i}` as the root element's key.
            let mut entry = col().gap(12.0).items_center().child(surface);
            if page.hidden || has_notes {
                let mut foot = col().w(w).gap(6.0).items_start();
                if page.hidden {
                    foot = foot.child(text(labels.hidden.as_str()).font(BADGE).color(p.muted).radius(4.0).border(1.0, p.border).px(6.0));
                }
                if has_notes {
                    foot = foot.child(text(page.notes.as_str()).font(NOTE).color(p.muted).wrap().wrap_anywhere().selectable(true).role("note").label(labels.notes.clone()).w_full());
                }
                entry = entry.child(foot);
            }
            entry
        })
    })
}

/// The pages a viewport either side of the one shown (Desktop's observer, `rootMargin: 100%`).
pub(crate) fn visible_window(pages: &[office_protocol::PageInfo], width: f32, zoom: f32, offset_y: f32, viewport_h: f32) -> Option<(usize, usize)> {
    if width <= 0.0 || pages.is_empty() {
        return None;
    }
    let viewport = if viewport_h > 0.0 { viewport_h } else { 900.0 };
    let (top, bottom) = (offset_y - viewport, offset_y + viewport * 2.0);
    let mut y = 1.0_f32;
    let (mut from, mut to) = (usize::MAX, 0usize);
    for (i, page) in pages.iter().enumerate() {
        let h = page.height as f32 * fit(width, zoom, page.width);
        if y + h >= top && y <= bottom {
            from = from.min(i);
            to = i + 1;
        }
        y += h + 16.0;
    }
    (from < to).then_some((from, to))
}

/// A large ghost-muted `IconButton` with its tooltip above (`preview-controls.tsx`).
fn control<H: 'static>(p: &Pal, id: u64, key: &'static str, label: &str, icon: &'static rune::Icon, disabled: bool, to: fn(f32) -> f32) -> El {
    let target = if opencode_ui::style::touch_controls() { 44.0 } else { 28.0 };
    let b = row().key(key).role("button").label(label.to_owned()).help(label.to_owned()).help_above().size(target, target).radius(6.0).center().child(rune::icon(icon, 16.0).color(p.icon_muted));
    if disabled {
        return b.layer_opacity(0.5).disabled(true).hit().cursor(rune::Cursor::NotAllowed);
    }
    b.hover(p.hover).press(p.pressed).on_press(move |_: &mut H, tx: &mut Tx| {
        tx.instant();
        registry::zoom(id, to);
    })
}

fn divider(p: &Pal) -> El {
    el().w(0.5).h(20.0).mx(4.0).fill(p.border)
}
