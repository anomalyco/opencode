//! The floating mini player (`packages/tui/src/component/media/pip.tsx`), open while `Media::pip` holds one. It never
//! takes keyboard focus; its commands are in the palette and on `media.pip.*` keybinds.

use opentui::native::ImageFit;
use opentui::widget::{VideoEvent, VideoView};

use super::files;
use super::model::{MediaItem, media_name};
use super::seek::{Control, Controls, Transport};
use super::tile::on_click;
use super::viewer::{self, Playback};
use crate::prelude::*;

/// The PiP draws below the viewer (2500), and both below dialogs (3000).
pub const Z_INDEX: i32 = 2000;

/// The transport row, with the mute and loop toggles.
type Toggles = (Rc<Controls>, Rc<Control>, Rc<Control>);

pub struct Pip {
    tui: Weak<Tui>,
    root: View,
    item: MediaItem,
    playback: Playback,
    transport: Transport,
    video: RefCell<Option<VideoView>>,
    /// Paused under the viewer, or before it opened: plays once it can.
    resume: Cell<bool>,
    muted: Cell<bool>,
    looping: Cell<bool>,
    moved: Cell<Option<(i32, i32)>>,
    drag: Cell<Option<(u16, u16, i32, i32)>>,
    stage: View,
    toggles: RefCell<Option<Toggles>>,
    /// The title's expand and close controls.
    buttons: RefCell<Vec<Text>>,
    layers: RefCell<Vec<Disposer>>,
    resize: Cell<Option<opentui::app::HandlerId>>,
}

/// The PiP's place: until dragged, at the right above the prompt; always inside the screen.
pub fn place(screen: (u16, u16), size: (u16, u16), moved: Option<(i32, i32)>) -> (u16, u16) {
    let (width, height) = (i32::from(screen.0), i32::from(screen.1));
    let (pip, video) = (i32::from(size.0), i32::from(size.1));
    let (left, top) = moved.unwrap_or((width - pip - 2, height - video - 10));
    let left = left.min(width - pip).max(0);
    let top = top.min(height - video - 2).max(0);
    (left as u16, top as u16)
}

/// The PiP's width and video rows for a screen and a video's aspect: a third of the width within 24 to 48 cells.
pub fn size(screen: (u16, u16), aspect: f64, cell_aspect: f64) -> (u16, u16) {
    let width = screen.0.min(24).max(((f64::from(screen.0) / 3.0).round() as u16).min(48));
    let rows = (f64::from(width) / (aspect * cell_aspect)).round().min(f64::from(screen.1 / 2)).max(2.0);
    (width, rows as u16)
}

/// Opens `item` in the PiP, paused until ready, then playing as `playback` says.
pub fn open(tui: &Rc<Tui>, item: MediaItem, playback: Playback) {
    close(tui);
    let pip = Pip::new(tui, item, playback);
    *tui.media.pip.borrow_mut() = Some(pip.clone());
    pip.show(tui);
}

pub fn close(tui: &Tui) {
    let Some(pip) = tui.media.pip.borrow_mut().take() else { return };
    pip.layers.borrow_mut().clear();
    if let Some(handler) = pip.resize.take() {
        tui.app.remove_handler(handler);
    }
    if let Some(video) = pip.video.borrow_mut().take() {
        video.close();
    }
    pip.root.detach();
    tui.app.request_redraw();
}

/// `expand`: the PiP's video in the viewer, where it left off.
pub fn expand(tui: &Rc<Tui>) {
    let Some(pip) = tui.media.pip.borrow().clone() else { return };
    let playing = pip.transport.player().is_some_and(|video| video.is_playing()) || pip.resume.get();
    let playback = Playback {
        time: Some(pip.transport.position()),
        playing: Some(playing),
        muted: pip.muted.get(),
        volume: pip.playback.volume,
        looping: pip.looping.get(),
    };
    let item = pip.item.clone();
    close(tui);
    viewer::open(tui, vec![item], 0, playback);
}

/// Pauses under the viewer, and plays again once it closes, if it played.
pub fn covered(tui: &Tui, covered: bool) {
    let Some(pip) = tui.media.pip.borrow().clone() else { return };
    let Some(video) = pip.transport.player() else { return };
    if covered && video.is_playing() {
        pip.resume.set(true);
        video.pause();
    } else if !covered && pip.resume.replace(false) {
        video.play();
    }
}

