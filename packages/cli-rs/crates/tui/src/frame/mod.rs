//! Layout and focus for the main route and its adjacent panes.

pub mod layout;
pub(crate) mod pointer;
pub mod resize;
pub mod ring;
pub mod slide;

use std::cell::OnceCell;
use std::sync::OnceLock;

use opencode_local::cli_config::{Sidebar, TabsLayout};
use opencode_local::serial::Serial;
use opencode_local::storage::Storage;
use opencode_plugin::{SlotInput, SlotMount, slot};
use opencode_tui_ui::toast::{ToastOptions, Variant};

use crate::panel::{Host, Presentation};
use crate::prelude::*;
use crate::tabs::{Tabs, rail, strip};
use layout::SESSION_SIDEBAR_WIDTH;
use resize::{PaneResize, Rules};

pub struct Frame {
    body: View,
    pub(crate) rail: Custom<rail::Rail>,
    pub(crate) rail_tooltip: Custom<rail::Tooltip>,
    rail_handle: Custom<resize::Handle>,
    /// The sidebar's handle: on its inner edge while it is docked, at the screen's right edge while it is hidden.
    sidebar_edge: Custom<resize::Handle>,
    sidebar_resize: Rc<PaneResize>,
    /// Tests and captures take the terminal to show frames whole, which a test terminal does not report.
    atomic_frames: Cell<bool>,
    /// The pointer is on a pane's bar.
    on_bar: Cell<bool>,
    /// The rail's width and its handle's offset, and the sidebar handle's, as last set: a layout that moves neither
    /// sets nothing, so a store flush that moves nothing paints no frame.
    placed: Cell<Option<(u16, u16)>>,
    sidebar_edge_at: Cell<u16>,
    /// Takes a pointer at rest as gone ([`pointer`]).
    resting: Cell<Option<TimerId>>,
    /// `session.sidebar` as last seen, so a change of it can be told from other config changes.
    sidebar_config: Cell<Option<Sidebar>>,
    pub(crate) strip: Custom<strip::Strip>,
    main: View,
    /// The column under the routes that holds the `app` slot.
    column: View,
    app: RefCell<Option<(View, Rc<SlotMount>)>>,
    tabs_resize: Rc<PaneResize>,
    pane_resize: Rc<PaneResize>,
    /// The `layout` storage key as last read or written.
    layout: RefCell<Value>,
    session: RefCell<Option<Weak<SessionState>>>,
    markers: Cell<bool>,
    /// The layer of [`TOGGLE_TABS`], whose title says what it will do.
    rail_command: RefCell<Option<Disposer>>,
    /// The context ring's images in the terminal.
    pub(crate) ring: ring::Images,
    /// Uploaded Living 3×3 sprites for Quiet's live status line, lazily allocated on first use.
    activity: OnceCell<Rc<opencode_tui_ui::motion::ActivitySprites>>,
}

impl Frame {
    /// The frame's widgets; [`install`] places them once the TUI exists.
    pub fn new(app: &App, tui: Weak<Tui>) -> Self {
        let main = View::new(app).column().grow(1.0).basis(Length::Auto).min_height(0);
        let strip = strip::new(app, tui.clone());
        let routes = View::new(app).column().grow(1.0).min_height(0).child(&strip).child(&main);
        let column = View::new(app).column().grow(1.0).min_width(0).min_height(0).child(&routes);
        let rail = rail::new(app, tui.clone());
        let rail_tooltip = rail::tooltip(app, tui.clone());
        let tabs_resize = PaneResize::new(tabs_rules());
        let pane_resize = PaneResize::new(pane_rules());
        let rail_handle = resize::handle(app, tui.clone(), tabs_resize.clone(), false);
        let sidebar_resize = PaneResize::new(sidebar_rules());
        let sidebar_edge =
            resize::handle(app, tui, sidebar_resize.clone(), true).position(Edge::Right, 0).visible(false);
        let body = View::new(app)
            .row()
            .grow(1.0)
            .basis(Length::Auto)
            .min_height(0)
            .child(&rail)
            .child(&column)
            .child(&rail_handle)
            .child(&sidebar_edge)
            .child(&rail_tooltip);
        let strip_hover = strip.clone();
        strip.on_hover(move |cx, hovered| {
            if !hovered {
                strip::leave(cx.app(), &strip_hover);
            }
        });
        let rail_hover = rail.clone();
        let tooltip_hover = rail_tooltip.clone();
        rail.on_hover(move |cx, hovered| {
            if !hovered {
                rail::leave(cx.app(), &rail_hover, &tooltip_hover);
            }
        });
        Self {
            body,
            rail,
            rail_tooltip,
            rail_handle,
            sidebar_edge,
            sidebar_resize,
            atomic_frames: Cell::new(false),
            on_bar: Cell::default(),
            placed: Cell::default(),
            sidebar_edge_at: Cell::default(),
            resting: Cell::default(),
            sidebar_config: Cell::default(),
            strip,
            main,
            column,
            app: RefCell::default(),
            tabs_resize,
            pane_resize,
            layout: RefCell::new(json!({})),
            session: RefCell::default(),
            markers: Cell::new(false),
            rail_command: RefCell::default(),
            ring: ring::Images::default(),
            activity: OnceCell::new(),
        }
    }

