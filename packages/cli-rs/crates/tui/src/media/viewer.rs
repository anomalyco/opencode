//! The fullscreen media viewer (`packages/tui/src/component/media/viewer.tsx`), open while `Media::viewer` holds one.

use opencode_tui_ui::dialog::MODAL_MODE;
use opentui::native::{ImageFit, KittyFileState};
use opentui::widget::{ImageView, VideoEvent, VideoView};

use opencode_tui_ui::select::truncate_middle;
use opentui::app::{HandlerId, TimerId};
use opentui::style::{Span, Style};

use super::files;
use super::model::{MediaItem, MediaKind, is_playable_video, media_name, media_path, media_source};
use super::seek::{Control, Controls, Transport};
use super::tile::{format_duration, on_click};
use super::zoom::{self, Geometry, Layout};
use crate::prelude::*;

/// The viewer draws above the PiP (2000) and below toasts (2600) and dialogs (3000).
pub const Z_INDEX: i32 = 2500;
const PLAYABLE_HINT: &str = "The viewer plays MP4, MOV and M4V files with H.264 video and AAC audio.";
const CARD_HEIGHT: u16 = 4;
const CARD_GAP: u16 = 2;
/// How long a message such as "Volume 80%" stays on the picture.
const OSD: Duration = Duration::from_millis(1200);
/// The keys panel.
const KEYS: &[(&str, &[(&str, &str)])] = &[
    (
        "Playback",
        &[
            ("space", "Play or pause"),
            ("⇧← ⇧→", "Seek 5 seconds"),
            (", .", "Step one frame"),
            ("0–9", "Jump to 0–90%"),
            ("↑ ↓", "Volume"),
            ("m", "Mute"),
            ("l", "Loop"),
        ],
    ),
    ("Navigate", &[("← →", "Previous or next"), ("p", "Picture-in-picture"), ("esc", "Close")]),
    (
        "View",
        &[
            ("+ -", "Zoom"),
            ("f", "Fit, fill, actual size"),
            ("r", "Reset zoom"),
            ("⇧← ⇧→", "Pan a zoomed picture"),
            ("drag", "Pan a zoomed picture"),
            ("i", "Details"),
            ("c", "Copy path"),
            ("?", "Keys"),
        ],
    ),
];

/// `MediaPlayback`: where and how a video picks up, as the PiP hands it over.
#[derive(Clone, Copy, Debug)]
pub struct Playback {
    pub time: Option<f64>,
    pub playing: Option<bool>,
    pub muted: bool,
    pub volume: f32,
    pub looping: bool,
}

impl Default for Playback {
    fn default() -> Self {
        Self { time: None, playing: None, muted: false, volume: 1.0, looping: false }
    }
}

/// The transport row, with the mute and loop toggles.
type Toggles = (Rc<Controls>, Rc<Control>, Rc<Control>);

/// A press on the stage: where, the zoomed view it pans, and whether it moved.
type Drag = (u16, u16, Option<zoom::View>, bool);

pub struct Viewer {
    tui: Weak<Tui>,
    this: Weak<Viewer>,
    root: View,
    items: RefCell<Vec<MediaItem>>,
    index: Cell<usize>,
    /// Counts the loads of the stage: a load's result shows only while it is the last, as items may move under it.
    load_gen: Cell<u64>,
    /// The session whose gallery it shows, which a scan adds to while `scanning`.
    session: RefCell<Option<SessionID>>,
    scanning: Cell<bool>,
    /// The request's time and playing state apply to the item it opened at.
    start: Cell<Playback>,
    muted: Cell<bool>,
    volume: Cell<f32>,
    looping: Cell<bool>,
    header: View,
    name: Text,
    count: Text,
    esc: Text,
    name_hovered: Cell<bool>,
    stage: View,
    /// A failure: its title and explanation lines.
    error: RefCell<Option<Vec<String>>>,
    video: RefCell<Option<VideoView>>,
    transport: RefCell<Transport>,
    image_size: Cell<Option<(u32, u32)>>,
    image: RefCell<Option<ImageView>>,
    /// The zoom and the source pixel at the stage's center, or the fit before any zoom.
    view: Cell<Option<zoom::View>>,
    drag: Cell<Option<Drag>>,
    /// Reads the Kitty transport's state again while the details show.
    info_timer: Cell<Option<TimerId>>,
    /// The transport row, the filmstrip, and what fills them.
    controls: View,
    transport_row: View,
    toggles: RefCell<Option<Toggles>>,
    filmstrip: View,
    cards: RefCell<Vec<Rc<Card>>>,
    osd: RefCell<Option<(View, Text, TimerId)>>,
    info: RefCell<Option<(View, Vec<Text>)>>,
    keys: RefCell<Option<(View, View, usize)>>,
    key_scroll: Cell<usize>,
    capture: Cell<Option<HandlerId>>,
    texts: RefCell<Vec<(Text, bool)>>,
    focused: RefCell<Option<AnyWidget>>,
    layers: RefCell<Vec<Disposer>>,
    resize: Cell<Option<opentui::app::HandlerId>>,
}

/// Opens the viewer over a gallery at `index`; inline tiles stop playing.
pub fn open(tui: &Rc<Tui>, items: Vec<MediaItem>, index: usize, playback: Playback) {
    if items.is_empty() {
        return;
    }
    super::set_active(tui, None);
    close(tui);
    let index = index.min(items.len() - 1);
    let viewer = Viewer::new(tui, items, index, playback);
    *tui.media.viewer.borrow_mut() = Some(viewer.clone());
    viewer.show(tui);
    super::pip::covered(tui, true);
    super::invalidate(tui);
}

/// Closes the viewer, giving focus back to what had it.
pub fn close(tui: &Tui) {
    let Some(viewer) = tui.media.viewer.borrow_mut().take() else { return };
    viewer.layers.borrow_mut().clear();
    for handler in [viewer.resize.take(), viewer.capture.take()].into_iter().flatten() {
        tui.app.remove_handler(handler);
    }
    if let Some((_, _, timer)) = viewer.osd.borrow_mut().take() {
        tui.app.cancel_timer(timer);
    }
    if let Some(timer) = viewer.info_timer.take() {
        tui.app.cancel_timer(timer);
    }
    if let Some(video) = viewer.video.borrow_mut().take() {
        video.close();
    }
    viewer.root.detach();
    let focused = viewer.focused.borrow_mut().take();
    if let Some(widget) = focused.filter(|_| !tui.dialogs.is_open() && tui.app.focused().is_none()) {
        tui.app.focus(&widget);
    }
    super::pip::covered(tui, false);
    super::invalidate(tui);
    tui.app.request_redraw();
    crate::features::release::freed(&tui.app);
}