impl Pip {
    fn new(tui: &Rc<Tui>, item: MediaItem, playback: Playback) -> Rc<Self> {
        let theme = tui.page();
        let stage = View::new(&tui.app);
        let root = View::new(&tui.app).absolute().z_index(Z_INDEX).column().bg(theme.background.raised.base);
        Rc::new(Self {
            tui: tui.weak(),
            root,
            item,
            playback,
            transport: Transport::new(&tui.app),
            video: RefCell::default(),
            resume: Cell::new(playback.playing != Some(false)),
            muted: Cell::new(playback.muted),
            looping: Cell::new(playback.looping),
            moved: Cell::new(None),
            drag: Cell::new(None),
            stage,
            toggles: RefCell::default(),
            buttons: RefCell::default(),
            layers: RefCell::default(),
            resize: Cell::new(None),
        })
    }

    fn show(self: &Rc<Self>, tui: &Rc<Tui>) {
        let theme = tui.page();
        let app = &tui.app;
        let grip = Text::new(app, "⠿").fg(theme.text.muted).shrink(0.0).selectable(false);
        let name = Text::new(app, media_name(&self.item))
            .fg(theme.text.base)
            .wrap(WrapMode::None)
            .truncate(true)
            .grow(1.0)
            .basis(Length::Auto)
            .shrink(1.0)
            .selectable(false);
        let expand_button = Control::new(tui, "⤢", false, expand);
        let close_button = Control::new(tui, "✕", false, |tui| close(tui));
        *self.buttons.borrow_mut() = vec![expand_button.text.clone(), close_button.text.clone()];
        let title = View::new(app)
            .height(1)
            .row()
            .padding_edge(Edge::Left, 1)
            .padding_edge(Edge::Right, 1)
            .gap(1)
            .bg(theme.background.raised.high)
            .child(&grip)
            .child(&name)
            .child(&expand_button.text)
            .child(&close_button.text);
        let weak = Rc::downgrade(self);
        title.on_mouse(move |cx, event| {
            let Some(pip) = weak.upgrade() else { return };
            match event.kind {
                // A control's press is its click: dragging the control along would release over it and click it.
                MouseEventKind::Down(MouseButton::Left) if !pip.on_control(event.x, event.y) => {
                    cx.stop_propagation();
                    let rect = pip.root.element().rect();
                    pip.drag.set(Some((event.x, event.y, rect.screen_x as i32, rect.screen_y as i32)));
                }
                MouseEventKind::Drag(MouseButton::Left) => {
                    let Some((x, y, left, top)) = pip.drag.get() else { return };
                    cx.stop_propagation();
                    let moved = (left + i32::from(event.x) - i32::from(x), top + i32::from(event.y) - i32::from(y));
                    pip.moved.set(Some(moved));
                    pip.layout();
                }
                MouseEventKind::Up(_) => pip.drag.set(None),
                _ => {}
            }
        });
        let transport = self.transport.clone();
        on_click(tui, &self.stage, move |_| transport.toggle());
        let controls = Controls::new(tui, &self.transport, 1);
        let row =
            View::new(app).height(1).padding_edge(Edge::Left, 1).padding_edge(Edge::Right, 1).child(&controls.root);
        let weak = Rc::downgrade(self);
        let mute = Control::new(tui, "♪", false, move |_| {
            if let Some(pip) = weak.upgrade() {
                pip.muted.set(!pip.muted.get());
                if let Some(video) = &*pip.video.borrow() {
                    video.muted(pip.muted.get());
                }
                pip.paint_toggles();
            }
        });
        let weak = Rc::downgrade(self);
        let repeat = Control::new(tui, "↻", false, move |_| {
            if let Some(pip) = weak.upgrade() {
                pip.looping.set(!pip.looping.get());
                if let Some(video) = &*pip.video.borrow() {
                    video.looping(pip.looping.get());
                }
                pip.paint_toggles();
            }
        });
        *self.toggles.borrow_mut() = Some((controls, mute, repeat));
        self.root.add(&title);
        self.root.add(&self.stage);
        self.root.add(&row);
        opencode_tui_ui::root::add(app, &self.root);
        let weak = Rc::downgrade(self);
        let handler = app.on_resize(move |_, _, _| {
            if let Some(pip) = weak.upgrade() {
                pip.layout();
            }
        });
        self.resize.set(Some(handler));
        self.commands(tui);
        self.layout();
        self.load(tui);
    }

