//! Media tiles (`packages/tui/src/component/media/tile.tsx`, `strip.tsx`): thumbnails of images and videos in a
//! row that opens the viewer.

use opentui::native::ImageFit;
use opentui::widget::{ImageView, VideoEvent, VideoView};

use super::files;
use super::model::{MediaItem, MediaKind, is_playable_video, media_name};
use crate::prelude::*;

/// A hovered video tile plays once the pointer rests this long, so sweeping across tiles opens no players.
const HOVER_REST: Duration = Duration::from_millis(300);

/// Called with the index of the opened item.
pub type OnOpen = Rc<dyn Fn(&Rc<Tui>, usize)>;

/// `MediaStrip`: a row of tiles holding as many items as fit in `width` cells. When some do not fit, a "+N more"
/// tile opens the first hidden one.
pub struct Strip {
    root: View,
    tui: Weak<Tui>,
    tiles: RefCell<Vec<Tile>>,
    rendered: RefCell<Option<(Vec<MediaItem>, u16, u16)>>,
    more: RefCell<Option<(View, Text)>>,
    on_open: Rc<RefCell<Option<OnOpen>>>,
}

impl Strip {
    pub fn new(tui: &Tui) -> Self {
        Self {
            root: View::new(&tui.app).row().shrink(0.0).gap(1),
            tui: tui.weak(),
            tiles: RefCell::default(),
            rendered: RefCell::default(),
            more: RefCell::default(),
            on_open: Rc::default(),
        }
    }

    pub fn root(&self) -> &View {
        &self.root
    }

    pub fn restyle(&self, theme: &Theme) {
        for tile in self.tiles.borrow().iter() {
            tile.restyle(theme);
        }
        if let Some((view, text)) = &*self.more.borrow() {
            view.bg(theme.background.raised.base);
            text.fg(theme.text.muted);
        }
    }

    /// Shows `items` in tiles `height` rows tall within `width` columns. Unchanged items keep their tiles.
    pub fn update(&self, items: &[MediaItem], width: u16, height: u16, on_open: OnOpen) {
        *self.on_open.borrow_mut() = Some(on_open);
        let next = (items.to_vec(), width, height);
        if self.rendered.borrow().as_ref() == Some(&next) {
            return;
        }
        let Some(tui) = self.tui.upgrade() else { return };
        let theme = tui.page();
        let count = fitting(items, width, height);
        let reserve = format!("+{} more", items.len()).chars().count() as u16 + 3;
        // A lone tile that does not fit shrinks to the space beside the "+N more" tile.
        let room = width.saturating_sub(if count < items.len() { reserve } else { 0 }).max(4);
        let mut tiles = self.tiles.borrow_mut();
        let mut kept: Vec<Tile> = Vec::new();
        for (index, item) in items.iter().take(count).enumerate() {
            let size = (room.min(tile_width(item, height)), height);
            let reuse = tiles.iter().position(|tile| tile.item() == *item);
            let tile = match reuse {
                Some(at) => tiles.remove(at),
                None => Tile::new(&tui, item.clone()),
            };
            tile.resize(size.0, size.1);
            tile.set_index(index, self.on_open.clone());
            kept.push(tile);
        }
        self.root.clear();
        for tile in &kept {
            self.root.add(tile.root());
        }
        *tiles = kept;
        let more = (count < items.len()).then(|| {
            let label = format!("+{} more", items.len() - count);
            let text = Text::new(&tui.app, label.clone()).fg(theme.text.muted).wrap(WrapMode::None).selectable(false);
            let view = View::new(&tui.app)
                .width(label.chars().count() as u16 + 2)
                .height(height)
                .align_items(Align::Center)
                .justify(Justify::Center)
                .bg(theme.background.raised.base)
                .child(&text);
            on_click(&tui, &view, {
                let on_open = self.on_open.clone();
                move |tui| {
                    let open = on_open.borrow().clone();
                    if let Some(open) = open {
                        open(tui, count);
                    }
                }
            });
            self.root.add(&view);
            (view, text)
        });
        *self.more.borrow_mut() = more;
        *self.rendered.borrow_mut() = Some(next);
    }
}

/// Square images and 16:9 videos, with cells twice as tall as wide.
fn tile_width(item: &MediaItem, height: u16) -> u16 {
    let ratio = if item.kind == MediaKind::Video { 32.0 / 9.0 } else { 2.0 };
    (f64::from(height) * ratio).round() as u16
}

/// How many tiles fit: each takes its width and a one-cell gap, and all but the last item leave room for the "+N
/// more" tile.
pub fn fitting(items: &[MediaItem], width: u16, height: u16) -> usize {
    let reserve = format!("+{} more", items.len()).chars().count() as i32 + 3;
    let mut used = -1;
    let end = items.iter().enumerate().position(|(index, item)| {
        used += i32::from(tile_width(item, height)) + 1;
        used + if index < items.len() - 1 { reserve } else { 0 } > i32::from(width)
    });
    end.map_or(items.len(), |end| end.max(1))
}

