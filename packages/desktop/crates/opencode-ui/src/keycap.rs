//! Compact Square keycaps (`opencode_ui::keycap`): one shared keycap primitive for command
//! palettes, menus, sidebar rows, composer/dock hints, Settings › Shortcuts, and the key-sequence
//! HUD.
//!
//! Single-character and single-symbol keys (`⌘`, `⌥`, `⇧`, `⌃`, `↑`, `↓`, `` ` ``, `,`, `B`, `1`)
//! render as exact squares (`18×18` at [`Size::Md`], `15×15` at [`Size::Sm`]) so modifier columns
//! align vertically down lists. Multi-character labels (`Esc`, `Tab`, `Ctrl`, `Shift`, `F12`, or
//! multi-stroke tokens like `⌘K`) expand horizontally with symmetric padding.

use std::cell::Cell;

use rune::{Color, Direction, El, Family, OpticalSize, TextStyle, row, text};

use crate::metrics_cache::StampCache;
use crate::palette::Pal;

/// Label typography for [`Size::Md`] (`18×18`): 11 pt weight 530, tabular/lining figures.
pub const LABEL_MD: TextStyle = TextStyle::new(11.0, 530.0)
    .lh(11.0)
    .tracking(0.05)
    .features("\"tnum\", \"lnum\"");

/// Label typography for [`Size::Sm`] (`15×15`): 10 pt weight 530, tabular/lining figures.
pub const LABEL_SM: TextStyle = TextStyle::new(10.0, 530.0)
    .lh(10.0)
    .tracking(0.05)
    .features("\"tnum\", \"lnum\"");

/// How far horizontal optical centering leans from a glyph's ink bounds toward its centre of mass
/// (helps asymmetric directional symbols like `←`, `→`, `⇥`, `⌫`).
const HORIZONTAL_PULL: f32 = 0.3;

/// Maximum number of resolved single-glyph offsets kept per thread before pruning stale stamps.
const OPTICAL_CACHE_CAP: usize = 256;

/// Maximum number of resolved multi-glyph badge offsets kept per thread before pruning stale stamps.
const BADGE_CACHE_CAP: usize = 128;

/// Longest UTF-8 badge label stored inline in [`BADGE_CACHE`] (covers `×N` and folded counts
/// without allocating on lookup; longer labels measure uncached).
const BADGE_LABEL_MAX: usize = 24;

