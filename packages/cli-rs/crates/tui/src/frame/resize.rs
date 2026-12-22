//! Drag handling for pane resize.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use opentui::input::{MouseButton, MouseEvent, MouseEventKind};

use crate::prelude::*;

const DOUBLE_CLICK: Duration = Duration::from_millis(300);

/// Names the commit whose write is outstanding, across panes and TUIs, so an older write's completion clears only
/// its own.
static COMMITS: AtomicU64 = AtomicU64::new(0);

type Size = Box<dyn Fn(&Tui) -> u16>;
type Clamp = Box<dyn Fn(&Tui, i64) -> u16>;
type FromMouse = Box<dyn Fn(&Tui, u16) -> i64>;
type Commit = Box<dyn Fn(&Tui, u16)>;
type Hidden = Box<dyn Fn(&Tui) -> Option<bool>>;
type End = Box<dyn Fn(&Tui, bool)>;

pub struct Rules {
    pub default: Size,
    pub clamp: Clamp,
    pub from_mouse: FromMouse,
    pub commit: Commit,
    /// A pane a drag can hide and show, when it can.
    pub collapse: Option<Collapse>,
}

/// How a drag hides and shows a pane: past `below` columns from its edge the pane hides, live, and the release keeps
/// what shows.
pub struct Collapse {
    pub below: i64,
    /// Whether the pane is hidden now; `None` while it cannot hide.
    pub hidden: Hidden,
    /// The press ended with the pane hidden, or shown.
    pub end: End,
}

pub struct PaneResize {
    rules: Rules,
    /// The size the store holds (`options.value`); `None` is the default, which can depend on the room.
    preferred: Cell<Option<u16>>,
    requested: Cell<Option<u16>>,
    resizing: Cell<bool>,
    moved: Cell<bool>,
    last_click: Cell<Option<Instant>>,
    /// The commit whose write is outstanding, and the size it holds: a reload that reads the layout file before
    /// that write lands must not undo the drag, while one after it takes whatever the file holds.
    committed: Cell<Option<(u64, u16)>>,
    /// While a press of a pane that can hide lasts: whether it was hidden at the press, and is now.
    collapsed: Cell<Option<(bool, bool)>>,
}

impl PaneResize {
    pub fn new(rules: Rules) -> Rc<Self> {
        Rc::new(Self {
            rules,
            preferred: Cell::new(None),
            requested: Cell::new(None),
            resizing: Cell::new(false),
            moved: Cell::new(false),
            last_click: Cell::new(None),
            committed: Cell::new(None),
            collapsed: Cell::new(None),
        })
    }

    /// The stored size changed; it applies unless a resize is under way. A write from anywhere else can reload the
    /// layout before this TUI's own write lands, so a reload that does not hold the size being written keeps it.
    pub fn set_value(&self, value: Option<u16>) {
        if self.resizing.get() {
            return;
        }
        if let Some((_, committed)) = self.committed.get() {
            if value != Some(committed) {
                return;
            }
            self.committed.set(None);
        }
        self.requested.set(value);
        self.preferred.set(value);
    }

    /// The commit whose write has not completed, if any.
    pub fn writing(&self) -> Option<u64> {
        self.committed.get().map(|(commit, _)| commit)
    }

    /// The write of `commit` completed: a reload now takes whatever the file holds, including another client's size.
    pub fn written(&self, commit: u64) {
        if self.committed.get().is_some_and(|(outstanding, _)| outstanding == commit) {
            self.committed.set(None);
        }
    }

    pub fn size(&self, tui: &Tui) -> u16 {
        let preferred = self.preferred.get().unwrap_or_else(|| (self.rules.default)(tui));
        (self.rules.clamp)(tui, i64::from(preferred))
    }

    pub fn resizing(&self) -> bool {
        self.resizing.get()
    }

    /// Whether a drag under way hides the pane; `None` outside one.
    pub fn collapsed(&self) -> Option<bool> {
        self.collapsed.get().map(|(_, now)| now)
    }

    /// Stores `next` as the preferred size, which `size` clamps to the room there is.
    fn commit(&self, tui: &Tui, next: u16) {
        self.preferred.set(Some(next));
        if self.requested.get().unwrap_or_else(|| (self.rules.default)(tui)) == next {
            return;
        }
        self.requested.set(Some(next));
        self.committed.set(Some((COMMITS.fetch_add(1, Ordering::Relaxed) + 1, next)));
        (self.rules.commit)(tui, next);
    }

