//! A window owns one live editor. Unfocused chats keep their real scrollports;
//! activation hands the editor over through the normal tab/draft machinery.
use super::*;
use crate::popup::{Item, Menu};
use opencode_i18n::t;
use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;
use rune::Tracked;
use rune_kit::headless::split_drag::{
    self, DragDirection, SplitDragConfig, SplitDragEffect, SplitDragEvent, SplitDragState,
    SplitKeyAxis, SplitKeyConfig, SplitKeyOutcome,
};
use std::cell::Cell;

pub(crate) mod drop;

pub(crate) static SPLITS: Slot<State> = Slot::new();
const MAX_COLUMNS: usize = 5;
const HANDLE: f32 = 6.0;
pub(crate) const ACROSS: &str = "chat-split-across";
pub(crate) const BELOW: &str = "chat-split-below";
const CLOSE: &str = "chat-close-pane";

pub(crate) enum State {
    Single(Cell<f32>),
    Split(Box<Grid>),
}

impl Default for State {
    fn default() -> Self { Self::Single(Cell::default()) }
}

struct Pane {
    route: Route,
    editor_y: Cell<f32>,
}

impl Pane {
    fn new(route: Route) -> Self { Self { route, editor_y: Cell::default() } }
}

#[derive(Clone, Copy, PartialEq)]
struct Position(usize, usize);

pub(crate) struct Grid {
    server: ServerKey,
    columns: Vec<Column>,
    focus: Position,
    // One ratio for the entire window, including columns split later.
    top: f32,
    drag: SplitDragState,
    tabs_version: u64,
}

struct Column {
    width: f32,
    rows: Vec<Pane>,
}

#[derive(Clone, Copy)]
enum Divider {
    Columns(usize),
    Rows,
}

enum Event {
    Visit(Route),
    Demote(Position, String),
    Add(Divider, Route),
    Close(Position),
    Resize(Divider, SplitDragEvent),
}

impl Grid {
    fn focused(&self) -> &Route {
        let Position(x, y) = self.focus;
        &self.columns[x].rows[y].route
    }

    fn panes(&self) -> impl Iterator<Item = (Position, &Route)> {
        self.columns.iter().enumerate().flat_map(|(x, col)| {
            col.rows.iter().enumerate().map(move |(y, pane)| (Position(x, y), &pane.route))
        })
    }

    fn equalize(&mut self) {
        let width = 1.0 / self.columns.len() as f32;
        for c in &mut self.columns { c.width = width; }
    }

    /// Returns the route to activate when removing the focused pane.
    fn step(&mut self, event: Event) -> Option<Route> {
        let Position(x, y) = self.focus;
        match event {
            Event::Visit(route) => {
                let existing = self.panes().find(|(_, r)| **r == route).map(|(pos, _)| pos);
                if let Some(pos) = existing {
                    self.focus = pos;
                } else {
                    self.columns[x].rows[y] = Pane::new(route);
                }
            }
            Event::Demote(Position(i, j), draft) => self.columns[i].rows[j] = Pane::new(Route::Draft(draft)),
            Event::Add(axis, route) => {
                self.drag = SplitDragState::Idle;
                match axis {
                    Divider::Columns(i) => {
                        self.columns.insert(i + 1, Column { width: 1.0, rows: vec![Pane::new(route)] });
                        self.equalize();
                        self.focus = Position(i + 1, 0);
                    }
                    Divider::Rows => {
                        self.columns[x].rows.push(Pane::new(route));
                        self.focus = Position(x, 1);
                    }
                }
            }
            Event::Close(pos @ Position(i, j)) => {
                self.drag = SplitDragState::Idle;
                self.columns[i].rows.remove(j);
                if self.columns[i].rows.is_empty() {
                    self.columns.remove(i);
                    self.equalize();
                    if i == x {
                        self.focus = Position(i.min(self.columns.len() - 1), 0);
                    } else if i < x {
                        self.focus.0 -= 1;
                    }
                } else if i == x {
                    self.focus.1 = 0;
                }
                if pos == Position(x, y) { return Some(self.focused().clone()); }
            }
            Event::Resize(divider, event) => {
                let effect = self.drag.step(event, &SplitDragConfig::new()).effect?;
                let size = match effect {
                    SplitDragEffect::UpdateLive(v) | SplitDragEffect::Reset { value: v } => v,
                    SplitDragEffect::Cancel { restore, .. } => restore,
                    SplitDragEffect::Commit { .. } => return None,
                };
                match divider {
                    Divider::Rows => self.top = size,
                    Divider::Columns(i) => {
                        self.columns[i + 1].width += self.columns[i].width - size;
                        self.columns[i].width = size;
                    }
                }
            }
        }
        None
    }
}

