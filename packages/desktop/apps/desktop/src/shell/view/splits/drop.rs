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
    /// Where each pane closed with its tab was, so reopening the tab puts it back.
    closed: Vec<(String, Position, Edge)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Edge { Left, Right, Top, Bottom }

#[derive(Clone, Copy, PartialEq)]
struct Target {
    pane: Position,
    edge: Edge,
    /// What to shade while hovering, relative to the chat area.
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

/// Where a pane lands: a new full-height column, or a row inside a column.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Spot { Column(usize), Row(usize, usize) }

/// Plans a drop on the `edge` side of `at`. `rows` is how many panes each column has, and `from`
/// is where the dragged session already sits, so dropping it moves it. Returns the place it takes
/// once it is lifted out, or `None` when nothing would change
/// or the grid (up to `MAX_COLUMNS` columns of one or two rows) has no room.
fn plan(rows: &[usize], from: Option<Position>, at: Position, edge: Edge) -> Option<Spot> {
    if from == Some(at) { return None; }
    let mut left = rows.to_vec();
    let Position(mut i, mut j) = at;
    if let Some(Position(x, y)) = from {
        left[x] -= 1;
        if left[x] == 0 {
            left.remove(x);
            if x < i { i -= 1; }
        } else if x == i && y < j {
            j -= 1;
        }
    }
    let spot = match edge {
        Edge::Left | Edge::Right if left.len() < MAX_COLUMNS => Spot::Column(i + usize::from(edge == Edge::Right)),
        Edge::Top | Edge::Bottom if left[i] == 1 => Spot::Row(i, j + usize::from(edge == Edge::Bottom)),
        _ => return None,
    };
    Some(spot)
}

fn position(s: &App, route: &Route) -> Option<Position> {
    match grid(s) {
        Some(g) => g.panes().find_map(|(pos, r)| (r == route).then_some(pos)),
        None => (*s.route == *route).then_some(Position(0, 0)),
    }
}

/// The half of the hovered column the drop fills: it never spills onto a neighbour, and left
/// or right runs the full height because the new pane is a whole column.
fn shade([x, _, w, _]: [f32; 4], h: f32, top: f32, edge: Edge) -> [f32; 4] {
    let upper = (h - HANDLE) * top;
    match edge {
        Edge::Left => [x, 0.0, w / 2.0, h],
        Edge::Right => [x + w / 2.0, 0.0, w / 2.0, h],
        Edge::Top => [x, 0.0, w, upper],
        Edge::Bottom => [x, upper + HANDLE, w, h - HANDLE - upper],
    }
}

fn target_at(s: &App, [px, py]: [f32; 2], route: &Route) -> Option<Target> {
    if !enabled(s) { return None; }
    let [ax, ay, w, h] = s.kernel.slots.try_untracked(&DROP)?.area.get();
    let (x, y) = (px - ax, py - ay);
    let (pane, rect) = pane_rects(s, w, h)
        .into_iter()
        .find(|(_, r)| x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3])?;
    let edge = nearest_edge(rect, x, y);
    let rows: Vec<usize> = grid(s).map_or_else(|| vec![1], |g| g.columns.iter().map(|c| c.rows.len()).collect());
    plan(&rows, position(s, route), pane, edge)?;
    Some(Target { pane, edge, highlight: shade(rect, h, grid(s).map_or(0.5, |g| g.top), edge) })
}

impl Grid {
    /// Puts `route` in a pane on the `edge` side of `at`, moving it there if it is already on
    /// screen, and focuses it.
    fn place(&mut self, at: Position, edge: Edge, route: Route) {
        let from = self.panes().find_map(|(pos, r)| (*r == route).then_some(pos));
        let rows: Vec<usize> = self.columns.iter().map(|c| c.rows.len()).collect();
        let Some(spot) = plan(&rows, from, at, edge) else { return };
        self.drag = SplitDragState::Idle;
        let pane = match from {
            Some(Position(x, y)) => {
                let pane = self.columns[x].rows.remove(y);
                if self.columns[x].rows.is_empty() {
                    self.columns.remove(x);
                    self.equalize();
                }
                pane
            }
            None => Pane::new(route),
        };
        match spot {
            Spot::Column(i) => {
                self.columns.insert(i, Column { width: 1.0, rows: vec![pane] });
                self.equalize();
                self.focus = Position(i, 0);
            }
            Spot::Row(i, j) => {
                self.columns[i].rows.insert(j, pane);
                self.focus = Position(i, j);
            }
        }
    }
}

