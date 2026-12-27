//! Scroll gutter, scrollbar style and the viewport/rows geometry tracker the code and diff
//! viewers share.

use opencode_ui::palette::Pal;

/// Desktop's code views (and the narrow Changes list) scroll in a plain `overflow-y: auto` box
/// (`[data-scrollable]`), so `scrollbar.css` styles their bar: while the rows overflow it takes an 8 px gutter from their
/// width (`::-webkit-scrollbar { width: 8px }`), and its 4 px pill shows only while the pointer
/// is over the box (`:hover::-webkit-scrollbar-thumb`). The end padding the rows leave for it,
/// from the viewport's and the rows' last laid-out heights.
#[inline]
pub fn scroll_gutter(bar: &rune_kit::ScrollBarStyle, viewport: &str, rows: &str) -> f32 {
    #[cfg(target_arch = "wasm32")]
    {
        return crate::core_ops::scroll_gutter(bar, viewport, rows);
    }
    #[cfg(not(target_arch = "wasm32"))]
    scroll_gutter_impl(bar, viewport, rows)
}

pub(crate) fn scroll_gutter_impl(bar: &rune_kit::ScrollBarStyle, viewport: &str, rows: &str) -> f32 {
    let Some(view) = rune::memo::layout_with(viewport, |r| r[3]) else { return 0.0 };
    if rune::memo::layout_with(rows, move |r| r[3] > view + 0.5) == Some(true) {
        bar.strip()
    } else {
        0.0
    }
}

/// Viewport and rows geometry tracked via `El::on_layout_tx` for [`crate::DiffViewer`] and [`crate::CodeViewer`].
///
/// Replaces raw `memo::layout_with` height/width reads so continuous `El::live_width` /
/// `El::live_height` pane drags stay `Tx::live_only()` on every pixel except the exact crossing
/// pixel where vertical scrollbar overflow (`pad_r`) or unwrapped horizontal overflow (`sticky_x`)
/// flips.
#[derive(Clone)]
pub(crate) struct ScrollMetrics {
    pub(crate) view_w: std::cell::Cell<f32>,
    pub(crate) view_h: std::cell::Cell<f32>,
    pub(crate) rows_w: std::cell::Cell<f32>,
    pub(crate) rows_h: std::cell::Cell<f32>,
    pub(crate) content_w: std::cell::Cell<f32>,
    pub(crate) pad_r: std::cell::Cell<f32>,
    pub(crate) built_v_over: std::cell::Cell<bool>,
    pub(crate) built_h_over: std::cell::Cell<bool>,
}

impl Default for ScrollMetrics {
    fn default() -> Self {
        Self {
            view_w: std::cell::Cell::new(0.0),
            view_h: std::cell::Cell::new(0.0),
            rows_w: std::cell::Cell::new(0.0),
            rows_h: std::cell::Cell::new(0.0),
            content_w: std::cell::Cell::new(0.0),
            pad_r: std::cell::Cell::new(0.0),
            built_v_over: std::cell::Cell::new(false),
            built_h_over: std::cell::Cell::new(true),
        }
    }
}

impl ScrollMetrics {
    #[inline]
    pub(crate) fn needs_seed(&self) -> bool {
        self.view_h.get() <= 0.0
    }