fn grid(s: &App) -> Option<&Grid> {
    match s.kernel.slots.try_untracked(&SPLITS)? {
        State::Split(g) => Some(g),
        State::Single(_) => None,
    }
}

pub(crate) fn shown(s: &App) -> bool {
    matches!(s.kernel.slots.get(&SPLITS), State::Split(g) if g.server == *s.checkout.active_untracked()) && enabled(s)
}

fn editor_y(s: &App) -> Option<&Cell<f32>> {
    match s.kernel.slots.try_untracked(&SPLITS)? {
        State::Single(y) => Some(y),
        State::Split(g) => Some(&g.columns[g.focus.0].rows[g.focus.1].editor_y),
    }
}

pub(super) fn editor_viewport(viewport: El) -> El {
    viewport.on_scroll_offset_state(|s: &mut App, at, tx| {
        if let Some(y) = editor_y(s) { y.set(at.offset[1]); }
        tx.live_only();
    })
}

pub(crate) fn holds_draft(s: &App, id: &str) -> bool {
    grid(s).is_some_and(|g| g.panes().any(|(_, r)| matches!(r, Route::Draft(d) if d == id)))
}

pub(crate) fn visible_parked_drafts(s: &App) -> Vec<String> {
    let Some(g) = grid(s) else { return Vec::new() };
    g.panes().filter(|(pos, _)| *pos != g.focus).filter_map(|(_, route)| crate::restore::draft_key(route)).collect()
}

/// The routed session is handled by the regular tab lifecycle.
pub(crate) fn previews<'a>(s: &'a App, server: &ServerKey) -> impl Iterator<Item = &'a str> {
    grid(s).filter(|g| g.server == *server).into_iter().flat_map(|g| {
        g.panes().filter_map(|(pos, r)| match r {
            Route::Session { id, .. } if pos != g.focus => Some(id.as_str()),
            _ => None,
        })
    })
}

/// Adds the unfocused panes' chats to `ids`, the sessions whose data must stay loaded. A chat
/// opened from the sessions list has no tab to keep it.
pub(crate) fn keep(s: &App, server: &ServerKey, ids: &mut Vec<String>) {
    ids.extend(previews(s, server).map(str::to_owned));
}

/// Closes the unfocused panes of deleted or archived sessions. With tabs, [`sync`] closes them
/// as their tabs go; the sessions list has no tabs to watch.
pub(crate) fn close_sessions(s: &mut App, server: &ServerKey, ids: &[String], tx: &mut Tx) -> bool {
    if !s.session_list_surface() { return false; }
    let mut changed = false;
    while let Some(g) = grid(s).filter(|g| g.server == *server) {
        let gone = g.panes().find_map(|(pos, r)| match r {
            Route::Session { id, .. } if pos != g.focus && s.ancestors(id).any(|a| ids.iter().any(|d| d == a)) => Some(pos),
            _ => None,
        });
        let Some(pos) = gone else { break };
        step(s, Event::Close(pos));
        changed = true;
    }
    if changed { keep_places(s, tx); }
    changed
}

pub(crate) fn demote(s: &mut App, id: &str, draft: &str) {
    let Some(g) = grid(s).filter(|g| g.server == *s.checkout.active_untracked()) else { return };
    let pos = g.panes().find_map(|(pos, r)| r.is_session(id).then_some(pos));
    if let Some(pos) = pos { step(s, Event::Demote(pos, draft.to_owned())); }
}

fn step(s: &mut App, event: Event) -> Option<Route> {
    let state = s.kernel.slots.get_mut(&SPLITS);
    let State::Split(g) = state else { return None };
    let next = g.step(event);
    if g.columns.len() == 1 && g.columns[0].rows.len() == 1 {
        *state = State::Single(g.columns[0].rows[0].editor_y.clone());
    }
    next
}

/// Tab navigation settles every scrollport. Preserve detached previews, including
/// those remounted under another column after a split or close.
fn keep_places(s: &App, tx: &mut Tx) {
    tx.settle_keep_scroll();
    if let Some(y) = editor_y(s).map(Cell::get).filter(|&y| y > 0.0) {
        tx.scroll_to_y("editor-scroll", y);
    }
    if let Some(g) = grid(s) {
        for (pos @ Position(i, j), route) in g.panes() {
            let y = g.columns[i].rows[j].editor_y.get();
            if pos != g.focus && y > 0.0 && let Some(id) = crate::restore::draft_key_ref(route) {
                tx.scroll_to_y(format!("preview-{id}-editor-scroll"), y);
            }
        }
    }
    for id in previews(s, s.checkout.active_untracked()) {
        if let Some((row, at)) = s.timeline_fx.ends.place(id) { tx.scroll_key_to(row, at); }
    }
}