/// Another mode, such as a question form mounting behind the viewer, takes the keys: a playing video moves to the PiP,
/// and the viewer closes.
pub fn yield_keys(tui: &Tui) {
    let viewer = tui.media.viewer.borrow().clone();
    match (viewer, tui.weak().upgrade()) {
        (Some(viewer), Some(tui)) if viewer.transport.borrow().playing() => viewer.pip(&tui),
        _ => close(tui),
    }
}

/// Runs `run` on the open viewer.
fn with(tui: &Tui, run: impl FnOnce(&Rc<Viewer>)) {
    let viewer = tui.media.viewer.borrow().clone();
    if let Some(viewer) = viewer {
        run(&viewer);
    }
}

impl Viewer {
    fn new(tui: &Rc<Tui>, items: Vec<MediaItem>, index: usize, playback: Playback) -> Rc<Self> {
        let theme = tui.page();
        let app = &tui.app;
        let name =
            Text::new(app, "").fg(theme.text.base).wrap(WrapMode::None).truncate(true).shrink(1.0).selectable(false);
        let count = Text::new(app, "").fg(theme.text.muted).selectable(false);
        let esc = Text::new(app, "esc").fg(theme.text.muted).selectable(false);
        let header = View::new(app)
            .row()
            .padding_edge(Edge::Left, 2)
            .padding_edge(Edge::Right, 2)
            .justify(Justify::SpaceBetween)
            .gap(2)
            .child(&name)
            .child(&View::new(app).row().gap(2).shrink(0.0).child(&count).child(&esc));
        let stage = View::new(app).grow(1.0).basis(Length::Auto).min_height(1);
        let transport_row =
            View::new(app).height(1).padding_edge(Edge::Left, 2).padding_edge(Edge::Right, 2).visible(false);
        let filmstrip = View::new(app)
            .row()
            .height(CARD_HEIGHT + 1)
            .margin_edge(Edge::Top, 1)
            .justify(Justify::Center)
            .gap(CARD_GAP)
            .visible(false);
        let controls = View::new(app).column().shrink(0.0).child(&transport_row).child(&filmstrip);
        let root = View::new(app)
            .absolute()
            .position(Edge::Left, 0)
            .position(Edge::Top, 0)
            .width(Length::percent(100.0))
            .height(Length::percent(100.0))
            .z_index(Z_INDEX)
            .bg(opaque(theme.background.base))
            .column()
            .child(&header)
            .child(&stage)
            .child(&controls);
        Rc::new_cyclic(|this| Self {
            tui: tui.weak(),
            this: this.clone(),
            root,
            items: RefCell::new(items),
            index: Cell::new(index),
            load_gen: Cell::new(0),
            session: RefCell::default(),
            scanning: Cell::new(false),
            start: Cell::new(playback),
            muted: Cell::new(playback.muted),
            volume: Cell::new(playback.volume),
            looping: Cell::new(playback.looping),
            header,
            name,
            count,
            esc,
            name_hovered: Cell::new(false),
            stage,
            error: RefCell::default(),
            video: RefCell::default(),
            transport: RefCell::new(Transport::new(app)),
            image_size: Cell::new(None),
            image: RefCell::default(),
            view: Cell::new(None),
            drag: Cell::new(None),
            info_timer: Cell::new(None),
            controls,
            transport_row,
            toggles: RefCell::default(),
            filmstrip,
            cards: RefCell::default(),
            osd: RefCell::default(),
            info: RefCell::default(),
            keys: RefCell::default(),
            key_scroll: Cell::new(0),
            capture: Cell::new(None),
            texts: RefCell::default(),
            focused: RefCell::default(),
            layers: RefCell::default(),
            resize: Cell::new(None),
        })
    }

    fn show(self: &Rc<Self>, tui: &Rc<Tui>) {
        // The viewer takes the keys: what had focus gets it back once the viewer closes.
        *self.focused.borrow_mut() = tui.app.focused();
        tui.app.blur();
        opencode_tui_ui::root::add(&tui.app, &self.root);
        on_click(tui, &self.esc, |tui| close(tui));
        let weak = self.this.clone();
        on_click(tui, &self.name, move |tui| {
            if let Some(viewer) = weak.upgrade() {
                viewer.open_menu(tui);
            }
        });
        let weak = self.this.clone();
        self.name.on_hover(move |_, hovered| {
            if let Some(viewer) = weak.upgrade() {
                viewer.name_hovered.set(hovered);
                viewer.paint_name();
            }
        });
        let weak = self.this.clone();
        let handler = tui.app.on_resize(move |_, _, _| {
            if let Some(viewer) = weak.upgrade() {
                viewer.layout();
            }
        });
        self.resize.set(Some(handler));
        // A comma splits key bindings, so the previous-frame key is read directly.
        let weak = tui.weak();
        let capture = tui.app.on_key_capture(move |cx, key| {
            let Some(tui) = weak.upgrade().filter(|tui| !tui.dialogs.is_open()) else { return };
            if key.text() != Some(',')
                || [Modifiers::CTRL, Modifiers::META, Modifiers::SUPER]
                    .into_iter()
                    .any(|modifier| key.modifiers.contains(modifier))
            {
                return;
            }
            with(&tui, |viewer| viewer.step(-1));
            cx.stop_propagation();
        });
        self.capture.set(Some(capture));
        let mut layers = self.layers.borrow_mut();
        layers.push(tui.keymap.push_mode(MODAL_MODE, Condition::Always));
        let open = Condition::when(bind!(tui, |tui| !tui.dialogs.is_open()));
        if let Ok(layer) = tui.keymap.layer(KeymapLayer::new(self.commands(tui)).mode(MODAL_MODE).enabled(open)) {
            layers.push(layer);
        }
        drop(layers);
        // A drag pans a zoomed picture, the wheel zooms at the pointer, and a click that does not drag plays or pauses.
        let weak = self.this.clone();
        self.stage.on_mouse(move |cx, event| {
            if let Some(viewer) = weak.upgrade() {
                viewer.mouse(cx, event);
            }
        });
        let weak = self.this.clone();
        self.stage.on_resize(move |_, _| {
            if let Some(viewer) = weak.upgrade() {
                viewer.apply_crop();
            }
        });
        self.layout();
        self.load(tui);
    }