/// Calls `run` on a left press and release over `view`. A release that ends a text selection reaches copy-on-select
/// instead, and a drag clicks nothing (`createMediaClick`).
pub fn on_click(tui: &Tui, view: &impl Widget, run: impl Fn(&Rc<Tui>) + 'static) {
    let pressed = Cell::new(false);
    let weak = tui.weak();
    let target = view.downgrade();
    view.mouse_pointer(MousePointer::POINTER);
    view.on_mouse(move |cx, event| match event.kind {
        MouseEventKind::Down(MouseButton::Left) => pressed.set(true),
        MouseEventKind::Down(_) | MouseEventKind::Drag(_) => pressed.set(false),
        MouseEventKind::Up(button) => {
            let press = pressed.replace(false);
            if !press || button != MouseButton::Left || cx.app().selected_text().is_some_and(|text| !text.is_empty()) {
                return;
            }
            let Some(target) = target.upgrade() else { return };
            let rect = target.element().rect();
            let (x, y) = (f64::from(event.x), f64::from(event.y));
            let inside = x >= rect.screen_x
                && x < rect.screen_x + f64::from(rect.width)
                && y >= rect.screen_y
                && y < rect.screen_y + f64::from(rect.height);
            if !inside {
                return;
            }
            cx.stop_propagation();
            if let Some(tui) = weak.upgrade() {
                run(&tui);
            }
        }
        _ => {}
    });
}

/// `MediaTile`: an image's thumbnail, or a video's poster frame while the media state lets it keep a player. The
/// active video plays silently in a loop once the pointer rests on it; leaving pauses it on the poster. A video over
/// the limit shows only its name, keeping no decoder open.
pub struct Tile(Rc<TileInner>);

struct TileInner {
    key: u64,
    tui: Weak<Tui>,
    item: RefCell<MediaItem>,
    root: View,
    mode: Cell<Option<Mode>>,
    /// The image's bytes, or the video's file, once read; `Err` when no source could supply them.
    image: RefCell<Option<Result<Vec<u8>, String>>>,
    file: RefCell<Option<Result<std::path::PathBuf, String>>>,
    /// The file that failed to open, so a new file for a changed item gets its own try.
    broken: RefCell<Option<std::path::PathBuf>>,
    video: RefCell<Option<(VideoView, Text)>>,
    labels: RefCell<Vec<Text>>,
    index: Cell<usize>,
    on_open: RefCell<Rc<RefCell<Option<OnOpen>>>>,
    rest: Cell<Option<opentui::app::TimerId>>,
    refresh: RefCell<Option<Refresh>>,
}

/// Runs when the tile's poster state changes.
type Refresh = Rc<dyn Fn(&Tui)>;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Image,
    Video,
    /// The video's name, on screen without a player.
    Poster,
    Nothing,
    /// The kind and name, for a file that does not load.
    Label,
}

impl Drop for TileInner {
    fn drop(&mut self) {
        if let Some(tui) = self.tui.upgrade() {
            if let Some(rest) = self.rest.take() {
                tui.app.cancel_timer(rest);
            }
            super::untrack(&tui, self.key);
        }
    }
}

impl Tile {
    pub fn new(tui: &Tui, item: MediaItem) -> Self {
        let theme = tui.page();
        let root = View::new(&tui.app).shrink(0.0).bg(theme.background.raised.base);
        let inner = Rc::new(TileInner {
            key: tui.media.key(),
            tui: tui.weak(),
            item: RefCell::new(item),
            root,
            mode: Cell::new(None),
            image: RefCell::default(),
            file: RefCell::default(),
            broken: RefCell::default(),
            video: RefCell::default(),
            labels: RefCell::default(),
            index: Cell::new(0),
            on_open: RefCell::default(),
            rest: Cell::new(None),
            refresh: RefCell::default(),
        });
        let weak = Rc::downgrade(&inner);
        let owner = tui.weak();
        on_click(tui, &inner.root, {
            let weak = weak.clone();
            move |tui| {
                let Some(inner) = weak.upgrade() else { return };
                let open = inner.on_open.borrow().borrow().clone();
                if let Some(open) = open {
                    open(tui, inner.index.get());
                }
            }
        });
        inner.root.on_hover({
            let (weak, owner) = (weak.clone(), owner.clone());
            move |_, hovered| {
                let (Some(inner), Some(tui)) = (weak.upgrade(), owner.upgrade()) else { return };
                if !hovered {
                    inner.release(&tui);
                } else if inner.poster() && tui.media.active() != Some(inner.key) && inner.rest.get().is_none() {
                    inner.arm(&tui);
                }
            }
        });
        inner.root.on_mouse({
            let (weak, owner) = (weak.clone(), owner.clone());
            move |_, event| {
                if event.kind != MouseEventKind::Moved {
                    return;
                }
                let (Some(inner), Some(tui)) = (weak.upgrade(), owner.upgrade()) else { return };
                if inner.rest.get().is_some() {
                    inner.arm(&tui);
                }
            }
        });
        let refresh: Refresh = Rc::new(move |tui: &Tui| {
            if let Some(inner) = weak.upgrade() {
                inner.refresh(tui);
            }
        });
        if inner.poster() {
            super::track(tui, inner.key, &inner.root, Rc::downgrade(&refresh));
        }
        *inner.refresh.borrow_mut() = Some(refresh);
        inner.refresh(tui);
        Self(inner)
    }

