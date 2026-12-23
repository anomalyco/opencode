//! Stills: the frame a video tile shows while nobody plays it. One decoder at a time reads one frame off the UI thread
//! and closes; the frame stays at about the size it is drawn at, in a cache bounded by bytes.

use std::path::{Path, PathBuf};
use std::time::Instant;

use opentui::app::{AppOptions, HeadlessOptions};
use opentui::native::{Image, ImageFit};
use opentui::widget::VideoView;

use super::files::{self, Origin, Sources};
use super::model::MediaItem;
use super::tile::{TileInner, poster_time};
use crate::prelude::*;

/// Pixel bytes the cache keeps beyond the stills of tiles on or near the screen: about 30 stills of 500x280.
const CACHE_BYTES: usize = 16 << 20;
/// The most pixels of one still, which a headless app draws one to a cell.
const PIXELS_MAX: u32 = 512 * 512;
/// A still waits until scrolling has stopped for this long, so tiles scrolled past decode nothing,
const REST: Duration = Duration::from_millis(150);
/// or until its tile has stayed near the screen for this long, as while a reply streams and scrolls the transcript.
const STAY: Duration = Duration::from_secs(1);

/// Pixels across and down.
pub(super) type Size = (u32, u32);

pub(super) struct Still {
    /// Distinguishes a still from the one it replaced.
    pub id: u64,
    pub image: Image,
    pub duration: Duration,
    /// Which version of the file it shows.
    version: String,
    /// The tile size it was decoded for.
    target: Size,
    /// The video has no more pixels than this.
    full: bool,
    bytes: usize,
    /// When a tile near the screen last showed it, by [`Stills::clock`].
    used: u64,
}

impl Still {
    /// Whether it is sharp enough for a tile of `target`, and has no more than four times its pixels.
    fn fits(&self, target: Size) -> bool {
        let area = |size: Size| u64::from(size.0) * u64::from(size.1);
        let sharp = self.full || (target.0 <= self.target.0 && target.1 <= self.target.1);
        sharp && area(self.target) <= 4 * area(target)
    }
}

#[derive(Default)]
pub(super) struct Stills {
    cache: RefCell<HashMap<String, Still>>,
    clock: Cell<u64>,
    /// Stills being read; each has a decoder open for part of that.
    reading: Cell<usize>,
    scrolled: Cell<Option<Instant>>,
    timer: Cell<Option<opentui::app::TimerId>>,
}

impl Stills {
    /// How many stills are being read.
    pub fn reading(&self) -> usize {
        self.reading.get()
    }

    pub fn scrolled(&self, now: Instant) {
        self.scrolled.set(Some(now));
    }

    pub fn get<T>(&self, file: &str, read: impl FnOnce(&Still) -> T) -> Option<T> {
        self.cache.borrow().get(file).map(read)
    }

    fn tick(&self) -> u64 {
        self.clock.set(self.clock.get() + 1);
        self.clock.get()
    }

    /// Marks the stills of `near` as used, then drops the least recently used others until they fit the cache.
    pub fn keep<'a>(&self, near: impl Iterator<Item = &'a str>) {
        let now = self.tick();
        let mut cache = self.cache.borrow_mut();
        for file in near {
            if let Some(still) = cache.get_mut(file) {
                still.used = now;
            }
        }
        let mut others: Vec<(u64, usize, String)> = cache
            .iter()
            .filter(|(_, still)| still.used != now)
            .map(|(file, still)| (still.used, still.bytes, file.clone()))
            .collect();
        others.sort_unstable_by_key(|other| std::cmp::Reverse(other.0));
        let mut total = 0;
        for (_, bytes, file) in others {
            total += bytes;
            if total > CACHE_BYTES {
                cache.remove(&file);
            }
        }
    }
}

