//! Optional per-theme Markdown prose color tokens (`markdown-*`) resolved once per [`Pal`]
//! and applied on top of [`crate::style::markdown_style`].
//!
//! Bundled themes define none of these tokens, so built-in appearance stays unchanged and
//! `Pal::markdown` remains `None`. Custom `desktop-theme.json` files and Psychoscript
//! `AddTheme` plugins can set any subset via `v2Overrides` or `overrides` to color timeline
//! and `ui.markdown` elements.

use rune::{Color, Theme};
use rune_kit::MarkdownStyle;

use crate::palette::Pal;

/// Optional `markdown-*` color overrides resolved from a custom or plugin [`Theme`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkdownTokens {
    pub heading: Option<Color>,
    pub strong: Option<Color>,
    pub emphasis: Option<Color>,
    pub list_bullet: Option<Color>,
    pub list_number: Option<Color>,
    pub code: Option<Color>,
    pub code_bg: Option<Color>,
    pub link: Option<Color>,
    pub link_hover: Option<Color>,
    pub quote_text: Option<Color>,
    pub quote_rule: Option<Color>,
    pub rule: Option<Color>,
}

impl MarkdownTokens {
    /// Extracts any configured `markdown-*` color tokens from `theme`.
    /// Returns `None` when none of the tokens are present (the common case for bundled themes).
    pub(crate) fn from_theme(theme: &Theme) -> Option<Self> {
        let heading = theme.try_color("markdown-heading");
        let strong = theme.try_color("markdown-strong");
        let emphasis = theme
            .try_color("markdown-emph")
            .or_else(|| theme.try_color("markdown-emphasis"));
        let list_bullet = theme.try_color("markdown-list-item");
        // Match TUI (`packages/theme/src/tui/syntax.ts`) where `markdown-list-item` colors all list
        // markers when `markdown-list-enumeration` is not separately overridden.
        let list_number = theme.try_color("markdown-list-enumeration").or(list_bullet);
        let code = theme.try_color("markdown-code");
        let code_bg = theme.try_color("markdown-code-background");
        let link = theme.try_color("markdown-link");
        let link_hover = theme.try_color("markdown-link-hover");
        let quote_text = theme
            .try_color("markdown-quote")
            .or_else(|| theme.try_color("markdown-block-quote"));
        let quote_rule = theme.try_color("markdown-quote-rule");
        let rule = theme
            .try_color("markdown-horizontal-rule")
            .or_else(|| theme.try_color("markdown-rule"));
        if heading.is_none()
            && strong.is_none()
            && emphasis.is_none()
            && list_bullet.is_none()
            && list_number.is_none()
            && code.is_none()
            && code_bg.is_none()
            && link.is_none()
            && link_hover.is_none()
            && quote_text.is_none()
            && quote_rule.is_none()
            && rule.is_none()
        {
            return None;
        }
        Some(Self {
            heading,
            strong,
            emphasis,
            list_bullet,
            list_number,
            code,
            code_bg,
            link,
            link_hover,
            quote_text,
            quote_rule,
            rule,
        })
    }
}

/// Applies pre-resolved `markdown-*` theme overrides from `p.markdown` onto `md`,
/// leaving unset elements at the host defaults configured by [`crate::style::markdown_style`].
pub(crate) fn apply(mut md: MarkdownStyle, p: &Pal) -> MarkdownStyle {
    let Some(m) = p.markdown else {
        return md;
    };
    if let Some(c) = m.heading {
        md = md.heading_color(c);
    }
    if let Some(c) = m.strong {
        md = md.strong_color(c);
    }
    if let Some(c) = m.emphasis {
        md = md.emphasis_color(c);
    }
    if let Some(c) = m.list_bullet {
        md = md.list_bullet_color(c);
    }
    if let Some(c) = m.list_number {
        md = md.list_number_color(c);
    }
    if let Some(c) = m.code {
        md = md.inline_code_text(c);
    }
    if let Some(c) = m.code_bg {
        md = md.inline_code_bg(c);
    }
    if let Some(c) = m.link {
        md = md.link(c);
    }
    if let Some(c) = m.link_hover {
        md = md.link_hover(c);
    }
    if let Some(c) = m.quote_text {
        md = md.quote(m.quote_rule.unwrap_or(p.border), 0.5, 8.0, c);
    } else if let Some(c) = m.quote_rule {
        md = md.quote_rule(c);
    }
    if let Some(c) = m.rule {
        md = md.rule(c);
    }
    md
}
