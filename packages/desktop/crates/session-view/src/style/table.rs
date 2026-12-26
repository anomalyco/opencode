//! Collapsible Markdown table bars, hover column-hide buttons, and column-picker triggers.

use std::rc::Rc;

use opencode_ui::readability::{TableLook, table_look};
use rune::{Color, El, Tx, col, el, icon, row, text};
use rune_kit::{Markdown, TableFrame, TableHeaderCell};
use rune_theme_opencode::icons as ic;

use super::{HOVER_FADE, UI_SMALL, hover_none};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::table_state::{ScopedTables, TableTarget};

const MAX_RESTORE_CHIPS: usize = 3;

fn header_surface(p: &Pal) -> Color {
    match table_look() {
        TableLook::ConsoleV2 | TableLook::LegacyTray => p.layer1,
        TableLook::TonalTray => crate::palette::over(p.bg_base, p.text, if p.dark { 0.06 } else { 0.05 }),
        TableLook::Flat => crate::palette::over(p.bg_base, p.text, if p.dark { 0.03 } else { 0.02 }),
        TableLook::Hairline => p.bg_base,
    }
}

fn header_top_inset() -> f32 {
    match table_look() {
        TableLook::ConsoleV2 | TableLook::TonalTray => 3.0,
        TableLook::LegacyTray => 2.0,
        TableLook::Flat => 0.5,
        TableLook::Hairline => 0.0,
    }
}

fn col_label(headers: &[String], idx: usize) -> String {
    match headers.get(idx).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(title) => title.to_owned(),
        None => opencode_i18n::t!("rune.table.columnFallback", index = idx + 1),
    }
}

fn anchor_key(scope: &str, block_key: &str, sub_index: usize) -> String {
    format!("tbl-cols-{scope}-{block_key}-{sub_index}")
}

fn collapsed_bar<S: TimelineHost>(p: &Pal, scope: &str, f: &TableFrame<'_>) -> El {
    let summary = (0..f.column_count)
        .map(|i| col_label(f.headers, i))
        .collect::<Vec<_>>()
        .join(" · ");
    let counts = if f.hidden_columns.is_empty() {
        opencode_i18n::t!("rune.table.counts", cols = f.column_count, rows = f.row_count)
    } else {
        opencode_i18n::t!(
            "rune.table.countsHidden",
            cols = f.column_count,
            hidden = f.hidden_columns.len(),
            rows = f.row_count
        )
        
    };
    let label = opencode_i18n::t!("rune.navigation.section.expand");
    let target = TableTarget::new(scope, f.key, f.sub_index);
    let mut bar = row()
        .key("table-collapsed")
        .role("button")
        .label(label)
        .help(label)
        .help_above()
        .w_full()
        .h(36.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(p.layer1)
        .border(0.5, p.border_muted)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .child(icon(&ic::CHEVRON_RIGHT, 12.0).color(p.icon_muted));
    if f.has_highlight {
        bar = bar.child(el().size(6.0, 6.0).radius(3.0).fill(p.accent).a11y_hidden());
    }
    bar.child(text(summary).font(UI_SMALL).color(p.text).grow(1.0).shrink().min_w(0.0).truncate())
        .child(text(counts).font(UI_SMALL).color(p.muted))
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            s.toggle_table_collapsed(target.clone());
        })
}

fn restore_chip<S: TimelineHost>(p: &Pal, target: TableTarget, col: usize, total: usize, title: String) -> El {
    let tip = opencode_i18n::t!("rune.table.showColumn", column = title.as_str());
    row()
        .key(format!("restore-{col}"))
        .role("button")
        .label(tip.clone())
        .help(tip)
        .help_above()
        .h(22.0)
        .px(6.0)
        .gap(3.0)
        .center_y()
        .max_w(120.0)
        .radius(4.0)
        .fill(p.layer2)
        .border(0.5, p.border_muted)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .child(icon(&ic::PLUS_SMALL, 11.0).color(p.icon_muted))
        .child(text(title).font(UI_SMALL).color(p.text).shrink().min_w(0.0).truncate())
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            s.set_table_column_hidden(target.clone(), col, total, false);
        })
}