/// Reads the next still the tiles `near` the screen lack, best first, each with when it came near. One is read at a
/// time, and none while tiles scroll past.
pub(super) fn next(tui: &Tui, near: &[(Rc<TileInner>, Instant)]) {
    let stills = &tui.media.stills;
    if let Some(timer) = stills.timer.take() {
        tui.app.cancel_timer(timer);
    }
    if stills.reading() > 0 {
        return;
    }
    let now = tui.app.now();
    let rested = stills.scrolled.get().map_or(now, |at| at + REST);
    let mut waiting: Option<Instant> = None;
    for (tile, since) in near {
        let target = tile.pixels(tui);
        let file = tile.file_key();
        let version = stills.get(file, |still| still.fits(target).then(|| still.version.clone())).flatten();
        // A still already checked, or refused, is read again only for another size.
        let have = stills.get(file, |_| ()).is_some();
        if target.0 == 0 || target.1 == 0 || (tile.checked.get() && (version.is_some() || !have)) {
            continue;
        }
        // The same URI always has the same bytes unless it names a file.
        if version.is_some() && !files::names_file(&tile.item) {
            tile.checked.set(true);
            continue;
        }
        let due = rested.min(*since + STAY);
        if due > now {
            waiting = Some(waiting.map_or(due, |at| at.min(due)));
            continue;
        }
        return start(tui, tile, target, version);
    }
    if let Some(due) = waiting {
        let timer = tui.app.set_timeout(
            due - now,
            bind!(tui, |tui, _| {
                tui.media.stills.timer.set(None);
                super::invalidate(&tui);
            }),
        );
        stills.timer.set(Some(timer));
    }
}

fn start(tui: &Tui, tile: &Rc<TileInner>, target: Size, version: Option<String>) {
    tui.media.stills.reading.set(tui.media.stills.reading() + 1);
    let (owner, weak) = (tui.weak(), Rc::downgrade(tile));
    let file = tile.file_key().to_owned();
    let read = read(tile.item.clone(), super::sources(tui), target, version);
    tui.app.spawn(read, move |_, result| {
        let Some(tui) = owner.upgrade() else { return };
        let stills = &tui.media.stills;
        stills.reading.set(stills.reading() - 1);
        match result {
            Ok(Some((version, frame))) => {
                if let Ok(image) =
                    Image::from_rgba(tui.app.session().context(), frame.size.0, frame.size.1, &frame.rgba)
                {
                    let (id, bytes) = (stills.tick(), frame.rgba.len());
                    let (duration, full) = (frame.duration, frame.full);
                    let still = Still { id, image, duration, version, target, full, bytes, used: id };
                    stills.cache.borrow_mut().insert(file, still);
                    if let Some(tile) = weak.upgrade() {
                        tui.media.note_duration(&tile.item, duration);
                        tile.failed.set(false);
                    }
                }
            }
            Ok(None) => {}
            Err(refused) => {
                stills.cache.borrow_mut().remove(&file);
                if let Some(tile) = weak.upgrade() {
                    tile.failed.set(!matches!(refused, files::Refused::TooLarge));
                }
            }
        }
        if let Some(tile) = weak.upgrade() {
            tile.checked.set(true);
        }
        super::refresh_all(&tui);
        super::invalidate(&tui);
    });
}

/// The file's version and its still, or `None` when it is still at `version`.
async fn read(
    item: MediaItem,
    sources: Sources,
    target: Size,
    version: Option<String>,
) -> Result<Option<(String, Frame)>, files::Refused> {
    let Some(Origin { path, version }) = files::tile_file(item, sources, version).await? else { return Ok(None) };
    let (send, receive) = tokio::sync::oneshot::channel();
    // A thread of its own: it limits the CPUs it may run on.
    std::thread::Builder::new()
        .name("media-still".into())
        .spawn(move || drop(send.send(decode(&path, target))))
        .map_err(|error| files::Refused::Failed(error.to_string()))?;
    let frame = receive.await.map_err(|error| files::Refused::Failed(error.to_string()))?;
    frame.map(|frame| Some((version, frame))).map_err(files::Refused::Failed)
}