#[inline]
fn canon_f32_bits(x: f32) -> u32 {
    if x == 0.0 {
        0
    } else if x.is_nan() {
        f32::NAN.to_bits()
    } else {
        x.to_bits()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum OpticalSizeKey {
    Auto,
    FontDefault,
    Fixed(u32),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct StyleKey {
    size_bits: u32,
    weight_bits: u32,
    family: Family,
    line_height_bits: u32,
    tracking_bits: u32,
    variations: &'static str,
    features: &'static str,
    optical_size: OpticalSizeKey,
    italic: bool,
}

impl From<TextStyle> for StyleKey {
    #[inline]
    fn from(style: TextStyle) -> Self {
        let TextStyle {
            size,
            weight,
            family,
            line_height,
            tracking,
            variations,
            features,
            optical_size,
            italic,
        } = style;
        Self {
            size_bits: canon_f32_bits(size),
            weight_bits: canon_f32_bits(weight),
            family,
            line_height_bits: canon_f32_bits(line_height),
            tracking_bits: canon_f32_bits(tracking),
            variations,
            features,
            optical_size: match optical_size {
                OpticalSize::Auto => OpticalSizeKey::Auto,
                OpticalSize::FontDefault => OpticalSizeKey::FontDefault,
                OpticalSize::Fixed(pt) => OpticalSizeKey::Fixed(canon_f32_bits(pt)),
            },
            italic,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct OpticalKey {
    ch: char,
    scale_bits: u32,
    style: StyleKey,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct BadgeKey {
    len: u8,
    bytes: [u8; BADGE_LABEL_MAX],
    scale_bits: u32,
    style: StyleKey,
}

impl BadgeKey {
    fn new(label: &str, scale: f32, style: TextStyle) -> Option<Self> {
        let src = label.as_bytes();
        if src.len() > BADGE_LABEL_MAX {
            return None;
        }
        let mut bytes = [0u8; BADGE_LABEL_MAX];
        bytes[..src.len()].copy_from_slice(src);
        Some(Self {
            len: src.len() as u8,
            bytes,
            scale_bits: canon_f32_bits(scale),
            style: StyleKey::from(style),
        })
    }
}

thread_local! {
    /// Backing pixel scale text is laid out at this frame (`Cx::env().scale`).
    static SCALE: Cell<f32> = const { Cell::new(2.0) };
    /// Bounded cache of resolved single-glyph [`optical_offset`] shifts keyed on Rune's active
    /// measurement stamp (which already tracks font collection, fallbacks, and text language),
    /// glyph, display scale, and canonicalized [`TextStyle`].
    static OPTICAL_CACHE: StampCache<OpticalKey, (f32, f32), OPTICAL_CACHE_CAP> =
        const { StampCache::new() };
    /// Bounded cache of resolved multi-glyph [`badge_optical_offset`] shifts, shared by compact
    /// badges (such as sidebar folded counts and Code Mode `×N` repeat badges).
    static BADGE_CACHE: StampCache<BadgeKey, (f32, f32), BADGE_CACHE_CAP> =
        const { StampCache::new() };
}

fn clear_optical_cache_on_rest() {
    OPTICAL_CACHE.try_with(StampCache::clear).ok();
}

fn clear_badge_cache_on_rest() {
    BADGE_CACHE.try_with(StampCache::clear).ok();
}

/// Records the window's backing pixel scale for baseline-accurate optical glyph centering.
pub fn set_scale(scale: f32) {
    if scale.is_finite() && scale > 0.0 {
        SCALE.set(scale);
    }
}

/// Keycap scale preset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Size {
    /// `15×15` single-key square (`px 4` multi-char), `r 3.5`, `gap 2.5`, `10/530` label.
    /// Used in compact `24 pt` toolbar pills, `/` slash suggestions, tooltips, and `1`–`9` badges.
    Sm,
    /// `18×18` single-key square (`px 5` multi-char), `r 4.0`, `gap 3.0`, `11/530` label.
    /// Used in command palettes, menus, sidebar rows, Settings › Shortcuts, and the sequence HUD.
    #[default]
    Md,
}

impl Size {
    /// `(side, multi_pad_x, corner_radius, gap, font)`.
    #[inline]
    pub const fn metrics(self) -> (f32, f32, f32, f32, TextStyle) {
        match self {
            Self::Sm => (15.0, 4.0, 3.5, 2.5, LABEL_SM),
            Self::Md => (18.0, 5.0, 4.0, 3.0, LABEL_MD),
        }
    }

    /// Square side / height in points.
    #[inline]
    pub const fn height(self) -> f32 {
        self.metrics().0
    }

    /// Inter-keycap gap in points.
    #[inline]
    pub const fn gap(self) -> f32 {
        self.metrics().3
    }

    /// Label `TextStyle` for this size.
    #[inline]
    pub const fn font(self) -> TextStyle {
        self.metrics().4
    }
}

/// Surface and ink tone for the surface a keycap sits on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tone {
    /// Resting row, dialog, card, or toolbar surface.
    #[default]
    Row,
    /// Highlighted or selected row (`lit == true`), lifting fill alpha and glyph contrast.
    Selected,
    /// Subtle inline or continuation key (`KeySequenceHint` continuations, button-in-button hints).
    Quiet,
    /// Transparent fill with an inset hairline outline (picked question-dock `1`–`9` badge).
    Outline,
}

/// Translucent background fill for `tone` derived from `p.text` so custom warm/cool themes keep a
/// single neutral hue temperature and caps brighten cleanly over hovered surfaces.
#[inline]
pub fn fill(p: &Pal, tone: Tone) -> Color {
    let glass = crate::glass::is_active();
    match tone {
        Tone::Row => p.text.alpha(match (glass, p.dark) { (true, true) => 0.16, (true, false) => 0.10, (false, true) => 0.082, (false, false) => 0.062 }),
        Tone::Selected => p.text.alpha(match (glass, p.dark) { (true, true) => 0.22, (true, false) => 0.15, (false, true) => 0.135, (false, false) => 0.098 }),
        Tone::Quiet => p.text.alpha(match (glass, p.dark) { (true, true) => 0.10, (true, false) => 0.07, (false, true) => 0.05, (false, false) => 0.04 }),
        Tone::Outline => Color::TRANSPARENT,
    }
}

/// Foreground glyph ink for `tone`.
#[inline]
pub fn ink(p: &Pal, tone: Tone) -> Color {
    match tone {
        Tone::Row | Tone::Outline => p.muted,
        Tone::Selected => p.text,
        Tone::Quiet => p.faint,
    }
}

#[inline]
fn single_char(s: &str) -> Option<char> {
    let mut chars = s.chars();
    let ch = chars.next()?;
    chars.next().is_none().then_some(ch)
}

#[inline]
fn is_at_most_one_char(s: &str) -> bool {
    if s.is_ascii() {
        s.len() <= 1
    } else {
        let mut chars = s.chars();
        chars.next();
        chars.next().is_none()
    }
}

fn scaled_style(style: TextStyle, factor: f32) -> TextStyle {
    let optical_size = match style.optical_size {
        OpticalSize::Auto => OpticalSize::Fixed(style.size),
        other => other,
    };
    TextStyle {
        size: style.size * factor,
        line_height: style.line_height * factor,
        tracking: style.tracking * factor,
        optical_size,
        ..style
    }
}

fn measure_badge_offset(label: &str, style: TextStyle, scale: f32) -> Option<((f32, f32), bool)> {
    let ink = rune::text::ink(label, style)?;
    let (w, h) = rune::text::measure(label, &[], style, None);
    let f = scale / 8.0;
    let at_scale = scaled_style(style, f);
    // Keep 8× oversampled ink bounds so 1× antialiasing fringes (such as sub-pixel digit
    // overshoot) do not quantize the centre to whole pixels; use the device-scale raster only for
    // the coverage-weighted baseline rounding delta, matching `measured_optical_offset`.
    let (baseline, both_ink_present) = match rune::text::ink(label, at_scale) {
        Some(coarse) => (coarse.mass[1] / f - ink.mass[1], true),
        None => (0.0, false),
    };
    let [cx, cy] = ink.centre();
    let snap = |v: f32| (v * scale).round() / scale;
    Some(((snap(w / 2.0 - cx), snap(h / 2.0 - (cy + baseline))), both_ink_present))
}

/// Optical `(dx, dy)` shift in points centering a multi-glyph badge label's rendered glyph ink
/// inside its laid-out text box at [`crate::scroller::device_scale`].
///
/// Unlike [`optical_offset`], this skips single-glyph punctuation clamping and horizontal
/// centre-of-mass bias so compact badges such as `×N` and folded section counts sit centered on
/// their full ink bounds. Labels up to 24 UTF-8 bytes are cached per thread under
/// [`rune::text::metrics_stamp`] (bypassed when either `rune::text::ink` call returns `None`) and
/// released on thread rest.
pub fn badge_optical_offset(label: &str, style: TextStyle) -> (f32, f32) {
    let scale = crate::scroller::device_scale().max(1.0);
    let Some(key) = BadgeKey::new(label, scale, style) else {
        return measure_badge_offset(label, style, scale).map_or((0.0, 0.0), |(off, _)| off);
    };
    BADGE_CACHE
        .try_with(|cache| {
            cache.get_or_measure(key, clear_badge_cache_on_rest, || {
                measure_badge_offset(label, style, scale)
            })
        })
        .unwrap_or_else(|_| measure_badge_offset(label, style, scale).map(|(off, _)| off))
        .unwrap_or((0.0, 0.0))
}

fn measured_optical_offset(upper: &str, style: TextStyle, scale: f32) -> ((f32, f32), bool) {
    let ratio = style.size / 11.0;
    let Some(ink) = rune::text::ink(upper, style) else {
        return (fallback_offset(upper, ratio), false);
    };
    let (w, h) = rune::text::measure(upper, &[], style, None);
    let f = scale / 8.0;
    let at_scale = scaled_style(style, f);
    let (baseline, both_ink_present) = match rune::text::ink(upper, at_scale) {
        Some(coarse) => (coarse.mass[1] / f - ink.mass[1], true),
        None => (0.0, false),
    };
    let [cx, cy] = ink.centre();
    let x = match upper {
        "↑" | "↓" => cx,
        _ => ink.optical(HORIZONTAL_PULL)[0],
    };
    let dx = w / 2.0 - x;
    let raw_dy = h / 2.0 - (cy + baseline);
    let dy = match upper {
        "," | "." | ";" => raw_dy.clamp(-1.25 * ratio, 0.0),
        "'" | "\"" => raw_dy.clamp(0.0, 1.75 * ratio),
        _ => raw_dy,
    };
    let snap = |v: f32| (v * scale).round() / scale;
    ((snap(dx), snap(dy)), both_ink_present)
}

/// Optical `(dx, dy)` shift in points so single-glyph keys (`\``, `⌃`, `~`, `-`, `⏎`, `⇧`, `,`,
/// `'`, arrows) sit visually centered inside their square cap.
///
/// Baseline punctuation (`,`, `.`, `;`) and ceiling quotes (`'`, `"`) clamp their shift so `,`
/// lifts off the floor without reading as `'`, and `.` lifts without reading as `·`.
///
/// Resolved shifts are cached per thread under [`rune::text::metrics_stamp`] (bypassed when no
/// stable stamp is available, the stamp shifts mid-call, or either `rune::text::ink` call returns
/// `None`) and released on thread rest.
pub fn optical_offset(upper: &str, style: TextStyle) -> (f32, f32) {
    let Some(ch) = single_char(upper).filter(|c| !c.is_whitespace()) else {
        return (0.0, 0.0);
    };
    let scale = SCALE.get();
    let key = OpticalKey {
        ch,
        scale_bits: canon_f32_bits(scale),
        style: StyleKey::from(style),
    };
    OPTICAL_CACHE
        .try_with(|cache| {
            cache.get_or_measure(key, clear_optical_cache_on_rest, || {
                Some(measured_optical_offset(upper, style, scale))
            })
        })
        .unwrap_or_else(|_| Some(measured_optical_offset(upper, style, scale).0))
        .unwrap_or((0.0, 0.0))
}

fn fallback_offset(upper: &str, ratio: f32) -> (f32, f32) {
    let dy = match upper {
        "`" => 3.5,
        "⌃" | "^" => 2.0,
        "'" | "\"" => 1.75,
        "⏎" | "↵" | "⇧" => 0.5,
        "←" | "→" | "[" | "]" | "/" | "\\" | "-" => -0.5,
        "+" | "=" => -0.75,
        "~" | ":" => -1.0,
        "," | "." | ";" => -1.25,
        _ => 0.0,
    };
    (0.0, dy * ratio)
}

/// Renders a single keycap (`"⌘"`, `"`"`, `"Esc"`, `"Ctrl"`).
pub fn cap(p: &Pal, label: &str, size: Size, tone: Tone) -> El {
    let (side, pad, radius, _, font) = size.metrics();
    let (glyph, dx, dy, single) = if let &[byte] = label.as_bytes()
        && byte.is_ascii()
    {
        let buf = [byte.to_ascii_uppercase()];
        // A single ASCII byte is always valid UTF-8.
        let upper = std::str::from_utf8(&buf).unwrap_or(label);
        let (dx, dy) = optical_offset(upper, font);
        (text(upper), dx, dy, true)
    } else if label.is_empty() {
        (text(""), 0.0, 0.0, true)
    } else if label.is_ascii() && label.len() <= 32 {
        let mut buf = [0u8; 32];
        for (dst, &src) in buf.iter_mut().zip(label.as_bytes()) {
            *dst = src.to_ascii_uppercase();
        }
        // All bytes are ASCII, so UTF-8 validation always succeeds.
        let upper = std::str::from_utf8(&buf[..label.len()]).unwrap_or(label);
        (text(upper), 0.0, 0.0, false)
    } else if label.is_ascii() {
        (text(label.to_ascii_uppercase()), 0.0, 0.0, false)
    } else {
        let upper = label.to_uppercase();
        let (dx, dy) = optical_offset(&upper, font);
        let single = is_at_most_one_char(&upper);
        (text(upper), dx, dy, single)
    };
    let glyph = glyph.font(font).color(ink(p, tone)).offset(dx, dy);
    let box_el = if single {
        row().w(side).h(side)
    } else {
        row().h(side).min_w(side).px(pad)
    };
    let box_el = box_el.center().radius(radius).fill(fill(p, tone)).child(glyph);
    if tone == Tone::Outline {
        box_el.box_shadow(Pal::ring_in(p.q.border_strong))
    } else if p.forced {
        box_el.box_shadow(Pal::ring_in(p.border))
    } else if crate::glass::is_active() {
        box_el.box_shadow(Pal::ring_in(if tone == Tone::Selected { p.border } else { p.border_muted }))
    } else {
        box_el
    }
}

/// Renders a left-to-right chord of keycaps (`["⌥", "⌘", "B"]`, `["Ctrl", "Shift", "P"]`).
#[inline]
pub fn chord<I, S>(p: &Pal, caps: I, size: Size, tone: Tone) -> El
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = caps.into_iter();
    chord_inner(size, &mut || iter.next().map(|c| cap(p, c.as_ref(), size, tone)))
}

fn chord_inner(size: Size, next: &mut dyn FnMut() -> Option<El>) -> El {
    let mut r = row().dir(Direction::Ltr).gap(size.gap()).center_y();
    while let Some(el) = next() {
        r = r.child(el);
    }
    r
}

/// Exact laid-out width in points of a single [`cap`].
pub fn cap_width(label: &str, size: Size) -> f32 {
    let (side, pad, _, _, font) = size.metrics();
    if label.is_ascii() {
        if label.len() <= 1 {
            return side;
        }
        let mut buf = [0u8; 32];
        if label.len() <= buf.len() {
            for (dst, &src) in buf.iter_mut().zip(label.as_bytes()) {
                *dst = src.to_ascii_uppercase();
            }
            // All bytes are ASCII, so UTF-8 validation always succeeds.
            let upper = std::str::from_utf8(&buf[..label.len()]).unwrap_or(label);
            return (rune::text::measure(upper, &[], font, None).0 + 2.0 * pad).max(side);
        }
    } else if let Some(ch) = single_char(label) {
        let mut up = ch.to_uppercase();
        if up.next().is_some() && up.next().is_none() {
            return side;
        }
    }
    let upper = label.to_uppercase();
    if is_at_most_one_char(&upper) {
        side
    } else {
        (rune::text::measure(&upper, &[], font, None).0 + 2.0 * pad).max(side)
    }
}

/// Exact laid-out width in points of [`chord`], used by palette and composer truncation math.
#[inline]
pub fn chord_width<S: AsRef<str>>(caps: &[S], size: Size) -> f32 {
    chord_width_inner(caps.len(), &|i: usize| caps[i].as_ref(), size)
}

fn chord_width_inner<'a>(len: usize, at: &dyn Fn(usize) -> &'a str, size: Size) -> f32 {
    if len == 0 {
        return 0.0;
    }
    let mut total = 0.0;
    for i in 0..len {
        total += cap_width(at(i), size);
    }
    total + size.gap() * (len - 1) as f32
}

#[inline(never)]
fn for_each_label_token<'a>(keys: &'a str, visit: &mut dyn FnMut(&'a str)) {
    let trimmed = keys.trim();
    if trimmed.is_empty() {
        return;
    }
    if trimmed.contains(' ') {
        for tok in trimmed.split_whitespace() {
            visit(tok);
        }
        return;
    }
    if trimmed.len() > 1 && trimmed.contains('+') {
        let mut rest = trimmed;
        while let Some((head, tail)) = rest.split_once('+') {
            if !head.is_empty() {
                visit(head);
            }
            if tail == "+" {
                visit("+");
                return;
            }
            rest = tail;
        }
        if !rest.is_empty() {
            visit(rest);
        }
        return;
    }
    // Peel macOS modifier glyphs (`⌃`, `⌥`, `⇧`, `⌘`) into individual caps ahead of the key.
    let mut rest = trimmed;
    while let Some(ch) = rest.chars().next() {
        if matches!(ch, '⌃' | '⌥' | '⇧' | '⌘') {
            let len = ch.len_utf8();
            visit(&rest[..len]);
            rest = &rest[len..];
            if rest.is_empty() {
                return;
            }
        } else {
            break;
        }
    }
    if !rest.is_empty() {
        visit(rest);
    }
}

/// Splits a pre-formatted shortcut display string (`"Ctrl+Shift+N"`, `"⇧⌘T"`, `"Ctrl+K Ctrl+C"`)
/// into individual keycap tokens so legacy string callers still render Compact Square keycaps.
pub fn split_label(keys: &str) -> Vec<String> {
    let mut out = Vec::new();
    for_each_label_token(keys, &mut |tok| out.push(tok.to_owned()));
    out
}

/// Renders a pre-formatted shortcut label string (`"⇧⌘P"`, `"Ctrl+Shift+P"`) as keycaps.
pub fn from_label(p: &Pal, keys: &str, size: Size, tone: Tone) -> El {
    let mut r = Some(row().dir(Direction::Ltr).gap(size.gap()).center_y());
    for_each_label_token(keys, &mut |tok| {
        if let Some(cur) = r.take() {
            r = Some(cur.child(cap(p, tok, size, tone)));
        }
    });
    r.unwrap_or_else(row)
}