    pub fn body(&self) -> View {
        self.body.clone()
    }

    pub fn main(&self) -> View {
        self.main.clone()
    }

    /// Returns the shared Living 3×3 sprite atlas, allocating it on first use.
    pub(crate) fn activity(&self, app: &App) -> Rc<opencode_tui_ui::motion::ActivitySprites> {
        self.activity.get_or_init(|| Rc::new(opencode_tui_ui::motion::ActivitySprites::new(app))).clone()
    }

    /// Returns the shared Living 3×3 sprite atlas if Quiet's live line has initialized it.
    pub(crate) fn activity_if_init(&self) -> Option<&Rc<opencode_tui_ui::motion::ActivitySprites>> {
        self.activity.get()
    }

    /// The vertical rail's width while it shows (`verticalTabsWidth` in `SessionFrame`), else 0.
    pub fn rail_width(&self, tui: &Tui) -> u16 {
        if visible(tui) && vertical(tui) && !rail_hidden(tui) { self.tabs_resize.size(tui) } else { 0 }
    }

    /// Whether the viewed session's sidebar shows, as it last laid out.
    pub fn sidebar_shown(&self) -> bool {
        self.session().is_some_and(|state| state.sidebar_place.get().0)
    }

    /// Whether the viewed session's sidebar shows over the transcript, which it dims.
    fn sidebar_floats(&self) -> bool {
        self.session().is_some_and(|state| state.sidebar_place.get() == (true, false))
    }

    /// Takes the terminal to show frames whole, so the floating sidebar slides; for tests and captures, whose terminal
    /// reports no synchronized output.
    #[doc(hidden)]
    pub fn assume_atomic_frames(&self) {
        self.atomic_frames.set(true);
    }

    fn session(&self) -> Option<Rc<SessionState>> {
        self.session.borrow().as_ref().and_then(Weak::upgrade)
    }

    pub fn remount_panel(&self, tui: &Tui) {
        let Some(state) = self.session() else { return };
        let Some(old) = state.host.borrow_mut().take() else { return };
        let target = old.target().clone();
        old.root.detach();
        drop(old);
        state.mount_host(tui, target);
        if state.active.get() == Pane::Right {
            state.focus_right(tui);
        }
    }
}

fn tabs_rules() -> Rules {
    Rules {
        default: Box::new(|_| SESSION_SIDEBAR_WIDTH),
        clamp: Box::new(|tui, width| layout::clamp_tabs_width(width, i64::from(tui.app.size().0))),
        from_mouse: Box::new(|_, x| i64::from(x) + 1),
        commit: Box::new(|tui, width| save_width(&tui.frame.tabs_resize, tui, "verticalTabsWidth", width)),
        // Quiet, a drag past the compact rail's middle hides the tabs, and one out from the hidden edge shows them.
        collapse: Some(resize::Collapse {
            below: TABS_COLLAPSE,
            hidden: Box::new(|tui| tabs_toggle_available(tui).then(|| stored_hidden(tui))),
            end: Box::new(|tui, hidden| match hidden == stored_hidden(tui) {
                true => refresh(tui),
                false => set_rail_hidden(tui, hidden),
            }),
        }),
    }
}

fn sidebar_rules() -> Rules {
    Rules {
        default: Box::new(|_| layout::SESSION_SIDEBAR_WIDTH),
        clamp: Box::new(|tui, width| {
            let room = i64::from(tui.app.size().0) - i64::from(tui.frame.rail_width(tui));
            layout::clamp_sidebar_width(width, room)
        }),
        from_mouse: Box::new(|tui, x| i64::from(tui.app.size().0) - i64::from(x)),
        commit: Box::new(|tui, width| save_width(&tui.frame.sidebar_resize, tui, "sidebarWidth", width)),
        // A drag past half the narrowest sidebar hides it, and one out from the hidden edge shows it.
        collapse: Some(resize::Collapse {
            below: layout::SESSION_SIDEBAR_MIN_WIDTH / 2,
            hidden: Box::new(|tui| sidebar_state(tui).map(|(shown, _)| !shown)),
            end: Box::new(|tui, hidden| relay_sidebar(tui, Some(!hidden))),
        }),
    }
}

