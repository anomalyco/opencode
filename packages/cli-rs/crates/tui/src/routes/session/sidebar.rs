//! Sidebar content and footer slots for the current session.

use opencode_local::cli_config::Sidebar as SidebarSetting;
use opencode_plugin::{SlotInput, SlotMount, slot};

use crate::frame::layout::SESSION_SIDEBAR_WIDTH;
use crate::prelude::*;

const WIDE: i64 = 120;

pub struct Sidebar {
    inner: Rc<Inner>,
}

struct Inner {
    app: App,
    session: SessionID,
    panel: View,
    title: Text,
    docked: View,
    overlay: View,
    content: View,
    footer: View,
    /// Keep claims mounted only while the sidebar is visible.
    slots: RefCell<Vec<SlotMount>>,
    open: Cell<bool>,
    /// `session.sidebar` as last seen; quiet, a change of it closes what the toggle opened.
    configured: Cell<Option<SidebarSetting>>,
    /// The width the panel was last given.
    width: Cell<u16>,
    /// Floated by a click on the footer's indicator: an overlay at any width, which no layout state records.
    floating: Cell<bool>,
    /// The floating panel's slide in or out (`drawer-slide`).
    slider: Rc<crate::frame::slide::Slider>,
    placed: Cell<Place>,
    /// Whether a plugin panel of this session showed at the last layout.
    panel_shown: Cell<bool>,
    /// The terminal of this session shown at the last layout.
    terminal: RefCell<Option<String>>,
    layers: RefCell<Vec<Disposer>>,
    /// The toggle's layer and its title, which says what it will do under `quiet-chrome`.
    toggle: RefCell<Option<(&'static str, Disposer)>>,
    this: Weak<Inner>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Hidden,
    Docked,
    Overlay,
}

pub fn mount(tui: &Tui, row: &View, session: &SessionID) -> Sidebar {
    let app = &tui.app;
    let title = Text::new(app, "").bold();
    let content = View::new(app).column().shrink(0.0).gap(1).padding_edge(Edge::Right, 1);
    let scroll = ScrollBox::new(app).axes(false, true).scrollbars(false).grow(1.0).min_height(0);
    opencode_ui::scroll::apply(&scroll, crate::dialogs::scroll_config(&tui.settings.info()));
    scroll.add(&content);
    let footer = View::new(app).column().shrink(0.0).gap(1).padding_edge(Edge::Top, 1);
    let width = crate::frame::sidebar_width(tui);
    let panel = View::new(app)
        .column()
        .width(width)
        .height(Length::percent(100.0))
        .shrink(0.0)
        .padding_y(1)
        .padding_x(2)
        .child(&View::new(app).shrink(0.0).padding_edge(Edge::Right, 2).padding_edge(Edge::Bottom, 1).child(&title))
        .child(&scroll)
        .child(&footer);
    let docked = View::new(app).column().shrink(0.0).width(width).min_width(0).min_height(0).visible(false);
    let overlay = View::new(app)
        .absolute()
        .position(Edge::Top, 0)
        .position(Edge::Left, 0)
        .width(Length::percent(100.0))
        .height(Length::percent(100.0))
        .align_items(Align::End)
        .bg(Color::rgba(0, 0, 0, 70))
        .z_index(10)
        .visible(false);
    row.add(&docked);
    row.add(&overlay);
    let inner = Rc::new_cyclic(|this| Inner {
        app: app.clone(),
        session: session.clone(),
        panel,
        title,
        docked,
        overlay,
        content,
        footer,
        slots: RefCell::default(),
        open: Cell::new(false),
        configured: Cell::new(crate::frame::configured_sidebar(tui)),
        floating: Cell::new(false),
        slider: Rc::default(),
        placed: Cell::new(Place::Hidden),
        width: Cell::new(width),
        panel_shown: Cell::new(false),
        terminal: RefCell::default(),
        layers: RefCell::default(),
        toggle: RefCell::default(),
        this: this.clone(),
    });
    // A click on the scrim, outside the panel, closes the floating sidebar; quiet, any sidebar shown over the
    // transcript, however it opened, as its bar or key would.
    let weak = Rc::downgrade(&inner);
    let owner = tui.weak();
    inner.overlay.on_mouse(move |_, event| {
        let (Some(inner), Some(tui)) = (weak.upgrade(), owner.upgrade()) else { return };
        if event.kind != MouseEventKind::Up(MouseButton::Left) || f64::from(event.x) >= inner.panel.rect().screen_x {
            return;
        }
        if inner.floating.get() {
            inner.close_float(&tui);
        } else if quiet(&tui) && inner.placed.get() == Place::Overlay {
            inner.set_shown(&tui, false);
            if let Some(textarea) = tui.textarea.borrow().as_ref() {
                tui.app.focus(textarea);
            }
        }
    });
    let weak = Rc::downgrade(&inner);
    let owner = tui.weak();
    let size = Cell::new((app.size(), 0));
    row.on_resize(move |cx, rect| {
        let (Some(inner), Some(tui)) = (weak.upgrade(), owner.upgrade()) else { return };
        // Quiet, hiding the tabs widens the row without a resize, and `auto` reads the room the row has.
        let row = if quiet(&tui) { rect.width as u16 } else { 0 };
        let next = (cx.app().size(), row);
        if size.replace(next) == next {
            return;
        }
        inner.layout(&tui);
    });
    let relay = Rc::downgrade(&inner);
    let relay: crate::frame::SidebarRelay = Rc::new(move |tui: &Tui, shown: Option<bool>| {
        let Some(inner) = relay.upgrade() else { return };
        match shown {
            Some(shown) => inner.set_shown(tui, shown),
            None => inner.layout(tui),
        }
    });
    crate::frame::sidebar_mounted(tui, session, relay);
    let settings = tui.settings.subscribe(bind!(inner, |inner, tui| {
        // Quiet, the setting is the user's latest word over a toggle before it (`frame::follow_sidebar_setting`).
        let configured = crate::frame::configured_sidebar(tui);
        if inner.configured.replace(configured) != configured && quiet(tui) {
            inner.open.set(false);
        }
        inner.layout(tui)
    }));
    inner.layers.borrow_mut().push(settings);
    install_layers(tui, &inner);
    let sidebar = Sidebar { inner };
    sidebar.inner.paint(&tui.page());
    sidebar.inner.layout(tui);
    sidebar.inner.retitle(tui);
    sidebar
}

impl Sidebar {
    /// Paints in the page theme again, keeping where it is and its scroll position. The plugin sections take the
    /// theme in place; when one cannot, they mount again.
    pub fn restyle(&self, tui: &Tui) {
        let inner = &self.inner;
        inner.paint(&tui.page());
        let restyled = inner.slots.borrow().iter().filter(|slot| !slot.restyle(tui)).count() == 0;
        if !restyled && inner.placed.get() != Place::Hidden {
            inner.slots.borrow_mut().clear();
            inner.content.clear();
            inner.footer.clear();
            *inner.slots.borrow_mut() = inner.mount_slots(tui);
        }
    }