    /// The commands, each acting on the open viewer.
    fn commands(&self, tui: &Rc<Tui>) -> Vec<TuiCommand> {
        let command = |bind: &str, title: &str, run: fn(&Rc<Viewer>, &Rc<Tui>)| {
            let weak = tui.weak();
            TuiCommand::inline(bind, move |_, _| {
                let Some(tui) = weak.upgrade() else { return };
                with(&tui, |viewer| run(viewer, &tui));
            })
            .title(title)
            .group("Media")
        };
        let mut commands = vec![
            command("escape,q,ctrl+c", "Close keys, details or viewer", |viewer, tui| {
                let panels = viewer.keys.borrow().is_some() || viewer.info.borrow().is_some();
                if panels {
                    viewer.show_keys(tui, false);
                    return viewer.show_info(tui, false);
                }
                close(tui);
            }),
            command("[,pageup", "Previous item", |viewer, tui| viewer.go(tui, -1)),
            command("],pagedown", "Next item", |viewer, tui| viewer.go(tui, 1)),
            command("left", "Previous item", |viewer, tui| viewer.go(tui, -1)),
            command("right", "Next item", |viewer, tui| viewer.go(tui, 1)),
            command("up", "Pan up or volume up", |viewer, tui| viewer.arrow(tui, 0, -1)),
            command("down", "Pan down or volume down", |viewer, tui| viewer.arrow(tui, 0, 1)),
            command("shift+left", "Pan left or seek back", |viewer, tui| viewer.arrow(tui, -1, 0)),
            command("shift+right", "Pan right or seek forward", |viewer, tui| viewer.arrow(tui, 1, 0)),
            command("shift+up", "Pan up", |viewer, tui| viewer.arrow(tui, 0, -1)),
            command("shift+down", "Pan down", |viewer, tui| viewer.arrow(tui, 0, 1)),
            command("space", "Play or pause", |viewer, _| viewer.toggle()),
            command(".", "Next frame", |viewer, _| viewer.step(1)),
            command("m", "Mute", |viewer, _| viewer.toggle_mute()),
            command("l", "Loop", |viewer, _| viewer.toggle_loop()),
            command("i", "Media details", |viewer, tui| {
                let open = viewer.info.borrow().is_none();
                viewer.show_info(tui, open);
            }),
            command("+,=", "Zoom in", |viewer, _| {
                viewer.zoom(|geometry, view| zoom::zoom_at(geometry, view, 1.5, None), None)
            }),
            command("-", "Zoom out", |viewer, _| {
                viewer.zoom(|geometry, view| zoom::zoom_at(geometry, view, 1.0 / 1.5, None), None);
            }),
            command("r", "Reset zoom", |viewer, _| {
                viewer.zoom(|geometry, _| zoom::initial_view(geometry.source), Some("Fit"))
            }),
            command("f", "Cycle fit, fill and actual size", |viewer, tui| viewer.cycle_fit(tui)),
            command("c", "Copy path", |viewer, tui| viewer.copy(tui)),
            command("p", "Picture-in-picture", |viewer, tui| viewer.pip(tui)),
            command("?,shift+?,shift+/", "Keys", |viewer, tui| {
                viewer.key_scroll.set(0);
                let open = viewer.keys.borrow().is_none();
                viewer.show_keys(tui, open);
            }),
        ];
        commands.extend((0..10).map(|digit| {
            let weak = tui.weak();
            TuiCommand::inline(digit.to_string(), move |_, _| {
                let Some(tui) = weak.upgrade() else { return };
                with(&tui, |viewer| {
                    let transport = viewer.transport.borrow().clone();
                    viewer.seek_to(transport.duration() * f64::from(digit) / 10.0, None);
                });
            })
            .title(format!("Go to {}%", digit * 10))
            .group("Media")
        }));
        commands
    }

    /// Shows `message` on the picture for a moment.
    fn flash(&self, message: String) {
        let Some(tui) = self.tui.upgrade() else { return };
        if let Some((view, _, timer)) = self.osd.borrow_mut().take() {
            tui.app.cancel_timer(timer);
            view.detach();
        }
        let theme = tui.page();
        let text = Text::new(&tui.app, message).fg(theme.text.base).wrap(WrapMode::None).selectable(false);
        let pill = View::new(&tui.app)
            .padding_edge(Edge::Left, 2)
            .padding_edge(Edge::Right, 2)
            .bg(theme.background.raised.high)
            .child(&text);
        let row = View::new(&tui.app)
            .absolute()
            .position(Edge::Top, 1)
            .position(Edge::Left, 0)
            .width(Length::percent(100.0))
            .z_index(6)
            .row()
            .justify(Justify::Center)
            .child(&pill);
        self.stage.add(&row);
        let weak = self.this.clone();
        let timer = tui.app.set_timeout(OSD, move |_| {
            if let Some(viewer) = weak.upgrade()
                && let Some((view, _, _)) = viewer.osd.borrow_mut().take()
            {
                view.detach();
            }
        });
        *self.osd.borrow_mut() = Some((row, text, timer));
    }

    fn playable(&self) -> bool {
        self.current().kind == MediaKind::Video && self.error.borrow().is_none() && self.video.borrow().is_some()
    }

    fn seek_to(&self, target: f64, message: Option<&str>) {
        if !self.playable() {
            return;
        }
        self.transport.borrow().seek(target);
        if let Some(message) = message {
            self.flash(message.to_owned());
        }
    }

    fn step(&self, frames: i32) {
        let transport = self.transport.borrow().clone();
        let Some(video) = transport.player().filter(|_| self.playable()) else { return };
        video.pause();
        let fps = transport.info().map(|info| info.fps).filter(|fps| *fps > 0.0).unwrap_or(30.0);
        let target = ((transport.position() * fps).round() + f64::from(frames)) / fps;
        self.seek_to(target, Some(if frames > 0 { "Next frame" } else { "Previous frame" }));
    }

    /// Hands a playable video to the PiP, where it left off.
    fn pip(&self, tui: &Rc<Tui>) {
        if !self.playable() {
            return;
        }
        let transport = self.transport.borrow().clone();
        let playback = Playback {
            time: Some(transport.position()),
            playing: Some(transport.player().is_some_and(|video| video.is_playing())),
            muted: self.muted.get(),
            volume: self.volume.get(),
            looping: self.looping.get(),
        };
        let item = self.current().clone();
        close(tui);
        super::pip::open(tui, item, playback);
    }

    fn toggle_mute(&self) {
        self.muted.set(!self.muted.get());
        if let Some(video) = &*self.video.borrow() {
            video.muted(self.muted.get());
        }
        self.paint_toggles();
        let volume = (self.volume.get() * 100.0).round();
        self.flash(if self.muted.get() { "Muted".into() } else { format!("Volume {volume}%") });
    }

    fn toggle_loop(&self) {
        self.looping.set(!self.looping.get());
        if let Some(video) = &*self.video.borrow() {
            video.looping(self.looping.get());
        }
        self.paint_toggles();
        self.flash(if self.looping.get() { "Loop on" } else { "Loop off" }.into());
    }

