//! Nesting layout for the activity list: row order, indentation, and gutter guides.

use rustc_hash::FxHashMap;
use rune::{Color, El, el};
use session_view::palette::Pal;

use crate::panel_row;

/// A row's left/right inset inside the activity list.
pub(crate) const ROW_PAD: f32 = 4.0;
/// Horizontal indent each nesting level adds to the activity list rows.
const NEST_INDENT: f32 = 16.0;
/// Radius of a branch's curved elbow into its row.
const ELBOW_RADIUS: f32 = 4.0;
/// Clearance between the bottom of a mark's ink and the rail leaving it.
const RAIL_GAP: f32 = 5.0;

/// One activity row's place in the list and the rails its gutter carries.
pub(crate) struct NestRow {
    pub index: usize,
    pub depth: u8,
    /// Per rail column from outermost to innermost, whether the rail continues below this
    /// row's elbow. The innermost column always draws its curved elbow; earlier columns with
    /// `false` are omitted.
    pub rails: Vec<bool>,
    /// Whether children follow at this row's next rail column, connecting down from its mark.
    pub has_children: bool,
    /// Where the connector under this row's mark begins (y within the row).
    pub connector_top: f32,
}

/// One row in the activity list's hierarchy: a subagent, a background Code Mode script, or a
/// shell a script invoked.
pub(crate) struct Node {
    /// Row index of the parent row, or `None` for a direct child of the listed session.
    pub parent: Option<usize>,
    pub depth: u8,
    pub started: i64,
    /// Bottom of the leading mark's inked bounds within the row.
    pub mark_bottom: f32,
}

/// Orders activity rows depth-first under the listed session, keeping start-time order among
/// siblings, so each nested subagent, script, and script shell sits under the row that started it.
pub(crate) fn rows(nodes: &[Node]) -> Vec<NestRow> {
    let mut children: FxHashMap<Option<usize>, Vec<usize>> = FxHashMap::default();
    for (i, node) in nodes.iter().enumerate() {
        children.entry(node.parent).or_default().push(i);
    }
    for siblings in children.values_mut() {
        siblings.sort_by(|&a, &b| (nodes[a].started, a).cmp(&(nodes[b].started, b)));
    }
    fn visit(
        parent: Option<usize>,
        children: &FxHashMap<Option<usize>, Vec<usize>>,
        nodes: &[Node],
        path_next: &mut Vec<bool>,
        out: &mut Vec<NestRow>,
    ) {
        let Some(siblings) = children.get(&parent) else { return };
        for (pos, &i) in siblings.iter().enumerate() {
            let next = pos + 1 < siblings.len();
            let depth = nodes[i].depth as usize;
            let mut rails = vec![false; depth];
            if depth > 0 {
                for level in 0..depth - 1 {
                    rails[level] = path_next.get(level + 1).copied().unwrap_or(false);
                }
                rails[depth - 1] = next;
            }
            let has_children = children.get(&Some(i)).is_some_and(|c| !c.is_empty());
            let connector_top = nodes[i].mark_bottom + RAIL_GAP;
            out.push(NestRow { index: i, depth: nodes[i].depth, rails, has_children, connector_top });
            path_next.push(next);
            visit(Some(i), children, nodes, path_next, out);
            path_next.pop();
        }
    }
    let mut out = Vec::with_capacity(nodes.len());
    visit(None, &children, nodes, &mut Vec::new(), &mut out);
    if out.len() < nodes.len() {
        let mut seen = vec![false; nodes.len()];
        for row in &out {
            seen[row.index] = true;
        }
        for (i, node) in nodes.iter().enumerate().filter(|(i, _)| !seen[*i]) {
            let has_children = children.get(&Some(i)).is_some_and(|c| !c.is_empty());
            out.push(NestRow {
                index: i,
                depth: node.depth,
                rails: vec![false; node.depth as usize],
                has_children,
                connector_top: node.mark_bottom + RAIL_GAP,
            });
        }
    }
    out
}

/// Left inset of a row's content at nesting `depth`.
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

fn rail(p: &Pal, x: f32, y: f32, h: f32) -> El {
    el().absolute(x, y).w(1.0).h(h).fill(guide_ink(p)).a11y_hidden()
}

/// Hairline guides in a row's gutter: a full rail for each ancestor column that still has rows
/// below it, a curved elbow into the row's content at the innermost column, and a connector
/// down from the row's own mark when children follow. A last child's elbow stops at the curve;
/// only a row with a following sibling keeps its rail down the rest of the row.
pub(crate) fn guides(p: &Pal, row: &NestRow) -> Vec<El> {
    let depth = row.depth as usize;
    let mut guides = Vec::with_capacity(depth + 2);
    if depth > 0 {
        for level in 0..depth - 1 {
            if row.rails.get(level).copied().unwrap_or(false) {
                guides.push(rail(p, rail_x(level), 0.0, panel_row()).key(format!("guide-{level}")));
            }
        }
        let level = depth - 1;
        let x = rail_x(level);
        if row.rails.get(level).copied().unwrap_or(false) {
            guides.push(rail(p, x, 0.0, panel_row()).key(format!("guide-{level}")));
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
    }
    if row.has_children {
        let top = row.connector_top;
        guides.push(rail(p, rail_x(depth), top, panel_row() - top).key("children"));
    }
    guides
}