    pub fn sync(&self, tui: &Tui, changes: &Changes) {
        if changes.has(&self.inner.session, Touched::INFO) {
            self.inner.retitle(tui);
        }
        self.inner.layout(tui);
        crate::plugins::host::changed(tui, changes, |changed| {
            self.inner.slots.borrow().iter().for_each(|slot| slot.sync(tui, changed));
        });
    }

    pub fn shown(&self) -> bool {
        self.inner.placed.get() != Place::Hidden
    }
}

impl Drop for Sidebar {
    fn drop(&mut self) {
        let layers = std::mem::take(&mut *self.inner.layers.borrow_mut());
        let toggle = self.inner.toggle.borrow_mut().take();
        self.inner.app.defer(move |_| drop((layers, toggle)));
    }
}

impl Inner {
    fn paint(&self, theme: &Theme) {
        self.title.fg(theme.text.base);
        self.panel.bg(theme.background.raised.base);
    }

    fn mount_slots(&self, tui: &Tui) -> Vec<SlotMount> {
        let input = SlotInput { session_id: Some(self.session.0.clone()), ..SlotInput::default() };
        vec![
            crate::plugins::host::slot(tui, &self.content, slot::SIDEBAR_CONTENT, &input),
            crate::plugins::host::slot(tui, &self.footer, slot::SIDEBAR_FOOTER, &input),
        ]
    }

    fn retitle(&self, tui: &Tui) {
        let title = tui.data.read(|state| state.session(&self.session).map(crate::dialogs::session_list::title));
        self.title.set_text(title.unwrap_or_default());
        tui.app.request_redraw();
    }

    /// Whether the sidebar docks: the session keeps as much room beside it as beside the default width at
    /// [`WIDE`] columns.
    fn wide(tui: &Tui) -> bool {
        let room = i64::from(tui.app.size().0) - i64::from(tui.frame.rail_width(tui));
        room - i64::from(crate::frame::sidebar_width(tui)) > WIDE - i64::from(SESSION_SIDEBAR_WIDTH)
    }

