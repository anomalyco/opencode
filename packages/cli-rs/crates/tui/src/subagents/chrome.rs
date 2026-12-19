//! A child view's one-row breadcrumb header and its quiet one-row bottom strip, and the keys a read-only child takes:
//! `esc` and `↑` to the parent, `←` and `→` to its siblings, `ctrl+d` twice to stop it and everything below it.
//!
//! The header has the whole row for the breadcrumb, with the sibling counter on the right. The strip is one row in the
//! prompt body's surface behind the session's `┃` spine, with the prompt box's half-cell caps above and below it, in
//! the neutral border color so it never reads as an editable prompt: progress and identity (model and provider first,
//! the agent last on a very wide row) on the left, and on the right the root's own footer surface (the context ring,
//! tokens, cost and `⠖ N agents`) mounted for this session, then the few keys that fit.

use std::cell::OnceCell;

use opencode_plugin::{abi, slot};
use opencode_tui_ui::motion::{ScannerOptions, ScannerStyle, Spinner, SpinnerColor, scanner_colors, scanner_frames};

use super::{Family, Glyph, cut, width};
use crate::prelude::*;

/// How long `ctrl+d` stays armed.
const ARM: Duration = Duration::from_secs(3);
/// The parent crumb's cap, in cells.
const PARENT: usize = 20;
/// The strip's text starts where the transcript's and the prompt's do: past the spine and two cells.
const INSET: u32 = 2;
/// The prompt body's right padding, kept inside the strip's band.
const RIGHT: u32 = 2;
/// The agent joins the identity, last and muted, from this terminal width.
const AGENT_WIDTH: u16 = 150;

pub struct Chrome(Rc<Inner>);

pub(crate) struct Inner {
    tui: Weak<Tui>,
    session: SessionID,
    child: Cell<bool>,
    /// The session was read once; a later flush reads it again only when something it shows may have changed.
    synced: Cell<bool>,
    /// A permission or form dock is up and owns `esc`, `ctrl+d` and the arrows.
    dock: Cell<bool>,
    armed: Cell<bool>,
    timer: Cell<Option<TimerId>>,
    header: View,
    crumbs: View,
    counter: Text,
    strip: Strip,
    status: View,
    status_text: Text,
    spinner: RefCell<Option<Spinner>>,
    identity: Text,
    /// Host slot for Quiet's scrolled-away Living 3×3 pill (lazy; hidden unless scrolled away and working).
    pill_slot: View,
    quiet_pill: OnceCell<Rc<crate::routes::session::quiet::Pill>>,
    /// The root's footer surface, mounted for this session: the context ring and `⠖ N agents`.
    usage: View,
    footer: RefCell<Option<opencode_plugin::SlotMount>>,
    stop: Text,
    back: Text,
    model: RefCell<Option<Model>>,
    /// The crumbs drawn, so a sync that changed nothing in them keeps their widgets.
    drawn: RefCell<Option<(Vec<Crumb>, u32)>>,
    layers: RefCell<Vec<Disposer>>,
}

/// What the rows show. It holds no wall-clock value while the child works, so a flush that changed nothing draws
/// nothing.
#[derive(Clone, Debug, PartialEq)]
struct Model {
    /// Parent first.
    ancestors: Vec<(SessionID, String)>,
    title: String,
    agent: String,
    /// The model, its provider and its variant as the prompt names them.
    model: Option<super::Identity>,
    siblings: (usize, usize),
    glyph: Glyph,
    /// Whole seconds worked once settled; 0 while it works.
    worked: u64,
    /// Sessions working below it, which a stop takes along.
    below: usize,
    /// It works itself, also while an ask shows over the work.
    working: bool,
}