    fn paint_toggles(&self) {
        if let Some((_, mute, repeat)) = &*self.toggles.borrow() {
            mute.set("♪", !self.muted.get(), self.muted.get());
            repeat.set("↻", self.looping.get(), false);
        }
    }

    /// Whether it is muted, and whether it loops.
    pub fn settings(&self) -> (bool, bool) {
        (self.muted.get(), self.looping.get())
    }

    pub fn current(&self) -> std::cell::Ref<'_, MediaItem> {
        std::cell::Ref::map(self.items.borrow(), |items| &items[self.index.get()])
    }

    /// Shows the gallery of `session` from now on, as a scan reads more of it.
    pub(crate) fn follow(&self, session: &SessionID, scanning: bool) {
        *self.session.borrow_mut() = Some(session.clone());
        self.scanning.set(scanning);
        self.paint_count();
    }

    pub(crate) fn session(&self) -> Option<SessionID> {
        self.session.borrow().clone()
    }

    pub(crate) fn follows(&self, session: &SessionID) -> bool {
        self.session.borrow().as_ref() == Some(session)
    }

    /// Shows `items`, the gallery as read so far, around the current item, which goes on playing or staying zoomed.
    /// Until the scan ends, a gallery without the current item waits; once settled, removal closes an empty viewer or
    /// clamps the index and reloads.
    pub(crate) fn update_items(self: &Rc<Self>, tui: &Rc<Tui>, items: Vec<MediaItem>, scanning: bool) {
        let (source, id) = {
            let current = self.current();
            (media_source(&current), current.id.clone())
        };
        let found = items
            .iter()
            .position(|item| media_source(item) == source)
            .or_else(|| items.iter().position(|item| item.id == id));
        if let Some(index) = found {
            *self.items.borrow_mut() = items;
            self.index.set(index);
        } else if !scanning {
            if items.is_empty() {
                return close(tui);
            }
            let index = self.index.get().min(items.len() - 1);
            *self.items.borrow_mut() = items;
            self.index.set(index);
            self.scanning.set(false);
            self.start.set(Playback { time: None, playing: None, ..self.start.get() });
            return self.load(tui);
        }
        self.scanning.set(scanning);
        self.paint_count();
        self.build_filmstrip(tui);
    }

    fn paint_count(&self) {
        let more = if self.scanning.get() { "…" } else { "" };
        self.count.set_text(format!("{} of {}{more}", self.index.get() + 1, self.items.borrow().len()));
    }

    fn roomy(&self, tui: &Tui) -> bool {
        tui.app.size().1 >= 22
    }

    fn layout(&self) {
        let Some(tui) = self.tui.upgrade() else { return };
        let margin = u16::from(self.roomy(&tui));
        self.header.margin_edge(Edge::Top, margin);
        self.stage.margin_edge(Edge::Top, margin);
        self.transport_row.margin_edge(Edge::Top, margin);
        self.controls.padding_edge(Edge::Bottom, margin);
        self.build_filmstrip(&tui);
        if self.keys.borrow().is_some() {
            self.show_keys(&tui, true);
        }
        tui.app.request_redraw();
    }

    fn paint_name(&self) {
        let Some(tui) = self.tui.upgrade() else { return };
        let underline = self.name_hovered.get() && media_path(&self.current()).is_some();
        self.name.fg(tui.page().text.base).attributes(if underline { Attributes::UNDERLINE } else { Attributes::NONE });
    }

    fn go(self: &Rc<Self>, tui: &Rc<Tui>, step: isize) {
        let len = self.items.borrow().len() as isize;
        let target = (self.index.get() as isize + step).rem_euclid(len) as usize;
        if target == self.index.get() {
            return;
        }
        self.start.set(Playback { time: None, playing: None, ..self.start.get() });
        self.index.set(target);
        self.load(tui);
    }

    fn arrow(self: &Rc<Self>, tui: &Rc<Tui>, dx: isize, dy: isize) {
        if self.keys.borrow().is_some() && dy != 0 {
            return self.scroll_keys(tui, dy);
        }
        if self.current().kind == MediaKind::Image && !self.zoomed() {
            return;
        }
        if self.current().kind == MediaKind::Image {
            let (Some(geometry), Some(layout)) = (self.geometry(), self.zoom_layout()) else { return };
            let (columns, rows) = ((geometry.stage.width / 8.0).ceil(), (geometry.stage.height / 8.0).ceil());
            let view = zoom::pan_by(geometry, layout.view, -(dx as f64) * columns, -(dy as f64) * rows);
            return self.set_view(Some(view));
        }
        if dx != 0 {
            return self.seek_by(dx as f64 * 5.0, Some(if dx > 0 { "+5s" } else { "−5s" }));
        }
        if !self.playable() {
            return;
        }
        let volume = ((self.volume.get() - dy as f32 * 0.1).clamp(0.0, 1.0) * 10.0).round() / 10.0;
        self.volume.set(volume);
        if let Some(video) = &*self.video.borrow() {
            video.volume(volume);
        }
        self.flash(format!("Volume {}%", (volume * 100.0).round()));
    }

    fn seek_by(&self, seconds: f64, message: Option<&str>) {
        let position = self.transport.borrow().position();
        self.seek_to(position + seconds, message);
    }

    /// Pauses a playing video, or plays it, from the start once it has reached the end.
    fn toggle(&self) {
        if self.playable() {
            self.transport.borrow().toggle();
        }
    }

    fn copy(&self, tui: &Tui) {
        match media_path(&self.current()) {
            Some(path) => drop(crate::dialogs::working_directory::copy_path(tui, &path)),
            None => self.flash("No file to copy".into()),
        }
    }

    /// The name opens a menu to copy the file's path, and to open its folder when the file is on this machine.
    fn open_menu(&self, tui: &Tui) {
        let current = self.current();
        let item = &*current;
        let Some(path) = media_path(item) else { return };
        let local = item.path.is_some() || tui.startup.args.local;
        let folder = local.then(|| std::path::Path::new(&path).parent().map(|dir| dir.to_string_lossy().into_owned()));
        crate::dialogs::working_directory::path_menu(tui, &media_name(item), &path, folder.flatten().as_deref(), false);
    }

    /// Shows the current item: the header, then its image, video or failure.
    fn load(self: &Rc<Self>, tui: &Rc<Tui>) {
        let generation = self.load_gen.get() + 1;
        self.load_gen.set(generation);
        let item = self.current().clone();
        self.name.set_text(media_name(&item));
        self.paint_name();
        self.paint_count();
        if let Some(video) = self.video.borrow_mut().take() {
            video.close();
        }
        self.stage.clear();
        self.texts.borrow_mut().clear();
        self.osd.borrow_mut().take();
        // The details stay open on the next item.
        let details = self.info.borrow_mut().take().is_some();
        self.image.borrow_mut().take();
        self.view.set(None);
        self.drag.set(None);
        self.transport_row.clear();
        self.transport_row.visible(false);
        self.toggles.borrow_mut().take();
        *self.transport.borrow_mut() = Transport::new(&tui.app);
        self.image_size.set(None);
        self.build_filmstrip(tui);
        if details {
            self.show_info(tui, true);
        }
        *self.error.borrow_mut() = unsupported(&item);
        if self.error.borrow().is_some() {
            self.show_error(tui);
            return self.refresh_info();
        }
        let sources = files::Sources {
            files: tui.media.files.clone(),
            local_server: tui.startup.args.local,
            client: tui.data.client().clone(),
        };
        let weak = self.this.clone();
        if item.kind == MediaKind::Image {
            // Whole, for zoom, and decoded off the UI thread.
            tui.app.spawn(files::picture(item, sources, None), move |_, result| {
                let Some(viewer) = weak.upgrade().filter(|viewer| viewer.load_gen.get() == generation) else { return };
                let Some(tui) = viewer.tui.upgrade() else { return };
                let image = ImageView::new(&tui.app)
                    .fit(ImageFit::Contain)
                    .width(Length::percent(100.0))
                    .height(Length::percent(100.0));
                let decoded = result.ok().and_then(|pixels| Some((super::image(&tui, &pixels)?, pixels)));
                match decoded {
                    Some((decoded, pixels)) => {
                        viewer.image_size.set(Some((pixels.width, pixels.height)));
                        viewer.stage.add(&image.image(Some(decoded)));
                        *viewer.image.borrow_mut() = Some(image);
                        viewer.apply_crop();
                        viewer.refresh_info();
                    }
                    None => viewer.fail(vec!["Couldn't load this image".into()]),
                }
            });
            return;
        }
        tui.app.spawn(files::video_file(item, sources), move |_, result| {
            let Some(viewer) = weak.upgrade().filter(|viewer| viewer.load_gen.get() == generation) else { return };
            match result {
                Ok(path) => viewer.play(&path),
                Err(_) => {
                    viewer.fail(vec!["Couldn't load this video".into(), "No source could supply its bytes.".into()]);
                }
            }
        });
    }

    fn play(self: &Rc<Self>, path: &std::path::Path) {
        let Some(tui) = self.tui.upgrade() else { return };
        // Sound is off in a remote session, where it would play on the remote machine.
        let video = VideoView::new(&tui.app)
            .audio(!tui.app.is_remote())
            .muted(self.muted.get())
            .volume(self.volume.get())
            .looping(self.looping.get())
            .fit(ImageFit::Contain)
            .width(Length::percent(100.0))
            .height(Length::percent(100.0));
        let weak = self.this.clone();
        video.on_event(move |_, event| {
            if let (VideoEvent::Error(cause), Some(viewer)) = (event, weak.upgrade()) {
                viewer.fail(vec!["Can't play this video".into(), cause.clone(), PLAYABLE_HINT.into()]);
            }
        });
        let info = match video.open(path) {
            Ok(info) => info,
            Err(_) => {
                let cause = video.last_error().unwrap_or_else(|| "The file did not open.".into());
                return self.fail(vec!["Can't play this video".into(), cause, PLAYABLE_HINT.into()]);
            }
        };
        tui.media.note_duration(&self.current(), info.duration);
        // The playing card's duration label shows now, not at the next move.
        self.build_filmstrip(&tui);
        self.stage.add(&video);
        *self.video.borrow_mut() = Some(video.clone());
        let transport = self.transport.borrow().clone();
        transport.attach(&video, path.to_path_buf(), info, self.start.get());
        self.apply_crop();
        let controls = Controls::new(&tui, &transport, 2);
        let weak = self.this.clone();
        let mute = Control::new(&tui, "♪", false, move |_| {
            if let Some(viewer) = weak.upgrade() {
                viewer.toggle_mute();
            }
        });
        let weak = self.this.clone();
        let repeat = Control::new(&tui, "↻", false, move |_| {
            if let Some(viewer) = weak.upgrade() {
                viewer.toggle_loop();
            }
        });
        if info.has_audio && !tui.app.is_remote() {
            controls.add(&mute);
        }
        controls.add(&repeat);
        self.transport_row.add(&controls.root);
        self.transport_row.visible(true);
        *self.toggles.borrow_mut() = Some((controls, mute, repeat));
        self.paint_toggles();
        let weak = self.this.clone();
        transport.on_change(move || {
            if let Some(viewer) = weak.upgrade() {
                viewer.refresh_info();
            }
        });
        self.refresh_info();
    }

    fn show_info(&self, tui: &Tui, open: bool) {
        if let Some((view, _)) = self.info.borrow_mut().take() {
            view.detach();
        }
        if !open {
            if let Some(timer) = self.info_timer.take() {
                tui.app.cancel_timer(timer);
            }
            return;
        }
        // OpenTUI reports the Kitty file transport's state without an event, and its probe or a fallback changes it, so
        // the details read it again every second while they show.
        if self.info_timer.get().is_none() {
            let weak = self.this.clone();
            let timer = tui.app.set_interval(Duration::from_secs(1), move |_| {
                if let Some(viewer) = weak.upgrade() {
                    viewer.refresh_info();
                }
            });
            self.info_timer.set(Some(timer));
        }
        let theme = tui.page();
        let stage = self.stage.element().rect();
        let view = View::new(&tui.app)
            .absolute()
            .position(Edge::Top, 0)
            .position(Edge::Right, 2)
            .z_index(5)
            .max_width((stage.width as u16).saturating_sub(4).max(4))
            .max_height(stage.height as u16)
            .overflow(Overflow::Hidden)
            .border(BorderStyle::Rounded)
            .border_color(theme.border.base)
            .title(" Details ")
            .title_color(theme.text.base)
            .padding_edge(Edge::Left, 1)
            .padding_edge(Edge::Right, 1)
            .column()
            .bg(theme.background.raised.base);
        self.stage.add(&view);
        *self.info.borrow_mut() = Some((view, Vec::new()));
        self.refresh_info();
    }

    /// The details rows, painted again when they change.
    fn refresh_info(&self) {
        let Some(tui) = self.tui.upgrade() else { return };
        let mut info = self.info.borrow_mut();
        let Some((view, texts)) = info.as_mut() else { return };
        let theme = tui.page();
        let rows = self.info_rows(&tui);
        if texts.len() != rows.len() {
            view.clear();
            texts.clear();
            for _ in &rows {
                let text = Text::new(&tui.app, "").wrap(WrapMode::None).truncate(true).shrink(0.0).selectable(false);
                view.add(&text);
                texts.push(text);
            }
        }
        for (text, (label, value)) in texts.iter().zip(rows) {
            let spans = vec![
                Span::styled(format!("{label:<12}"), Style::new().fg(theme.text.muted)),
                Span::styled(value, Style::new().fg(theme.text.base)),
            ];
            text.set_text(spans);
        }
    }

    fn info_rows(&self, tui: &Tui) -> Vec<(&'static str, String)> {
        let current = self.current();
        let item = &*current;
        let transport = self.transport.borrow();
        let metadata = transport.info();
        let size = metadata.map(|info| (info.width, info.height)).or(self.image_size.get());
        let video = item.kind == MediaKind::Video;
        let mut rows = vec![
            ("Name", truncate_middle(&media_name(item), 40)),
            ("Type", if item.mime.is_empty() { item.kind.label().to_owned() } else { item.mime.clone() }),
            ("Resolution", size.map_or_else(|| "…".to_owned(), |(width, height)| format!("{width}×{height}"))),
        ];
        if video {
            rows.push((
                "Duration",
                metadata.map_or_else(|| "…".into(), |info| format_duration(info.duration.as_secs_f64())),
            ));
            let fps = metadata.map(|info| info.fps).filter(|fps| *fps > 0.0);
            rows.push(("Frame rate", fps.map_or_else(|| "…".into(), |fps| format!("{} fps", fixed(fps)))));
            let sound = match metadata {
                Some(info) if info.has_audio && tui.app.is_remote() => "off in a remote session".to_owned(),
                Some(info) if info.has_audio && self.muted.get() => "muted".to_owned(),
                Some(info) if info.has_audio => format!("{}%", (self.volume.get() * 100.0).round()),
                _ => "none".to_owned(),
            };
            rows.push(("Sound", sound));
            let tier = transport.tier();
            rows.push((
                "Quality",
                if tier > 0 { format!("reduced to keep up (tier {tier})") } else { "full size".into() },
            ));
        }
        let bytes = item.path.as_ref().and_then(|path| std::fs::metadata(path).ok()).map_or(0, |info| info.len());
        if bytes > 0 {
            let size = if bytes >= 1_000_000 {
                format!("{:.1} MB", bytes as f64 / 1e6)
            } else {
                format!("{} KB", (bytes as f64 / 1e3).ceil())
            };
            rows.push(("Size", size));
        }
        let protocol = match super::Media::protocol(tui) {
            opentui::native::ImageProtocol::Kitty => {
                let state = match tui.app.kitty_image_transport_status().file_state {
                    KittyFileState::Ready => "file",
                    KittyFileState::Probing => "probing",
                    _ => "raw",
                };
                format!("kitty · {state}")
            }
            opentui::native::ImageProtocol::Sixel => "sixel".to_owned(),
            _ => "blocks".to_owned(),
        };
        rows.push(("Protocol", protocol));
        let zoom = match self.zoom_layout().filter(|_| self.zoomed()) {
            Some(layout) => {
                let crop = layout.crop;
                format!("{} · {}×{} at {},{}", self.percent(tui, &layout), crop.width, crop.height, crop.left, crop.top)
            }
            None => "fit".to_owned(),
        };
        rows.push(("Zoom", zoom));
        if let Some(path) = media_path(item) {
            rows.push(("Path", truncate_middle(&path, 40)));
        }
        rows
    }

    fn show_keys(&self, tui: &Tui, open: bool) {
        if let Some((overlay, _, _)) = self.keys.borrow_mut().take() {
            overlay.detach();
        }
        if !open {
            return;
        }
        let theme = tui.page();
        let (width, height) = tui.app.size();
        let list = View::new(&tui.app).row().flex_wrap(Wrap::Wrap).column_gap(4).shrink(0.0);
        for (title, keys) in KEYS {
            let group = View::new(&tui.app).column().padding_edge(Edge::Bottom, 1);
            group.add(&Text::new(&tui.app, *title).fg(theme.text.base).bold().wrap(WrapMode::None).selectable(false));
            for (key, description) in *keys {
                let spans = vec![
                    Span::styled(format!("{key:<7}"), Style::new().fg(theme.text.base)),
                    Span::styled(*description, Style::new().fg(theme.text.muted)),
                ];
                group.add(&Text::new(&tui.app, spans).wrap(WrapMode::None).selectable(false));
            }
            list.add(&group);
        }
        let panel = View::new(&tui.app)
            .max_width(width.saturating_sub(2))
            .max_height(height.saturating_sub(2))
            .overflow(Overflow::Hidden)
            .border(BorderStyle::Rounded)
            .border_color(theme.border.base)
            .title(" Keys ")
            .title_color(theme.text.base)
            .bg(theme.background.raised.base)
            .padding_edge(Edge::Left, 2)
            .padding_edge(Edge::Right, 2)
            .padding_edge(Edge::Top, u16::from(self.roomy(tui)))
            .child(&list);
        let weak = self.this.clone();
        panel.on_mouse(move |_, event| {
            let rows = match event.kind {
                MouseEventKind::ScrollUp => -1,
                MouseEventKind::ScrollDown => 1,
                _ => return,
            };
            if let (Some(viewer), Some(tui)) = (weak.upgrade(), weak.upgrade().and_then(|viewer| viewer.tui.upgrade()))
            {
                viewer.scroll_keys(&tui, rows);
            }
        });
        let weak = self.this.clone();
        list.on_resize(move |_, rect| {
            let Some(viewer) = weak.upgrade() else { return };
            let list = match viewer.keys.borrow_mut().as_mut() {
                Some((_, list, height)) => {
                    *height = rect.height as usize;
                    list.clone()
                }
                None => return,
            };
            list.margin_edge(Edge::Top, -(viewer.key_offset() as i32));
        });
        let overlay = View::new(&tui.app)
            .absolute()
            .position(Edge::Left, 0)
            .position(Edge::Top, 0)
            .width(Length::percent(100.0))
            .height(Length::percent(100.0))
            .z_index(10)
            .align_items(Align::Center)
            .justify(Justify::Center)
            .child(&panel);
        self.root.add(&overlay);
        *self.keys.borrow_mut() = Some((overlay, list, 0));
    }

    /// The rows of the keys list a short terminal cuts off: the panel fits the terminal less a row above and below, and
    /// has a border and, when roomy, a padding row.
    fn key_overflow(&self) -> usize {
        let Some(tui) = self.tui.upgrade() else { return 0 };
        let height = self.keys.borrow().as_ref().map_or(0, |(_, _, height)| *height);
        let room = usize::from(tui.app.size().1).saturating_sub(4 + usize::from(self.roomy(&tui)));
        height.saturating_sub(room)
    }

    fn key_offset(&self) -> usize {
        self.key_scroll.get().min(self.key_overflow())
    }

    fn scroll_keys(&self, _tui: &Tui, rows: isize) {
        let next = (self.key_offset() as isize + rows).clamp(0, self.key_overflow() as isize) as usize;
        self.key_scroll.set(next);
        if let Some((_, list, _)) = &*self.keys.borrow() {
            list.margin_edge(Edge::Top, -(next as i32));
        }
    }

    /// The filmstrip: cards share the width evenly, within bounds, and the window keeps the current item near its
    /// middle. It shows with more than one item on a terminal at least 24 rows tall.
    fn build_filmstrip(&self, tui: &Tui) {
        let (width, height) = tui.app.size();
        let items = self.items.borrow();
        let count = items.len();
        let shown = count > 1 && height >= 24;
        self.filmstrip.visible(shown);
        self.filmstrip.clear();
        let mut kept = std::mem::take(&mut *self.cards.borrow_mut());
        if !shown {
            return;
        }
        let room = (i32::from(width) - 4 + i32::from(CARD_GAP)).max(0) as usize;
        let card = (room / count).saturating_sub(usize::from(CARD_GAP)).clamp(12, 18);
        let fit = (room / (card + usize::from(CARD_GAP))).clamp(1, count);
        let first = self.index.get().saturating_sub(fit / 2).min(count - fit);
        let width = card as u16;
        for (index, item) in items.iter().enumerate().skip(first).take(fit) {
            let (duration, source) = (tui.media.duration(item), media_source(item));
            let reused =
                kept.iter().position(|card| card.source == source && card.width == width && card.duration == duration);
            let card = match reused {
                Some(at) => kept.swap_remove(at),
                None => Card::new(tui, self, item, source, width),
            };
            card.index.set(index);
            card.paint(tui, index == self.index.get());
            self.filmstrip.add(&card.root);
            self.cards.borrow_mut().push(card);
        }
    }

    /// The source shown in the stage, once both have a size.
    fn geometry(&self) -> Option<Geometry> {
        let tui = self.tui.upgrade()?;
        let source = self.transport.borrow().info().map(|info| (info.width, info.height)).or(self.image_size.get())?;
        let rect = self.stage.element().rect();
        let usable = source.0 > 0 && source.1 > 0 && rect.width >= 1.0 && rect.height >= 1.0;
        usable.then(|| Geometry {
            source: zoom::Size { width: f64::from(source.0), height: f64::from(source.1) },
            stage: zoom::Size { width: f64::from(rect.width), height: f64::from(rect.height) },
            cell_aspect: super::Media::cell_aspect(&tui),
        })
    }

    fn zoom_layout(&self) -> Option<Layout> {
        let geometry = self.geometry()?;
        Some(zoom::layout_view(geometry, self.view.get().unwrap_or_else(|| zoom::initial_view(geometry.source))))
    }

    fn zoomed(&self) -> bool {
        self.zoom_layout().is_some_and(|layout| layout.view.zoom > 1.0)
    }

    /// The zoom as terminal pixels per source pixel.
    fn percent(&self, tui: &Tui, layout: &Layout) -> String {
        format!("{}%", (layout.scale * super::Media::cell_pixels(tui) * 100.0 + 0.5).floor())
    }

    /// Shows the source pixels the view crops, or the whole source before the stage has a size.
    fn apply_crop(&self) {
        let crop = self.zoom_layout().map(|layout| opentui::native::Crop {
            left: layout.crop.left as u32,
            top: layout.crop.top as u32,
            width: layout.crop.width as u32,
            height: layout.crop.height as u32,
        });
        if let Some(image) = &*self.image.borrow() {
            image.crop(crop);
        }
        if let Some(video) = &*self.video.borrow() {
            video.crop(crop);
        }
    }

    fn set_view(&self, view: Option<zoom::View>) {
        self.view.set(view);
        self.apply_crop();
        self.refresh_info();
    }

    /// Moves to the view `next` gives, and says the zoom it lands on, or `label`.
    fn zoom(&self, next: impl FnOnce(Geometry, zoom::View) -> zoom::View, label: Option<&str>) {
        let (Some(geometry), Some(layout), Some(tui)) = (self.geometry(), self.zoom_layout(), self.tui.upgrade())
        else {
            return;
        };
        self.set_view(Some(next(geometry, layout.view)));
        let message = match (label, self.zoom_layout().filter(|_| self.zoomed())) {
            (Some(label), _) => label.to_owned(),
            (None, Some(layout)) => format!("Zoom {}", self.percent(&tui, &layout)),
            (None, None) => "Fit".to_owned(),
        };
        self.flash(message);
    }

    /// `f`: the next of fill and actual size past the current zoom, then the fit again.
    fn cycle_fit(&self, tui: &Tui) {
        let (Some(geometry), Some(layout)) = (self.geometry(), self.zoom_layout()) else { return };
        let fill = zoom::fill_zoom(geometry);
        let actual = zoom::actual_zoom(geometry, super::Media::cell_pixels(tui));
        let mut targets = [fill, actual];
        targets.sort_by(f64::total_cmp);
        let target = targets.into_iter().find(|target| *target > layout.view.zoom + 1e-3).unwrap_or(1.0);
        let label = if target == 1.0 {
            "Fit"
        } else if target == fill {
            "Fill"
        } else {
            "Actual size"
        };
        self.zoom(|_, view| zoom::View { zoom: target, ..view }, Some(label));
    }

    fn mouse(&self, cx: &mut Cx<'_>, event: &MouseEvent) {
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let view = self.zoom_layout().filter(|_| self.zoomed()).map(|layout| layout.view);
                self.drag.set(Some((event.x, event.y, view, false)));
            }
            MouseEventKind::Drag(_) => {
                let Some((x, y, view, moved)) = self.drag.get() else { return };
                self.drag.set(Some((x, y, view, moved || event.x != x || event.y != y)));
                if let (Some(view), Some(geometry)) = (view, self.geometry()) {
                    let (dx, dy) = (f64::from(event.x) - f64::from(x), f64::from(event.y) - f64::from(y));
                    self.set_view(Some(zoom::pan_by(geometry, view, dx, dy)));
                }
            }
            MouseEventKind::Up(button) => {
                let pressed = self.drag.take();
                if button == MouseButton::Left && pressed.is_some_and(|(.., moved)| !moved) && self.playable() {
                    self.toggle();
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                if self.geometry().is_none() {
                    return;
                }
                cx.stop_propagation();
                let rect = self.stage.element().rect();
                let point =
                    zoom::Point { x: f64::from(event.x) - rect.screen_x, y: f64::from(event.y) - rect.screen_y };
                let factor = if event.kind == MouseEventKind::ScrollUp { 1.25 } else { 0.8 };
                self.zoom(|geometry, view| zoom::zoom_at(geometry, view, factor, Some(point)), None);
            }
            _ => {}
        }
    }

    fn fail(&self, lines: Vec<String>) {
        if let Some(video) = self.video.borrow_mut().take() {
            video.close();
        }
        *self.error.borrow_mut() = Some(lines);
        if let Some(tui) = self.tui.upgrade() {
            self.show_error(&tui);
        }
    }

    fn show_error(&self, tui: &Tui) {
        let theme = tui.page();
        let app = &tui.app;
        self.stage.clear();
        let lines = self.error.borrow().clone().unwrap_or_default();
        let panel = View::new(app)
            .max_width(64)
            .border(BorderStyle::Rounded)
            .border_color(theme.border.base)
            .padding_edge(Edge::Left, 2)
            .padding_edge(Edge::Right, 2)
            .padding_edge(Edge::Top, 1)
            .padding_edge(Edge::Bottom, 1)
            .column()
            .gap(1);
        let mut texts = self.texts.borrow_mut();
        for (index, line) in lines.into_iter().enumerate() {
            let error = index == 0;
            let text = Text::new(app, line)
                .fg(if error { theme.text.feedback.error.base } else { theme.text.muted })
                .wrap(WrapMode::Word);
            panel.add(&text);
            texts.push((text, error));
        }
        self.stage.add(
            &View::new(app)
                .width(Length::percent(100.0))
                .height(Length::percent(100.0))
                .align_items(Align::Center)
                .justify(Justify::Center)
                .padding(1)
                .child(&panel),
        );
    }
}

