//! The code and diff viewers' colours, text styles and span layering.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use opencode_ui::palette::{Pal, kit};
use rune::{Color, ColorSpan, Span, TextStyle};
use rune_kit::syntax::{Paint, Syntax, SyntaxTheme};

use crate::LINE_H;
use crate::spans::{is_ordered_disjoint_in_bounds, layer_spans_general, sweep_ordered_disjoint};

/// How far in, in mono columns, a line's number starts (`padding-left: 2ch`).
const NUMBER_INSET: f32 = 2.0;

/// A changed line's colours (`session-ui/src/pierre/index.ts:39-65,119-157`).
#[derive(Clone, Copy)]
pub struct DiffTints {
    /// The row and its number cell, laid over the diff's background.
    pub line: Color,
    /// A changed word's fill and text.
    pub word: Color,
    pub word_text: Color,
    pub number: Color,
    pub bar: Color,
}

#[derive(Clone)]
pub struct CodeLook {
    pub dark: bool,
    pub mono: TextStyle,
    pub mono_small: TextStyle,
    pub label: TextStyle,
    pub label_med: TextStyle,
    pub adv: f32,
    pub bg: Color,
    pub header_bg: Color,
    pub text: Color,
    /// Code no token colours (Pierre's `editor.foreground`, the v1 `text-base`): a Markdown or
    /// plain text file's words, and a fold separator's button under the pointer.
    pub plain: Color,
    pub muted: Color,
    pub faint: Color,
    pub border: Color,
    pub border_muted: Color,
    /// An unchanged row under the pointer (Pierre's `lineHoverHighlight: "both"`).
    pub hover: Color,
    pub add: DiffTints,
    pub del: DiffTints,
    pub empty_bg: Color,
    /// A selected row and its number cell, and the number's colour.
    pub selected: Color,
    pub selected_number: Color,
    /// Selected text.
    pub selection: Color,
    pub match_bg: Color,
    pub active_match_bg: Color,
    pub accent: Color,
    pub syntax: SyntaxTheme,
    pub version: u64,
}

fn tint(base: Color, hue: Color, t: f32) -> Color {
    let [a, b] = [base.to_oklab(), hue.to_oklab()];
    Color::from_oklab([0, 1, 2, 3].map(|i| if i == 3 { a[3] } else { a[i] + (b[i] - a[i]) * t }))
}

