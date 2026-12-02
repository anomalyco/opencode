//! Rich media (`packages/tui/src/component/media`, `context/media.tsx`), behind the `rich_media` feature flag.

pub mod checks;
pub mod files;
pub mod model;
pub mod pip;
pub mod seek;
pub mod tile;
pub mod viewer;
pub mod zoom;

use std::collections::HashSet;
use std::time::Instant;

use opencode_local::cli_config::Info;
use opentui::app::TimerId;
use opentui::native::{CapabilityFlags, ImageProtocol, KittyImageTransport, Multiplexer};
use opentui::widget::WeakWidget;

use opencode_api::generated::LocationRef;

use self::model::MediaItem;
use crate::prelude::*;

/// Each poster player holds a decoder of about 86 MB and a dozen threads.
const POSTER_LIMIT: usize = 4;
/// A tile that drops out keeps its player this long: opening one and seeking it to the poster blocks for about 70 ms
/// on a 1080p clip, so a tile scrolled out and back would stall each time.
const POSTER_GRACE: Duration = Duration::from_secs(2);

/// `MediaProvider`: media coordination for the TUI. The viewer and the poster players of inline tiles.
pub struct Media {
    pub(crate) files: files::MediaFiles,
    /// The key of the one inline tile allowed to play.
    active: Cell<Option<u64>>,
    next_key: Cell<u64>,
    tracked: RefCell<HashMap<u64, Tracked>>,
    /// The tiles keeping a player, each with when it dropped out of the ranking; `None` while it ranks.
    players: RefCell<HashMap<u64, Option<Instant>>>,
    shown: RefCell<HashSet<u64>>,
    measuring: Cell<bool>,
    expiry: Cell<Option<TimerId>>,
    /// The scroll boxes tiles may sit in, by widget id: a tile's share counts only what they show.
    scrolls: RefCell<Vec<(u32, WeakWidget)>>,
    durations: RefCell<HashMap<String, Duration>>,
    /// Whether the files replies name exist, by server path.
    pub(crate) checks: RefCell<HashMap<String, checks::Check>>,
    pub(crate) viewer: RefCell<Option<Rc<viewer::Viewer>>>,
    pub(crate) pip: RefCell<Option<Rc<pip::Pip>>>,
    /// Where each tracked tile was at the last placement, and whether it showed.
    placed: RefCell<HashMap<u64, (f64, f64, bool)>>,
    /// A check of the tiles' places waits for the end of a frame whose layout changed.
    relaid: Cell<bool>,
    /// The Kitty image transport asked for before rich media asked for files.
    transport: Cell<Option<KittyImageTransport>>,
}

struct Tracked {
    view: View,
    refresh: Weak<dyn Fn(&Tui)>,
}

impl Media {
    pub(crate) fn new(directory: std::path::PathBuf) -> Self {
        Self {
            files: files::MediaFiles::new(directory, files::LIMITS),
            active: Cell::new(None),
            next_key: Cell::new(0),
            tracked: RefCell::default(),
            players: RefCell::default(),
            shown: RefCell::default(),
            measuring: Cell::new(false),
            expiry: Cell::new(None),
            scrolls: RefCell::default(),
            durations: RefCell::default(),
            checks: RefCell::default(),
            viewer: RefCell::default(),
            pip: RefCell::default(),
            placed: RefCell::default(),
            relaid: Cell::new(false),
            transport: Cell::new(None),
        }
    }

    pub(crate) fn key(&self) -> u64 {
        let key = self.next_key.get();
        self.next_key.set(key + 1);
        key
    }

    pub fn active(&self) -> Option<u64> {
        self.active.get()
    }

    /// Whether the tile is on screen, or within half a scroll box of it, so it shows before it scrolls in.
    pub fn poster_shown(&self, key: u64) -> bool {
        self.shown.borrow().contains(&key)
    }

    /// Whether the tile keeps a player open for its poster frame: one of the [`POSTER_LIMIT`] tiles showing the most
    /// of themselves, or one of up to as many more that dropped out of those less than [`POSTER_GRACE`] ago. Tiles
    /// under the viewer rank no more. When several tiles rank at once, they get their players one per frame.
    pub fn poster_open(&self, key: u64) -> bool {
        self.players.borrow().contains_key(&key)
    }

