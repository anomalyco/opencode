//! Shared session-tab hover card model and unanchored `El` tree (`tab-popover.tsx`,
//! `tab-popover.css`), rendered identically inside both the native floating `PopupHost` surface
//! and the in-window fallback overlay.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_ui::palette::{Elevate as _, Pal};
#[cfg(not(target_arch = "wasm32"))]
use rune::Direction;
use rune::{Align, Color, El, Shadow, Side, Spring, TextStyle, col, row, text};

use super::host::TabPreviewHost;
#[cfg(not(target_arch = "wasm32"))]
use super::machine::measure_card_view_size;
use super::preview::resolved_previewed;

/// The card (`width: 256px; padding: 12px; gap: 4px; border-radius: 6px`).
pub(super) const W: f32 = 256.0;
pub(super) const PAD: f32 = 12.0;
pub(super) const GAP: f32 = 4.0;
pub(super) const ANCHOR_GAP: f32 = 6.0;
pub(super) const INNER_W: f32 = W - 2.0 * PAD;
/// Transparent margin (in view points) around the native popup card so `p.floating`
/// (`far`: `y = 8`, `blur = 16` => `sigma = 8`, `3 * sigma = 24`) renders unclipped on all sides.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const FLOATING_SHADOW_INSET: f32 = 32.0;
// The card's `font-variant-numeric: tabular-nums` reaches every line.
pub(super) const PROJECT: TextStyle = TextStyle::new(13.0, 440.0)
    .lh(19.5)
    .tracking(-0.04)
    .features("\"tnum\"");
pub(super) const TITLE: TextStyle = TextStyle::new(13.0, 530.0)
    .lh(19.5)
    .tracking(-0.04)
    .features("\"tnum\"");
/// The server's line (`[data-slot="server"]`: 13 at 440 on `--line-height-compact`, 16).
pub(super) const SERVER: TextStyle = TextStyle::new(13.0, 440.0)
    .lh(16.0)
    .tracking(-0.04)
    .features("\"tnum\"");

/// Cap on the total UTF-8 byte length stored in [`CardMeasureCache`] so unusually large
/// session titles or paths bypass caching instead of being retained on the window.
#[cfg(not(target_arch = "wasm32"))]
const MAX_MEASURE_CACHE_BYTES: usize = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct CardContent {
    pub(super) project: String,
    pub(super) title: String,
    pub(super) detail: String,
    pub(super) server: Option<String>,
}

#[cfg(all(feature = "perf-monitor", not(target_arch = "wasm32")))]
impl CardContent {
    pub(super) fn heap_bytes(&self) -> usize {
        self.project
            .capacity()
            .saturating_add(self.title.capacity())
            .saturating_add(self.detail.capacity())
            .saturating_add(self.server.as_ref().map_or(0, String::capacity))
    }
}

/// Window-scoped single-entry cache for native floating card text measurements.
///
/// Keyed by Rune's active text-metrics stamp, font epoch, system-font flag, layout direction,
/// and exact [`CardContent`] equality (zero hash collisions, zero `thread_local!` caches).
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct CardMeasureCache {
    stamp: (u64, u64),
    font_epoch: u64,
    system_fonts: bool,
    dir: Direction,
    content: CardContent,
    size: (f32, f32),
}

#[cfg(not(target_arch = "wasm32"))]
fn copy_bounded(dst: &mut String, src: &str) {
    dst.clear();
    if dst.capacity() > src.len().saturating_mul(2).max(256) {
        dst.shrink_to(src.len());
    }
    dst.push_str(src);
}