impl Model {
    fn running(&self) -> bool {
        self.working || self.below > 0
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Crumb {
    text: String,
    target: Option<SessionID>,
    current: bool,
}

impl Chrome {
    pub fn new(tui: &Tui, session: &SessionID) -> Self {
        let app = &tui.app;
        let crumbs = View::new(app).row().grow(1.0).shrink(1.0).min_width(0).overflow(Overflow::Hidden);
        let counter = Text::new(app, "").wrap(WrapMode::None).shrink(0.0).mouse_pointer(MousePointer::POINTER);
        let header = View::new(app)
            .row()
            .shrink(0.0)
            .margin_edge(Edge::Bottom, 1)
            .gap(2)
            .visible(false)
            .child(&crumbs)
            .child(&counter);
        let status_text = Text::new(app, "").wrap(WrapMode::None).shrink(0.0);
        let status = View::new(app).row().shrink(0.0).child(&status_text);
        let identity = Text::new(app, "").wrap(WrapMode::None).min_width(0).shrink(1.0);
        let left = View::new(app)
            .row()
            .gap(2)
            .grow(1.0)
            .shrink(1.0)
            .min_width(0)
            .overflow(Overflow::Hidden)
            .child(&status)
            .child(&identity);
        let pill_slot = View::new(app).row().shrink(0.0).visible(false);
        let usage = View::new(app).row().shrink(0.0);
        let stop = Text::new(app, "").wrap(WrapMode::None).shrink(0.0).mouse_pointer(MousePointer::POINTER);
        let back = Text::new(app, "").wrap(WrapMode::None).shrink(0.0);
        let right = View::new(app).row().gap(2).shrink(0.0).child(&pill_slot).child(&usage).child(&stop).child(&back);
        let strip = Strip::new(app, &left, &right);
        strip.paint(&tui.page());
        let inner = Rc::new(Inner {
            tui: tui.weak(),
            session: session.clone(),
            child: Cell::new(false),
            synced: Cell::new(false),
            dock: Cell::new(false),
            armed: Cell::new(false),
            timer: Cell::new(None),
            header,
            crumbs,
            counter,
            strip,
            status,
            status_text,
            spinner: RefCell::default(),
            identity,
            pill_slot,
            quiet_pill: OnceCell::new(),
            usage,
            footer: RefCell::default(),
            stop,
            back,
            model: RefCell::default(),
            drawn: RefCell::default(),
            layers: RefCell::default(),
        });
        inner.header.on_resize(bind!(inner, |inner, cx, rect: &Rect| {
            if inner.drawn.borrow().as_ref().is_some_and(|(_, drawn)| *drawn != rect.width as u32) {
                cx.app().defer(bind!(inner, |inner, _| inner.render()));
            }
        }));
        let click = |text: &Text, action: fn(&Rc<Inner>, &Tui)| {
            text.on_mouse(bind!(inner, |inner, _, event: &MouseEvent| {
                if !matches!(event.kind, MouseEventKind::Up(_)) {
                    return;
                }
                let Some(tui) = inner.tui.upgrade() else { return };
                tui.app.defer(bind!(inner, |inner, _| {
                    if let Some(tui) = inner.tui.upgrade() {
                        action(&inner, &tui);
                    }
                }));
            }));
        };
        click(&inner.counter, |_, tui| picker(tui));
        click(&inner.stop, |inner, tui| {
            if !inner.dock.get() {
                inner.stop(tui);
            }
        });
        click(&inner.back, |inner, tui| {
            // While a dock is up its own buttons answer it; the hint only says what `esc` does.
            if !inner.dock.get() {
                inner.back(tui);
            }
        });
        inner.register(tui);
        Self(inner)
    }

    pub fn header(&self) -> &View {
        &self.0.header
    }

    pub fn strip(&self) -> &View {
        &self.0.strip.root
    }

    pub fn child(&self) -> bool {
        self.0.child.get()
    }

    pub(crate) fn weak(&self) -> Weak<Inner> {
        Rc::downgrade(&self.0)
    }

    /// Reads the child's metadata (never another session's messages) when this family, its asks or the catalogs
    /// changed, and draws both rows when what they show changed.
    pub fn sync(&self, tui: &Tui, changes: &Changes, dock: bool) {
        let inner = &self.0;
        if let Some(footer) = &*inner.footer.borrow() {
            crate::plugins::host::changed(tui, changes, |changed| footer.sync(tui, changed));
        }
        let dock_changed = inner.dock.replace(dock) != dock;
        let bits = Touched::INFO | Touched::STATUS | Touched::PERMISSIONS | Touched::FORMS | Touched::JOBS;
        let relevant = dock_changed
            || changes.all()
            || changes.any_location()
            || (changes.any(bits)
                && tui.data.read(|state| {
                    let root = state.root(&inner.session);
                    changes.sessions_with(state, bits).any(|id| state.root(id) == root)
                }));
        if !relevant && inner.synced.get() {
            if inner.child.get()
                && changes.has(&inner.session, Touched::CONTENT | Touched::SHAPE)
                && crate::routes::session::grouping::quiet(&tui.settings.info())
                && crate::plugins::host::is_scrolled_away(tui, &inner.session)
                && inner.sync_quiet_pill(tui, false)
            {
                inner.notify_footer(tui, &abi::Changed { local: true, ..abi::Changed::default() });
                inner.render();
            }
            return;
        }
        inner.synced.set(true);
        let read = tui.data.read(|state| {
            let info = state.session(&inner.session)?;
            info.parent_id.as_ref()?;
            let family = Family::read(state, &inner.session);
            let glyph = family.glyph(state, info);
            let (siblings, index) = family.siblings(state, &inner.session);
            Some(Model {
                ancestors: super::ancestors(state, &inner.session)
                    .into_iter()
                    .map(|info| (info.id.clone(), super::title(info)))
                    .collect(),
                title: super::title(info),
                agent: super::agent(info),
                model: None,
                siblings: (index + 1, siblings.len()),
                glyph,
                worked: if glyph == Glyph::Working { 0 } else { super::worked(info) },
                below: family.working_below(state, inner.session.as_str()),
                working: family.working(state, inner.session.as_str()),
            })
            .map(|model| (model, info.model.clone()))
        });
        // The catalog's names are reads of their own, taken after the session's.
        let model = read.map(|(model, reference)| Model {
            model: reference.as_ref().map(|reference| super::identity(tui, reference)),
            ..model
        });
        let child = model.is_some();
        let was_child = inner.child.replace(child);
        inner.header.visible(child);
        inner.strip.root.visible(child);
        if child {
            if !was_child {
                crate::plugins::host::set_quiet_chrome(tui, Rc::downgrade(inner));
            }
            inner.mount_footer(tui);
        } else if was_child {
            crate::plugins::host::clear_quiet_chrome(tui, &Rc::downgrade(inner));
            if let Some(pill) = inner.quiet_pill.get() {
                let _ = pill.hide_immediate();
            }
        }
        // Nothing left to stop, or a dock over the strip, disarms `ctrl+d`.
        if dock || !model.as_ref().is_some_and(Model::running) {
            inner.armed.set(false);
            if let Some(timer) = inner.timer.take() {
                tui.app.cancel_timer(timer);
            }
        }
        if dock_changed || *inner.model.borrow() != model {
            *inner.model.borrow_mut() = model;
            inner.render();
        } else if child && inner.sync_quiet_pill(tui, false) {
            inner.notify_footer(tui, &abi::Changed { local: true, ..abi::Changed::default() });
            inner.render();
        }
    }

    pub fn restyle(&self, tui: &Tui) {
        let inner = &self.0;
        inner.drawn.take();
        inner.spinner.take();
        inner.status.clear();
        inner.status.add(&inner.status_text);
        inner.strip.paint(&tui.page());
        let restyled = inner.footer.borrow().as_ref().is_none_or(|footer| footer.restyle(tui));
        if !restyled {
            inner.footer.take();
            inner.usage.clear();
            if inner.child.get() {
                inner.mount_footer(tui);
            }
        }
        inner.render();
    }
}

impl Drop for Chrome {
    fn drop(&mut self) {
        if let Some(pill) = self.0.quiet_pill.get() {
            let _ = pill.hide_immediate();
        }
        self.0.spinner.take();
        let Some(tui) = self.0.tui.upgrade() else { return };
        if self.0.child.get() {
            crate::plugins::host::clear_quiet_chrome(&tui, &Rc::downgrade(&self.0));
        }
        if let Some(timer) = self.0.timer.take() {
            tui.app.cancel_timer(timer);
        }
        let layers = std::mem::take(&mut *self.0.layers.borrow_mut());
        tui.app.defer(move |_| drop(layers));
    }
}

/// Opens the popup on `Subagents`, as `↓` does.
fn picker(tui: &Tui) {
    let _ = tui.keymap.dispatch("session.child.first", Some("subagents"));
}

/// The strip as the prompt box draws itself (`prompt::editor::mount`): a body in the prompt's surface behind the `┃`
/// spine, between half-cell caps whose outer halves stay transparent, `╻▄▄▄` above and `╹▀▀▀` below. The spine
/// cells have no background, so `╻`, `┃` and `╹` join without a seam on any theme.
struct Strip {
    root: View,
    /// The `╻`, `┃` and `╹` columns, in the neutral border color.
    spine: [View; 3],
    /// The `▄` and `▀` half cells, in the surface's color.
    edges: [View; 2],
    body: View,
}

impl Strip {
    fn new(app: &App, left: &View, right: &View) -> Self {
        use crate::prompt::editor::border_chars;
        let edge = |side: Sides, half: char| {
            View::new(app)
                .height(1)
                .grow(1.0)
                .basis(Length::Auto)
                .border_sides(side)
                .border_chars(Some(border_chars(' ', ' ', half)))
        };
        let (top_edge, bottom_edge) = (edge(Sides::TOP, '▄'), edge(Sides::BOTTOM, '▀'));
        let cap = |stem: char, edge: &View| {
            View::new(app)
                .row()
                .height(1)
                .shrink(0.0)
                .border_sides(Sides::LEFT)
                .border_chars(Some(border_chars(stem, ' ', ' ')))
                .child(edge)
        };
        let (top, bottom) = (cap('╻', &top_edge), cap('╹', &bottom_edge));
        let body = View::new(app)
            .row()
            .grow(1.0)
            .min_width(0)
            .justify(Justify::SpaceBetween)
            .gap(2)
            .padding_edge(Edge::Left, INSET)
            .padding_edge(Edge::Right, RIGHT)
            .child(left)
            .child(right);
        let frame = View::new(app)
            .row()
            .shrink(0.0)
            .border_sides(Sides::LEFT)
            .border_chars(Some(border_chars('┃', ' ', ' ')))
            .child(&body);
        let root = View::new(app).column().shrink(0.0).visible(false).child(&top).child(&frame).child(&bottom);
        Self { root, spine: [top, frame, bottom], edges: [top_edge, bottom_edge], body }
    }

    /// The surface is the prompt body's background, the spine the neutral border color: never the agent's, so the
    /// strip does not read as an editable prompt.
    fn paint(&self, theme: &Theme) {
        let surface = theme.decrease(&theme.background.raised.base, 1);
        self.body.bg(surface);
        self.edges.iter().for_each(|edge| drop(edge.border_color(surface)));
        self.spine.iter().for_each(|spine| drop(spine.border_color(theme.border.base)));
    }
}

impl Inner {
    fn register(self: &Rc<Self>, tui: &Tui) {
        // On a child, in the session pane: a docked panel or terminal with the keys keeps them.
        let when = |check: fn(&Inner) -> bool| {
            let weak = Rc::downgrade(self);
            Condition::when(move || {
                weak.upgrade().is_some_and(|inner| {
                    check(&inner) && inner.tui.upgrade().is_some_and(|tui| crate::frame::session_interactive(&tui))
                })
            })
        };
        let run = |action: fn(&Rc<Inner>, &Tui)| {
            bind!(self, |inner, _: Option<&str>, _: Option<&KeyEvent>| {
                let Some(tui) = inner.tui.upgrade() else { return };
                action(&inner, &tui);
            })
        };
        let sibling = |id: &str, title: &str, by: isize| {
            TuiCommand::new(
                id,
                bind!(self, |inner, _: Option<&str>, _: Option<&KeyEvent>| {
                    if let Some(tui) = inner.tui.upgrade() {
                        inner.sibling(&tui, by);
                    }
                }),
            )
            .title(title)
            .group("Session")
            .bind(Bind::Off)
            .enabled(when(|inner| inner.child.get()))
        };
        // A child's `esc` goes back and `ctrl+d` stops, over the root's interrupt and exit; a dock, a sidebar or a
        // permission registered after this view keeps them.
        let undocked = || when(|inner| inner.child.get() && !inner.dock.get());
        let layers = [
            KeymapLayer::global(vec![
                sibling("session.child.previous", "Go to previous child session", -1),
                sibling("session.child.next", "Go to next child session", 1),
            ]),
            KeymapLayer::default().bindings(["session.child.previous", "session.child.next"]).enabled(undocked()),
            KeymapLayer::new(vec![
                TuiCommand::inline("escape", run(Inner::back)).title("Back to parent session").group("Subagent"),
                TuiCommand::inline("ctrl+d", run(Inner::stop)).title("Stop subagent").group("Subagent"),
            ])
            .enabled(undocked()),
        ];
        for layer in layers {
            match tui.keymap.layer(layer) {
                Ok(disposer) => self.layers.borrow_mut().push(disposer),
                Err(error) => log::error!("subagent keymap layer: {error}"),
            }
        }
        // The scanner and Quiet pill follow animations, verbosity, and experiment settings as the prompt's do.
        let settings = tui.settings.subscribe(bind!(self, |inner, tui| {
            inner.spinner.take();
            inner.status.clear();
            inner.status.add(&inner.status_text);
            inner.render();
            inner.notify_footer(tui, &abi::Changed::everything());
        }));
        self.layers.borrow_mut().push(settings);
    }

    /// Mounts the root's footer surface for this session once: the same ring, numbers, hover and clicks.
    fn mount_footer(&self, tui: &Tui) {
        if self.footer.borrow().is_some() {
            return;
        }
        let input = opencode_plugin::SlotInput {
            session_id: Some(self.session.0.clone()),
            prompt: Some(slot::PromptFooter { shell: false, show_details: true }),
            ..opencode_plugin::SlotInput::default()
        };
        let footer = tui.plugins.batch(|| crate::plugins::host::slot(tui, &self.usage, slot::PROMPT_FOOTER, &input));
        *self.footer.borrow_mut() = Some(footer);
    }

    fn back(self: &Rc<Self>, tui: &Tui) {
        let parent = tui.data.read(|state| state.session(&self.session).and_then(|info| info.parent_id.clone()));
        tui.dialogs.clear();
        if let Some(parent) = parent {
            tui.navigate(Route::Session { id: parent });
        }
    }

    fn sibling(self: &Rc<Self>, tui: &Tui, by: isize) {
        let (siblings, index) =
            tui.data.read(|state| Family::read(state, &self.session).siblings(state, &self.session));
        if siblings.len() < 2 {
            return;
        }
        let next = (index as isize + by).rem_euclid(siblings.len() as isize) as usize;
        tui.dialogs.clear();
        tui.navigate(Route::Session { id: siblings[next].clone() });
    }

    fn stop(self: &Rc<Self>, tui: &Tui) {
        if let Some(timer) = self.timer.take() {
            tui.app.cancel_timer(timer);
        }
        let running = self.model.borrow().as_ref().is_some_and(Model::running);
        if !running || !self.armed.replace(true) {
            self.armed.set(running);
            if running {
                let timer = tui.app.set_timeout(
                    ARM,
                    bind!(self, |inner, _| {
                        inner.timer.set(None);
                        inner.armed.set(false);
                        inner.render();
                    }),
                );
                self.timer.set(Some(timer));
            }
            return self.render();
        }
        self.armed.set(false);
        let below = super::stop_tree(tui, &self.session);
        let title = self.model.borrow().as_ref().map(|model| model.title.clone()).unwrap_or_default();
        let extra = if below > 0 { format!(" + {below} below") } else { String::new() };
        tui.toasts.show(ToastOptions::new(Variant::Info, format!("Stopping {}{extra}", cut(&title, 40))));
        self.render();
    }

    fn width(&self) -> usize {
        match self.header.rect().width as usize {
            0 => self.tui.upgrade().map_or(80, |tui| usize::from(tui.app.size().0).saturating_sub(4)),
            laid => laid,
        }
    }

    /// Updates the child strip's Quiet pill and plugin footer after a scroll handoff or debounced settle tick.
    pub(crate) fn tell_footer(self: &Rc<Self>, tui: &Tui, changed: &abi::Changed) {
        if !self.child.get() {
            return;
        }
        let label_changed = self.sync_quiet_pill(tui, changed.local && !changed.all && !changed.size);
        self.notify_footer(tui, changed);
        if label_changed {
            self.render();
        }
    }

    fn notify_footer(&self, tui: &Tui, changed: &abi::Changed) {
        if let Some(footer) = self.footer.borrow().as_ref() {
            footer.sync(tui, Some(changed));
        }
    }

    fn sync_quiet_pill(&self, tui: &Tui, scrolled: bool) -> bool {
        if !self.child.get() || !crate::routes::session::grouping::quiet(&tui.settings.info()) {
            return self.quiet_pill.get().is_some_and(|pill| pill.hide_immediate());
        }
        let away = crate::plugins::host::is_scrolled_away(tui, &self.session);
        let (asks, busy, working) = tui.data.read(|state| {
            let asks = self.dock.get() || crate::routes::session::quiet::asks(state, &self.session);
            if asks {
                return (true, crate::subagents::Busy::default(), None);
            }
            let busy = crate::subagents::Busy::read(state, &self.session);
            let working = (!busy.any())
                .then(|| crate::routes::session::quiet::working_status(tui, state, &self.session))
                .flatten();
            (false, busy, working)
        });
        if asks {
            return self.quiet_pill.get().is_some_and(|pill| pill.hide_immediate());
        }
        if !(away && (busy.any() || working.is_some())) && self.quiet_pill.get().is_none() {
            return false;
        }
        let theme = tui.page();
        let bg =
            crate::routes::session::quiet::resolve_background(tui, theme.decrease(&theme.background.raised.base, 1));
        let pill = self
            .quiet_pill
            .get_or_init(|| crate::routes::session::quiet::Pill::new_on(tui, &theme, bg, &self.pill_slot));
        pill.sync_on(&theme, bg, busy, working, away, scrolled)
    }

    fn render(self: &Rc<Self>) {
        let Some(tui) = self.tui.upgrade() else { return };
        let Some(model) = self.model.borrow().clone() else { return };
        let theme = tui.page();
        if self.sync_quiet_pill(&tui, false) {
            self.notify_footer(&tui, &abi::Changed { local: true, ..abi::Changed::default() });
        }
        let width = self.width();
        self.render_header(&tui, &theme, &model, width);
        self.render_strip(&tui, &theme, &model, width.saturating_sub((1 + INSET + RIGHT) as usize));
        tui.app.request_redraw();
    }

    /// Left: `Parent › Title` at depth 1, `… › Parent › Title` deeper, ancestors dim and clickable, cut at the end.
    /// Right: the sibling counter, which opens the popup.
    fn render_header(self: &Rc<Self>, tui: &Tui, theme: &Theme, model: &Model, cols: usize) {
        let counter = (model.siblings.1 > 1).then(|| format!("{}/{}", model.siblings.0, model.siblings.1));
        self.counter
            .set_text(Span::styled(counter.clone().unwrap_or_default(), Style::new().fg(theme.text.muted)))
            .visible(counter.is_some());
        let left = cols.saturating_sub(counter.as_ref().map_or(0, |counter| width(counter) + 2));
        let mut crumbs: Vec<Crumb> = Vec::new();
        if model.ancestors.len() > 1 {
            crumbs.push(Crumb { text: "…".to_owned(), target: None, current: false });
        }
        if let Some((id, parent)) = model.ancestors.first() {
            crumbs.push(Crumb { text: cut(parent, PARENT), target: Some(id.clone()), current: false });
        }
        let fixed: usize = crumbs.iter().map(|crumb| width(&crumb.text) + 3).sum();
        let title = cut(&model.title, left.saturating_sub(fixed).max(8));
        crumbs.push(Crumb { text: title, target: None, current: true });
        let key = (crumbs.clone(), cols as u32);
        if self.drawn.borrow().as_ref() == Some(&key) {
            return;
        }
        self.crumbs.clear();
        for (index, crumb) in crumbs.into_iter().enumerate() {
            if index > 0 {
                self.crumbs.add(&Text::new(&tui.app, " › ").fg(theme.text.muted).shrink(0.0));
            }
            let text = Text::new(&tui.app, crumb.text.as_str())
                .wrap(WrapMode::None)
                .shrink(if crumb.current { 1.0 } else { 0.0 })
                .min_width(0)
                .fg(if crumb.current { theme.text.base } else { theme.text.muted })
                .attributes(if crumb.current { Attributes::BOLD } else { Attributes::NONE });
            if !crumb.current {
                text.mouse_pointer(MousePointer::POINTER);
                let target = crumb.target.clone();
                text.on_mouse(bind!(self, |inner, _, event: &MouseEvent| {
                    if !matches!(event.kind, MouseEventKind::Up(_)) {
                        return;
                    }
                    let Some(tui) = inner.tui.upgrade() else { return };
                    let target = target.clone();
                    tui.app.defer(bind!(tui, |tui, _| match &target {
                        Some(id) => tui.navigate(Route::Session { id: id.clone() }),
                        None => picker(&tui),
                    }));
                }));
            }
            self.crumbs.add(&text);
        }
        *self.drawn.borrow_mut() = Some(key);
    }

    fn render_strip(self: &Rc<Self>, tui: &Tui, theme: &Theme, model: &Model, cols: usize) {
        let working = model.glyph == Glyph::Working;
        let quiet = crate::routes::session::grouping::quiet(&tui.settings.info());
        let animations = opencode_tui_ui::motion::enabled(tui.config().info.animations);
        // In Quiet, `quiet::Tail` (or the scrolled-away `quiet::Pill`) is the sole spinner; hide the left slot while
        // working so the identity aligns directly with the transcript's prose column.
        if working && quiet {
            if self.spinner.borrow_mut().take().is_some() {
                self.status.clear();
                self.status.add(&self.status_text);
            }
            self.status.visible(false);
        } else if working {
            self.status.visible(true);
            if self.spinner.borrow().is_none() {
                let color = if animations {
                    scanner_colors(&scanner(theme.text.base))
                } else {
                    SpinnerColor::from(theme.text.muted)
                };
                let spinner = if tui.settings.info().experiment(crate::routes::session::grouping::QUIET_TRANSCRIPT) {
                    Spinner::new(&tui.app).animations(animations).color(theme.text.base)
                } else {
                    Spinner::new(&tui.app)
                        .frames(&scanner_frames(&scanner(theme.border.base)))
                        .interval(Duration::from_millis(40))
                        .still("[⋯]")
                        .animations(animations)
                        .color(color)
                };
                self.status.clear();
                self.status.add(&spinner);
                *self.spinner.borrow_mut() = Some(spinner);
            }
        } else {
            self.status.visible(true);
            if self.spinner.borrow_mut().take().is_some() {
                self.status.clear();
                self.status.add(&self.status_text);
            }
            let word = match model.glyph {
                Glyph::Done => format!("done {}", super::clock(model.worked as f64)),
                Glyph::Failed => format!("failed {}", super::clock(model.worked as f64)),
                Glyph::Interrupted => "stopped".to_owned(),
                Glyph::Idle => "idle".to_owned(),
                Glyph::Permission => "needs permission".to_owned(),
                Glyph::Question => "has a question".to_owned(),
                Glyph::Working => String::new(),
            };
            self.status_text.set_text(vec![
                Span::styled(model.glyph.symbol(), Style::new().fg(model.glyph.color(theme))),
                Span::styled(format!(" {word}"), Style::new().fg(theme.text.muted)),
            ]);
        }
        // Right, after the footer surface: the keys, their words only where the row is wide.
        let words = cols >= 110;
        let (key, muted) = (theme.text.base, theme.text.muted);
        // A dock answers for the strip while it shows; stopping waits until it goes.
        let stop: Vec<Span> = match (self.armed.get(), model.running() && !self.dock.get()) {
            (true, _) => {
                let below = (model.below > 0 && cols >= 100).then(|| format!(" + {} below", model.below));
                vec![Span::styled(
                    format!("ctrl+d again to stop{}", below.unwrap_or_default()),
                    Style::new().fg(theme.text.feedback.error.base),
                )]
            }
            (false, true) if words => {
                vec![Span::styled("ctrl+d", Style::new().fg(key)), Span::styled(" stop", Style::new().fg(muted))]
            }
            (false, true) => vec![Span::styled("ctrl+d", Style::new().fg(key))],
            (false, false) => Vec::new(),
        };
        let dock = self.dock.get();
        let back = match (dock, words) {
            (true, _) => vec![Span::styled("esc reject", Style::new().fg(theme.text.feedback.warning.base))],
            (false, true) => {
                vec![Span::styled("esc", Style::new().fg(key)), Span::styled(" back", Style::new().fg(muted))]
            }
            (false, false) => vec![Span::styled("esc", Style::new().fg(key))],
        };
        let spans_width = |spans: &[Span]| spans.iter().map(|span| width(&span.content)).sum::<usize>();
        // Left identity: model and variant, then the provider, then (very wide) the agent, while it fits beside the
        // status and the right side (the footer surface takes about a ring, tokens and `⠖ N agents`).
        // The footer surface: about 10 cells of ring and tokens, and `⠖ N agents` (13 with its gap) while any work.
        let pill_cols = if quiet {
            let w = self.quiet_pill.get().map_or(0, |pill| pill.label_width());
            if w > 0 { w + 2 } else { 0 }
        } else if model.below > 0 {
            13
        } else {
            0
        };
        let right = 10 + pill_cols + spans_width(&stop) + spans_width(&back) + 6;
        let status = if working && quiet {
            0
        } else if working {
            5
        } else {
            width(model.glyph.symbol()) + 14
        };
        let room = cols.saturating_sub(right + status + 4);
        self.stop.visible(!stop.is_empty()).set_text(stop);
        self.back.set_text(back).mouse_pointer(opencode_tui_ui::click_pointer(!dock));
        let agent = (tui.app.size().0 >= AGENT_WIDTH).then_some(model.agent.as_str());
        let identity = match &model.model {
            Some(identity) => identity_spans(theme, identity, agent, room),
            None => vec![Span::styled(model.agent.clone(), Style::new().fg(muted))],
        };
        self.identity.set_text(identity);
    }
}

/// The identity as the prompt draws it (`prompt/metadata.rs`): `Model Provider · variant`, the model in the text color,
/// the provider muted, the variant bold in the warning color, then, on a very wide row, `· Agent` muted. Narrower, the
/// agent goes first, then the provider, then the model is cut; the variant stays.
fn identity_spans(theme: &Theme, identity: &super::Identity, agent: Option<&str>, room: usize) -> Vec<Span<'static>> {
    let muted = Style::new().fg(theme.text.muted);
    let variant = identity.variant.as_ref().map_or(0, |variant| 3 + width(variant));
    let tiers = [(true, agent), (true, None), (false, None)];
    let size = |(provider, agent): (bool, Option<&str>)| {
        width(&identity.model)
            + if provider { 1 + width(&identity.provider) } else { 0 }
            + variant
            + agent.map_or(0, |agent| 3 + width(agent))
    };
    let (provider, agent) = tiers.into_iter().find(|tier| size(*tier) <= room).unwrap_or((false, None));
    let model = cut(&identity.model, room.saturating_sub(variant).max(9));
    let mut spans = vec![Span::styled(model, Style::new().fg(theme.text.base))];
    if provider {
        spans.extend([Span::styled(" ", muted), Span::styled(identity.provider.clone(), muted)]);
    }
    if let Some(variant) = &identity.variant {
        spans.extend([
            Span::styled(" · ", muted),
            Span::styled(variant.clone(), Style::new().fg(theme.text.feedback.warning.base).bold()),
        ]);
    }
    if let Some(agent) = agent {
        spans.extend([Span::styled(" · ", muted), Span::styled(agent.to_owned(), muted)]);
    }
    spans
}

fn scanner(color: Color) -> ScannerOptions {
    ScannerOptions {
        style: ScannerStyle::Blocks,
        width: 5,
        inactive_factor: 0.6,
        min_alpha: 0.3,
        ..ScannerOptions::new(color)
    }
}