    /// How many tiles keep a poster player.
    #[doc(hidden)]
    pub fn poster_players(&self) -> usize {
        self.players.borrow().len()
    }

    /// How many tiles are on screen or near it.
    #[doc(hidden)]
    pub fn posters_shown(&self) -> usize {
        self.shown.borrow().len()
    }

    /// The open viewer's sound and loop: whether it is muted, and whether it loops.
    #[doc(hidden)]
    pub fn viewer_settings(&self) -> Option<(bool, bool)> {
        self.viewer.borrow().as_ref().map(|viewer| viewer.settings())
    }

    pub fn pip_open(&self) -> bool {
        self.pip.borrow().is_some()
    }

    pub fn viewer_open(&self) -> bool {
        self.viewer.borrow().is_some()
    }

    /// The duration of a video some player has opened, so a filmstrip card can show it without a decoder of its own.
    pub fn duration(&self, item: &MediaItem) -> Option<Duration> {
        self.durations.borrow().get(&duration_key(item)).copied()
    }

    pub fn note_duration(&self, item: &MediaItem, duration: Duration) {
        self.durations.borrow_mut().insert(duration_key(item), duration);
    }

    /// Lets tiles inside `scroll` count only what it shows, and measures them again as it scrolls.
    pub fn watch_scroll(tui: &Tui, scroll: &ScrollBox) {
        tui.media.scrolls.borrow_mut().push((scroll.id(), scroll.downgrade()));
        scroll.on_scroll(bind!(tui, |tui, _, _| invalidate(&tui)));
    }

    /// The protocol images draw with (`resolveImageRenderProtocol("auto", …)`).
    pub fn protocol(tui: &Tui) -> ImageProtocol {
        let Ok(capabilities) = tui.app.session().capabilities() else { return ImageProtocol::Blocks };
        let flags = capabilities.flags;
        resolve_protocol(
            capabilities.image_protocol,
            capabilities.multiplexer == Multiplexer::Tmux,
            flags.contains(CapabilityFlags::KITTY_GRAPHICS),
            flags.contains(CapabilityFlags::SIXEL),
            tui.app.session().resolution().is_some(),
        )
    }

    /// Terminal pixels across a cell, once the terminal reported its pixel size.
    fn cell_width(tui: &Tui) -> Option<f64> {
        let (pixels, _) = tui.app.session().resolution().filter(|(width, height)| *width > 0 && *height > 0)?;
        let columns = tui.app.size().0;
        (columns > 0).then(|| f64::from(pixels) / f64::from(columns))
    }

    /// How many times taller than wide a cell is; twice as tall without a known pixel resolution.
    pub fn cell_aspect(tui: &Tui) -> f64 {
        let rows = f64::from(tui.app.size().1);
        match (Self::cell_width(tui), tui.app.session().resolution()) {
            (Some(width), Some((_, pixels))) if rows > 0.0 => f64::from(pixels) / rows / width,
            _ => 2.0,
        }
    }

    /// Terminal pixels across a cell. Blocks draw two per cell; a pixel protocol without a resolution guesses 10.
    pub fn cell_pixels(tui: &Tui) -> f64 {
        if Self::protocol(tui) == ImageProtocol::Blocks { 2.0 } else { Self::cell_width(tui).unwrap_or(10.0) }
    }

    /// `THUMBNAIL_FPS`: each frame redraws every cell of a block thumbnail and re-encodes a Sixel one, so those play
    /// slower than Kitty.
    pub fn thumbnail_fps(tui: &Tui) -> u32 {
        match Self::protocol(tui) {
            ImageProtocol::Kitty => 15,
            ImageProtocol::Sixel => 10,
            _ => 12,
        }
    }
}

/// `resolveImageRenderProtocol("auto", …)`: a protocol the environment forces, else Kitty or Sixel as the terminal
/// supports them, and blocks in tmux. Sixel needs the terminal's pixel size.
pub fn resolve_protocol(
    configured: ImageProtocol,
    tmux: bool,
    kitty: bool,
    sixel: bool,
    resolution: bool,
) -> ImageProtocol {
    let sized =
        |protocol| if protocol == ImageProtocol::Sixel && !resolution { ImageProtocol::Blocks } else { protocol };
    if configured != ImageProtocol::Auto {
        return sized(configured);
    }
    if tmux {
        ImageProtocol::Blocks
    } else if kitty {
        ImageProtocol::Kitty
    } else if sixel && resolution {
        ImageProtocol::Sixel
    } else {
        ImageProtocol::Blocks
    }
}