/// Sidebar, shortcuts, history, and draft promotion all commit through the window route.
pub(crate) fn sync(s: &mut App, tx: &mut Tx) -> bool {
    let Some(g) = grid(s) else { return false };
    if g.server != *crate::servers::runtime::active(s) || !available(s) {
        *s.kernel.slots.get_mut(&SPLITS) = State::default();
        return true;
    }
    let route = Tracked::untracked(&s.route);
    let mut changed = matches!(route, Route::Session { .. } | Route::Draft(_)) && route != g.focused();
    let version = Tracked::version(&s.tabs);
    let tabs_changed = g.tabs_version != version;
    if changed { step(s, Event::Visit(route.clone())); }
    if tabs_changed {
        let listed = s.session_list_surface();
        while let Some(g) = grid(s) {
            let missing = g.panes().find(|(pos, r)| *pos != g.focus && match r {
                Route::Draft(id) => s.tab(id).is_none(),
                // Chats opened from the sessions list have no tab.
                Route::Session { .. } if listed => false,
                Route::Session { id, server } => {
                    let root = crate::session_state::tab_root_of(s, server, id);
                    !s.tabs.iter().any(|tab| tab.is(server, &root))
                }
                _ => true,
            }).map(|(pos, _)| pos);
            let Some(pos) = missing else { break };
            step(s, Event::Close(pos));
            changed = true;
        }
        if let State::Split(g) = s.kernel.slots.get_mut(&SPLITS) { g.tabs_version = version; }
    }
    if changed { keep_places(s, tx); }
    changed
}

pub(super) fn activate(s: &mut App, route: &Route, tx: &mut Tx) {
    match route {
        Route::Session { id, server } if server == crate::servers::runtime::active(s) => s.open(id, tx),
        Route::Draft(id) if s.tab(id).is_some() => s.select_tab(id, tx),
        _ => return,
    }
    sync(s, tx);
    s.focus_composer(tx);
}

// Use the same bounds when building the menu and when the popup returns a choice.
fn split_target(s: &App, id: &str) -> Option<Divider> {
    let g = grid(s);
    let x = g.map_or(0, |g| g.focus.0);
    match id {
        ACROSS if g.is_none_or(|g| g.columns.len() < MAX_COLUMNS) => Some(Divider::Columns(x)),
        BELOW if g.is_none_or(|g| g.columns[x].rows.len() == 1) => Some(Divider::Rows),
        _ => None,
    }
}

pub(super) fn available(s: &App) -> bool {
    // Fixtures and servers without a flag response use the desktop channel default.
    let flags = s.kernel.slots.get(&crate::session::meta::flags::FLAGS);
    flags.flags_for(s.checkout.active_untracked(), None)
        .and_then(|map| map.get("split_sessions").copied())
        .unwrap_or_else(|| matches!(crate::updater::build_channel(), "local" | "dev"))
}

pub(crate) fn enabled(s: &App) -> bool {
    available(s) && !s.narrow() && !s.settings_open()
        && matches!(*s.route, Route::Session { .. } | Route::Draft(_))
}

pub(crate) fn menu(s: &App, existing: Option<Menu>) -> Option<Menu> {
    if !enabled(s) { return existing; }
    let mut menu = match existing {
        Some(menu) => menu.separator(),
        None => Menu::new(t!("ui.message.moreActions")),
    }.min_width(192.0)
        .item(Item::new(ACROSS, t!("rune.session.splitHorizontal")).enabled(split_target(s, ACROSS).is_some()))
        .item(Item::new(BELOW, t!("rune.session.splitVertical")).enabled(split_target(s, BELOW).is_some()));
    if grid(s).is_some() { menu = menu.item(Item::new(CLOSE, t!("rune.session.closePane"))); }
    Some(menu)
}

/// Turns the single chat into a grid of one pane, ready to be split.
fn ensure_grid(s: &mut App) {
    if grid(s).is_none() {
        let g = Grid {
            server: crate::servers::runtime::active(s).clone(),
            columns: vec![Column { width: 1.0, rows: vec![Pane {
                route: (*s.route).clone(), editor_y: editor_y(s).cloned().unwrap_or_default(),
            }] }],
            focus: Position(0, 0),
            top: 0.5,
            drag: SplitDragState::Idle,
            tabs_version: Tracked::version(&s.tabs),
        };
        *s.kernel.slots.get_mut(&SPLITS) = State::Split(Box::new(g));
    }
}