struct Frame {
    size: Size,
    rgba: Vec<u8>,
    duration: Duration,
    full: bool,
}

/// The frame at the poster time of the video at `path`, whole, scaled to cover `target`. Blocks.
///
/// OpenTUI has no call that returns a frame's pixels. A headless app draws the frame with one cell for each pixel of
/// the still, and each cell's colors, weighted by how much of it its block glyph covers, are the pixel.
fn decode(path: &Path, target: Size) -> Result<Frame, String> {
    let text = |error: opentui::Error| error.to_string();
    single_threaded();
    let mut options = AppOptions::default();
    options.host.context.render_cells_max = PIXELS_MAX;
    let app = App::headless(HeadlessOptions { width: 1, height: 1, app: options }).map_err(text)?;
    let full = Length::percent(100.0);
    let video = VideoView::new(&app).audio(false).fit(ImageFit::Fill).width(full).height(full);
    let info = video.open(path).map_err(text)?;
    let size = still_size((info.width, info.height), target);
    app.resize(size.0 as u16, size.1 as u16).map_err(text)?;
    video.seek(Duration::from_secs_f64(poster_time(info.duration.as_secs_f64())));
    app.root().add(&video);
    let capture = app.capture().map_err(text)?;
    if !video.state().is_some_and(|state| state.has_frame && !state.failed) {
        return Err(video.last_error().unwrap_or_else(|| "no frame".into()));
    }
    video.close();
    let mut rgba = Vec::with_capacity(capture.cells.len() * 4);
    for cell in &capture.cells {
        let covered = quadrants(&cell.symbol).ok_or("the frame was not drawn as blocks")?;
        let mix = |fg: u8, bg: u8| ((u16::from(fg) * covered + u16::from(bg) * (4 - covered) + 2) / 4) as u8;
        let (fg, bg) = (cell.fg, cell.bg);
        rgba.extend([mix(fg.r, bg.r), mix(fg.g, bg.g), mix(fg.b, bg.b), u8::MAX]);
    }
    Ok(Frame { size, rgba, duration: info.duration, full: size == (info.width, info.height) })
}

/// The smallest size with the video's aspect that covers `target`, within the video's own and [`PIXELS_MAX`].
fn still_size(video: Size, target: Size) -> Size {
    let (width, height) = (f64::from(video.0.max(1)), f64::from(video.1.max(1)));
    let cover = (f64::from(target.0) / width).max(f64::from(target.1) / height);
    let scale = cover.min(1.0).min((f64::from(PIXELS_MAX) / (width * height)).sqrt());
    (((width * scale) as u32).max(1), ((height * scale) as u32).max(1))
}

/// How many quarters of its cell a block glyph covers.
fn quadrants(symbol: &str) -> Option<u16> {
    Some(match symbol {
        " " => 0,
        "▘" | "▝" | "▖" | "▗" => 1,
        "▀" | "▄" | "▌" | "▐" | "▞" | "▚" => 2,
        "▛" | "▜" | "▙" | "▟" => 3,
        "█" => 4,
        _ => return None,
    })
}

/// FFmpeg opens a decoding thread, with frames of its own, for each CPU the opening thread may run on, up to 8. One
/// frame needs one, so this thread keeps to the CPU it is on. Elsewhere than on Linux FFmpeg counts the machine's CPUs.
fn single_threaded() {
    #[cfg(target_os = "linux")]
    {
        let mut one = rustix::thread::CpuSet::new();
        one.set(rustix::thread::sched_getcpu());
        if let Err(error) = rustix::thread::sched_setaffinity(None, &one) {
            log::debug!("a still decodes on every CPU: {error}");
        }
    }
}

/// A file of a tile to play: its path, as [`files::tile_file`] finds it.
pub(super) async fn playable(item: MediaItem, sources: Sources) -> Result<PathBuf, files::Refused> {
    match files::tile_file(item, sources, None).await? {
        Some(origin) => Ok(origin.path),
        None => Err(files::Refused::Failed("unchanged".into())),
    }
}