/// Starts following layout changes for the tiles, and the Kitty image transport for the flag. `app::mount` calls it
/// once.
pub(crate) fn install(tui: &Rc<Tui>) {
    // Hiding or showing an ancestor resizes no tile and scrolls nothing, and nor does a tile moving in a scroll box whose
    // content keeps its size, as one shorter than the box does. So after a frame whose layout changed, once its geometry
    // is published, the tiles are compared with where they were placed; other frames cost nothing.
    tui.app.on_layout_changed(bind!(tui, |tui, _, _, _| {
        if tui.media.tracked.borrow().is_empty() || tui.media.relaid.replace(true) {
            return;
        }
        tui.app.defer(bind!(tui, |tui, _| {
            tui.media.relaid.set(false);
            if !tui.media.measuring.get() && moved(&tui) {
                place(&tui);
            }
        }));
    }));
    sync_transport(tui);
}

/// Whether a tracked tile moved, hid or showed since the last placement.
fn moved(tui: &Tui) -> bool {
    let placed = tui.media.placed.borrow();
    tui.media.tracked.borrow().iter().any(|(key, tracked)| {
        let rect = tracked.view.element().rect();
        placed.get(key) != Some(&(rect.screen_x, rect.screen_y, tracked.view.is_shown()))
    })
}

/// Kitty frames pass through temporary files instead of base64 in the output while rich media is on, and the transport
/// asked for before comes back when it turns off. OpenTUI keeps sending them inline until a probe shows the terminal
/// reads the files, and always in a remote session, a multiplexer, or on Windows.
pub(crate) fn sync_transport(tui: &Tui) {
    let previous = match tui.media.transport.get() {
        Some(previous) => previous,
        None => {
            let requested = tui.app.kitty_image_transport_status().requested;
            tui.media.transport.set(Some(requested));
            requested
        }
    };
    let next = if tui.rich_media() { KittyImageTransport::File } else { previous };
    if tui.app.kitty_image_transport_status().requested != next {
        tui.app.set_kitty_image_transport(next);
    }
}

/// Follows where an inline video tile is, until [`untrack`]. `refresh` runs when its poster state changes.
pub(crate) fn track(tui: &Tui, key: u64, view: &View, refresh: Weak<dyn Fn(&Tui)>) {
    tui.media.tracked.borrow_mut().insert(key, Tracked { view: view.clone(), refresh });
    view.on_resize(bind!(tui, |tui, _, _| invalidate(&tui)));
    invalidate(tui);
}

pub(crate) fn untrack(tui: &Tui, key: u64) {
    let removed = tui.media.tracked.borrow_mut().remove(&key);
    if removed.is_some() {
        if tui.media.active.get() == Some(key) {
            tui.media.active.set(None);
        }
        invalidate(tui);
    }
}

/// Sets the one tile allowed to play, refreshing the one it replaces.
pub(crate) fn set_active(tui: &Tui, key: Option<u64>) {
    let before = tui.media.active.replace(key);
    if before == key {
        return;
    }
    for key in [before, key].into_iter().flatten() {
        let refresh = tui.media.tracked.borrow().get(&key).and_then(|tracked| tracked.refresh.upgrade());
        if let Some(refresh) = refresh {
            refresh(tui);
        }
    }
}

/// Measures the tracked tiles before the next frame, with the latest frame's layout.
pub(crate) fn invalidate(tui: &Tui) {
    if tui.media.measuring.replace(true) {
        return;
    }
    let weak = tui.weak();
    tui.app.animate(move |_, _| {
        if let Some(tui) = weak.upgrade() {
            place(&tui);
        }
        false
    });
}

