//! How a session row nests under its parent: the indent step, where a row's content starts, and the
//! guide lines that join a parent to its subagents.

use opencode_ui::palette::Pal;
use opencode_ui::virtual_key::with_u64_key;
use rune::{El, el};

use super::design::Design;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Nesting {
    Compact,
    Iconless,
    Named,
}

/// Rows that lead with the project's tile nest under it; a project-only row without the tile
/// starts its own rail, and rows without a tile nest by a shorter step.
pub(super) fn nesting_of(design: Design, under_project: bool) -> Nesting {
    if under_project {
        Nesting::Iconless
    } else if design.tile() {
        Nesting::Compact
    } else if design.shows_project() && !design.shows_time() && !design.shows_server() {
        Nesting::Named
    } else {
        Nesting::Iconless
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
fn rail(p: &Pal, nesting: Nesting, parent_depth: usize, top: f32, bottom: f32) -> El {
    let x = row_start(nesting, parent_depth) + 7.5;
    el().pin(Some(x), Some(top), None, Some(bottom)).w(1.0).fill(p.q.border_strong)
}

pub(super) fn stem(p: &Pal, nesting: Nesting, depth: usize, top: f32) -> El {
    rail(p, nesting, depth, top, 0.0).key("stem")
}

/// Virtual rows paint their own segment, including the gap above them. Carry outer
/// rails through deeper branches and stop each one at its last descendant.
pub(super) fn guides(p: &Pal, nesting: Nesting, depth: usize, next_depth: usize, trim: f32) -> impl Iterator<Item = El> + '_ {
    (0..depth).map(move |parent| {
        let bottom = if parent < next_depth { 0.0 } else { trim };
        with_u64_key("guide-", parent as u64, |k| {
            rail(p, nesting, parent, -super::ROW_GAP, bottom).key(k)
        })
    })
}