    fn down(&self, tui: &Tui, now: Instant) {
        let hidden = self.rules.collapse.as_ref().and_then(|collapse| (collapse.hidden)(tui));
        self.collapsed.set(hidden.map(|hidden| (hidden, hidden)));
        if !hidden.unwrap_or(false)
            && self.last_click.take().is_some_and(|click| now.duration_since(click) < DOUBLE_CLICK)
        {
            self.collapsed.set(None);
            self.resizing.set(false);
            self.commit(tui, (self.rules.default)(tui));
            return;
        }
        self.moved.set(false);
        self.resizing.set(true);
    }

    fn drag(&self, tui: &Tui, x: u16) {
        if !self.resizing.get() {
            return;
        }
        self.moved.set(true);
        self.last_click.set(None);
        let wanted = (self.rules.from_mouse)(tui, x);
        if let (Some(collapse), Some((start, _))) = (&self.rules.collapse, self.collapsed.get()) {
            let hide = wanted < collapse.below;
            self.collapsed.set(Some((start, hide)));
            if hide {
                return;
            }
        }
        self.preferred.set(Some((self.rules.clamp)(tui, wanted)));
    }

    fn finish(&self, tui: &Tui, x: u16, now: Instant) {
        let collapsed = self.collapsed.take();
        if !self.resizing.replace(false) {
            return;
        }
        let end = |hidden: bool| {
            if let Some(collapse) = &self.rules.collapse {
                (collapse.end)(tui, hidden);
            }
        };
        match collapsed {
            // A press on the hidden pane's edge that never brought it out is a click: it shows.
            Some((true, true)) => {
                self.preferred.set(self.requested.get());
                end(false);
            }
            // A click on the shown pane's handle hides it, as its key does; the handle then moves to the screen's edge,
            // so a double click hides the pane and its second click lands where the handle was.
            Some((false, false)) if !self.moved.get() => end(true),
            // Hidden by the drag: the width it had stays for its return.
            Some((false, true)) => {
                self.preferred.set(self.requested.get());
                end(true);
            }
            _ if !self.moved.get() => {
                // A click keeps the preference: committing the size shown would store it clamped to this terminal.
                self.last_click.set(Some(now));
            }
            Some(_) => {
                self.commit(tui, (self.rules.clamp)(tui, (self.rules.from_mouse)(tui, x)));
                end(false);
            }
            None => self.commit(tui, (self.rules.clamp)(tui, (self.rules.from_mouse)(tui, x))),
        }
    }
}

pub struct Handle {
    tui: Weak<Tui>,
    resize: Rc<PaneResize>,
    right: bool,
    hovered: Rc<Cell<bool>>,
}

pub fn handle(app: &App, tui: Weak<Tui>, resize: Rc<PaneResize>, right: bool) -> Custom<Handle> {
    let hovered = Rc::new(Cell::new(false));
    let handle = Custom::new(app, Handle { tui: tui.clone(), resize, right, hovered: hovered.clone() })
        .absolute()
        .position(Edge::Top, 0)
        .width(2)
        .height(Length::Percent(100.0))
        .z_index(10)
        .mouse_pointer(MousePointer::EW_RESIZE);
    // The handler must not hold the widget: a widget that owns a handler holding itself is never freed.
    handle.on_hover(move |cx, over| {
        hovered.set(over);
        if let Some(tui) = tui.upgrade() {
            super::pointer::on_bar(&tui, over);
        }
        cx.app().request_redraw();
    })
}

impl Component for Handle {
    fn paint(&self, painter: &mut Painter<'_>) {
        let Some(tui) = self.tui.upgrade() else { return };
        if self.hovered.get() || self.resize.resizing() {
            let color = tui.page().background.raised.high;
            painter.fill(i32::from(self.right), 0, 1, painter.height(), color);
        }
    }

    fn mouse(&mut self, cx: &mut Cx<'_>, event: &MouseEvent, _local: (i32, i32)) -> bool {
        let Some(tui) = self.tui.upgrade() else { return false };
        let now = cx.now();
        let resize = &self.resize;
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => resize.down(&tui, now),
            MouseEventKind::Drag(MouseButton::Left) => resize.drag(&tui, event.x),
            MouseEventKind::Up(MouseButton::Left) => {
                resize.finish(&tui, event.x, now);
                // Nobody else sees this release, which may be outside the window.
                super::pointer::seen(&tui, event);
            }
            _ => return false,
        }
        cx.defer(bind!(self.tui, |tui, _| super::refresh(&tui)));
        true
    }
}