    fn wanted(&self, tui: &Tui) -> bool {
        let panel = tui.panels.current().is_some_and(|panel| panel.session == self.session.0);
        if panel && !self.panel_shown.replace(true) {
            self.open.set(false);
            self.floating.set(false);
        }
        if !panel {
            self.panel_shown.set(false);
        }
        if panel {
            return false;
        }
        // So does a terminal that opens; it takes the pane unless the toggle opened the sidebar.
        let terminal = tui.terminals.selected(&self.session.0);
        if terminal.is_some() && self.terminal.replace(terminal.clone()) != terminal {
            // A floating sidebar gives way too, as the one the toggle opened does.
            self.open.set(false);
            self.floating.set(false);
        }
        if terminal.is_none() {
            self.terminal.replace(None);
        }
        let child =
            tui.data.read(|state| state.session(&self.session).is_some_and(|session| session.parent_id.is_some()));
        if child {
            return false;
        }
        // A drag of the sidebar's handle shows or hides it as it goes.
        if let Some(hidden) = crate::frame::sidebar_collapsed(tui) {
            return !hidden;
        }
        self.open.get()
            || self.floating.get()
            || (terminal.is_none() && setting(tui) == SidebarSetting::Auto && Self::wide(tui))
    }

    fn layout(&self, tui: &Tui) {
        let place = match (self.wanted(tui), Self::wide(tui) && !self.floating.get()) {
            (false, _) => Place::Hidden,
            (true, true) => Place::Docked,
            (true, false) => Place::Overlay,
        };
        if place == Place::Hidden {
            self.floating.set(false);
            self.settle();
        }
        let width = crate::frame::sidebar_width(tui);
        if self.width.replace(width) != width {
            self.panel.width(width);
            self.docked.width(width);
            tui.app.request_redraw();
        }
        crate::frame::sidebar_placed(tui, &self.session, place != Place::Hidden, place == Place::Docked);
        let before = self.placed.replace(place);
        if self.toggle.borrow().as_ref().is_some_and(|(title, _)| *title != toggle_title(tui, place)) {
            // The command that ran may be in the layer this replaces.
            let weak = self.this.clone();
            tui.app.defer(bind!(tui.weak(), |tui, _| if let Some(inner) = weak.upgrade() {
                install_toggle(&tui, &inner)
            }));
        }
        if before == place {
            return;
        }
        // The sections mount as the sidebar shows and unmount as it hides, so a hidden sidebar renders nothing.
        if before == Place::Hidden {
            *self.slots.borrow_mut() = self.mount_slots(tui);
        }
        if place == Place::Hidden {
            self.slots.borrow_mut().clear();
            self.content.clear();
            self.footer.clear();
        }
        self.panel.detach();
        if place == Place::Docked {
            self.docked.add(&self.panel);
        }
        if place == Place::Overlay {
            self.overlay.add(&self.panel);
        }
        self.docked.visible(place == Place::Docked);
        self.overlay.visible(place == Place::Overlay);
        tui.app.request_redraw();
    }

    /// What a click on the footer's indicator does: floats the hidden sidebar, or closes it.
    fn float(&self, tui: &Tui) {
        if self.floating.get() {
            // On its way out, it turns back.
            if let Some(slide) = self.slider.current().filter(|slide| slide.target() == 0.0) {
                return self.slide(tui, slide.toward(tui.app.now(), 1.0));
            }
            return self.close_float(tui);
        }
        if self.placed.get() != Place::Hidden {
            return self.toggle(tui);
        }
        self.floating.set(true);
        self.layout(tui);
        if crate::frame::slide::slides(tui) {
            self.slide(tui, crate::frame::slide::Slide::new(tui.app.now(), 0.0, 1.0));
        }
    }

    /// Closes the floating sidebar and gives the prompt its input back. A sidebar on its way out lands at once; one on
    /// its way in turns back.
    fn close_float(&self, tui: &Tui) {
        if let Some(textarea) = tui.textarea.borrow().as_ref() {
            tui.app.focus(textarea);
        }
        let now = tui.app.now();
        match self.slider.current() {
            Some(slide) if slide.target() > 0.0 => self.slide(tui, slide.toward(now, 0.0)),
            None if crate::frame::slide::slides(tui) && self.placed.get() == Place::Overlay => {
                self.slide(tui, crate::frame::slide::Slide::new(now, 1.0, 0.0));
            }
            _ => self.land_closed(tui),
        }
    }

    fn land_closed(&self, tui: &Tui) {
        self.settle();
        self.floating.set(false);
        self.layout(tui);
    }

    /// Slides the floating panel from the right edge, or back to it; out, it closes.
    fn slide(&self, tui: &Tui, slide: crate::frame::slide::Slide) {
        let (weak, landed) = (self.this.clone(), self.this.clone());
        let apply = move |_: &Tui, open: f64| {
            if let Some(inner) = weak.upgrade() {
                let offset = crate::frame::slide::offset(inner.width.get(), open);
                inner.panel.translate(f64::from(offset), 0.0);
            }
        };
        self.slider.run(tui, slide, apply, move |tui, to| {
            if let Some(inner) = landed.upgrade().filter(|_| to == 0.0) {
                inner.land_closed(tui);
            }
        });
    }