/// The sidebar's width: as stored, or as a drag under way has it, clamped to the room.
pub(crate) fn sidebar_width(tui: &Tui) -> u16 {
    tui.frame.sidebar_resize.size(tui)
}

/// Whether a drag of the sidebar's handle under way hides it; `None` outside one.
pub(crate) fn sidebar_collapsed(tui: &Tui) -> Option<bool> {
    tui.frame.sidebar_resize.collapsed()
}

/// A drag that leaves the rail narrower than this hides the tabs: under half the compact rail, so the pointer passes
/// the compact width, where the rail holds, before it hides.
const TABS_COLLAPSE: i64 = 3;

fn pane_rules() -> Rules {
    Rules {
        default: Box::new(|tui| (tui.panels.width() / 2).max(1) as u16),
        clamp: Box::new(|tui, width| layout::clamp_pane_width(width, tui.panels.width())),
        from_mouse: Box::new(|tui, x| i64::from(tui.app.size().0) - i64::from(x) - 1),
        commit: Box::new(|tui, width| save_width(&tui.frame.pane_resize, tui, "paneWidth", width)),
        collapse: None,
    }
}

/// A layout width's write landed: a reload may now take whatever the file holds.
#[derive(Clone, Copy)]
struct LayoutWritten(u64);

pub fn install(tui: &Rc<Tui>, shell: &View) {
    tui.dialogs.on_backdrop(bind!(tui, |tui| ring::layered(&tui)));
    shell.insert(0, &tui.frame.body);
    if let Some(storage) = tui.storage() {
        reload(tui, &storage);
    }
    tui.app.on_message(bind!(tui, |tui, _, written: &LayoutWritten| {
        tui.frame.tabs_resize.written(written.0);
        tui.frame.pane_resize.written(written.0);
        tui.frame.sidebar_resize.written(written.0);
    }));
    tui.app.on_resize(bind!(tui, |tui, _, _, _| refresh(&tui)));
    pointer::install(tui);
    install_commands(tui);
    install_rail_command(tui);
    tui.frame.sidebar_config.set(configured_sidebar(tui));
    tui.settings.on_change(follow_sidebar_setting);
    refresh(tui);
}

/// Remount the app slot with its route so its claims follow theme and plugin changes.
pub fn mount_app(tui: &Tui, remount: bool) {
    if !remount && tui.frame.app.borrow().is_some() {
        return;
    }
    if let Some((old, _)) = tui.frame.app.borrow_mut().take() {
        old.detach();
    }
    let holder = View::new(&tui.app).column().shrink(0.0);
    let slot = crate::plugins::host::slot(tui, &holder, slot::APP, &SlotInput::default());
    tui.frame.column.add(&holder);
    *tui.frame.app.borrow_mut() = Some((holder, Rc::new(slot)));
    sync_app(tui, &opencode_store::Changes::everything(&tui.data));
}

/// Restyles the `app` slot's claims in place, or mounts the slot again when one cannot.
pub fn restyle_app(tui: &Tui) {
    let slot = tui.frame.app.borrow().as_ref().map(|(_, slot)| slot.clone());
    if !slot.is_some_and(|slot| slot.restyle(tui)) {
        mount_app(tui, true);
    }
}

pub fn sync_app(tui: &Tui, changes: &opencode_store::Changes) {
    // A claim's handler may remount the slot while it syncs.
    let slot = tui.frame.app.borrow().as_ref().map(|(_, slot)| slot.clone());
    if let Some(slot) = slot {
        crate::plugins::host::changed(tui, changes, |changed| slot.sync(tui, changed));
    }
}

/// Rereads `layout` after the storage directory changed.
pub fn reload(tui: &Tui, storage: &Storage) {
    let value = storage.load("layout", &json!({})).unwrap_or_else(|_| json!({}));
    let width = |key: &str| value.get(key).and_then(Value::as_u64).map(|width| width as u16);
    tui.frame.tabs_resize.set_value(width("verticalTabsWidth"));
    tui.frame.sidebar_resize.set_value(width("sidebarWidth"));
    tui.frame.pane_resize.set_value(width("paneWidth").or_else(|| width("terminalWidth")));
    let hidden = rail_hidden(tui);
    *tui.frame.layout.borrow_mut() = value;
    if rail_hidden(tui) != hidden {
        install_rail_command(tui);
    }
    refresh(tui);
}

/// Writes one `layout` width; the worker then tells the pane which committed the width that its write completed.
fn save_width(resize: &Rc<PaneResize>, tui: &Tui, key: &'static str, width: u16) {
    let commit = tui.storage().and_then(|_| resize.writing());
    save_layout(tui, key, json!(width), commit);
}

