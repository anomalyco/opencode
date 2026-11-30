//! Safe inline-style and tag-attribute helpers for the static HTML preview.
//!
//! Never executes CSS selectors or rules; extracts only bounded visibility, vertical margin,
//! and basic text-emphasis hints from inline `style` attributes, ignoring all other properties.

use rune::TextStyle;

use super::RunKind;

const MAX_MARGIN: f32 = 128.0;

#[derive(Clone, Copy, Default)]
pub(super) struct Inline {
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
    pub link: bool,
    pub underline: bool,
    pub mark: bool,
    pub pre: bool,
    pub hidden: bool,
}

#[derive(Default)]
pub(super) struct StyleHints {
    pub display_none: bool,
    pub display_block: bool,
    pub visibility: Option<bool>,
    pub margin_top: Option<f32>,
    pub margin_bottom: Option<f32>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
}

pub(super) fn is_html_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{000c}')
}

pub(super) fn is_skipped_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script" | "style" | "template" | "noscript" | "head" | "title" | "meta" | "link" | "base"
            | "svg" | "math" | "canvas" | "iframe" | "frame" | "frameset" | "noframes" | "object"
            | "embed" | "applet" | "audio" | "video" | "picture" | "source" | "track" | "param"
            | "map" | "area" | "img" | "form" | "input" | "button" | "select" | "option"
            | "optgroup" | "textarea" | "datalist" | "fieldset" | "legend" | "colgroup" | "col"
    )
}

fn strip_important(val: &str) -> &str {
    let trimmed = val.trim();
    if trimmed.len() >= 10 && trimmed[trimmed.len() - 10..].eq_ignore_ascii_case("!important") {
        trimmed[..trimmed.len() - 10].trim_end()
    } else {
        trimmed
    }
}

fn parse_px(val: &str) -> Option<f32> {
    let val = val.trim();
    let px = if val == "0" {
        0.0
    } else if val.len() >= 2 && val[val.len() - 2..].eq_ignore_ascii_case("px") {
        val[..val.len() - 2].trim().parse::<f32>().ok()?
    } else {
        return None;
    };
    (px.is_finite() && px >= 0.0).then(|| px.min(MAX_MARGIN))
}

fn matches_any_ci(val: &str, candidates: &[&str]) -> bool {
    candidates.iter().any(|c| val.eq_ignore_ascii_case(c))
}

pub(super) fn parse_inline_style(attr: Option<&str>) -> StyleHints {
    let mut hints = StyleHints::default();
    let Some(raw) = attr else { return hints };
    for decl in raw.split(';') {
        let Some((k, v)) = decl.split_once(':') else { continue };
        let key = k.trim();
        let val = strip_important(v);
        if key.eq_ignore_ascii_case("display") {
            if val.eq_ignore_ascii_case("none") {
                hints.display_none = true;
                return hints;
            }
            if matches_any_ci(val, &["block", "flex", "grid", "list-item", "table"]) {
                hints.display_block = true;
            }
        } else if key.eq_ignore_ascii_case("visibility") {
            if matches_any_ci(val, &["hidden", "collapse"]) {
                hints.visibility = Some(false);
            } else if val.eq_ignore_ascii_case("visible") {
                hints.visibility = Some(true);
            }
        } else if key.eq_ignore_ascii_case("margin-top") {
            hints.margin_top = parse_px(val).or(hints.margin_top);
        } else if key.eq_ignore_ascii_case("margin-bottom") {
            hints.margin_bottom = parse_px(val).or(hints.margin_bottom);
        } else if key.eq_ignore_ascii_case("font-weight") {
            if matches_any_ci(val, &["bold", "bolder"]) {
                hints.bold = Some(true);
            } else if matches_any_ci(val, &["normal", "lighter"]) {
                hints.bold = Some(false);
            } else if let Ok(n) = val.parse::<u16>() {
                if (600..=1000).contains(&n) {
                    hints.bold = Some(true);
                } else if (1..600).contains(&n) {
                    hints.bold = Some(false);
                }
            }
        } else if key.eq_ignore_ascii_case("font-style") {
            if matches_any_ci(val, &["italic", "oblique"]) {
                hints.italic = Some(true);
            } else if val.eq_ignore_ascii_case("normal") {
                hints.italic = Some(false);
            }
        } else if matches_any_ci(key, &["text-decoration", "text-decoration-line"]) {
            if val.eq_ignore_ascii_case("none") {
                hints.underline = Some(false);
            } else if val.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("underline")) {
                hints.underline = Some(true);
            }
        }
    }
    hints
}

pub(super) fn apply_style_inline(mut i: Inline, hints: &StyleHints) -> Inline {
    if let Some(visible) = hints.visibility {
        i.hidden = !visible;
    }
    if let Some(bold) = hints.bold {
        i.bold = bold;
    }
    if let Some(italic) = hints.italic {
        i.italic = italic;
    }
    if let Some(underline) = hints.underline {
        i.underline = underline;
    }
    i
}

pub(super) fn apply_inline_tag(mut i: Inline, tag: &str, has_href: bool) -> Inline {
    match tag {
        "strong" | "b" | "dt" | "summary" | "th" => i.bold = true,
        "em" | "i" | "cite" | "var" | "dfn" | "address" => i.italic = true,
        "code" | "samp" | "kbd" | "tt" => i.mono = true,
        "a" if has_href => i.link = true,
        "u" | "ins" => i.underline = true,
        "mark" => i.mark = true,
        _ => {}
    }
    i
}

pub(super) fn heading_style(tag: &str) -> (TextStyle, f32, f32, RunKind) {
    match tag {
        "h1" => (TextStyle::new(22.0, 650.0).lh(30.0), 20.0, 8.0, RunKind::Normal),
        "h2" => (TextStyle::new(18.0, 600.0).lh(25.0), 18.0, 6.0, RunKind::Normal),
        "h3" => (TextStyle::new(15.5, 600.0).lh(22.0), 14.0, 6.0, RunKind::Normal),
        "h4" => (TextStyle::new(14.0, 600.0).lh(20.0), 12.0, 4.0, RunKind::Normal),
        "h5" => (TextStyle::new(13.0, 600.0).lh(19.0), 10.0, 4.0, RunKind::Normal),
        _ => (TextStyle::new(12.5, 600.0).lh(18.0), 10.0, 4.0, RunKind::Muted),
    }
}