fn place(tui: &Tui) {
    let media = &tui.media;
    media.measuring.set(false);
    let now = tui.app.now();
    let (width, height) = tui.app.size();
    let screen = Clip { x: 0.0, y: 0.0, width: f64::from(width), height: f64::from(height) };
    *media.placed.borrow_mut() = media
        .tracked
        .borrow()
        .iter()
        .map(|(key, tracked)| {
            let rect = tracked.view.element().rect();
            (*key, (rect.screen_x, rect.screen_y, tracked.view.is_shown()))
        })
        .collect();
    let tiles: Vec<(u64, f64, bool)> = media
        .tracked
        .borrow()
        .iter()
        .filter(|(_, tracked)| tracked.view.is_shown())
        .map(|(key, tracked)| {
            let (share, near) = measure(&tracked.view, screen, &media.scrolls.borrow());
            (*key, share, near)
        })
        .collect();
    let mut near: Vec<&(u64, f64, bool)> = tiles.iter().filter(|tile| tile.2).collect();
    // Fully visible tiles rank first, then those showing more of themselves. Tiles under the viewer do not rank.
    near.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    let best: Vec<u64> =
        if media.viewer_open() { Vec::new() } else { near.iter().take(POSTER_LIMIT).map(|tile| tile.0).collect() };
    let players = media.players.borrow().clone();
    let fresh: Vec<u64> = best.iter().copied().filter(|key| !players.contains_key(key)).collect();
    // Each new player blocks its frame, so one opens per frame, the best ranked first.
    let ranked: Vec<u64> =
        best.iter().copied().filter(|key| players.contains_key(key) || fresh.first() == Some(key)).collect();
    let tracked = media.tracked.borrow().keys().copied().collect::<HashSet<_>>();
    let mut kept: Vec<(u64, Instant)> = players
        .iter()
        .map(|(key, since)| (*key, since.map_or(now, |since| since.min(now))))
        .filter(|(key, since)| tracked.contains(key) && now - *since < POSTER_GRACE && !ranked.contains(key))
        .collect();
    kept.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    kept.truncate(POSTER_LIMIT);
    let next: HashMap<u64, Option<Instant>> =
        ranked.iter().map(|key| (*key, None)).chain(kept.iter().map(|(key, since)| (*key, Some(*since)))).collect();
    let shown: HashSet<u64> = near.iter().map(|tile| tile.0).collect();
    let changed: Vec<u64> = tracked
        .iter()
        .copied()
        .filter(|key| {
            players.contains_key(key) != next.contains_key(key)
                || media.shown.borrow().contains(key) != shown.contains(key)
        })
        .collect();
    *media.players.borrow_mut() = next;
    *media.shown.borrow_mut() = shown;
    if fresh.len() > 1 {
        invalidate(tui);
    }
    if let Some(timer) = media.expiry.take() {
        tui.app.cancel_timer(timer);
    }
    if let Some(due) = kept.iter().map(|(_, since)| *since + POSTER_GRACE - now).min() {
        let timer = tui.app.set_timeout(
            due,
            bind!(tui, |tui, _| {
                tui.media.expiry.set(None);
                invalidate(&tui);
            }),
        );
        media.expiry.set(Some(timer));
    }
    for key in changed {
        let refresh = media.tracked.borrow().get(&key).and_then(|tracked| tracked.refresh.upgrade());
        if let Some(refresh) = refresh {
            refresh(tui);
        }
    }
}

