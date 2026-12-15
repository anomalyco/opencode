//! Media tiles (`packages/tui/src/component/media/tile.tsx`, `strip.tsx`): thumbnails of images and videos in a
//! row that opens the viewer.

use opentui::native::ImageFit;
use opentui::widget::{ImageView, VideoEvent, VideoView};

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
        let same = |(shown, w, h): &(Vec<MediaItem>, u16, u16)| shown == items && (*w, *h) == (width, height);
        if self.rendered.borrow().as_ref().is_some_and(same) {
            return;
        }
        let next = (items.to_vec(), width, height);
        let Some(tui) = self.tui.upgrade() else { return };
        let theme = tui.page();
        let widths = strip_tiles(items, width, height);
        let count = widths.len();
        let mut tiles = self.tiles.borrow_mut();
        let mut kept: Vec<Tile> = Vec::new();
        for ((index, item), tile_width) in items.iter().enumerate().zip(widths) {
            let size = (tile_width, height);
            let reuse = tiles.iter().position(|tile| tile.0.item == *item);
            let tile = match reuse {
                Some(at) => tiles.remove(at),
                None => Tile::new(&tui, item.clone(), size),
            };
            tile.resize(&tui, size);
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

/// `stripTiles`: the widths of the tiles a strip shows in `width` cells: all that fit, beside "+N more" while some
/// are hidden. Square images and 16:9 videos, with cells twice as tall as wide, each followed by a one-cell gap.
pub fn strip_tiles(items: &[MediaItem], width: u16, height: u16) -> Vec<u16> {
    let ratio = |item: &MediaItem| if item.kind == MediaKind::Video { 32.0 / 9.0 } else { 2.0 };
    let widths: Vec<i64> = items.iter().map(|item| (f64::from(height) * ratio(item)).round() as i64).collect();
    let ends: Vec<i64> = widths
        .iter()
        .scan(-1, |used, tile| {
            *used += tile + 1;
            Some(*used)
        })
        .collect();
    let width = i64::from(width);
    if ends.last().is_none_or(|used| *used <= width) {
        return widths.iter().map(|tile| *tile as u16).collect();
    }
    let reserve = format!("+{} more", items.len()).chars().count() as i64 + 3;
    let hidden = ends.iter().position(|end| end + reserve > width).unwrap_or(0);
    // At least one shows; a lone tile that does not fit shrinks to the space beside the "+N more" tile.
    let count = hidden.max(1);
    let room = (width - if count < items.len() { reserve } else { 0 }).max(4);
    widths[..count].iter().map(|tile| (*tile).min(room) as u16).collect()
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

/// `MediaTile`: an image's thumbnail, or a video's still ([`super::stills`]), and its name until there is one. The
/// active video plays silently in a loop once the pointer rests on it; leaving closes its player and shows the still.
pub struct Tile(Rc<TileInner>);

/// A decoded picture, and the pixels it was decoded to cover.
type Picture = (opentui::native::Image, (u32, u32));

pub(super) struct TileInner {
    pub key: u64,
    tui: Weak<Tui>,
    pub item: MediaItem,
    file_key: std::cell::OnceCell<String>,
    /// The still is of the file as it was when the tile came near the screen, or there is none to have.
    pub checked: Cell<bool>,
    /// The video did not load, at the last try.
    pub failed: Cell<bool>,
    root: View,
    mode: Cell<Option<Mode>>,
    /// The picture, decoded for the size in [`Self::cells`] at the time; `Err` when it did not load.
    picture: RefCell<Option<Result<Picture, ()>>>,
    /// The tile's size in cells.
    cells: Cell<(u16, u16)>,
    /// The file to play, while the tile is active; `None` inside until it is found.
    file: RefCell<Option<Option<std::path::PathBuf>>>,
    video: RefCell<Option<VideoView>>,
    badge: RefCell<Option<Text>>,
    labels: RefCell<Vec<Text>>,
    index: Cell<usize>,
    on_open: RefCell<Rc<RefCell<Option<OnOpen>>>>,
    rest: Cell<Option<opentui::app::TimerId>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Image,
    Video,
    /// The video's still, by its id.
    Still(u64),
    /// The video's name, on screen without a still.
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
    pub fn new(tui: &Tui, item: MediaItem, size: (u16, u16)) -> Self {
        let theme = tui.page();
        let root = View::new(&tui.app).shrink(0.0).bg(theme.background.raised.base);
        let inner = Rc::new(TileInner {
            key: tui.media.key(),
            tui: tui.weak(),
            item,
            file_key: std::cell::OnceCell::new(),
            checked: Cell::new(false),
            failed: Cell::new(false),
            root,
            mode: Cell::new(None),
            picture: RefCell::default(),
            cells: Cell::new(size),
            file: RefCell::default(),
            video: RefCell::default(),
            badge: RefCell::default(),
            labels: RefCell::default(),
            index: Cell::new(0),
            on_open: RefCell::default(),
            rest: Cell::new(None),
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
        if inner.poster() {
            super::track(tui, inner.key, &inner.root, weak);
        }
        inner.refresh(tui);
        Self(inner)
    }

    pub fn root(&self) -> &View {
        &self.0.root
    }

    /// A picture decoded for a smaller tile is read again at the new size.
    fn resize(&self, tui: &Tui, (width, height): (u16, u16)) {
        self.0.root.width(width).height(height);
        let inner = &self.0;
        if inner.cells.replace((width, height)) == (width, height) {
            return;
        }
        let target = super::picture_pixels(tui, (width, height));
        let small = matches!(&*inner.picture.borrow(), Some(Ok((_, done))) if target.0 > done.0 || target.1 > done.1);
        if small {
            inner.picture.take();
            inner.mode.set(None);
            inner.refresh(tui);
        }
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
        if let Some(badge) = &*self.0.badge.borrow() {
            badge.fg(theme.text.base).bg(theme.background.raised.high);
        }
    }
}

impl TileInner {
    fn poster(&self) -> bool {
        is_playable_video(&self.item)
    }

    /// The file the tile shows, however its URI names it.
    pub fn file_key(&self) -> &str {
        self.file_key.get_or_init(|| super::file_key(&self.item))
    }

    /// The tile's size in the pixels it draws.
    pub fn pixels(&self, tui: &Tui) -> (u32, u32) {
        let (rect, cell) = (self.root.element().rect(), super::Media::cell_pixels(tui));
        let height = f64::from(rect.height) * cell * super::Media::cell_aspect(tui);
        ((f64::from(rect.width) * cell).ceil() as u32, height.ceil() as u32)
    }

    pub fn playing(&self) -> bool {
        self.video.borrow().is_some()
    }

    pub fn still(&self) -> bool {
        matches!(self.mode.get(), Some(Mode::Still(_)))
    }

    fn arm(&self, tui: &Tui) {
        if let Some(rest) = self.rest.take() {
            tui.app.cancel_timer(rest);
        }
        let key = self.key;
        let timer = tui.app.set_timeout(
            HOVER_REST,
            bind!(tui, |tui, _| {
                if tui.media.poster_shown(key) && !tui.media.viewer_open() {
                    super::set_active(&tui, Some(key));
                }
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
        if self.item.kind == MediaKind::Image {
            return if matches!(*self.picture.borrow(), Some(Err(()))) { Mode::Label } else { Mode::Image };
        }
        if !self.poster() || self.failed.get() {
            return Mode::Label;
        }
        let media = &tui.media;
        if media.active() == Some(self.key) && matches!(*self.file.borrow(), Some(Some(_))) {
            return Mode::Video;
        }
        if !media.poster_shown(self.key) {
            return Mode::Nothing;
        }
        media.stills.get(self.file_key(), |still| still.id).map_or(Mode::Poster, Mode::Still)
    }

    pub fn refresh(self: &Rc<Self>, tui: &Tui) {
        if tui.media.active() != Some(self.key) {
            self.file.take();
        } else if self.file.borrow().is_none() {
            self.find_file(tui);
        }
        let mode = self.mode(tui);
        if self.mode.replace(Some(mode)) == Some(mode) {
            return;
        }
        self.root.clear();
        self.labels.borrow_mut().clear();
        self.badge.take();
        self.video.take();
        match mode {
            Mode::Image => self.show_image(tui),
            Mode::Video => self.show_video(tui),
            Mode::Still(_) => self.show_still(tui),
            Mode::Poster => self.label(tui, format!("▶ {}", media_name(&self.item))),
            Mode::Nothing => {}
            Mode::Label => {
                let kind = self.item.kind.label();
                let text = match &self.item.name {
                    Some(_) => format!("{kind} · {}", media_name(&self.item)),
                    None => kind.to_owned(),
                };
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

    fn show_image(self: &Rc<Self>, tui: &Tui) {
        let loaded = self.picture.borrow().as_ref().map(|result| result.as_ref().ok().map(|(image, _)| image.clone()));
        match loaded {
            Some(Some(picture)) => {
                let image = ImageView::new(&tui.app)
                    .fit(ImageFit::Cover)
                    .width(Length::percent(100.0))
                    .height(Length::percent(100.0));
                self.root.add(&image.image(Some(picture)));
            }
            Some(None) => {}
            None => {
                let target = super::picture_pixels(tui, self.cells.get());
                let (weak, owner) = (Rc::downgrade(self), tui.weak());
                let read = super::files::picture(self.item.clone(), super::sources(tui), Some(target));
                tui.app.spawn(read, move |_, result| {
                    let (Some(inner), Some(tui)) = (weak.upgrade(), owner.upgrade()) else { return };
                    let image = result.ok().and_then(|pixels| super::image(&tui, &pixels));
                    // A tile that grew while it decoded reads it again, at its new size.
                    let wanted = super::picture_pixels(&tui, inner.cells.get());
                    let small = image.is_some() && (wanted.0 > target.0 || wanted.1 > target.1);
                    *inner.picture.borrow_mut() = (!small).then(|| image.map(|image| (image, target)).ok_or(()));
                    inner.mode.set(None);
                    inner.refresh(&tui);
                });
            }
        }
    }

    /// Finds the file of the active tile, which plays once it is here.
    fn find_file(self: &Rc<Self>, tui: &Tui) {
        *self.file.borrow_mut() = Some(None);
        let (weak, owner) = (Rc::downgrade(self), tui.weak());
        let find = super::stills::playable(self.item.clone(), super::sources(tui));
        tui.app.spawn(find, move |_, result| {
            let (Some(inner), Some(tui), Ok(path)) = (weak.upgrade(), owner.upgrade(), result) else { return };
            if tui.media.active() == Some(inner.key) {
                *inner.file.borrow_mut() = Some(Some(path));
                inner.refresh(&tui);
            }
        });
    }

    fn show_still(&self, tui: &Tui) {
        let Some((still, duration)) =
            tui.media.stills.get(self.file_key(), |still| (still.image.clone(), still.duration))
        else {
            return;
        };
        let image =
            ImageView::new(&tui.app).fit(ImageFit::Cover).width(Length::percent(100.0)).height(Length::percent(100.0));
        self.root.add(&image.image(Some(still)));
        self.add_badge(tui, duration);
    }

    fn show_video(self: &Rc<Self>, tui: &Tui) {
        let Some(path) = self.file.borrow().clone().flatten() else { return };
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
                inner.fail(&tui);
            }
        });
        let Ok(info) = video.open(&path) else { return self.fail(tui) };
        tui.media.note_duration(&self.item, info.duration);
        self.root.add(&video);
        self.add_badge(tui, info.duration);
        // It plays on from the still.
        video.seek(Duration::from_secs_f64(poster_time(info.duration.as_secs_f64())));
        video.play();
        *self.video.borrow_mut() = Some(video);
    }

    /// A video that does not play stops; it keeps its still, and shows its kind and name without one. A later
    /// still clears that.
    fn fail(self: &Rc<Self>, tui: &Tui) {
        if tui.media.stills.get(self.file_key(), |_| ()).is_none() {
            self.failed.set(true);
        }
        super::set_active(tui, None);
        self.refresh(tui);
    }

    fn add_badge(&self, tui: &Tui, duration: Duration) {
        let theme = tui.page();
        let badge = Text::new(&tui.app, format!("▶ {}", format_duration(duration.as_secs_f64())))
            .fg(theme.text.base)
            .bg(theme.background.raised.high)
            .wrap(WrapMode::None)
            .selectable(false);
        self.root.add(
            &View::new(&tui.app).absolute().position(Edge::Left, 0).position(Edge::Bottom, 0).z_index(1).child(&badge),
        );
        *self.badge.borrow_mut() = Some(badge);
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