    pub fn root(&self) -> &View {
        &self.0.root
    }

    pub fn item(&self) -> MediaItem {
        self.0.item.borrow().clone()
    }

    fn resize(&self, width: u16, height: u16) {
        self.0.root.width(width).height(height);
    }

    fn set_index(&self, index: usize, on_open: Rc<RefCell<Option<OnOpen>>>) {
        self.0.index.set(index);
        *self.0.on_open.borrow_mut() = on_open;
    }

    fn restyle(&self, theme: &Theme) {
        self.0.root.bg(theme.background.raised.base);
        for label in self.0.labels.borrow().iter() {
            label.fg(theme.text.muted);
        }
        if let Some((_, badge)) = &*self.0.video.borrow() {
            badge.fg(theme.text.base).bg(theme.background.raised.high);
        }
    }
}

impl TileInner {
    fn poster(&self) -> bool {
        is_playable_video(&self.item.borrow())
    }

    fn arm(&self, tui: &Tui) {
        if let Some(rest) = self.rest.take() {
            tui.app.cancel_timer(rest);
        }
        let key = self.key;
        let timer = tui.app.set_timeout(
            HOVER_REST,
            bind!(tui, |tui, _| {
                super::set_active(&tui, Some(key));
            }),
        );
        self.rest.set(Some(timer));
    }

    fn release(&self, tui: &Tui) {
        if let Some(rest) = self.rest.take() {
            tui.app.cancel_timer(rest);
        }
        if tui.media.active() == Some(self.key) {
            super::set_active(tui, None);
        }
    }

    fn mode(&self, tui: &Tui) -> Mode {
        let item = self.item.borrow();
        if item.kind == MediaKind::Image {
            return if matches!(*self.image.borrow(), Some(Err(_))) { Mode::Label } else { Mode::Image };
        }
        if !self.poster() {
            return Mode::Label;
        }
        let failed = match &*self.file.borrow() {
            Some(Err(_)) => true,
            Some(Ok(path)) => self.broken.borrow().as_ref() == Some(path),
            None => false,
        };
        if failed {
            return Mode::Label;
        }
        let media = &tui.media;
        if media.active() == Some(self.key) || media.poster_open(self.key) {
            Mode::Video
        } else if media.poster_shown(self.key) {
            Mode::Poster
        } else {
            Mode::Nothing
        }
    }

    fn refresh(self: &Rc<Self>, tui: &Tui) {
        let mode = self.mode(tui);
        if self.mode.replace(Some(mode)) == Some(mode) {
            if mode == Mode::Video {
                self.apply_playback(tui);
            }
            return;
        }
        self.root.clear();
        self.labels.borrow_mut().clear();
        self.video.borrow_mut().take();
        match mode {
            Mode::Image => self.show_image(tui),
            Mode::Video => self.show_video(tui),
            Mode::Poster => self.label(tui, format!("▶ {}", media_name(&self.item.borrow()))),
            Mode::Nothing => {}
            Mode::Label => {
                let item = self.item.borrow();
                let text = match &item.name {
                    Some(_) => format!("{} · {}", item.kind.label(), media_name(&item)),
                    None => item.kind.label().to_owned(),
                };
                drop(item);
                self.label(tui, text);
            }
        }
    }

    fn label(&self, tui: &Tui, label: String) {
        let text =
            Text::new(&tui.app, label).fg(tui.page().text.muted).wrap(WrapMode::None).truncate(true).selectable(false);
        let center = View::new(&tui.app)
            .width(Length::percent(100.0))
            .height(Length::percent(100.0))
            .align_items(Align::Center)
            .justify(Justify::Center)
            .child(&text);
        self.root.add(&center);
        self.labels.borrow_mut().push(text);
    }

    fn sources(tui: &Tui) -> files::Sources {
        files::Sources {
            files: tui.media.files.clone(),
            local_server: tui.startup.args.local,
            client: tui.data.client().clone(),
        }
    }