fn table_card<S: TimelineHost>(p: &Pal, scope: &str, card: El, f: &TableFrame<'_>, streaming: bool) -> El {
    if f.collapsed {
        return collapsed_bar::<S>(p, scope, f);
    }
    if streaming && f.open {
        return card;
    }
    let bg = header_surface(p);
    let inset = header_top_inset();
    let target = TableTarget::new(scope, f.key, f.sub_index);
    let has_hidden = !f.hidden_columns.is_empty();

    let mut chips: Vec<El> = f
        .hidden_columns
        .iter()
        .take(MAX_RESTORE_CHIPS)
        .map(|&col_idx| {
            let title = col_label(f.headers, col_idx);
            restore_chip::<S>(p, target.clone(), col_idx, f.column_count, title)
        })
        .collect();
    if f.hidden_columns.len() > MAX_RESTORE_CHIPS {
        let extra = f.hidden_columns.len() - MAX_RESTORE_CHIPS;
        let more = opencode_i18n::t!("rune.table.moreHidden", count = extra);
        let headers = f.headers.to_vec();
        let more_target = target.clone();
        let more_anchor = anchor_key(scope, f.key, f.sub_index);
        chips.push(
            row()
                .key("restore-more")
                .role("button")
                .label(more.clone())
                .h(22.0)
                .px(6.0)
                .center_y()
                .radius(4.0)
                .fill(p.layer2)
                .border(0.5, p.border_muted)
                .focus_default(p)
                .hover(p.hover)
                .press(p.pressed)
                .child(text(more).font(UI_SMALL).color(p.muted))
                .on_press(move |s: &mut S, tx: &mut Tx| {
                    s.open_table_columns_menu(more_anchor.clone(), more_target.clone(), headers.clone(), tx);
                }),
        );
    }

    let columns_btn = (f.column_count > 1).then(|| {
        let label = opencode_i18n::t!("rune.table.columns");
        let key = anchor_key(scope, f.key, f.sub_index);
        let btn_target = target.clone();
        let headers = f.headers.to_vec();
        let mut btn = row()
            .key(key.clone())
            .role("button")
            .label(label)
            .help(label)
            .help_above()
            .h(24.0)
            .px(6.0)
            .gap(4.0)
            .center_y()
            .radius(5.0)
            .focus_default(p)
            .hover(p.hover)
            .press(p.pressed)
            .child(icon(&ic::SLIDERS, 13.0).color(p.icon_muted));
        if has_hidden && f.has_highlight {
            btn = btn.child(el().size(5.0, 5.0).radius(2.5).fill(p.accent).a11y_hidden());
        }
        btn.on_press(move |s: &mut S, tx: &mut Tx| {
            s.open_table_columns_menu(key.clone(), btn_target.clone(), headers.clone(), tx);
        })
    });

    let collapse_label = opencode_i18n::t!("rune.navigation.section.collapse");
    let collapse_btn = row()
        .key("table-collapse")
        .role("button")
        .label(collapse_label)
        .help(collapse_label)
        .help_above()
        .size(24.0, 24.0)
        .center()
        .radius(5.0)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .child(icon(&ic::CHEVRON_DOWN, 13.0).color(p.icon_muted))
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            s.toggle_table_collapsed(target.clone());
        });

    let backdrop = el()
        .key("table-actions-bg")
        .pin(Some(-28.0), Some(-4.0), Some(-4.0), Some(-4.0))
        .clip_fade_linear(28.0, 0.0, 0.0, 0.0)
        .inert()
        .child(el().w_full().h_full().radius(4.0).fill(bg));
    let buttons = row()
        .key("table-actions")
        .gap(4.0)
        .center_y()
        .pin(None, Some(inset + 4.0), Some(inset + 4.0), None)
        .child(backdrop)
        .children(columns_btn)
        .child(collapse_btn);

    let idle = if hover_none() { 1.0 } else { 0.0 };
    let wrapped = col()
        .w_full()
        .hover_group_focus()
        .hover_motion(HOVER_FADE, HOVER_FADE)
        .child(card)
        .child(buttons.group_opacity(idle, 1.0));
    if !has_hidden {
        return wrapped;
    }
    let chip_bar = row()
        .key("table-hidden-chips")
        .w_full()
        .pb(6.0)
        .gap(4.0)
        .center_y()
        .flex_wrap()
        .children(chips);
    col().w_full().child(chip_bar).child(wrapped)
}