/// A filmstrip card: an image's thumbnail, or for a video a play mark and its duration once a player has read it,
/// with the name under it. The current item has a heavy border in the accent. A rebuild of the filmstrip keeps the
/// cards it still shows.
struct Card {
    root: View,
    frame: View,
    name: Text,
    /// Where its item is in the gallery, which moves as older items come in.
    index: Cell<usize>,
    /// The file it shows.
    source: std::sync::Arc<str>,
    width: u16,
    current: Cell<bool>,
    image: Option<ImageView>,
    /// The video's duration it shows; a card built before the viewer knew it is built again.
    duration: Option<Duration>,
}

impl Card {
    fn new(tui: &Tui, viewer: &Viewer, item: &MediaItem, source: std::sync::Arc<str>, width: u16) -> Rc<Self> {
        let theme = tui.page();
        let frame = View::new(&tui.app).height(CARD_HEIGHT).align_items(Align::Center).justify(Justify::Center);
        let image = (item.kind == MediaKind::Image).then(|| {
            let image = ImageView::new(&tui.app)
                .fit(ImageFit::Cover)
                .width(Length::percent(100.0))
                .height(Length::percent(100.0));
            frame.add(&image);
            image
        });
        if image.is_none() {
            let fg = if is_playable_video(item) { theme.text.base } else { theme.text.muted };
            frame.add(&Text::new(&tui.app, "▶").fg(fg).selectable(false));
            if let Some(duration) = tui.media.duration(item) {
                let text = format_duration(duration.as_secs_f64());
                frame.add(&Text::new(&tui.app, text).fg(theme.text.muted).selectable(false));
            }
        }
        let name = Text::new(&tui.app, truncate_middle(&media_name(item), usize::from(width)))
            .wrap(WrapMode::None)
            .selectable(false)
            .align_self(Align::Center);
        let root = View::new(&tui.app).width(width).shrink(0.0).column().child(&frame).child(&name);
        let duration = tui.media.duration(item);
        let index = Cell::new(0);
        let card =
            Rc::new(Self { root, frame, name, index, source, width, current: Cell::new(false), image, duration });
        card.paint(tui, false);
        let (viewer, weak) = (viewer.this.clone(), Rc::downgrade(&card));
        on_click(tui, &card.frame, move |tui| {
            if let (Some(viewer), Some(card)) = (viewer.upgrade(), weak.upgrade()) {
                viewer.go(tui, card.index.get() as isize - viewer.index.get() as isize);
            }
        });
        // Weak: the frame owns its handler, so a handle to the frame would keep the card and its picture alive.
        let weak = Rc::downgrade(&card);
        let (hovered, base) = (theme.text.formfield.hovered, theme.border.base);
        card.frame.on_hover(move |_, over| {
            if let Some(card) = weak.upgrade().filter(|card| !card.current.get()) {
                card.frame.border_color(if over { hovered } else { base });
            }
        });
        if card.image.is_some() {
            let target = super::picture_pixels(tui, (width.saturating_sub(2), CARD_HEIGHT - 2));
            let (weak, owner) = (Rc::downgrade(&card), tui.weak());
            tui.app.spawn(files::picture(item.clone(), super::sources(tui), Some(target)), move |_, result| {
                let (Some(card), Some(tui), Ok(pixels)) = (weak.upgrade(), owner.upgrade(), result) else { return };
                if let (Some(view), Some(image)) = (&card.image, super::image(&tui, &pixels)) {
                    view.image(Some(image));
                }
            });
        }
        card
    }

    /// Draws the card as the current item's, or not.
    fn paint(&self, tui: &Tui, current: bool) {
        self.current.set(current);
        let theme = tui.page();
        let border = if current { theme.text.formfield.selected } else { theme.border.base };
        self.frame.border(if current { BorderStyle::Heavy } else { BorderStyle::Rounded }).border_color(border);
        self.name.fg(if current { theme.text.base } else { theme.text.muted });
    }
}
/// `+value.toFixed(2)`: two decimals without trailing zeros.
fn fixed(value: f64) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// What the viewer cannot show at all.
fn unsupported(item: &MediaItem) -> Option<Vec<String>> {
    match item.kind {
        MediaKind::Other => Some(vec!["No preview for this file".into(), item.mime.clone()]),
        MediaKind::Video if !is_playable_video(item) => {
            let mime = if item.mime.is_empty() { "this video" } else { item.mime.as_str() };
            Some(vec![format!("Can't play {mime}"), PLAYABLE_HINT.into()])
        }
        _ => None,
    }
}

/// A theme that follows the terminal's background leaves it transparent, which would show the screen underneath.
fn opaque(color: Color) -> Color {
    if color.a == 255 { color } else { Color::rgb(color.r, color.g, color.b) }
}
