//! How a session row nests under its parent: the indent step, where a row's content starts, and the
//! guide lines that join a parent to its subagents.

use opencode_feature_settings::row_layout::{FormItem, ItemForm, RowItem, RowLayout};
use opencode_ui::palette::Pal;
use rune::{El, el};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Nesting {
    Compact,
    Iconless,
    Named,
}

/// The line whose first item is the project's avatar, counting only lines the layout fills
/// (`avatarLine`, `row.tsx`, `opencode#69404`).
fn avatar_line(layout: &RowLayout) -> Option<usize> {
    if layout.form(FormItem::ProjectName) == ItemForm::Text {
        return None;
    }
    layout.visible_lines().into_iter().position(|line| line.first() == Some(&RowItem::ProjectName))
}

pub(super) fn nesting_of(layout: Option<&RowLayout>, under_project: bool) -> Nesting {
    match layout {
        Some(l) => {
            if !under_project && avatar_line(l).is_some() {
                Nesting::Named
            } else {
                Nesting::Iconless
            }
        }
        None if under_project => Nesting::Iconless,
        None => Nesting::Compact,
    }
}

fn indent_step(nesting: Nesting) -> f32 {
    match nesting {
        Nesting::Compact | Nesting::Named => 22.0,
        Nesting::Iconless => 16.0,
    }
}

fn indent_at(nesting: Nesting, depth: usize) -> f32 {
    if depth == 0 {
        return 0.0;
    }
    let step = indent_step(nesting);
    match nesting {
        Nesting::Iconless | Nesting::Named => depth as f32 * step,
        Nesting::Compact => (depth - 1) as f32 * step,
    }
}

/// Logical-start padding for a row at `depth`: keeps subagent content clear of its parent's
/// guide line (including Compact subagents, which omit the root's 16 pt avatar + 8 pt gap).
pub(super) fn row_start(nesting: Nesting, depth: usize) -> f32 {
    if depth == 0 {
        return 8.0;
    }
    indent_at(nesting, depth) + if nesting == Nesting::Compact { 32.0 } else { 8.0 }
}

/// A rail is centered under its parent's 16 pt avatar or status slot.
fn rail(p: &Pal, nesting: Nesting, parent_depth: usize, top: f32, bottom: f32, enabled: bool) -> El {
    let x = if enabled {
        parent_depth as f32 * indent_step(nesting) + if nesting == Nesting::Iconless { 8.0 } else { 15.5 }
    } else {
        row_start(nesting, parent_depth) + 7.5
    };
    el().pin(Some(x), Some(top), None, Some(bottom)).w(1.0).fill(p.q.border_strong)
}

pub(super) fn stem(p: &Pal, nesting: Nesting, depth: usize, top: f32, enabled: bool) -> El {
    rail(p, nesting, depth, top, 0.0, enabled).key("stem")
}

/// Virtual rows paint their own segment, including the gap above them. Carry outer
/// rails through deeper branches and stop each one at its last descendant.
pub(super) fn guides(p: &Pal, nesting: Nesting, depth: usize, next_depth: usize, trim: f32, enabled: bool) -> impl Iterator<Item = El> + '_ {
    let first = if enabled { depth.saturating_sub(1) } else { 0 };
    (first..depth).map(move |parent| {
        let bottom = if parent < next_depth { 0.0 } else { trim };
        rail(p, nesting, parent, if enabled { 0.0 } else { -super::ROW_GAP }, bottom, enabled).key(format!("guide-{parent}"))
    })
}
