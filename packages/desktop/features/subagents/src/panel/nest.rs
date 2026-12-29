//! Nesting layout for the subagent activity list: row order, indentation, and gutter guides.

use rustc_hash::FxHashMap;
use rune::{Color, El, el};
use session_view::palette::Pal;

use crate::{Running, SubagentsHost, ancestors, panel_row};

/// A row's left/right inset inside the activity list.
pub(crate) const ROW_PAD: f32 = 4.0;
/// Horizontal indent each subagent nesting level adds to the activity list rows.
const NEST_INDENT: f32 = 16.0;
/// Radius of a branch's curved elbow into its row.
const ELBOW_RADIUS: f32 = 4.0;

/// One subagent row's place in the activity list and the rails its gutter carries.
pub(crate) struct NestRow {
    pub index: usize,
    pub depth: u8,
    /// Per rail column from outermost to innermost, whether the rail continues below this
    /// row's elbow. The innermost column always draws its curved elbow; earlier columns with
    /// `false` are omitted.
    pub rails: Vec<bool>,
}

/// Orders subagent rows depth-first under the listed session, keeping the cache's start-time
/// order among siblings, so each nested subagent sits under the subagent that started it.
pub(crate) fn rows(host: &dyn SubagentsHost, root: &str, items: &[Running]) -> Vec<NestRow> {
    if items.iter().all(|it| it.depth == 0) {
        return (0..items.len())
            .map(|index| NestRow { index, depth: items[index].depth, rails: Vec::new() })
            .collect();
    }
    let index: FxHashMap<&str, usize> = items.iter().enumerate().map(|(i, it)| (it.session.as_str(), i)).collect();
    let mut children: FxHashMap<Option<usize>, Vec<usize>> = FxHashMap::default();
    for (i, it) in items.iter().enumerate() {
        let parent = ancestors(host, &it.session)
            .skip(1)
            .take_while(|a| *a != root)
            .find_map(|a| index.get(a).copied());
        children.entry(parent).or_default().push(i);
    }
    fn visit(
        parent: Option<usize>,
        children: &FxHashMap<Option<usize>, Vec<usize>>,
        items: &[Running],
        path_next: &mut Vec<bool>,
        out: &mut Vec<NestRow>,
    ) {
        let Some(siblings) = children.get(&parent) else { return };
        for (pos, &i) in siblings.iter().enumerate() {
            let next = pos + 1 < siblings.len();
            let depth = items[i].depth as usize;
            let mut rails = vec![false; depth];
            if depth > 0 {
                for level in 0..depth - 1 {
                    rails[level] = path_next.get(level + 1).copied().unwrap_or(false);
                }
                rails[depth - 1] = next;
            }
            out.push(NestRow { index: i, depth: items[i].depth, rails });
            path_next.push(next);
            visit(Some(i), children, items, path_next, out);
            path_next.pop();
        }
    }
    let mut out = Vec::with_capacity(items.len());
    visit(None, &children, items, &mut Vec::new(), &mut out);
    if out.len() < items.len() {
        let mut seen = vec![false; items.len()];
        for row in &out {
            seen[row.index] = true;
        }
        for (i, it) in items.iter().enumerate().filter(|(i, _)| !seen[*i]) {
            out.push(NestRow { index: i, depth: it.depth, rails: vec![false; it.depth as usize] });
        }
    }
    out
}

/// Left inset of a subagent row's content at nesting `depth`.
pub(crate) fn indent(depth: u8) -> f32 {
    ROW_PAD + depth as f32 * NEST_INDENT
}

fn rail_x(level: usize) -> f32 {
    ROW_PAD + level as f32 * NEST_INDENT + NEST_INDENT * 0.5 - 0.5
}

/// The guide ink resolved over the panel's surface to an opaque colour, so overlapping guide
/// segments (a continued rail under its elbow, or adjacent rows) never compound their alpha.
fn guide_ink(p: &Pal) -> Color {
    let ink = p.border_muted;
    let bg = p.layer1;
    let a = ink.a.clamp(0.0, 1.0);
    let over = |fg: f32, base: f32| fg * a + base * (1.0 - a);
    Color { r: over(ink.r, bg.r), g: over(ink.g, bg.g), b: over(ink.b, bg.b), a: 1.0 }
}

fn rail(p: &Pal, x: f32) -> El {
    el().absolute(x, 0.0).w(1.0).h(panel_row()).fill(guide_ink(p)).a11y_hidden()
}

/// Hairline guides in a nested subagent row's gutter: a full rail for each ancestor column
/// that still has rows below it, and a curved elbow into the row's content at the innermost
/// column. A last child's elbow stops at the curve; only a row with a following sibling keeps
/// its rail down the rest of the row.
pub(crate) fn guides(p: &Pal, row: &NestRow) -> Vec<El> {
    let depth = row.depth as usize;
    if depth == 0 {
        return Vec::new();
    }
    let mut guides = Vec::with_capacity(depth + 1);
    for level in 0..depth - 1 {
        if row.rails.get(level).copied().unwrap_or(false) {
            guides.push(rail(p, rail_x(level)).key(format!("guide-{level}")));
        }
    }
    let level = depth - 1;
    let x = rail_x(level);
    if row.rails.get(level).copied().unwrap_or(false) {
        guides.push(rail(p, x).key(format!("guide-{level}")));
    }
    guides.push(
        el()
            .key("branch")
            .absolute(x, 0.0)
            .w(indent(row.depth) - x)
            .h(panel_row() * 0.5)
            .corners([0.0, 0.0, 0.0, ELBOW_RADIUS])
            .border_sides([0.0, 0.0, 1.0, 1.0], guide_ink(p))
            .a11y_hidden(),
    );
    guides
}
