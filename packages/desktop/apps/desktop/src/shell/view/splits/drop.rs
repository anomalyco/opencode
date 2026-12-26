//! Drag-to-split: drag a session row from the sidebar onto an edge of a chat pane, and it opens
//! in a new pane on that side.
use super::*;
use opencode_i18n::t;

const SLOP: f32 = 4.0;
/// The gap between the shade and the edges of the half it covers.
const INSET: f32 = 8.0;

pub(crate) static DROP: Slot<Gesture> = Slot::new();

#[derive(Default)]
pub(crate) struct Gesture {
    /// The chat area in window points, from its last layout.
    area: Cell<[f32; 4]>,
    /// The dragged session's title and the pointer, in window points.
    held: Option<(String, [f32; 2])>,
    /// Where the dragged session would land right now.
    target: Option<Target>,
    /// The row whose trailing press ends a drop, so it must not also open the session.
    dropped: Option<String>,
    /// The chat on screen when a tab was pressed: pressing selects the tab, and the split
    /// is against the chat the person was looking at.
    before: Option<Route>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Edge { Left, Right, Top, Bottom }

#[derive(Clone, Copy, PartialEq)]
struct Target {
    pane: Position,
    edge: Edge,
    /// The half of the pane the new one will take, relative to the chat area.
    highlight: [f32; 4],
}

/// The edge of `rect` closest to the point, in proportion to the pane's size.
fn nearest_edge(rect: [f32; 4], x: f32, y: f32) -> Edge {
    let (fx, fy) = ((x - rect[0]) / rect[2], (y - rect[1]) / rect[3]);
    [(fx, Edge::Left), (1.0 - fx, Edge::Right), (fy, Edge::Top), (1.0 - fy, Edge::Bottom)]
        .into_iter()
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map_or(Edge::Right, |(_, edge)| edge)
}

fn half([x, y, w, h]: [f32; 4], edge: Edge) -> [f32; 4] {
    match edge {
        Edge::Left => [x, y, w / 2.0, h],
        Edge::Right => [x + w / 2.0, y, w / 2.0, h],
        Edge::Top => [x, y, w, h / 2.0],
        Edge::Bottom => [x, y + h / 2.0, w, h / 2.0],
    }
}

/// Every pane's rect, relative to the chat area. Mirrors the layout in `page`.
fn pane_rects(s: &App, w: f32, h: f32) -> Vec<(Position, [f32; 4])> {
    let Some(g) = grid(s) else { return vec![(Position(0, 0), [0.0, 0.0, w, h])] };
    let width = (w - HANDLE * (g.columns.len() - 1) as f32).max(1.0);
    let mut rects = Vec::new();
    let mut x = 0.0;
    for (i, column) in g.columns.iter().enumerate() {
        let cw = column.width * width;
        if column.rows.len() == 1 {
            rects.push((Position(i, 0), [x, 0.0, cw, h]));
        } else {
            let top = (h - HANDLE) * g.top;
            rects.push((Position(i, 0), [x, 0.0, cw, top]));
            rects.push((Position(i, 1), [x, top + HANDLE, cw, h - HANDLE - top]));
        }
        x += cw + HANDLE;
    }
    rects
}

/// The grid holds up to `MAX_COLUMNS` columns of one or two rows.
fn fits(s: &App, pane: Position, edge: Edge) -> bool {
    match edge {
        Edge::Left | Edge::Right => grid(s).is_none_or(|g| g.columns.len() < MAX_COLUMNS),
        Edge::Top | Edge::Bottom => grid(s).is_none_or(|g| g.columns[pane.0].rows.len() == 1),
    }
}

fn target_at(s: &App, [px, py]: [f32; 2]) -> Option<Target> {
    if !enabled(s) { return None; }
    let [ax, ay, w, h] = s.kernel.slots.try_untracked(&DROP)?.area.get();
    let (x, y) = (px - ax, py - ay);
    let (pane, rect) = pane_rects(s, w, h)
        .into_iter()
        .find(|(_, r)| x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3])?;
    let edge = nearest_edge(rect, x, y);
    fits(s, pane, edge).then(|| Target { pane, edge, highlight: half(rect, edge) })
}

impl Grid {
    /// Puts `route` in a new pane on the `edge` side of `at`, and focuses it.
    fn place(&mut self, at: Position, edge: Edge, route: Route) {
        let Position(i, j) = at;
        self.drag = SplitDragState::Idle;
        match edge {
            Edge::Left | Edge::Right => {
                let i = if edge == Edge::Left { i } else { i + 1 };
                self.columns.insert(i, Column { width: 1.0, rows: vec![Pane::new(route)] });
                self.equalize();
                self.focus = Position(i, 0);
            }
            Edge::Top | Edge::Bottom => {
                let j = if edge == Edge::Top { j } else { j + 1 };
                self.columns[i].rows.insert(j, Pane::new(route));
                self.focus = Position(i, j);
            }
        }
    }
}

fn open_at(s: &mut App, target: Target, server: &ServerKey, id: &str, tx: &mut Tx) {
    if server != crate::servers::runtime::active(s) { return; }
    let route = Route::Session { id: id.to_owned(), server: server.clone() };
    sync(s, tx);
    let shown = match grid(s) {
        Some(g) => g.panes().any(|(_, r)| *r == route),
        None => *s.route == route,
    };
    // A session already on screen is focused, not opened twice.
    if !shown {
        ensure_grid(s);
        if let State::Split(g) = s.kernel.slots.get_mut(&SPLITS) {
            g.place(target.pane, target.edge, route.clone());
        }
    }
    activate(s, &route, tx);
    keep_places(s, tx);
}