    /// Ends any slide with the panel in its place.
    fn settle(&self) {
        self.slider.stop();
        self.panel.translate(0.0, 0.0);
    }

    fn toggle(&self, tui: &Tui) {
        self.set_shown(tui, self.placed.get() == Place::Hidden);
    }

    /// Shows or hides the sidebar, by key, command or drag.
    fn set_shown(&self, tui: &Tui, shown: bool) {
        self.settle();
        self.floating.set(false);
        let visible = !shown;
        let value = if visible { "hide" } else { "auto" };
        // Quiet, showing and hiding is layout, kept beside the tabs' widths, not a config edit.
        if quiet(tui) {
            crate::frame::save_layout(tui, crate::frame::SIDEBAR_LAYOUT, json!(value), None);
        } else {
            crate::dialogs::settings::update(tui, move |draft| {
                crate::dialogs::settings::set_path(draft, &["session", "sidebar"], json!(value));
            });
        }
        self.open.set(!visible);
        if !visible && tui.panels.current().is_some_and(|panel| panel.session == self.session.0) {
            tui.panels.close(tui);
            self.panel_shown.set(false);
        }
        if !visible && tui.terminals.selected(&self.session.0).is_some() {
            crate::terminal::select(tui, &self.session.0, None, true);
        }
        self.layout(tui);
    }
}

fn setting(tui: &Tui) -> SidebarSetting {
    let stored =
        quiet(tui).then(|| crate::frame::layout_value(tui, crate::frame::SIDEBAR_LAYOUT)).and_then(|value| match value
            .as_str()
        {
            Some("hide") => Some(SidebarSetting::Hide),
            Some("auto") => Some(SidebarSetting::Auto),
            _ => None,
        });
    stored.or_else(|| crate::frame::configured_sidebar(tui)).unwrap_or(SidebarSetting::Auto)
}

fn quiet(tui: &Tui) -> bool {
    tui.settings.experiment("quiet-chrome")
}

/// What the toggle says in the palette: quiet, what it will do.
fn toggle_title(tui: &Tui, place: Place) -> &'static str {
    match (quiet(tui), place) {
        (false, _) => "Toggle sidebar",
        (true, Place::Hidden) => "Show sidebar",
        (true, _) => "Hide sidebar",
    }
}

/// Registers `session.sidebar.toggle`, titled for where the sidebar is, in place of the last.
fn install_toggle(tui: &Tui, inner: &Rc<Inner>) {
    let weak = Rc::downgrade(inner);
    let owner = tui.weak();
    let toggle = move |input: Option<&str>, _: Option<&opentui::input::KeyEvent>| {
        let (Some(inner), Some(tui)) = (weak.upgrade(), owner.upgrade()) else { return };
        // The footer's indicator floats it (quiet chrome); the key docks or hides it.
        match input == Some("float") && quiet(&tui) {
            true => inner.float(&tui),
            false => inner.toggle(&tui),
        }
        tui.dialogs.clear();
    };
    let title = toggle_title(tui, inner.placed.get());
    let layer = KeymapLayer::global(vec![
        TuiCommand::new("session.sidebar.toggle", toggle).title(title).group("Session").palette().bind(Bind::Default),
    ]);
    match tui.keymap.layer(layer) {
        Ok(disposer) => *inner.toggle.borrow_mut() = Some((title, disposer)),
        Err(error) => log::error!("sidebar keymap layer: {error}"),
    }
}

/// `session.sidebar.toggle` in the palette, and Escape or Ctrl+C to close the overlay while no dialog is open.
fn install_layers(tui: &Tui, inner: &Rc<Inner>) {
    install_toggle(tui, inner);
    let close = {
        let weak = Rc::downgrade(inner);
        let tui = tui.weak();
        move |_: Option<&str>, _: Option<&opentui::input::KeyEvent>| {
            let (Some(inner), Some(tui)) = (weak.upgrade(), tui.upgrade()) else { return };
            match inner.floating.get() {
                true => inner.close_float(&tui),
                false => inner.toggle(&tui),
            }
        }
    };
    let overlay = {
        let weak = Rc::downgrade(inner);
        let tui = tui.weak();
        Condition::when(move || {
            weak.upgrade().is_some_and(|inner| inner.placed.get() == Place::Overlay)
                && tui.upgrade().is_some_and(|tui| !tui.dialogs.is_open())
        })
    };
    let layers =
        [KeymapLayer::new(vec![TuiCommand::inline("escape,ctrl+c", close).title("Close sidebar").group("Session")])
            .enabled(overlay)];
    for layer in layers {
        match tui.keymap.layer(layer) {
            Ok(disposer) => inner.layers.borrow_mut().push(disposer),
            Err(error) => log::error!("sidebar keymap layer: {error}"),
        }
    }
}