fn close_pane(s: &mut App, tx: &mut Tx) -> Option<Route> {
    let g = grid(s)?;
    let closed = g.focused().clone();
    if let Some(next) = step(s, Event::Close(g.focus)) { activate(s, &next, tx); }
    keep_places(s, tx);
    // Switching first parks any unsent content, including attachments, on the old tab.
    if let Route::Draft(id) = &closed && !s.draft_has_content(id) {
        s.close_tab(id, tx);
    }
    Some(closed)
}

/// The close-tab shortcut on a split view, as in a browser: the focused pane goes and so does
/// its session's tab.
pub(crate) fn close_focused(s: &mut App, tx: &mut Tx) {
    sync(s, tx);
    let place = drop::focused_place(s);
    if let Some(Route::Session { id, .. }) = close_pane(s, tx) {
        let tab = s.tab(&id).map(crate::tabs::Tab::uid);
        if let Some(tab) = tab { s.close_tab(&tab, tx); }
    }
    // After the close, which forgets older places of the same session.
    if let Some(place) = place { drop::remember_closed(s, place); }
}

pub(crate) fn pick(s: &mut App, id: &str, tx: &mut Tx) -> bool {
    if !matches!(id, ACROSS | BELOW | CLOSE) { return false; }
    if !enabled(s) { return true; }
    sync(s, tx);
    if id == CLOSE {
        close_pane(s, tx);
        return true;
    }
    let Some(axis) = split_target(s, id) else { return true };
    let draft = crate::tabs::draft_id();
    let next = Route::Draft(draft.clone());
    let tab = crate::tabs::Tab::draft(draft, s.composer_directory());
    if crate::tabs::sections::on(s) { s.tabs.insert(0, tab); } else { s.tabs.push(tab); }
    ensure_grid(s);
    step(s, Event::Add(axis, next.clone()));
    activate(s, &next, tx);
    keep_places(s, tx);
    s.apply_default_destination();
    s.save_tabs();
    super::sidebar::rows::start_at_top(s, tx);
    true
}

fn context(s: &mut App, press: rune::PointerPress, tx: &mut Tx) {
    crate::popup::context::open(s, Default::default(), press, tx);
}

fn divider(g: &Grid, p: &Pal, axis: Divider, extent: f32) -> El {
    let (size, span, min, keys, direction) = match axis {
        Divider::Rows => (g.top, 1.0, 190.0, SplitKeyAxis::Vertical, DragDirection::Forward),
        Divider::Columns(i) => {
            let width = g.columns[i].width;
            (width, width + g.columns[i + 1].width, 250.0, SplitKeyAxis::Horizontal, sidebar::sidebar_direction())
        }
    };
    let min = (min / extent).min(span * 0.45);
    let max = span - min;
    let key_config = SplitKeyConfig::new(keys, direction, 8.0 / extent, 32.0 / extent, min, max);
    let across = matches!(axis, Divider::Columns(_));
    let bar = if across {
        row().w(HANDLE).h_full().center().child(el().w(1.0).h_full().fill(p.border))
    } else {
        col().h(HANDLE).w_full().center().child(el().h(1.0).w_full().fill(p.border))
    };
    bar.role("separator").focusable(true).focus_inset(p).shrink_by(0.0).hover(p.hover)
        .cursor(if across { Cursor::ResizeColumn } else { Cursor::ResizeRow })
        .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| {
            let event = match d.phase {
                Phase::Down => SplitDragEvent::press(0.0, size, min, max),
                Phase::Move => SplitDragEvent::Moved { position: direction.apply(if across { d.dx } else { d.dy }) / extent },
                Phase::Up if d.cancelled() => SplitDragEvent::Cancel,
                Phase::Up => SplitDragEvent::Release,
            };
            step(s, Event::Resize(axis, event));
            tx.instant();
        })
        .on_key(move |s: &mut App, ev: &rune::KeyEvent, tx: &mut Tx| {
            let SplitKeyOutcome::Set { value, .. } = split_drag::step_key(size, ev, &key_config) else { return false };
            step(s, Event::Resize(axis, SplitDragEvent::Reset { value }));
            tx.instant();
            true
        })
}