#[derive(Clone, Copy)]
struct Clip {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// The share of the tile inside the screen and every watched scroll box around it, and whether it is within half a
/// scroll box of them.
fn measure(view: &View, screen: Clip, scrolls: &[(u32, WeakWidget)]) -> (f64, bool) {
    let mut clips = vec![screen];
    let mut node = view.parent();
    while let Some(widget) = node {
        if let Some(scroll) = scrolls.iter().find(|(id, _)| *id == widget.id()).and_then(|(_, scroll)| scroll.upgrade())
        {
            let rect = scroll.element().rect();
            clips.push(Clip {
                x: rect.screen_x,
                y: rect.screen_y,
                width: f64::from(rect.width),
                height: f64::from(rect.height),
            });
        }
        node = widget.parent();
    }
    let rect = view.element().rect();
    let (x, y, width, height) = (rect.screen_x, rect.screen_y, f64::from(rect.width), f64::from(rect.height));
    let area = |grow: f64| {
        let left = clips.iter().map(|clip| clip.x - clip.width * grow).fold(x, f64::max);
        let top = clips.iter().map(|clip| clip.y - clip.height * grow).fold(y, f64::max);
        let right = clips.iter().map(|clip| clip.x + clip.width * (1.0 + grow)).fold(x + width, f64::min);
        let bottom = clips.iter().map(|clip| clip.y + clip.height * (1.0 + grow)).fold(y + height, f64::min);
        (right - left).max(0.0) * (bottom - top).max(0.0)
    };
    let size = width * height;
    (area(0.0) / if size > 0.0 { size } else { 1.0 }, area(0.5) > 0.0)
}

/// A file however its URL is encoded and its drive letter cased, or a hash of other URIs, so a data URI of many
/// megabytes is not kept as a key.
fn duration_key(item: &MediaItem) -> String {
    model::media_file_key(item).unwrap_or_else(|| opencode_util::hash::sha256_hex(item.uri.as_bytes()))
}

/// Opens the viewer over the media of `session` at `item`: each file once, the session's media in transcript order.
pub fn open_gallery(tui: &Rc<Tui>, session: &SessionID, item: Option<&MediaItem>) {
    let gallery = gallery(tui, session);
    let (items, index) = model::viewer_media(&gallery, item);
    viewer::open(tui, items, index, viewer::Playback::default());
}

/// Every image and video of the session's loaded transcript, in order, without the reverted and queued messages it
/// hides.
pub fn gallery(tui: &Tui, session: &SessionID) -> Vec<MediaItem> {
    collect(tui, session, usize::MAX)
}

/// Whether the session shows any media: what `session.media.view` needs. It stops at the first message with some.
pub fn has_media(tui: &Tui, session: &SessionID) -> bool {
    tui.rich_media() && !collect(tui, session, 1).is_empty()
}

/// The gallery up to its first `limit` messages with media.
fn collect(tui: &Tui, session: &SessionID, limit: usize) -> Vec<MediaItem> {
    let local = tui.startup.args.local;
    tui.data.read(|state| {
        let info = state.session(session);
        let location = info.map(|info| LocationRef { directory: info.location.directory.clone(), workspace_id: None });
        let boundary = info.and_then(|info| info.revert.as_ref()).map(|revert| revert.message_id.0.clone());
        let queued = crate::routes::session::queued::queued_ids(state, session);
        state
            .messages(session)
            .iter()
            .filter(|message| {
                let id = message.id();
                !queued.contains(id) && boundary.as_ref().is_none_or(|boundary| id < boundary.as_str())
            })
            .map(|message| {
                let mut items = model::message_media(message, location.as_ref(), local);
                if let (SessionMessageInfo::Assistant(reply), Some(location)) = (message, location.as_ref()) {
                    items.extend(model::reply_media(
                        reply,
                        location,
                        &mentioned(tui, &|file, _| checks::found(tui, file)),
                    ));
                }
                items
            })
            .filter(|items| !items.is_empty())
            .take(limit)
            .flatten()
            .collect()
    })
}

/// The mentions of this TUI: `~/` paths name this machine's home while the server runs here.
pub fn mentioned<'a>(tui: &Tui, exists: &'a dyn Fn(&str, &LocationRef) -> bool) -> model::Mentioned<'a> {
    static HOME: std::sync::LazyLock<String> = std::sync::LazyLock::new(opencode_local::paths::home);
    let home = (tui.startup.args.local && !HOME.is_empty()).then_some(HOME.as_str());
    model::Mentioned { home, exists }
}

/// `useRichMedia`: the `rich_media` flag, from the TUI's own config, its channel (`OPENCODE_TUI_CHANNEL`, else
/// `OPENCODE_CHANNEL`) and `OPENCODE_FLAGS`.
pub fn rich_media(info: &Info, channel: &str, overrides: Option<&str>) -> bool {
    opencode_local::flag::enabled("rich_media", info.experimental.as_ref(), channel, overrides)
}

/// `useTranscriptMedia`: whether the transcript shows the files tools return: with rich media unless
/// `session.image_preview` is false, and otherwise only when it is true.
pub fn transcript_media(info: &Info, rich_media: bool) -> bool {
    let preview = info.session.as_ref().and_then(|session| session.image_preview);
    if rich_media { preview != Some(false) } else { preview == Some(true) }
}