#[cfg(not(target_arch = "wasm32"))]
impl CardMeasureCache {
    pub(super) fn measure(
        slot: &RefCell<Option<Box<Self>>>,
        content: &CardContent,
        dir: Direction,
    ) -> (f32, f32) {
        let Some(stamp) = rune::text::metrics_stamp() else {
            return measure_card_view_size(content, dir);
        };
        let font_epoch = rune::text::font_epoch();
        let system_fonts = rune::text::system_fonts_enabled();
        if let Ok(guard) = slot.try_borrow()
            && let Some(cached) = guard.as_deref()
            && cached.stamp == stamp
            && cached.font_epoch == font_epoch
            && cached.system_fonts == system_fonts
            && cached.dir == dir
            && cached.content == *content
        {
            return cached.size;
        }
        let size = measure_card_view_size(content, dir);
        let total_len = content
            .project
            .len()
            .saturating_add(content.title.len())
            .saturating_add(content.detail.len())
            .saturating_add(content.server.as_deref().map_or(0, str::len));
        if total_len <= MAX_MEASURE_CACHE_BYTES
            && size.0.is_finite()
            && size.1.is_finite()
            && rune::text::metrics_stamp() == Some(stamp)
            && rune::text::font_epoch() == font_epoch
            && rune::text::system_fonts_enabled() == system_fonts
            && let Ok(mut guard) = slot.try_borrow_mut()
        {
            match guard.as_deref_mut() {
                Some(cached) => {
                    cached.stamp = stamp;
                    cached.font_epoch = font_epoch;
                    cached.system_fonts = system_fonts;
                    cached.dir = dir;
                    copy_bounded(&mut cached.content.project, &content.project);
                    copy_bounded(&mut cached.content.title, &content.title);
                    copy_bounded(&mut cached.content.detail, &content.detail);
                    match (&mut cached.content.server, &content.server) {
                        (Some(dst), Some(src)) => copy_bounded(dst, src),
                        (entry, src) => *entry = src.clone(),
                    }
                    cached.size = size;
                }
                None => {
                    *guard = Some(Box::new(Self {
                        stamp,
                        font_epoch,
                        system_fonts,
                        dir,
                        content: content.clone(),
                        size,
                    }));
                }
            }
        }
        size
    }

    pub(super) fn clear(slot: &RefCell<Option<Box<Self>>>) {
        let evicted = slot.try_borrow_mut().ok().and_then(|mut guard| guard.take());
        drop(evicted);
    }

    #[cfg(feature = "perf-monitor")]
    pub(super) fn estimated_bytes(slot: &RefCell<Option<Box<Self>>>) -> usize {
        slot.try_borrow().ok().map_or(0, |guard| {
            guard.as_deref().map_or(0, |cached| {
                std::mem::size_of::<Self>().saturating_add(cached.content.heap_bytes())
            })
        })
    }
}

#[inline]
fn f32_bits(v: f32) -> u32 {
    if v.is_nan() {
        f32::NAN.to_bits()
    } else if v == 0.0 {
        0
    } else {
        v.to_bits()
    }
}

#[inline]
fn color_bits(c: Color) -> [u32; 4] {
    [f32_bits(c.r), f32_bits(c.g), f32_bits(c.b), f32_bits(c.a)]
}

