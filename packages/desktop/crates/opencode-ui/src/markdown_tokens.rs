//! Optional per-theme Markdown prose color tokens (`markdown-*`) applied on top of
//! [`crate::style::markdown_style`].
//!
//! Bundled themes define none of these tokens, so built-in appearance stays unchanged. Custom
//! `desktop-theme.json` files and Psychoscript `AddTheme` plugins can set any subset via
//! `v2Overrides` or `overrides` to color timeline Markdown elements.

use rune::Color;
use rune_kit::MarkdownStyle;

use crate::palette::{Pal, token};

fn opt(dark: bool, primary: &str, alias: Option<&str>) -> Option<Color> {
    token(dark, primary).or_else(|| alias.and_then(|name| token(dark, name)))
}

/// Applies optional `markdown-*` theme tokens from the active custom or plugin theme to `md`,
/// leaving unset elements at the host defaults configured by [`crate::style::markdown_style`].
pub(crate) fn apply(mut md: MarkdownStyle, p: &Pal) -> MarkdownStyle {
    if p.theme == 0 {
        return md;
    }
    let dark = p.dark;
    if let Some(c) = token(dark, "markdown-heading") {
        md = md.heading_color(c);
    }
    if let Some(c) = token(dark, "markdown-strong") {
        md = md.strong_color(c);
    }
    if let Some(c) = token(dark, "markdown-code") {
        md = md.inline_code_text(c);
    }
    if let Some(c) = token(dark, "markdown-code-background") {
        md = md.inline_code_bg(c);
    }
    if let Some(c) = token(dark, "markdown-link") {
        md = md.link(c);
    }
    if let Some(c) = token(dark, "markdown-link-hover") {
        md = md.link_hover(c);
    }
    let quote_text = opt(dark, "markdown-quote", Some("markdown-block-quote"));
    let quote_rule = token(dark, "markdown-quote-rule");
    if quote_text.is_some() || quote_rule.is_some() {
        md = md.quote(quote_rule.unwrap_or(p.border), 0.5, 8.0, quote_text.unwrap_or(p.muted));
    }
    if let Some(c) = opt(dark, "markdown-horizontal-rule", Some("markdown-rule")) {
        md = md.rule(c);
    }
    md
}