impl CodeLook {
    #[inline]
    pub fn new(p: &Pal) -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            return crate::core_ops::code_look_new(p);
        }
        #[cfg(not(target_arch = "wasm32"))]
        Self::new_impl(p)
    }

    pub(crate) fn new_impl(p: &Pal) -> Self {
        let k = &kit(p);
        // Desktop draws code on `background-stronger` (session-ui's `--diffs-bg`, `index.ts:33`).
        let bg = p.code_bg;
        let dark = p.dark;
        let d = &p.diff;
        // Pierre's number cell is the computed weight 440 of the page; IBM Plex Mono's Text cut
        // draws every weight below 600 (`app/src/index.css`).
        let mono = TextStyle::new(13.0, 440.0).mono().lh(LINE_H);
        let mono_small = TextStyle::new(11.5, 400.0).mono().lh(16.0);
        let label = TextStyle::new(12.5, 450.0).lh(18.0).tracking(-0.04);
        let label_med = TextStyle::new(12.5, 530.0).lh(18.0).tracking(-0.04);
        let mut h = DefaultHasher::new();
        dark.hash(&mut h);
        for c in [bg, p.text, p.diff_add, p.diff_del, p.info, p.layer1] {
            [c.r, c.g, c.b, c.a].map(f32::to_bits).hash(&mut h);
        }
        (p.theme, p.generation, opencode_i18n::locale().id()).hash(&mut h);
        mono.size.to_bits().hash(&mut h);

        Self {
            dark,
            mono,
            mono_small,
            label,
            label_med,
            adv: 0.6 * mono.size,
            bg,
            header_bg: p.layer1,
            text: p.text,
            plain: p.syntax.parameter,
            muted: p.muted,
            faint: p.faint,
            border: p.border,
            border_muted: p.border_muted,
            hover: d.hover,
            add: DiffTints { line: d.add_row, word: d.add_word, word_text: d.add_word_text, number: d.add_bar, bar: d.add_bar },
            del: DiffTints { line: d.del_row, word: d.del_word, word_text: d.del_word_text, number: d.del_bar, bar: d.del_bar },
            empty_bg: d.empty,
            selected: d.selected,
            selected_number: p.accent,
            // `[data-diff]::selection`: `--timeline-quote-background` (session-ui `pierre/index.ts:76-79`).
            selection: p.timeline_selection,
            match_bg: tint(bg, p.warning, if dark { 0.28 } else { 0.22 }),
            active_match_bg: tint(bg, p.warning, if dark { 0.48 } else { 0.38 }),
            accent: p.info,
            // Desktop colours code with its own theme's `syntax-*` tokens in every theme
            // (`OpenCodeTheme`), the default's included.
            syntax: p.syntax.syntax(SyntaxTheme::from_kit(k), p.diff_add, p.diff_del),
            version: h.finish(),
        }
    }

    /// A line-number cell: Pierre's `[data-column-number]`, 2ch in (`padding-left: 2ch`, room for
    /// the bar), the number right-aligned in at least 3ch (session-ui's
    /// `--diffs-min-number-column-width: 3ch`, `index.ts:331`), then 1ch (`padding-inline: 1ch`).
    #[inline]
    pub fn number_w(&self, digits: u32) -> f32 {
        (NUMBER_INSET + digits.max(3) as f32 + 1.0) * self.adv
    }

    /// Compact 24-byte paint-only [`ColorSpan`]s when a line carries only syntax foreground
    /// colours (`bgs.is_empty()`, `word.is_none()`, and no `Syntax::Heading` bold token); returns
    /// `None` when full 92-byte [`Span`]s are needed.
    #[inline]
    pub fn color_spans(
        &self,
        len: usize,
        highlights: &[(Range<usize>, Paint)],
        bgs: &[(Range<usize>, Color)],
        word: Option<(Color, Color)>,
    ) -> Option<Vec<ColorSpan>> {
        #[cfg(target_arch = "wasm32")]
        {
            return crate::core_ops::code_look_color_spans(self, len, highlights, bgs, word);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.color_spans_impl(len, highlights, bgs, word)
    }

    pub(crate) fn color_spans_impl(
        &self,
        len: usize,
        highlights: &[(Range<usize>, Paint)],
        bgs: &[(Range<usize>, Color)],
        word: Option<(Color, Color)>,
    ) -> Option<Vec<ColorSpan>> {
        if !bgs.is_empty() || word.is_some() {
            return None;
        }
        if highlights.is_empty() {
            return Some(Vec::new());
        }
        if !is_ordered_disjoint_in_bounds(len, highlights)
            || highlights.iter().any(|(_, p)| *p == Paint::Kind(Syntax::Heading))
        {
            return None;
        }
        let mut out = Vec::with_capacity(highlights.len());
        for (r, paint) in highlights {
            out.push(ColorSpan::new(r.start as u32, r.end as u32, self.syntax.paint(*paint)));
        }
        Some(out)
    }

    /// Single-allocation `PackedSpan -> Rc<[ColorSpan]>` fast path for untabbed, untruncated
    /// lines without background highlights or word-diff overrides (`None` falls back to full
    /// [`Self::spans`] layering).
    #[inline]
    pub fn chunk_color_spans(
        &self,
        chunk: Option<&crate::HighlightChunk>,
        offset: usize,
        len: usize,
    ) -> Option<Rc<[ColorSpan]>> {
        #[cfg(target_arch = "wasm32")]
        {
            return crate::core_ops::code_look_chunk_color_spans(self, chunk, offset, len);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.chunk_color_spans_impl(chunk, offset, len)
    }

    pub(crate) fn chunk_color_spans_impl(
        &self,
        chunk: Option<&crate::HighlightChunk>,
        offset: usize,
        len: usize,
    ) -> Option<Rc<[ColorSpan]>> {
        match chunk {
            Some(ch) => ch.line_color_spans(offset, len, &self.syntax),
            None => Some(crate::highlight::empty_color_spans()),
        }
    }

    /// `highlights` coloured, with `bgs` (word changes, find matches) under them: a Markdown
    /// heading in Desktop's bold mono (its highlight theme's `title`, weight 700). A changed
    /// word (`word`, its fill and text colour) takes that colour over its syntax colour, as
    /// session-ui's `[data-diff-span] { color: … !important }` does (`index.ts:148-157`).
    #[inline]
    pub fn spans(
        &self,
        len: usize,
        highlights: &[(Range<usize>, Paint)],
        bgs: &[(Range<usize>, Color)],
        word: Option<(Color, Color)>,
    ) -> Vec<Span> {
        #[cfg(target_arch = "wasm32")]
        {
            return crate::core_ops::code_look_spans(self, len, highlights, bgs, word);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.spans_impl(len, highlights, bgs, word)
    }

    pub(crate) fn spans_impl(
        &self,
        len: usize,
        highlights: &[(Range<usize>, Paint)],
        bgs: &[(Range<usize>, Color)],
        word: Option<(Color, Color)>,
    ) -> Vec<Span> {
        if highlights.is_empty() && bgs.is_empty() {
            return Vec::new();
        }
        if is_ordered_disjoint_in_bounds(len, highlights) && is_ordered_disjoint_in_bounds(len, bgs)
        {
            return sweep_ordered_disjoint(highlights, bgs, |a, b, paint, bg| {
                let color = match word {
                    Some((fill, ink)) if bg == Some(fill) => Some(ink),
                    _ => paint.map(|p| self.syntax.paint(p)),
                };
                let weight = (paint == Some(Paint::Kind(Syntax::Heading))).then_some(700.0);
                Span {
                    color,
                    bg,
                    weight,
                    ..Span::new(a, b)
                }
            });
        }
        let syntax: Vec<(Range<usize>, Color)> = highlights
            .iter()
            .map(|(r, p)| (r.clone(), self.syntax.paint(*p)))
            .collect();
        let mut spans = layer_spans_general(len, &syntax, bgs);
        for (r, _) in highlights
            .iter()
            .filter(|(_, p)| *p == Paint::Kind(Syntax::Heading))
        {
            for sp in spans
                .iter_mut()
                .filter(|sp| r.start <= sp.start as usize && sp.end as usize <= r.end)
            {
                sp.weight = Some(700.0);
            }
        }
        if let Some((fill, ink)) = word {
            for sp in spans.iter_mut().filter(|sp| sp.bg == Some(fill)) {
                sp.color = Some(ink);
            }
        }
        spans
    }
}