fn header_cell_wrap<S: TimelineHost>(p: &Pal, scope: &str, cell: El, info: &TableHeaderCell<'_>, streaming: bool) -> El {
    if !info.can_hide || hover_none() || (streaming && info.open) {
        return cell;
    }
    let title = if info.title.trim().is_empty() {
        opencode_i18n::t!("rune.table.columnFallback", index = info.column + 1)
    } else {
        info.title.trim().to_owned()
    };
    let tip = opencode_i18n::t!("rune.table.hideColumn", column = title.as_str());
    let target = TableTarget::new(scope, info.key, info.sub_index);
    let col_idx = info.column;
    let total = info.column_count;
    let bg = header_surface(p);
    let backdrop = el()
        .key("th-hide-bg")
        .pin(Some(-16.0), Some(-2.0), Some(-2.0), Some(-2.0))
        .clip_fade_linear(16.0, 0.0, 0.0, 0.0)
        .inert()
        .child(el().w_full().h_full().radius(4.0).fill(bg));
    let btn = row()
        .key(format!("th-hide-{col_idx}"))
        .role("button")
        .label(tip.clone())
        .help(tip)
        .help_above()
        .size(18.0, 18.0)
        .center()
        .radius(4.0)
        .pin(None, Some(7.0), Some(4.0), None)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .child(backdrop)
        .child(icon(&ic::MINUS, 11.0).color(p.icon_muted))
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            s.set_table_column_hidden(target.clone(), col_idx, total, true);
        });
    cell.hover_group_focus()
        .hover_motion(HOVER_FADE, HOVER_FADE)
        .child(btn.group_opacity(0.0, 1.0))
}

pub(super) type AttachFn = dyn Fn(Markdown, &Pal, &Rc<str>, Option<Rc<ScopedTables>>, bool) -> Markdown;

#[inline]
pub(super) fn attach<S: TimelineHost>(
    md: Markdown,
    p: &Pal,
    scope: &Rc<str>,
    scoped: Option<Rc<ScopedTables>>,
    streaming: bool,
) -> Markdown {
    if scope.is_empty() {
        return md;
    }
    let pal = *p;
    let frame_scope = Rc::clone(scope);
    let state_stamp = scoped.as_ref().map_or(0, |s| s.stamp);
    let frame_key = (
        (pal.theme, pal.generation, pal.dark, pal.forced, pal.readable),
        opencode_ui::readability::stamp(),
        opencode_i18n::locale().id(),
        hover_none(),
        streaming,
        scope.as_ref(),
        state_stamp,
    );
    let mut md = md
        .table_frame_key(frame_key)
        .table_frame(move |card, f| table_card::<S>(&pal, &frame_scope, card, f, streaming));
    if !hover_none() {
        let cell_scope = Rc::clone(scope);
        md = md.table_header_cell(move |cell, info| header_cell_wrap::<S>(&pal, &cell_scope, cell, info, streaming));
    }
    if let Some(st) = scoped {
        let c_st = Rc::clone(&st);
        md = md
            .table_state_key(st.stamp)
            .table_collapsed(move |key, sub| c_st.is_collapsed(key, sub))
            .table_column_hidden(move |key, sub, col| st.is_column_hidden(key, sub, col));
    }
    md
}