#[inline]
fn shadow_bits(s: Shadow) -> ([u32; 4], [u32; 4], bool) {
    (
        [
            f32_bits(s.x),
            f32_bits(s.y),
            f32_bits(s.blur),
            f32_bits(s.spread),
        ],
        color_bits(s.color),
        s.inset,
    )
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn card_body(content: &CardContent, p: &Pal) -> El {
    card_body_unkeyed(content, p).key("tab-preview")
}

/// Anchored in-window fallback card, memoized via `rune::memo` while font metrics are settled.
pub(super) fn fallback_card(
    content: &CardContent,
    p: &Pal,
    anchor: String,
    vertical: bool,
    max_w: f32,
    scale: f32,
) -> El {
    let side = if vertical { Side::Right } else { Side::Bottom };
    let version = rune::text::metrics_stamp().map(|metrics| {
        let mut h = DefaultHasher::new();
        // Hash untrusted strings with SipHash (`DefaultHasher`) instead of `rune::memo`'s built-in hasher.
        (
            content,
            anchor.as_str(),
            vertical,
            f32_bits(max_w),
            f32_bits(scale),
        )
            .hash(&mut h);
        (p.theme, p.generation, p.dark, p.forced, p.readable).hash(&mut h);
        (
            color_bits(p.bg_base),
            color_bits(p.muted),
            color_bits(p.text),
            p.floating.map(shadow_bits),
        )
            .hash(&mut h);
        (
            opencode_ui::style::settled_software(),
            opencode_ui::themes::raised_contrast(),
            opencode_ui::readability::stamp(),
            rune::theme::blends_srgb(),
            metrics,
            rune::text::font_epoch(),
            rune::text::system_fonts_enabled(),
        )
            .hash(&mut h);
        h.finish()
    });
    let build = || {
        card_body_unkeyed(content, p)
            .anchored(anchor, side, Align::Start, ANCHOR_GAP)
            .anchored_round()
            .w(W)
            .max_w(max_w)
            .elevate(p.floating)
    };
    // Omit `.key(...)` inside `build`: `rune::memo` assigns `"tab-preview"` as the root key
    // and folds window `env` (scale, dark mode, contrast, reduced motion, blend, languages).
    match version {
        Some(version) => rune::memo("tab-preview", version, build),
        None => build().key("tab-preview"),
    }
}

fn card_body_unkeyed(content: &CardContent, p: &Pal) -> El {
    col()
        .a11y_hidden()
        .padding(PAD)
        .gap(GAP)
        .radius(6.0)
        .fill(p.bg_base)
        .transition(rune::Transition::none())
        .motion(Spring::NONE)
        .child(
            col()
                .key("header")
                .w_full()
                .max_w(INNER_W)
                .gap(GAP)
                .children((!content.project.is_empty()).then(|| {
                    // Wrap multi-word project names (matching official) and also break unbroken folder/worktree
                    // names mid-word: official `tab-popover.css:55-61` omits `overflow-wrap`, overflowing the 256 px card.
                    text(content.project.clone())
                        .key("project-name")
                        .font(PROJECT)
                        .color(p.muted)
                        .wrap_anywhere()
                }))
                .children((!content.title.is_empty()).then(|| {
                    // Official `tab-popover.css:63-70` sets `overflow-wrap: anywhere` on `[data-slot="title"]`.
                    text(content.title.clone())
                        .key("title")
                        .font(TITLE)
                        .color(p.text)
                        .wrap_anywhere()
                })),
        )
        .children((!content.detail.is_empty()).then(|| {
            row().key("row").w_full().max_w(INNER_W).min_w(0.0).child(
                text(content.detail.clone())
                    .key("detail")
                    .font(PROJECT)
                    .color(p.muted)
                    .wrap_anywhere()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
        }))
        .children(content.server.as_ref().map(|name| {
            text(name.clone())
                .key("server")
                .font(SERVER)
                .color(p.muted)
                .w_full()
                .max_w(INNER_W)
                .truncate()
        }))
}

pub(super) fn resolve_card(
    host: &dyn TabPreviewHost,
) -> Option<(String, String, bool, CardContent)> {
    let (id, anchor, vertical) = resolved_previewed(host)?;
    let card = host.tab_card(id)?;
    // Paths prefer breaking after separators (`<wbr>`, `tab-popover.tsx:124-128`); a single folder
    // name wider than the card still breaks mid-word via `wrap_anywhere` (`tab-popover.css:81-82`).
    let detail = breakable(&card.path);
    Some((
        id.to_owned(),
        anchor,
        vertical,
        CardContent {
            project: card.project,
            title: card.title,
            detail,
            server: card.server,
        },
    ))
}

/// `path` with a break allowed after each separator.
fn breakable(path: &str) -> String {
    // One pass into one pre-sized buffer (no per-char `Vec`): each ASCII separator gains a
    // 3-byte U+200B, and every other `char` (multi-byte included) copies through unchanged.
    let seps = path.bytes().filter(|&b| b == b'/' || b == b'\\').count();
    let mut out = String::with_capacity(path.len() + seps * '\u{200B}'.len_utf8());
    for c in path.chars() {
        out.push(c);
        if c == '/' || c == '\\' {
            out.push('\u{200B}');
        }
    }
    out
}
