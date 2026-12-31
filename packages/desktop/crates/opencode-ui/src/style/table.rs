//! Markdown table surface and layout configuration for [`super::markdown_style`].

use rune::{Color, TextStyle};
use rune_kit::MarkdownStyle;

use crate::palette::Pal;
use crate::readability::{TableColumns, TableLook, TableWidth};

/// Configures Markdown tables for the active [`TableLook`], [`TableColumns`], and [`TableWidth`].
///
/// The default (`ConsoleV2`) keeps OpenCode's tactile `layer_01` Console tray
/// (`packages/session-ui/src/components/markdown.css`) while removing the double parallel outer
/// border (fill contrast defines the 3 pt bezel; one crisp 0.5 pt inner ring frames the concentric
/// `bg_base` body card), keeping 18 pt wrapped leading, sizing columns by [`TableColumns`]
/// (`Optimal` by default), letting narrow tables hug their content, respecting column alignment,
/// fading scrolling edges per [`crate::readability::TableFade`] (`24 pt` by default), and leaving
/// row hover off for read-only text.
pub(super) fn apply_table_look(md: MarkdownStyle, p: &Pal, k: &rune_kit::Kit) -> MarkdownStyle {
    let body_font = TextStyle { weight: 440.0, tracking: -0.04, ..k.ty.ui_compact }.lh(18.0);
    let hug = crate::readability::table_hug();
    let fade = crate::readability::table_fade().points();
    let shrink = match crate::readability::table_columns() {
        TableColumns::Proportional => rune_kit::TableShrink::Proportional,
        TableColumns::WidestFirst => rune_kit::TableShrink::WidestFirst,
        TableColumns::Optimal => rune_kit::TableShrink::Optimal,
    };
    let bleed = match crate::readability::table_width() {
        TableWidth::Auto => rune_kit::TableBleed::EndFirst,
        TableWidth::Column | TableWidth::BleedRight | TableWidth::BleedSymmetric => {
            rune_kit::TableBleed::Symmetric
        }
    };
    let shared = |md: MarkdownStyle, header_pad_y: f32| {
        md.table_rules(p.border_muted)
            .table_header_text(p.muted)
            .table_header_pad(12.0, header_pad_y)
            .table_cell_padding(12.0, 9.0)
            .table_font(body_font)
            .table_tabular_figures(true)
            .table_shrink(shrink)
            .table_bleed(bleed)
            .table_margin(16.0, 16.0)
            .table_fade(fade)
    };
    let editorial = |md: MarkdownStyle, header_pad_y: f32| {
        shared(md, header_pad_y)
            .table_header_weight(520.0)
            .table_full_width(!hug)
            .table_column_align(true)
            .table_row_hover(None)
    };
    let (glass, soft) = (crate::glass::is_active(), super::settled_software());
    let g_frame = if p.dark { Color::WHITE.alpha(0.06) } else { Color::BLACK.alpha(0.04) };
    let g_body = if p.dark { Color::BLACK.alpha(0.22) } else { Color::WHITE.alpha(0.36) };
    match crate::readability::table_look() {
        TableLook::ConsoleV2 => {
            // Under forced-colors (`p.forced`), `layer_01` and `bg_base` share the same window
            // fill, so keep solid theme `border` rings to preserve contrast.
            let (outer_ring, inner_ring, inner_drop) = if p.forced {
                (p.border, p.border, Color::TRANSPARENT)
            } else {
                (
                    if p.dark { Color::TRANSPARENT } else { p.text.alpha(0.04) },
                    p.text.alpha(if p.dark { 0.13 } else { 0.11 }),
                    if soft { Color::TRANSPARENT } else { Color::BLACK.alpha(if p.dark { 0.34 } else { 0.06 }) },
                )
            };
            let shadows = [
                rune::Shadow { y: 1.0, blur: 3.0, color: inner_drop, ..rune::Shadow::default() },
                Pal::ring_out(inner_ring),
            ];
            let (frame, body) = if glass { (g_frame, g_body) } else { (p.layer1, p.bg_base) };
            // Concentric inside rune-kit's 6 pt frame radius (`6.0 - 3.0 = 3.0`).
            editorial(md.table_frame(frame, outer_ring, 3.0).table_body(body, 3.0, &shadows[usize::from(soft)..]), 7.0)
        }
        TableLook::TonalTray => {
            let (tray, card) = if glass {
                (g_frame, g_body)
            } else if p.dark {
                (
                    crate::palette::over(p.bg_base, p.text, 0.06),
                    crate::palette::over(p.bg_base, Color::BLACK, 0.22),
                )
            } else {
                (crate::palette::over(p.bg_base, p.text, 0.05), p.bg_base)
            };
            let forced_ring = [Pal::ring_out(p.border)];
            let (outer_ring, shadows): (Color, &[rune::Shadow]) =
                if p.forced { (p.border, &forced_ring) } else { (Color::TRANSPARENT, &[]) };
            editorial(md.table_frame(tray, outer_ring, 3.0).table_body(card, 3.0, shadows), 7.0)
        }
        TableLook::Hairline => editorial(
            md.table_outline(None)
                .table_header_fill(Color::TRANSPARENT)
                .table_header_rule(p.border)
                .table_flush_left(true),
            8.0,
        ),
        TableLook::LegacyTray => md
            .table_card(k)
            .table_header_text(p.muted)
            .table_header_weight(530.0)
            .table_column_align(false)
            .table_fade(0.0),
        // Keep `Flat` full-width until upstream `anomalyco/rune#4488` shrinks ringed outline frames.
        TableLook::Flat => shared(
            md.table_frame(if glass { g_body } else { p.bg_base }, p.border_muted, 0.5)
                .table_header_fill(p.text.alpha(if p.dark { 0.03 } else { 0.02 })),
            8.0,
        )
        .table_full_width(true)
        .table_header_weight(530.0)
        .table_column_align(false),
    }
}