/// The `layout` value of `key`, as last read or written; `Null` without one.
pub(crate) fn layout_value(tui: &Tui, key: &str) -> Value {
    tui.frame.layout.borrow()[key].clone()
}

/// Writes one `layout` value under the storage lock, on one worker thread so the writes land in order.
pub(crate) fn save_layout(tui: &Tui, key: &'static str, value: Value, commit: Option<u64>) {
    tui.frame.layout.borrow_mut()[key] = value.clone();
    let Some(storage) = tui.storage() else { return };
    let proxy = tui.app.proxy();
    static WRITER: OnceLock<Serial> = OnceLock::new();
    WRITER.get_or_init(|| Serial::new("layout")).run(move || {
        let result = storage.update("layout", &json!({}), |stored| {
            if let Some(object) = stored.as_object_mut() {
                object.insert(key.to_owned(), value);
            }
        });
        if let Err(error) = result {
            log::error!("Failed to persist TUI layout: {error}");
        }
        if let Some(commit) = commit {
            let _ = proxy.send(LayoutWritten(commit));
        }
    });
}

/// `tabsAvailable`: tabs are on, one is open, the route is not a plugin's, and `--continue` or `--fork` is not still
/// resolving.
fn available(tui: &Tui) -> bool {
    Tabs::enabled(tui)
        && !tui.startup.resolving()
        && !tui.tabs.tabs(tui).is_empty()
        && !matches!(&*tui.route(), Route::Plugin { .. })
}

pub(crate) fn fullscreen_panel(tui: &Tui) -> bool {
    matches!(&*tui.route(), Route::Session { id } if tui.panels.current().is_some_and(|panel| panel.session == id.0))
        && tui.panels.presentation() == Presentation::Fullscreen
}

fn visible(tui: &Tui) -> bool {
    available(tui) && !fullscreen_panel(tui)
}

/// Only the setting picks the orientation: no width turns the rail into the strip, which has no handle to drag back.
fn vertical(tui: &Tui) -> bool {
    tui.config().tabs.layout == TabsLayout::Vertical
}

/// Shows or hides the vertical tabs.
pub(crate) const TOGGLE_TABS: &str = "session.tabs.toggle";
/// The `layout` key that hides the vertical tabs.
const TABS_HIDDEN: &str = "tabsHidden";
/// The `layout` key set once a hide has said how to bring the tabs back.
const TABS_HINTED: &str = "tabsHiddenHinted";

/// Whether the vertical tabs are hidden: the layout says so, or a drag of their handle under way has them hidden. The
/// tabs stay on and open.
pub(crate) fn rail_hidden(tui: &Tui) -> bool {
    vertical(tui) && tui.frame.tabs_resize.collapsed().unwrap_or_else(|| stored_hidden(tui))
}

fn stored_hidden(tui: &Tui) -> bool {
    tui.frame.layout.borrow()[TABS_HIDDEN] == json!(true)
}

/// Hides the vertical tabs, or shows them again.
pub(crate) fn toggle_rail(tui: &Tui) {
    set_rail_hidden(tui, !rail_hidden(tui));
}

/// Hides or shows the vertical tabs, by key, command or drag. The first hide says how to bring them back.
fn set_rail_hidden(tui: &Tui, hide: bool) {
    save_layout(tui, TABS_HIDDEN, json!(hide), None);
    if hide && tui.frame.layout.borrow()[TABS_HINTED] != json!(true) {
        save_layout(tui, TABS_HINTED, json!(true), None);
        let message = match tui.keymap.shortcut(TOGGLE_TABS) {
            Some(key) => format!("Tabs hidden · {key}"),
            None => "Tabs hidden".to_owned(),
        };
        let show = bind!(tui.weak(), |tui| if rail_hidden(&tui) {
            toggle_rail(&tui)
        });
        tui.toasts.show(ToastOptions::new(Variant::Info, message).action("Show tabs", show));
    }
    // The command that ran is in the layer this replaces.
    tui.app.defer(bind!(tui.weak(), |tui, _| install_rail_command(&tui)));
    refresh(tui);
}

/// Whether the prompt footer shows the session's cost beside the tokens: the setting `session.footer_cost`.
pub(crate) fn session_cost(tui: &Tui) -> bool {
    tui.config().info.session.as_ref().and_then(|session| session.footer_cost).unwrap_or(false)
}

/// Whether [`TOGGLE_TABS`] runs: the vertical tabs have a tab to show.
pub(crate) fn tabs_toggle_available(tui: &Tui) -> bool {
    vertical(tui) && available(tui)
}

/// The sidebar of `session` was laid out: shown or not, and docked or not.
pub(crate) fn sidebar_placed(tui: &Tui, session: &SessionID, shown: bool, docked: bool) {
    let Some(state) = tui.frame.session().filter(|state| state.session == *session) else { return };
    state.sidebar_place.set((shown, docked));
    ring::layered(tui);
    sync_sidebar_edge(tui);
}