    fn show_image(self: &Rc<Self>, tui: &Tui) {
        let loaded = self.image.borrow().as_ref().map(|result| result.as_ref().ok().cloned());
        match loaded {
            Some(Some(bytes)) => {
                let image = ImageView::new(&tui.app)
                    .fit(ImageFit::Cover)
                    .width(Length::percent(100.0))
                    .height(Length::percent(100.0));
                if image.load(&bytes).is_ok() {
                    self.root.add(&image);
                } else {
                    *self.image.borrow_mut() = Some(Err("decode".into()));
                    self.mode.set(None);
                    self.refresh(tui);
                }
            }
            Some(None) => {}
            None => {
                let (weak, owner) = (Rc::downgrade(self), tui.weak());
                let item = self.item.borrow().clone();
                tui.app.spawn(files::image_bytes(item, Self::sources(tui)), move |_, result| {
                    let (Some(inner), Some(tui)) = (weak.upgrade(), owner.upgrade()) else { return };
                    *inner.image.borrow_mut() = Some(result);
                    inner.mode.set(None);
                    inner.refresh(&tui);
                });
            }
        }
    }

    fn show_video(self: &Rc<Self>, tui: &Tui) {
        let file = self.file.borrow().clone();
        let Some(file) = file else {
            let (weak, owner) = (Rc::downgrade(self), tui.weak());
            let item = self.item.borrow().clone();
            tui.app.spawn(files::video_file(item, Self::sources(tui)), move |_, result| {
                let (Some(inner), Some(tui)) = (weak.upgrade(), owner.upgrade()) else { return };
                *inner.file.borrow_mut() = Some(result);
                inner.mode.set(None);
                inner.refresh(&tui);
            });
            return;
        };
        let Ok(path) = file else { return };
        let theme = tui.page();
        let video = VideoView::new(&tui.app)
            .audio(false)
            .looping(true)
            .fit(ImageFit::Cover)
            .max_fps(super::Media::thumbnail_fps(tui))
            .width(Length::percent(100.0))
            .height(Length::percent(100.0));
        let (weak, owner) = (Rc::downgrade(self), tui.weak());
        video.on_event(move |_, event| {
            if let VideoEvent::Error(_) = event
                && let (Some(inner), Some(tui)) = (weak.upgrade(), owner.upgrade())
            {
                let path = inner.file.borrow().clone().and_then(Result::ok);
                *inner.broken.borrow_mut() = path;
                inner.mode.set(None);
                inner.refresh(&tui);
            }
        });
        let info = match video.open(&path) {
            Ok(info) => info,
            Err(_) => {
                *self.broken.borrow_mut() = Some(path);
                self.mode.set(None);
                self.refresh(tui);
                return;
            }
        };
        tui.media.note_duration(&self.item.borrow(), info.duration);
        let badge = Text::new(&tui.app, format!("▶ {}", format_duration(info.duration.as_secs_f64())))
            .fg(theme.text.base)
            .bg(theme.background.raised.high)
            .wrap(WrapMode::None)
            .selectable(false);
        let corner =
            View::new(&tui.app).absolute().position(Edge::Left, 0).position(Edge::Bottom, 0).z_index(1).child(&badge);
        self.root.add(&video);
        self.root.add(&corner);
        *self.video.borrow_mut() = Some((video, badge));
        self.apply_playback(tui);
    }

    /// The active tile plays; the others pause on the poster.
    fn apply_playback(&self, tui: &Tui) {
        let video = self.video.borrow();
        let Some((player, _)) = &*video else { return };
        if tui.media.active() == Some(self.key) {
            player.play();
            return;
        }
        let poster = poster_time(player.info().map_or(0.0, |info| info.duration.as_secs_f64()));
        let paused = !player.is_playing();
        let at = player.state().map(|state| state.current_time.as_secs_f64());
        if paused && at == Some(poster) {
            return;
        }
        player.pause();
        player.seek(Duration::from_secs_f64(poster));
    }
}

/// `posterTime`: where a paused tile shows its poster: 10% in, past the fade most clips open with, and at most 30 s.
pub fn poster_time(duration: f64) -> f64 {
    if duration < 3.0 { 0.0 } else { (duration * 0.1).min(30.0) }
}

/// `formatDuration`: `m:ss`, or `h:mm:ss` from an hour.
pub fn format_duration(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    let clock = format!("{}:{:02}", (total / 60) % 60, total % 60);
    if total >= 3600 { format!("{}:{clock:0>5}", total / 3600) } else { clock }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_posters() {
        assert_eq!(format_duration(0.4), "0:00");
        assert_eq!(format_duration(61.5), "1:02");
        assert_eq!(format_duration(3725.0), "1:02:05");
        assert_eq!(poster_time(2.0), 0.0);
        assert_eq!(poster_time(10.0), 1.0);
        assert_eq!(poster_time(600.0), 30.0);
    }
}