fn pane_content(s: &App, p: &Pal, route: &Route, size: (f32, f32), focused: bool) -> El {
    let content = match route {
        Route::Session { id, .. } => session_page(s, p, id),
        Route::Draft(id) if !focused => draft_layout(s, p, size, Some(id)).inert(),
        Route::Draft(_) => draft_region(s, p, size),
        _ => unreachable!(),
    };
    if focused && enabled(s) { content.on_secondary_press(context) } else { content }
}

pub(super) fn draft_title(p: &Pal) -> El {
    row().center().h(32.0)
        .child(text(t!("command.session.new")).font(UI_MED).color(p.muted))
}

pub(super) fn parked_dock(s: &App, p: &Pal, id: &str, child: bool) -> El {
    let dock = dock_frame().inert();
    if child { return dock.children(crate::subagents::reply::status_line(s, p, id)); }
    let queue = !crate::queue::rows(s, id).is_empty();
    dock.children(queue.then(|| crate::queue::panel(s, p, id, s.busy(id))))
        .child(parked_composer(s, p, id, true))
}

pub(super) fn parked_session<'a>(s: &'a App, id: &str) -> Option<&'a Route> {
    let g = grid(s).filter(|g| g.server == *s.checkout.active_untracked())?;
    g.panes().find_map(|(pos, r)| (pos != g.focus && r.is_session(id)).then_some(r))
}

fn activate_on_press(cell: El, route: &Route) -> El {
    let click = route.clone();
    let right = route.clone();
    cell.on_background_press(move |s: &mut App, tx: &mut Tx| activate(s, &click, tx))
        .on_secondary_press(move |s: &mut App, press, tx| {
            activate(s, &right, tx);
            context(s, press, tx);
        })
}

pub(super) fn page(s: &App, p: &Pal, size: (f32, f32), covered: bool, cx: &Cx<App>) -> El {
    let Some(g) = grid(s).filter(|_| shown(s)) else {
        return pane_content(s, p, &s.route, size, true);
    };
    let width = (size.0 - HANDLE * (g.columns.len() - 1) as f32).max(1.0);
    let height = (size.1 - HANDLE).max(1.0);
    let mut layout = row().key("chat-grid").w_full().grow(1.0).shrink().min_h(0.0);
    session_view::style::set_content_w(session_view::TimelineHost::content_width(s));
    for (i, column) in g.columns.iter().enumerate() {
        let w = column.width * width;
        let mut stack = col().key(format!("chat-column-{i}")).w(w).h_full().min_w(0.0).min_h(0.0);
        for (j, pane) in column.rows.iter().enumerate() {
            let route = &pane.route;
            let h = if column.rows.len() == 1 { size.1 } else if j == 0 { height * g.top } else { height * (1.0 - g.top) };
            let mut cell = col().key(format!("chat-{i}-{j}")).w_full().h(h).min_h(0.0).clip_soft(0.0);
            let focused = Position(i, j) == g.focus;
            let content = pane_content(s, p, route, (w, h), focused);
            if focused {
                // Only the focused pane owns a file drop target and overlay.
                #[cfg(not(target_arch = "wasm32"))]
                let content = crate::dropzone::page(content);
                // The ring says which pane typing and ⌘W go to.
                let ring = el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .radius(10.0).border(1.5, p.v2.icon_accent).paint_order(3);
                cell = crate::dropzone::screen(cell, covered).child(content)
                    .child(crate::dropzone::overlay(s, p, (w, h))).child(ring);
            } else {
                cell = activate_on_press(cell, route).child(content);
            }
            if let Route::Session { id, .. } = route && !crate::panels::view::toggle_in_strip(s) {
                // The tray belongs to the live chat. `resizing` pins the toggle to its pane without a spring.
                let toggle = if focused {
                    crate::panels::view::side_toggle(s, p)
                        .map(|toggle| crate::shell::focus_mode::wrap_side_toggle(s, p, cx, toggle.el, 10.0, 12.0, true))
                } else {
                    crate::panels::view::side_toggle_preview(s, p, id)
                        .map(|toggle| toggle.pin(None, Some(10.0), Some(12.0), None).motion(Spring::NONE))
                };
                cell = cell.children(toggle.map(|toggle| toggle.paint_order(2)));
            }
            if j > 0 { stack = stack.child(divider(g, p, Divider::Rows, height).key(format!("chat-row-{i}"))); }
            stack = stack.child(cell);
        }
        if i > 0 {
            layout = layout.child(divider(g, p, Divider::Columns(i - 1), width).key(format!("chat-col-{i}")));
        }
        layout = layout.child(stack);
    }
    layout
}