/// The `layout` key that holds `session.sidebar`'s value as the toggle last set it.
pub(crate) const SIDEBAR_LAYOUT: &str = "sidebar";

/// `session.sidebar` as the config holds it.
pub(crate) fn configured_sidebar(tui: &Tui) -> Option<Sidebar> {
    tui.config().info.session.as_ref().and_then(|session| session.sidebar)
}

/// A change of `session.sidebar` is the user's latest word on the sidebar: the shown state a toggle kept in
/// `layout` stops overriding it, until the next toggle.
fn follow_sidebar_setting(tui: &Tui) {
    let configured = configured_sidebar(tui);
    if tui.frame.sidebar_config.replace(configured) == configured || layout_value(tui, SIDEBAR_LAYOUT).is_null() {
        return;
    }
    save_layout(tui, SIDEBAR_LAYOUT, Value::Null, None);
    relay_sidebar(tui, None);
}

/// What lays a session's sidebar out again (`None`), or shows or hides it (`Some(shown)`).
pub(crate) type SidebarRelay = Rc<dyn Fn(&Tui, Option<bool>)>;

/// The sidebar of `session` lays out again with `relay(None)`, and shows or hides with `relay(Some(shown))`, as
/// its toggle does.
pub(crate) fn sidebar_mounted(tui: &Tui, session: &SessionID, relay: SidebarRelay) {
    if let Some(state) = tui.frame.session().filter(|state| state.session == *session) {
        *state.sidebar.borrow_mut() = Some(relay);
    }
}

fn relay_sidebar(tui: &Tui, shown: Option<bool>) {
    let relay = tui.frame.session().and_then(|state| state.sidebar.borrow().clone());
    if let Some(relay) = relay {
        relay(tui, shown);
    }
}

/// Where the sidebar's handle applies: in a session (a subagent's too, which shows its own sidebar), while no panel or
/// terminal takes the right side; then whether the sidebar shows, and whether it is docked.
fn sidebar_state(tui: &Tui) -> Option<(bool, bool)> {
    let route = tui.route();
    let Route::Session { id } = &*route else { return None };
    let state = tui.frame.session().filter(|state| state.session == *id)?;
    let free = state.host.borrow().is_none() && state.terminal.borrow().is_none();
    free.then(|| state.sidebar_place.get())
}

/// The sidebar's handle sits on its inner edge while it is docked and at the screen's right edge while it is hidden;
/// an overlay or a floating sidebar has none.
fn sync_sidebar_edge(tui: &Tui) {
    let place = match sidebar_state(tui) {
        Some((false, _)) => Some(0),
        Some((true, true)) => Some(sidebar_width(tui).saturating_sub(1)),
        _ => None,
    };
    let edge = &tui.frame.sidebar_edge;
    if let Some(right) = place
        && tui.frame.sidebar_edge_at.replace(right) != right
    {
        edge.position(Edge::Right, right);
    }
    if edge.is_visible() != place.is_some() {
        edge.visible(place.is_some());
    }
}

/// Registers [`TOGGLE_TABS`] titled with what it will do, in place of the last.
fn install_rail_command(tui: &Tui) {
    let weak = tui.weak();
    let enabled = Condition::when(bind!(weak, |tui| tabs_toggle_available(&tui) && !tui.media.viewer_open()));
    let command = TuiCommand::new(
        TOGGLE_TABS,
        bind!(weak, |tui, _: Option<&str>, _: Option<&opentui::input::KeyEvent>| { toggle_rail(&tui) }),
    )
    .bind(Bind::Key("<leader>v".to_owned()))
    .title(if rail_hidden(tui) { "Show tabs" } else { "Hide tabs" })
    .group("Session")
    .enabled(enabled.clone())
    .palette_when(enabled);
    match tui.keymap.layer(KeymapLayer::global(vec![command])) {
        Ok(layer) => *tui.frame.rail_command.borrow_mut() = Some(layer),
        Err(error) => log::error!("tabs keymap layer: {error}"),
    }
}

/// Lays the frame out again after the tabs, the route, the panel, or the terminal size changed.
pub fn refresh(tui: &Tui) {
    sync(tui);
    tui.app.request_redraw();
}