    /// `media.pip.*`: in the palette, and on their keybinds; each closes an open dialog.
    fn commands(&self, tui: &Rc<Tui>) {
        let command = |id: &str, title: &str, run: fn(&Rc<Tui>)| {
            let weak = tui.weak();
            TuiCommand::new(id, move |_, _| {
                if let Some(tui) = weak.upgrade() {
                    run(&tui);
                }
            })
            .title(format!("Picture-in-picture: {title}"))
            .group("Media")
            .palette()
            .bind(Bind::Off)
        };
        let commands = vec![
            command("media.pip.toggle", "play or pause", |tui| {
                let pip = tui.media.pip.borrow().clone();
                if let Some(pip) = pip {
                    pip.transport.toggle();
                }
            }),
            command("media.pip.expand", "open in viewer", expand),
            command("media.pip.close", "close", |tui| close(tui)),
        ];
        let ids: Vec<String> = commands.iter().filter_map(|command| command.id.clone()).collect();
        let mut layers = self.layers.borrow_mut();
        for layer in [KeymapLayer::global(commands), KeymapLayer::default().bindings(ids)] {
            match tui.keymap.layer(layer) {
                Ok(disposer) => layers.push(disposer),
                Err(error) => log::error!("picture-in-picture keymap layer: {error}"),
            }
        }
    }

    /// Whether a cell is on the expand or close control.
    fn on_control(&self, x: u16, y: u16) -> bool {
        let (x, y) = (f64::from(x), f64::from(y));
        self.buttons.borrow().iter().any(|button| {
            let rect = button.element().rect();
            let across = x >= rect.screen_x && x < rect.screen_x + f64::from(rect.width);
            across && y >= rect.screen_y && y < rect.screen_y + f64::from(rect.height)
        })
    }

    fn paint_toggles(&self) {
        if let Some((_, mute, repeat)) = &*self.toggles.borrow() {
            mute.set("♪", !self.muted.get(), self.muted.get());
            repeat.set("↻", self.looping.get(), false);
        }
    }

    fn layout(&self) {
        let Some(tui) = self.tui() else { return };
        let screen = tui.app.size();
        let aspect = self
            .transport
            .info()
            .filter(|info| info.height > 0)
            .map_or(16.0 / 9.0, |info| f64::from(info.width) / f64::from(info.height));
        let (width, rows) = size(screen, aspect, super::Media::cell_aspect(&tui));
        let (left, top) = place(screen, (width, rows), self.moved.get());
        self.root.width(width).height(rows + 2).position(Edge::Left, left).position(Edge::Top, top);
        self.stage.height(rows);
        tui.app.request_redraw();
    }

    fn tui(&self) -> Option<Rc<Tui>> {
        self.tui.upgrade()
    }

    fn load(self: &Rc<Self>, tui: &Rc<Tui>) {
        let sources = files::Sources {
            files: tui.media.files.clone(),
            local_server: tui.startup.args.local,
            client: tui.data.client().clone(),
        };
        let weak = Rc::downgrade(self);
        tui.app.spawn(files::video_file(self.item.clone(), sources), move |_, result| {
            let Some(pip) = weak.upgrade() else { return };
            let Some(tui) = pip.tui() else { return };
            match result {
                Ok(path) => pip.play(&tui, &path),
                Err(_) => pip.fail(&tui),
            }
        });
    }

    fn play(self: &Rc<Self>, tui: &Rc<Tui>, path: &std::path::Path) {
        // Sound would play on the remote machine in a remote session.
        let audio = !tui.app.is_remote();
        let video = VideoView::new(&tui.app)
            .audio(audio)
            .muted(self.muted.get())
            .volume(self.playback.volume)
            .looping(self.looping.get())
            .fit(ImageFit::Contain)
            .width(Length::percent(100.0))
            .height(Length::percent(100.0));
        let weak = Rc::downgrade(self);
        video.on_event(move |_, event| {
            if let (VideoEvent::Error(_), Some(pip)) = (event, weak.upgrade())
                && let Some(tui) = pip.tui()
            {
                pip.fail(&tui);
            }
        });
        let Ok(info) = video.open(path) else { return self.fail(tui) };
        self.stage.add(&video);
        *self.video.borrow_mut() = Some(video.clone());
        // It opens paused, and plays once ready unless the viewer covers it.
        let start = Playback { playing: Some(false), ..self.playback };
        self.transport.attach(&video, path.to_path_buf(), info, start);
        if let Some((controls, mute, repeat)) = &*self.toggles.borrow() {
            if audio && info.has_audio {
                controls.add(mute);
            }
            controls.add(repeat);
        }
        self.paint_toggles();
        self.layout();
        if !tui.media.viewer_open() && self.resume.replace(false) {
            video.play();
        }
    }

    fn fail(&self, tui: &Tui) {
        if let Some(video) = self.video.borrow_mut().take() {
            video.close();
        }
        self.stage.clear();
        let text = Text::new(&tui.app, "Can't play this video").fg(tui.page().text.feedback.error.base);
        self.stage.add(
            &View::new(&tui.app)
                .width(Length::percent(100.0))
                .height(Length::percent(100.0))
                .align_items(Align::Center)
                .justify(Justify::Center)
                .child(&text),
        );
    }
}