    /// One-shot layout read while `view_h <= 0.0` (before `on_layout_tx` has measured the mounted
    /// scroll container, or after a fresh state attaches to an already-mounted key). Registers
    /// zero `memo::layout_with` reads once `view_h > 0.0`.
    #[inline]
    pub(crate) fn seed_from_layout(&self, viewport: &str, rows: &str) {
        #[cfg(target_arch = "wasm32")]
        {
            crate::core_ops::scroll_metrics_seed(self, viewport, rows);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.seed_from_layout_impl(viewport, rows);
    }

    pub(crate) fn seed_from_layout_impl(&self, viewport: &str, rows: &str) {
        if self.view_h.get() > 0.0 {
            return;
        }
        if let Some([_, _, vw, vh]) = rune::memo::layout_with(viewport, |r| r)
            && vh.is_finite()
            && vh > 0.0
        {
            let vw = if vw.is_finite() && vw > 0.0 { vw } else { 0.0 };
            self.view_w.set(vw);
            self.view_h.set(vh);
        }
        if let Some([_, _, rw, rh]) = rune::memo::layout_with(rows, |r| r) {
            if rw.is_finite() && rw > 0.0 {
                self.rows_w.set(rw);
            }
            if rh.is_finite() && rh > 0.0 {
                self.rows_h.set(rh);
            }
        }
    }

    #[inline]
    pub(crate) fn v_overflows(&self) -> bool {
        let vh = self.view_h.get();
        vh > 0.0 && self.rows_h.get() > vh + 0.5
    }

    #[inline]
    pub(crate) fn h_overflows(&self, content_w: f32, pad_r: f32) -> bool {
        let vw = self.view_w.get();
        vw <= 0.0 || content_w > (vw - pad_r).max(0.0) - 0.5 || self.rows_w.get() > vw + 0.5
    }

    #[inline]
    pub(crate) fn begin_build(&self, content_w: f32, pad_r: f32, v_over: bool, h_over: bool) {
        self.content_w.set(content_w);
        self.pad_r.set(pad_r);
        self.built_v_over.set(v_over);
        self.built_h_over.set(h_over);
    }

    /// Updates viewport rect from `scroll`'s `on_layout_tx`; returns `true` only when vertical
    /// overflow or (when `track_h`) horizontal overflow differs from the last built view.
    #[inline]
    pub(crate) fn on_view_layout(&self, w: f32, h: f32, track_h: bool) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            return crate::core_ops::scroll_metrics_on_view(self, w, h, track_h);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.on_view_layout_impl(w, h, track_h)
    }

    pub(crate) fn on_view_layout_impl(&self, w: f32, h: f32, track_h: bool) -> bool {
        let w = if w.is_finite() && w > 0.0 { w } else { 0.0 };
        let h = if h.is_finite() && h > 0.0 { h } else { 0.0 };
        let prev_vw = self.view_w.get();
        self.view_w.set(w);
        self.view_h.set(h);
        // Parent `scroll` reports `on_layout_tx` before child `rows` in pre-order traversal. When
        // shrinking a fitted `w_full()` list, clamp stale `rows_w` to `w.max(content_w)` until
        // `rows`'s own `on_layout_tx` fires in the same frame so shrinking never false-flips.
        let cw = self.content_w.get();
        if w > 0.0 && w < prev_vw && self.rows_w.get() <= prev_vw + 0.5 {
            self.rows_w.set(w.max(cw));
        }
        let v_flip = self.v_overflows() != self.built_v_over.get();
        let h_flip = track_h && self.h_overflows(cw, self.pad_r.get()) != self.built_h_over.get();
        v_flip || h_flip
    }

    /// Updates rows rect from `rows`'s `on_layout_tx`; returns `true` only when vertical overflow
    /// or (when `track_h`) horizontal overflow differs from the last built view.
    #[inline]
    pub(crate) fn on_rows_layout(&self, w: f32, h: f32, track_h: bool) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            return crate::core_ops::scroll_metrics_on_rows(self, w, h, track_h);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.on_rows_layout_impl(w, h, track_h)
    }

    pub(crate) fn on_rows_layout_impl(&self, w: f32, h: f32, track_h: bool) -> bool {
        let w = if w.is_finite() && w > 0.0 { w } else { 0.0 };
        let h = if h.is_finite() && h > 0.0 { h } else { 0.0 };
        self.rows_w.set(w);
        self.rows_h.set(h);
        let v_flip = self.v_overflows() != self.built_v_over.get();
        let h_flip = track_h && self.h_overflows(self.content_w.get(), self.pad_r.get()) != self.built_h_over.get();
        v_flip || h_flip
    }
}

/// The bar [`scroll_gutter`] leaves room for, drawn over the viewport's end edge.
#[inline]
pub fn scroll_bar(p: &Pal) -> rune_kit::ScrollBarStyle {
    #[cfg(target_arch = "wasm32")]
    {
        return crate::core_ops::scroll_bar(p);
    }
    #[cfg(not(target_arch = "wasm32"))]
    scroll_bar_impl(p)
}

pub(crate) fn scroll_bar_impl(p: &Pal) -> rune_kit::ScrollBarStyle {
    rune_kit::ScrollBarStyle::native(p.border_muted, p.q.border_strong).inside()
}