/// Lays the frame out again after a store flush. Only a widget that moves asks for a frame: a flush that changes
/// nothing on screen, such as a background session streaming, paints none.
pub(crate) fn sync(tui: &Tui) {
    let frame = &tui.frame;
    let width = i64::from(tui.app.size().0);
    let vertical = vertical(tui);
    let hidden = rail_hidden(tui);
    let rail_width = frame.tabs_resize.size(tui);
    // The split is measured even while a full-screen panel hides the tabs.
    tui.panels.set_width(width - if available(tui) && vertical && !hidden { i64::from(rail_width) } else { 0 });
    if let Some(panel) = tui.panels.current()
        && !matches!(&*tui.route(), Route::Session { id } if id.0 == panel.session)
    {
        tui.panels.close(tui);
        return;
    }
    let visible = visible(tui);
    let docked = visible && vertical && !hidden;
    // Hidden, the rail's handle waits at the screen's left edge, where a click or a drag brings the tabs back.
    let edge = visible && hidden && tabs_toggle_available(tui);
    frame.strip.visible(visible && !vertical);
    let shown = frame.rail.is_visible();
    frame.rail.visible(docked);
    frame.rail_handle.visible(docked || edge);
    let placed = (rail_width, if docked { rail_width.saturating_sub(1) } else { 0 });
    if frame.placed.replace(Some(placed)) != Some(placed) {
        frame.rail.width(placed.0);
        frame.rail_handle.position(Edge::Left, placed.1);
    }
    if let Some(session) = frame.session() {
        session.layout(tui);
    }
    relay_sidebar(tui, None);
    if !visible || vertical {
        strip::forget(&frame.strip);
    }
    // A hidden rail paints nothing and takes no pointer, so what it forgets keeps until it shows again.
    if docked {
        rail::sync_tooltip(tui);
    } else if shown {
        rail::forget(&tui.app, &frame.rail, &frame.rail_tooltip);
    }
    sync_sidebar_edge(tui);
}

/// Brings the tabs' unread markers up to the store after a flush.
pub(crate) fn observe_markers(tui: &Tui, changes: &Changes) {
    strip::observe(&tui.frame.strip, tui, changes);
    rail::observe(&tui.frame.rail, tui);
}

