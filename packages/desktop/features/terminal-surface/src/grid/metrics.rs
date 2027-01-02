//! The terminal's cell: the Settings › Appearance face as a text style, ghostty-web's
//! whole-device-pixel cell measurement, and the tracking that sets glyphs one cell apart.

use std::cell::{Cell, RefCell};

use rune::{Family, TextStyle};
use rune_knobs::Knobs;

use crate::{TERM_FONT, TERM_LINE_HEIGHT, TERM_SIZE};

const METRIC_CACHE_CAP: usize = 16;

type MetricKey = (u8, u32, u64);
type MetricVal = (f32, f32, f32);
type MetricCache = [Option<(MetricKey, MetricVal)>; METRIC_CACHE_CAP];

rune::tls::thread_local! {
    static METRIC_CACHE: RefCell<MetricCache> = const { RefCell::new([None; METRIC_CACHE_CAP]) };
    /// Settings › Appearance › Terminal Font's installed family, before the default face, as a
    /// family list; `None` for one of the knob's faces.
    static CUSTOM: Cell<Option<&'static str>> = const { Cell::new(None) };
}

/// Puts installed family `name` (empty for none) before the terminal's default face.
///
/// Delegates to `opencode_ui::terminal_font::resolve_custom` so built-ins borrow static literals,
/// installed families canonicalize and deduplicate without a breaking entry cap, and unresolvable
/// names fall back without leaking memory.
pub fn set_custom_font(name: &str) {
    CUSTOM.set(opencode_ui::terminal_font::resolve_custom(
        name,
        opencode_ui::terminal_font::ResolveMode::Committed,
    ));
}

pub fn terminal_font_style(knobs: &Knobs) -> (u8, TextStyle) {
    let custom = CUSTOM.get();
    // A typed family measures apart from the knob's faces.
    let choice = if custom.is_some() { 200 } else { knobs.get(&TERM_FONT).round() as u8 };
    let size = knobs.get(&TERM_SIZE).clamp(10.0, 22.0);
    // ghostty-web's cell: the face's ascent and descent, 18 px at Desktop's 14 px.
    let lh = (size * 1.3).round();
    let family = match choice {
        _ if custom.is_some() => Family::Named(custom.unwrap_or_default()),
        // By name, so the code font (the mono slot) doesn't change the terminal's.
        1 => Family::Named("IBM Plex Mono, OpenMono, OpenMono Icons"),
        2 => Family::SystemMono,
        3 => Family::Named("OpenMono, OpenMono Icons"),
        _ => Family::Named("CommitMono, OpenMono, OpenMono Icons"),
    };
    let mut st = TextStyle::new(size, 400.0).lh(lh);
    st.family = family;
    // Disable ligatures/contextual alternates that could shift cell widths on grid runs.
    st.features = "'calt' 0, 'liga' 0";
    (choice, st)
}

pub fn cell_metrics(choice: u8, style: TextStyle) -> (f32, f32) {
    cell_metrics_at(choice, style, 1.0)
}

/// The cell at `scale` device pixels a point, as ghostty-web measures it (`renderer.ts`
/// `measureFont`): the advance of "M" and the face's ascent plus descent, each rounded to whole
/// device pixels, so the grid stays integral. At 14 pt on a 1x screen JetBrains Mono's 8.4 pt
/// advance makes an 8 pt cell, 8.67 at 1.5x.
pub fn cell_metrics_at(choice: u8, style: TextStyle, scale: f32) -> (f32, f32) {
    let (cw, ch, _) = measure(choice, style, scale);
    (cw, ch)
}

/// Scales a face's base cell height by [`TERM_LINE_HEIGHT`], snapped to whole device pixels.
pub fn scale_cell_height(base_h: f32, knobs: &Knobs, scale: f32) -> f32 {
    let factor = knobs.get(&TERM_LINE_HEIGHT).clamp(1.0, 2.0);
    if (factor - 1.0).abs() <= f32::EPSILON {
        return base_h;
    }
    let scale = if scale > 0.0 { scale } else { 1.0 };
    (base_h * factor * scale).round().max(1.0) / scale
}

/// The spacing that sets the face's glyphs one cell apart: the cell less the face's advance.
pub fn cell_tracking(choice: u8, style: TextStyle, scale: f32) -> f32 {
    let (cw, _, advance) = measure(choice, style, scale);
    cw - advance
}

fn measure(choice: u8, style: TextStyle, scale: f32) -> MetricVal {
    // A font switch (Settings › Appearance) can change what a style's family resolves to.
    // A typed family measures apart from the knob's faces and from another typed family.
    let family = match style.family {
        Family::Named(list) => list.as_ptr().addr() as u64,
        _ => 0,
    };
    let scale = if scale > 0.0 { scale } else { 1.0 };
    let key = (choice, style.size.to_bits() ^ scale.to_bits().rotate_left(16), rune::text::font_epoch() ^ family);
    let cached = METRIC_CACHE
        .try_with(|c| {
            let mut entries = c.try_borrow_mut().ok()?;
            let mut hit = None;
            for (i, slot) in entries.iter().enumerate() {
                let Some((k, m)) = *slot else { break };
                if k == key {
                    hit = Some((i, m));
                    break;
                }
            }
            let (pos, m) = hit?;
            if pos > 0 {
                entries[..=pos].rotate_right(1);
            }
            Some(m)
        })
        .ok()
        .flatten();
    if let Some(m) = cached {
        return m;
    }
    let style = style.tracking(0.0);
    let advance = rune::text::advance("MMMMMMMMMM", style) / 10.0;
    let advance = if advance > 1.0 { advance } else { (style.size * 0.6).max(6.0) };
    let cw = (advance * scale).round().max(1.0) / scale;
    // OpenMono's font box (hhea 965 up, 220 down at 1000 UPM, `opencode#64797`), each side
    // rounded as the canvas reports it; another face keeps its line height.
    let ch = if choice == 3 {
        let px = style.size * scale;
        ((px * 0.965).round() + (px * 0.22).round()).max(1.0) / scale
    } else {
        style.line_px().max(style.size.ceil() + 2.0)
    };
    let m = (cw, ch, advance);
    METRIC_CACHE
        .try_with(|c| {
            if let Ok(mut entries) = c.try_borrow_mut() {
                let end = entries
                    .iter()
                    .position(|slot| slot.is_some_and(|(k, _)| k == key))
                    .unwrap_or(METRIC_CACHE_CAP - 1);
                entries[..=end].rotate_right(1);
                entries[0] = Some((key, m));
            }
            m
        })
        .unwrap_or(m)
}
