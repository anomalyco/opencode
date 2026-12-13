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

pub(super) fn guide_for(nesting: Nesting, depth: usize) -> f32 {
    let base = match nesting {
        Nesting::Iconless => 8.0,
        Nesting::Compact | Nesting::Named => 15.5,
    };
    (depth.saturating_sub(1)) as f32 * indent_step(nesting) + base
}

pub(super) fn guide_line(p: &Pal, key: &'static str, x: f32, top: f32, bottom: f32) -> El {
    el().key(key).pin(Some(x), Some(top), None, Some(bottom)).w(1.0).fill(p.q.border_strong)
}
