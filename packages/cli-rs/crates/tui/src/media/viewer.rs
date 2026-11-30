//! The fullscreen media viewer (`packages/tui/src/component/media/viewer.tsx`), open while `Media::viewer` holds one.

use opencode_ui::dialog::MODAL_MODE;
use opentui::native::ImageFit;
use opentui::widget::{ImageView, VideoEvent, VideoView};

use super::files;
use super::model::{MediaItem, MediaKind, is_playable_video, media_name, media_path};
use super::tile::on_click;
use crate::prelude::*;

/// The viewer draws above the PiP (2000) and below toasts (2600) and dialogs (3000).
pub const Z_INDEX: i32 = 2500;
const PLAYABLE_HINT: &str = "The viewer plays MP4, MOV and M4V files with H.264 video and AAC audio.";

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

pub struct Viewer {
    tui: Weak<Tui>,
    this: Weak<Viewer>,
    root: View,
    items: Vec<MediaItem>,
    index: Cell<usize>,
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
    super::invalidate(tui);
}

/// Closes the viewer, giving focus back to what had it.
pub fn close(tui: &Tui) {
    let Some(viewer) = tui.media.viewer.borrow_mut().take() else { return };
    viewer.layers.borrow_mut().clear();
    if let Some(handler) = viewer.resize.take() {
        tui.app.remove_handler(handler);
    }
    if let Some(video) = viewer.video.borrow_mut().take() {
        video.close();
    }
    viewer.root.detach();
    let focused = viewer.focused.borrow_mut().take();
    if let Some(widget) = focused.filter(|_| !tui.dialogs.is_open() && tui.app.focused().is_none()) {
        tui.app.focus(&widget);
    }
    super::invalidate(tui);
    tui.app.request_redraw();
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
            .child(&stage);
        Rc::new_cyclic(|this| Self {
            tui: tui.weak(),
            this: this.clone(),
            root,
            items,
            index: Cell::new(index),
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
        opencode_ui::root::add(&tui.app, &self.root);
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
        let mut layers = self.layers.borrow_mut();
        layers.push(tui.keymap.push_mode(MODAL_MODE, Condition::Always));
        let open = Condition::when(bind!(tui, |tui| !tui.dialogs.is_open()));
        if let Ok(layer) = tui.keymap.layer(KeymapLayer::new(self.commands(tui)).mode(MODAL_MODE).enabled(open)) {
            layers.push(layer);
        }
        drop(layers);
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
        vec![
            command("escape,q,ctrl+c", "Close keys, details or viewer", |_, tui| close(tui)),
            command("[,pageup", "Previous item", |viewer, tui| viewer.go(tui, -1)),
            command("],pagedown", "Next item", |viewer, tui| viewer.go(tui, 1)),
            command("left", "Previous image, pan or seek back", |viewer, tui| viewer.arrow(tui, -1)),
            command("right", "Next image, pan or seek forward", |viewer, tui| viewer.arrow(tui, 1)),
            command("space", "Play or pause", |viewer, _| viewer.toggle()),
            command("c", "Copy path", |viewer, tui| viewer.copy(tui)),
        ]
    }

    pub fn current(&self) -> &MediaItem {
        &self.items[self.index.get()]
    }

    fn roomy(&self, tui: &Tui) -> bool {
        tui.app.size().1 >= 22
    }

    fn layout(&self) {
        let Some(tui) = self.tui.upgrade() else { return };
        let margin = u16::from(self.roomy(&tui));
        self.header.margin_edge(Edge::Top, margin);
        self.stage.margin_edge(Edge::Top, margin);
        tui.app.request_redraw();
    }

    fn paint_name(&self) {
        let Some(tui) = self.tui.upgrade() else { return };
        let underline = self.name_hovered.get() && media_path(self.current()).is_some();
        self.name.fg(tui.page().text.base).attributes(if underline { Attributes::UNDERLINE } else { Attributes::NONE });
    }

    fn go(self: &Rc<Self>, tui: &Rc<Tui>, step: isize) {
        let len = self.items.len() as isize;
        let target = (self.index.get() as isize + step).rem_euclid(len) as usize;
        if target == self.index.get() {
            return;
        }
        self.start.set(Playback { time: None, playing: None, ..self.start.get() });
        self.index.set(target);
        self.load(tui);
    }

    fn arrow(self: &Rc<Self>, tui: &Rc<Tui>, dx: isize) {
        if self.current().kind == MediaKind::Image {
            return self.go(tui, dx);
        }
        self.seek_by(dx as f64 * 5.0);
    }

    fn seek_by(&self, seconds: f64) {
        let video = self.video.borrow();
        let Some(video) = video.as_ref().filter(|_| self.error.borrow().is_none()) else { return };
        let now = video.state().map_or(0.0, |state| state.current_time.as_secs_f64());
        let duration = video.info().map_or(0.0, |info| info.duration.as_secs_f64());
        video.seek(Duration::from_secs_f64((now + seconds).clamp(0.0, duration)));
    }

    /// Pauses a playing video, or plays it, from the start once it has reached the end.
    fn toggle(&self) {
        let video = self.video.borrow();
        let Some(video) = video.as_ref() else { return };
        if video.is_playing() {
            return video.pause();
        }
        let ended = video.state().is_some_and(|state| state.ended);
        let at_end = video.state().zip(video.info()).is_some_and(|(state, info)| state.current_time >= info.duration);
        if ended || at_end {
            video.seek(Duration::ZERO);
        }
        video.play();
    }

    fn copy(&self, tui: &Tui) {
        match media_path(self.current()) {
            Some(path) => drop(crate::dialogs::working_directory::copy_path(tui, &path)),
            None => tui.toasts.show(ToastOptions::new(Variant::Info, "No file to copy")),
        }
    }

    /// The name opens a menu to copy the file's path, and to open its folder when the file is on this machine.
    fn open_menu(&self, tui: &Tui) {
        let item = self.current();
        let Some(path) = media_path(item) else { return };
        let local = item.path.is_some() || tui.startup.args.local;
        let folder = local.then(|| std::path::Path::new(&path).parent().map(|dir| dir.to_string_lossy().into_owned()));
        crate::dialogs::working_directory::path_menu(tui, &media_name(item), &path, folder.flatten().as_deref(), false);
    }

    /// Shows the current item: the header, then its image, video or failure.
    fn load(self: &Rc<Self>, tui: &Rc<Tui>) {
        let item = self.current().clone();
        self.name.set_text(media_name(&item));
        self.paint_name();
        self.count.set_text(format!("{} of {}", self.index.get() + 1, self.items.len()));
        if let Some(video) = self.video.borrow_mut().take() {
            video.close();
        }
        self.stage.clear();
        self.texts.borrow_mut().clear();
        *self.error.borrow_mut() = unsupported(&item);
        if self.error.borrow().is_some() {
            return self.show_error(tui);
        }
        let sources = files::Sources {
            files: tui.media.files.clone(),
            local_server: tui.startup.args.local,
            client: tui.data.client().clone(),
        };
        let (weak, index) = (self.this.clone(), self.index.get());
        if item.kind == MediaKind::Image {
            tui.app.spawn(files::image_bytes(item, sources), move |_, result| {
                let Some(viewer) = weak.upgrade().filter(|viewer| viewer.index.get() == index) else { return };
                let Some(tui) = viewer.tui.upgrade() else { return };
                let image = ImageView::new(&tui.app)
                    .fit(ImageFit::Contain)
                    .width(Length::percent(100.0))
                    .height(Length::percent(100.0));
                match result.ok().and_then(|bytes| image.load(&bytes).ok()) {
                    Some(image) => drop(viewer.stage.add(&image)),
                    None => viewer.fail(vec!["Couldn't load this image".into()]),
                }
            });
            return;
        }
        tui.app.spawn(files::video_file(item, sources), move |_, result| {
            let Some(viewer) = weak.upgrade().filter(|viewer| viewer.index.get() == index) else { return };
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
        tui.media.note_duration(self.current(), info.duration);
        self.stage.add(&video);
        let start = self.start.get();
        if let Some(time) = start.time.filter(|time| *time > 0.0) {
            video.seek(Duration::from_secs_f64(time.min(info.duration.as_secs_f64())));
        }
        if start.playing != Some(false) {
            video.play();
        }
        *self.video.borrow_mut() = Some(video);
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