fn session_route(server: &ServerKey, id: &str) -> Route {
    Route::Session { id: id.to_owned(), server: server.clone() }
}

fn open_at(s: &mut App, target: Target, server: &ServerKey, id: &str, tx: &mut Tx) {
    if server != crate::servers::runtime::active(s) { return; }
    let route = session_route(server, id);
    sync(s, tx);
    ensure_grid(s);
    if let State::Split(g) = s.kernel.slots.get_mut(&SPLITS) {
        g.place(target.pane, target.edge, route.clone());
    }
    activate(s, &route, tx);
    keep_places(s, tx);
}

/// Notes the focused pane's place, as a side of the neighbour that outlives it.
pub(super) fn remember_closed(s: &mut App) {
    let Some(g) = grid(s) else { return };
    let Route::Session { id, .. } = g.focused() else { return };
    let Position(i, j) = g.focus;
    let (at, edge) = if g.columns[i].rows.len() == 2 {
        (Position(i, 0), if j == 0 { Edge::Top } else { Edge::Bottom })
    } else if i > 0 {
        (Position(i - 1, 0), Edge::Right)
    } else {
        (Position(0, 0), Edge::Left)
    };
    let id = id.clone();
    s.kernel.slots.get_mut(&DROP).closed.push((id, at, edge));
}

/// The reopen-tab shortcut: a tab that was closed with its pane gets the pane back.
pub(crate) fn reopen(s: &mut App, tx: &mut Tx) {
    let before = (*s.route).clone();
    s.reopen_tab(tx);
    let Route::Session { id, server } = (*s.route).clone() else { return };
    let closed = s.kernel.slots.try_untracked(&DROP)
        .and_then(|g| g.closed.iter().rposition(|(closed, ..)| *closed == id));
    let Some(n) = closed else { return };
    let (_, Position(i, j), edge) = s.kernel.slots.get_mut(&DROP).closed.remove(n);
    if !enabled(s) || *s.route == before { return; }
    // The other chat goes back where it was before the reopened one is placed beside it.
    activate(s, &before, tx);
    let last = grid(s).map_or(0, |g| g.columns.len() - 1);
    let target = Target { pane: Position(i.min(last), j), edge, highlight: [0.0; 4] };
    open_at(s, target, &server, &id, tx);
}

/// A sidebar row's `on_drag`. Returns whether the pointer is over a place to drop.
pub(crate) fn on_drag(s: &mut App, server: &ServerKey, id: &str, title: &str, uid: &str, d: &mut Drag, tx: &mut Tx) -> bool {
    if tx.button() != rune::PointerButton::Primary { return false; }
    if d.phase == Phase::Down {
        s.kernel.slots.get_mut(&DROP).dropped = None;
        return false;
    }
    let moved = d.dx.hypot(d.dy) >= SLOP;
    let target = if moved { target_at(s, d.window_point(), &session_route(server, id)) } else { None };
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

/// The dragged tab's session.
fn tab_session(s: &App, id: &str) -> Option<(ServerKey, String)> {
    let tab = s.tab(id).filter(|t| !t.is_draft())?;
    Some((tab.server.clone(), super::super::tab_strip::face(s, tab).title))
}

/// A tab pulled off the strip. Returns whether the pointer is over a place to drop.
pub(crate) fn tab_move(s: &mut App, id: &str, torn: bool, point: [f32; 2], tx: &mut Tx) -> bool {
    let session = tab_session(s, id).filter(|_| torn);
    let Some((server, title)) = session else {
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
    let target = target_at(s, point, &session_route(&server, id));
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
    let Some(target) = target_at(s, point, &session_route(&server, id)) else { return false };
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