/// A sidebar row's `on_drag`. Returns whether the pointer is over a place to drop.
pub(crate) fn on_drag(s: &mut App, server: &ServerKey, id: &str, title: &str, uid: &str, d: &mut Drag, tx: &mut Tx) -> bool {
    if tx.button() != rune::PointerButton::Primary { return false; }
    if d.phase == Phase::Down {
        s.kernel.slots.get_mut(&DROP).dropped = None;
        return false;
    }
    let moved = d.dx.hypot(d.dy) >= SLOP;
    let target = if moved { target_at(s, d.window_point()) } else { None };
    if d.phase == Phase::Move {
        if moved {
            let gesture = s.kernel.slots.get_mut(&DROP);
            gesture.held = Some((title.to_owned(), d.window_point()));
            gesture.target = target;
            tx.instant();
        }
        return target.is_some();
    }
    let gesture = s.kernel.slots.get_mut(&DROP);
    gesture.held = None;
    gesture.target = None;
    tx.instant();
    let Some(target) = target.filter(|_| !d.cancelled()) else { return false };
    s.kernel.slots.get_mut(&DROP).dropped = Some(uid.to_owned());
    open_at(s, target, server, id, tx);
    true
}

/// Called before a press on a tab selects it.
pub(crate) fn remember(s: &mut App) {
    let route = (*s.route).clone();
    s.kernel.slots.get_mut(&DROP).before = Some(route);
}

/// The dragged tab's session, when splitting by it makes sense.
fn tab_session(s: &App, id: &str) -> Option<(ServerKey, String)> {
    let tab = s.tab(id).filter(|t| !t.is_draft())?;
    let route = Route::Session { id: tab.id.clone(), server: tab.server.clone() };
    let before = s.kernel.slots.try_untracked(&DROP)?.before.as_ref();
    // Dragging the chat already on screen onto itself splits nothing.
    (before != Some(&route)).then(|| (tab.server.clone(), super::super::tab_strip::face(s, tab).title))
}

/// A tab pulled off the strip. Returns whether the pointer is over a place to drop.
pub(crate) fn tab_move(s: &mut App, id: &str, torn: bool, point: [f32; 2], tx: &mut Tx) -> bool {
    let session = tab_session(s, id).filter(|_| torn);
    let Some((_, title)) = session else {
        let gesture = s.kernel.slots.get_mut(&DROP);
        gesture.held = None;
        gesture.target = None;
        tx.instant();
        return false;
    };
    // Put the chat being split back on screen as soon as the tab leaves the strip.
    let before = s.kernel.slots.try_untracked(&DROP).and_then(|g| g.before.clone());
    if let Some(before) = before && *s.route != before {
        activate(s, &before, tx);
    }
    let target = target_at(s, point);
    let gesture = s.kernel.slots.get_mut(&DROP);
    gesture.held = Some((title, point));
    gesture.target = target;
    tx.instant();
    target.is_some()
}

/// A pulled-off tab let go. Returns whether it split the chat.
pub(crate) fn tab_release(s: &mut App, id: &str, point: Option<[f32; 2]>, tx: &mut Tx) -> bool {
    let session = tab_session(s, id);
    let gesture = s.kernel.slots.get_mut(&DROP);
    gesture.held = None;
    gesture.target = None;
    tx.instant();
    let (Some((server, _)), Some(point)) = (session, point) else { return false };
    let Some(target) = target_at(s, point) else { return false };
    open_at(s, target, &server, id, tx);
    true
}

/// Swallows the press that ends a drop on row `uid`.
pub(crate) fn take_press(s: &mut App, uid: &str) -> bool {
    let dropped = s.kernel.slots.try_untracked(&DROP).is_some_and(|g| g.dropped.as_deref() == Some(uid));
    if dropped { s.kernel.slots.get_mut(&DROP).dropped = None; }
    dropped
}

fn label(edge: Edge) -> String {
    match edge {
        Edge::Left => t!("rune.session.dropLeft"),
        Edge::Right => t!("rune.session.dropRight"),
        Edge::Top => t!("rune.session.dropTop"),
        Edge::Bottom => t!("rune.session.dropBottom"),
    }.into()
}

/// The label and title chip, styled like the one that follows a dragged panel tab.
fn pill(p: &Pal, content: String) -> El {
    row().center().max_w(240.0).h(28.0).px(10.0).radius(6.0).fill(p.bg_base).elevate(p.raised)
        .child(text(content).font(UI_MED).color(p.text).truncate())
}

/// Covers the chat area: remembers where it is and shades the half a drop would fill.
pub(crate) fn overlay(s: &App, p: &Pal) -> El {
    let shade = s.kernel.slots.get(&DROP).target.map(|t| {
        let [x, y, w, h] = t.highlight;
        col().center()
            .pin(Some(x + INSET), Some(y + INSET), None, None)
            .w((w - 2.0 * INSET).max(0.0))
            .h((h - 2.0 * INSET).max(0.0))
            .radius(10.0)
            .border(1.0, p.v2.icon_accent)
            .fill(p.v2.icon_accent.alpha(0.12))
            .child(pill(p, label(t.edge)))
    });
    el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .on_layout_tx(|s: &mut App, rect: [f32; 4], tx: &mut Tx| {
            tx.live_only();
            if let Some(g) = s.kernel.slots.try_untracked(&DROP) { g.area.set(rect); }
        })
        .children(shade)
}

/// The dragged session's name, following the pointer across the whole window.
pub(crate) fn ghost(s: &App, p: &Pal) -> Option<El> {
    let (title, [x, y]) = s.kernel.slots.get(&DROP).held.clone()?;
    Some(row().pin(Some(x + 12.0), Some(y + 12.0), None, None).paint_order(10).child(pill(p, title)))
}