/// Request frames until the unread marker stops fading.
pub(crate) fn wake_markers(tui: &Tui) {
    if tui.frame.markers.replace(true) {
        return;
    }
    tui.app.animate(bind!(tui.weak(), |tui, cx, _| {
        let now = tui.app.now();
        let fading = strip::fading(&tui.frame.strip, now) || rail::fading(&tui.frame.rail, now);
        tui.frame.markers.set(fading);
        cx.request_redraw();
        fading
    }));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pane {
    Session,
    Right,
}

struct SessionState {
    session: SessionID,
    pane: View,
    right: View,
    handle: Custom<resize::Handle>,
    host: RefCell<Option<Host>>,
    /// Selected terminal pane when no panel is open.
    terminal: RefCell<Option<Rc<crate::terminal::pane::Pane>>>,
    /// The panel and terminal of the last layout, to tell which of them just opened.
    shown: RefCell<(Option<crate::panel::Target>, Option<String>)>,
    active: Cell<Pane>,
    /// The session's sidebar shows, and is docked, as its last layout placed it.
    sidebar_place: Cell<(bool, bool)>,
    /// The right pane's width and its handle's offset as last set.
    placed: Cell<Option<(u16, u16)>>,
    /// What lays the session's sidebar out again, and shows or hides it ([`sidebar_mounted`]).
    sidebar: RefCell<Option<SidebarRelay>>,
}

pub struct SessionFrame {
    root: View,
    state: Rc<SessionState>,
}

impl SessionFrame {
    pub fn new(tui: &Tui, session: &SessionID, column: &View) -> Self {
        let app = &tui.app;
        let pane = View::new(app).column().grow(1.0).basis(0).min_width(0).min_height(0).child(column);
        let right = View::new(app).column().shrink(0.0).min_width(0).min_height(0).visible(false);
        let handle = resize::handle(app, tui.weak(), tui.frame.pane_resize.clone(), true).visible(false);
        let root = View::new(app)
            .row()
            .grow(1.0)
            .basis(Length::Auto)
            .min_width(0)
            .min_height(0)
            .child(&pane)
            .child(&right)
            .child(&handle);
        let state = Rc::new(SessionState {
            session: session.clone(),
            pane,
            right,
            handle,
            host: RefCell::default(),
            terminal: RefCell::default(),
            shown: RefCell::default(),
            active: Cell::new(Pane::Session),
            sidebar_place: Cell::new((false, false)),
            placed: Cell::default(),
            sidebar: RefCell::default(),
        });
        *tui.frame.session.borrow_mut() = Some(Rc::downgrade(&state));
        // A click in the session pane takes input back from the right pane.
        let weak = Rc::downgrade(&state);
        let owner = tui.weak();
        state.pane.on_mouse(move |_, event| {
            if event.kind != MouseEventKind::Up(MouseButton::Left) {
                return;
            }
            if let (Some(state), Some(tui)) = (weak.upgrade(), owner.upgrade())
                && state.active.get() == Pane::Right
                && !tui.frame.pane_resize.resizing()
            {
                state.focus_session(&tui);
            }
        });
        state.layout(tui);
        crate::terminal::session_mounted(tui, session);
        Self { root, state }
    }

    pub fn root(&self) -> View {
        self.root.clone()
    }

    /// Paints in the page theme again: the terminal pane keeps its connection and screen. A plugin panel takes the
    /// theme when it renders, so its host renders it again where it is, as a plugin route mounts again.
    pub fn restyle(&self, tui: &Tui) {
        let state = &self.state;
        if let Some(pane) = state.terminal.borrow().as_ref() {
            pane.restyle(tui);
        }
        if state.host.borrow().as_ref().is_some_and(|host| host.restyle(tui)) {
            return;
        }
        let Some(old) = state.host.borrow_mut().take() else { return };
        let target = old.target().clone();
        old.root.detach();
        drop(old);
        state.mount_host(tui, target);
        if state.active.get() == Pane::Right {
            state.focus_right(tui);
        }
    }

    pub fn session_active(&self) -> bool {
        self.state.active.get() == Pane::Session
    }
}

impl SessionState {
    fn mount_host(&self, tui: &Tui, target: crate::panel::Target) {
        let host = Host::new(tui, target);
        host.root.on_mouse(bind!(tui, |tui, _, event| {
            if matches!(event.kind, MouseEventKind::Down(_))
                && let Some(session) = tui.frame.session()
            {
                session.focus_right(&tui);
            }
        }));
        self.right.add(&host.root);
        *self.host.borrow_mut() = Some(host);
    }

    fn layout(&self, tui: &Tui) {
        let panel = tui.panels.current().filter(|panel| panel.session == self.session.0);
        let fullscreen = panel.is_some() && tui.panels.presentation() == Presentation::Fullscreen;
        let available = (i64::from(tui.app.size().0) - i64::from(tui.frame.rail_width(tui))).max(0);
        let size = tui.frame.pane_resize.size(tui);
        let host = self.host.borrow().as_ref().map(|host| host.target().clone());
        let mut focus = false;
        if host != panel {
            if let Some(old) = self.host.borrow_mut().take() {
                old.root.detach();
            }
            if let Some(target) = panel.clone() {
                self.mount_host(tui, target);
                focus = true;
            }
        }
        let selected = tui.terminals.selected(&self.session.0);
        let previous = self.shown.replace((panel.clone(), selected.clone()));
        if panel.is_some() && panel != previous.0 {
            if selected.is_some() {
                crate::terminal::select(tui, &self.session.0, None, true);
            }
        } else if selected.is_some() && selected != previous.1 && panel.is_some() {
            tui.panels.close(tui);
            return;
        }
        let terminal = selected.filter(|_| panel.is_none());
        let current = self.terminal.borrow().as_ref().map(|pane| pane.pty().to_owned());
        if current != terminal {
            if let Some(old) = self.terminal.borrow_mut().take() {
                old.dispose();
                old.root().detach();
            }
            if let Some(pty) = &terminal {
                let pane = crate::terminal::pane::Pane::new(tui, pty);
                self.right.add(pane.root());
                focus = tui.terminals.take_focus(pty);
                *self.terminal.borrow_mut() = Some(pane);
            }
        }
        if tui.terminals.take_restore(terminal.is_some()) {
            self.focus_session(tui);
        }
        if let Some(pane) = self.terminal.borrow().as_ref()
            && tui.frame.pane_resize.resizing()
        {
            pane.interact();
        }
        let shown = panel.is_some() || terminal.is_some();
        self.right.visible(shown);
        self.pane.visible(!fullscreen);
        let handle = shown && !fullscreen && available >= 3;
        self.handle.visible(handle);
        let placed =
            (if fullscreen { available as u16 } else { size }, (available - i64::from(size) - 1).max(0) as u16);
        if self.placed.replace(Some(placed)) != Some(placed) {
            self.right.width(placed.0);
            self.handle.position(Edge::Left, placed.1);
        }
        if fullscreen || focus {
            self.focus_right(tui);
        } else if !shown {
            self.set_active(tui, Pane::Session);
        }
    }

    fn set_active(&self, tui: &Tui, pane: Pane) -> Pane {
        let before = self.active.replace(pane);
        if before != pane {
            tui.app.defer(bind!(tui, |tui, _| tui.resync()));
            crate::plugins::host::local_changed(tui);
        }
        before
    }

    fn focus_session(&self, tui: &Tui) {
        if tui.panels.current().is_some_and(|panel| panel.session == self.session.0)
            && tui.panels.presentation() == Presentation::Fullscreen
        {
            return;
        }
        if self.set_active(tui, Pane::Session) == Pane::Right {
            tui.app.blur();
        }
        let textarea = tui.textarea.borrow().clone();
        if let Some(textarea) = textarea {
            tui.app.focus(&textarea);
        }
    }

    fn focus_right(&self, tui: &Tui) {
        self.set_active(tui, Pane::Right);
        if let Some(host) = self.host.borrow().as_ref() {
            tui.app.focus(&host.root);
            return;
        }
        let terminal = self.terminal.borrow().clone();
        if let Some(terminal) = terminal {
            terminal.focus();
        }
    }
}

impl Drop for SessionState {
    fn drop(&mut self) {
        if let Some(terminal) = self.terminal.get_mut().take() {
            terminal.dispose();
        }
    }
}

pub(crate) fn terminal(tui: &Tui) -> Option<Rc<crate::terminal::pane::Pane>> {
    tui.frame.session()?.terminal.borrow().clone()
}

pub(crate) fn terminal_host(tui: &Tui) -> bool {
    tui.frame.session().is_some()
}

pub(crate) fn terminal_shown(tui: &Tui) -> bool {
    terminal(tui).is_some()
}

/// Notify the panel when plugin-controlled focus crosses the pane boundary.
pub(crate) fn follow_focus(tui: &Tui) {
    let Some(session) = tui.frame.session() else { return };
    let Some(focused) = tui.app.focused() else { return };
    let path: Vec<u32> =
        std::iter::successors(Some(focused), |widget| widget.parent()).map(|widget| widget.id()).collect();
    let within = |id: u32| path.contains(&id);
    // A focus moved while the panel's host is replaced: the layout that replaces it sets the pane.
    let Ok(host) = session.host.try_borrow() else { return };
    let in_panel = host.as_ref().is_some_and(|host| within(host.root.id()));
    drop(host);
    if in_panel {
        session.set_active(tui, Pane::Right);
    } else if within(session.pane.id()) {
        session.set_active(tui, Pane::Session);
    }
}

pub(crate) fn right_focused(tui: &Tui) {
    if let Some(session) = tui.frame.session() {
        session.set_active(tui, Pane::Right);
    }
}

/// Whether the session pane owns the input (`useInteractivity`): no right pane has it and no panel is full screen.
/// The width of the panel `target` shows in, and whether it has the input; `None` while it does not show.
pub(crate) fn panel_state(tui: &Tui, target: &crate::panel::Target) -> Option<(u16, bool)> {
    let session = tui.frame.session()?;
    let host = session.host.borrow();
    let host = host.as_ref().filter(|host| host.target() == target)?;
    let width = match host.root.rect().width as u16 {
        0 => tui.panels.width().clamp(0, i64::from(u16::MAX)) as u16,
        width => width,
    };
    Some((width, session.active.get() == Pane::Right))
}

pub(crate) fn session_interactive(tui: &Tui) -> bool {
    tui.frame.session().is_none_or(|session| session.active.get() == Pane::Session) && !fullscreen_panel(tui)
}

pub(crate) fn activate_session(tui: &Tui) {
    if let Some(session) = tui.frame.session() {
        session.set_active(tui, Pane::Session);
    }
}

pub(crate) fn focus_session(tui: &Tui) {
    if let Some(session) = tui.frame.session() {
        session.focus_session(tui);
    }
}

/// `pane.focus.left` and `pane.focus.right`, enabled while the right pane is a panel or a terminal and no dialog
/// is open.
fn install_commands(tui: &Rc<Tui>) {
    let weak = tui.weak();
    let run = |focus: fn(&SessionState, &Tui)| {
        bind!(weak, |tui, _: Option<&str>, _: Option<&opentui::input::KeyEvent>| {
            if let Some(session) = tui.frame.session() {
                focus(&session, &tui);
            }
        })
    };
    let right_pane = Condition::when(bind!(weak, |tui| {
        !tui.dialogs.is_open()
            && !tui.media.viewer_open()
            && tui
                .frame
                .session()
                .is_some_and(|session| session.host.borrow().is_some() || session.terminal.borrow().is_some())
    }));
    let not_fullscreen = Condition::when(bind!(weak, |tui| !fullscreen_panel(&tui)));
    let commands = vec![
        TuiCommand::new("pane.focus.left", run(SessionState::focus_session))
            .title("Focus session pane")
            .enabled(not_fullscreen),
        TuiCommand::new("pane.focus.right", run(SessionState::focus_right)).title("Focus right pane"),
    ]
    .into_iter()
    .map(|command| command.bind(Bind::Default))
    .collect();
    tui.keymap.install("pane", [KeymapLayer::global(commands).enabled(right_pane)]);
}
