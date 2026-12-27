//! The media of a whole session (`<leader>i`, and a tile's viewer) beyond its loaded messages: the pages they leave
//! out, read newest first in the background and kept for the last few sessions. An inline file of an unloaded message
//! keeps the hash of its bytes rather than the bytes ([`model::lazy_uri`]), which [`super::files`] reads back from the
//! message once shown.

use std::collections::HashSet;

use futures_util::StreamExt;
use opencode_api::client::Client;
use opencode_api::error::Error;
use opencode_api::generated::{LocationRef, SessionAssetInfo};
use opencode_store::{AssetStatus, Changes, State, Touched};
use opencode_tui_ui::prompt_input::attach::data_uri;
use opentui::app::TaskHandle;

use super::model::{self, MediaItem};
use super::{checks, viewer};
use crate::prelude::*;
use crate::routes::session::{history, queued};

/// The sessions whose scans are kept, the least recently asked for going first.
const SESSIONS: usize = 8;
/// The files replies name that are checked at once.
const CHECKS: usize = 4;

/// The media of a message, by its id: `None` for a loaded message, whose media the store has.
type Group = (String, Option<Vec<MediaItem>>);

pub(crate) struct Scan {
    session: SessionID,
    /// The message of the revert staged when it started.
    boundary: Option<String>,
    /// The transcript window it started in, which a committed revert ends.
    incarnation: u64,
    /// The messages it met, newest first.
    groups: Vec<Group>,
    /// The newest message it met, never a prompt waiting in the inbox: the loaded messages after it came later.
    head: Option<String>,
    revert: Revert,
    /// The page to read next, from the newest without a cursor; `None` once all are read.
    next: Option<Option<(String, bool)>>,
    task: Option<TaskHandle>,
    /// The check of the videos loaded replies name.
    check: Option<TaskHandle>,
    /// `<leader>i` or a tile waits for the viewer, which opens at the item, if any, once the gallery holds it.
    open: Option<Option<MediaItem>>,
}

impl Drop for Scan {
    fn drop(&mut self) {
        for task in [self.task.take(), self.check.take()].into_iter().flatten() {
            task.abort();
        }
    }
}

/// [`history::Latest`]'s revert over every message, fed newest first: the staged revert's message and the messages
/// after it hide by position, as an id sorts nowhere in particular, and a session without that message hides none.
#[derive(Clone, Default)]
struct Revert {
    /// The boundary while it is still ahead.
    boundary: Option<String>,
    /// The groups past it, which show only if the session lacks it.
    held: Vec<Group>,
}

impl Revert {
    fn feed(&mut self, group: Group, kept: &mut Vec<Group>) {
        if self.boundary.as_ref() == Some(&group.0) {
            self.boundary = None;
            self.held.clear();
        } else if group.1.as_ref().is_none_or(|items| !items.is_empty()) {
            if self.boundary.is_some() { self.held.push(group) } else { kept.push(group) }
        }
    }

    /// Every message was fed.
    fn end(&mut self, kept: &mut Vec<Group>) {
        if self.boundary.take().is_some() {
            kept.append(&mut self.held);
        }
    }
}

impl Scan {
    fn new(state: &State, session: &SessionID) -> Self {
        let boundary = boundary(state, session);
        let revert = Revert { boundary: boundary.clone(), held: Vec::new() };
        let mut scan = Self {
            session: session.clone(),
            boundary,
            incarnation: state.incarnation(session),
            groups: Vec::new(),
            head: None,
            revert,
            next: Some(None),
            task: None,
            check: None,
            open: None,
        };
        if !history::reaches_tail(state, session) {
            return scan;
        }
        // The loaded messages, which keep their media in the store, lead to the older pages. The prompts waiting in the
        // inbox show from the store wherever they go.
        let pending: HashSet<&str> = state.pending(session).iter().map(|item| item.id()).collect();
        for id in state.messages(session).iter().map(SessionMessageInfo::id).filter(|id| !pending.contains(id)).rev() {
            scan.head.get_or_insert_with(|| id.to_owned());
            scan.revert.feed((id.to_owned(), None), &mut scan.groups);
        }
        scan.next = state.older_messages(session).map(|(cursor, asc)| Some((cursor.to_owned(), asc)));
        if scan.next.is_none() {
            scan.revert.end(&mut scan.groups);
        }
        scan
    }

    /// Whether it still holds for what the store has: the same revert and transcript window, the loaded messages it met
    /// still loaded, and none missed between its newest and the loaded ones.
    fn current(&self, state: &State) -> bool {
        let loaded: HashSet<&str> = state.messages(&self.session).iter().map(SessionMessageInfo::id).collect();
        let hidden = hidden(state, &self.session);
        let kept = |id: &String| loaded.contains(id.as_str());
        let shown = |id: &String| kept(id) && !hidden.contains(id);
        self.boundary == boundary(state, &self.session)
            && self.incarnation == state.incarnation(&self.session)
            && self.groups.iter().chain(&self.revert.held).all(|(id, items)| items.is_some() || kept(id))
            && (!history::reaches_tail(state, &self.session) || self.head.as_ref().is_none_or(shown))
    }

    /// Its gallery, with the store's media for the loaded messages and the prompts waiting in the inbox.
    fn items(&self, tui: &Tui, state: &State) -> Vec<MediaItem> {
        let live: Vec<(String, Vec<MediaItem>)> = loaded(tui, state, &self.session).collect();
        let (queued, location) = (queued::queued_ids(state, &self.session), location(state, &self.session));
        let unseen = |id: &str| {
            !queued.contains(id)
                && !live.iter().any(|(known, _)| known == id)
                && !self.groups.iter().any(|(met, _)| met == id)
        };
        let rows = history::pending_rows(state, &self.session).into_iter().rev().filter(|row| unseen(row.id()));
        let pending: Vec<(String, Vec<MediaItem>)> = rows
            .filter(|_| self.boundary.is_none())
            .map(|row| (row.id().to_owned(), model::message_media(&row, location.as_ref(), tui.startup.args.local)))
            .collect();
        arrange(&self.groups, self.head.as_deref(), self.boundary.as_deref(), &pending, &live)
    }
}

/// The gallery of a scan's `groups` around the `live` media of the loaded messages, with the `pending` prompts' last,
/// all fed newest first. The loaded messages lie together: the groups before the first loaded one are newer. With none
/// loaded, every group is older when they hold the scan's `head`, and newer when not, as the scan has yet to reach them.
/// A staged revert at `boundary` hides the loaded messages after it, and all of them when they lie after it: when it
/// is not among them and they hold no group the scan kept before it.
fn arrange(
    groups: &[Group],
    head: Option<&str>,
    boundary: Option<&str>,
    pending: &[(String, Vec<MediaItem>)],
    live: &[(String, Vec<MediaItem>)],
) -> Vec<MediaItem> {
    let loaded: HashSet<&str> = live.iter().map(|(id, _)| id.as_str()).collect();
    let window = groups.iter().position(|(id, _)| loaded.contains(id.as_str()));
    let split = match window {
        Some(at) => at,
        None if head.is_some_and(|head| loaded.contains(head)) => 0,
        None => groups.len(),
    };
    let shown: Vec<&Vec<MediaItem>> = match boundary {
        Some(boundary) if loaded.contains(boundary) => {
            live.iter().skip_while(|(id, _)| id != boundary).skip(1).map(|(_, items)| items).collect()
        }
        Some(_) if window.is_none() => Vec::new(),
        _ => live.iter().map(|(_, items)| items).collect(),
    };
    let unloaded = |(id, _): &&Group| !loaded.contains(id.as_str());
    let newer = groups[..split].iter().filter(unloaded).filter_map(|(_, items)| items.as_ref());
    let older = groups[split..].iter().filter(unloaded).filter_map(|(_, items)| items.as_ref());
    let newest_first: Vec<&Vec<MediaItem>> =
        pending.iter().map(|(_, items)| items).chain(newer).chain(shown).chain(older).collect();
    newest_first.into_iter().rev().flatten().cloned().collect()
}

/// Every image and video of `session`, in order, without the reverted and queued messages it hides: from the
/// `session_asset` index when loaded (plus pending steered prompts), otherwise from loaded messages and a legacy scan.
pub fn gallery(tui: &Tui, session: &SessionID) -> Vec<MediaItem> {
    tui.data.read(|state| match state.assets(session) {
        AssetStatus::Ready(assets, _) => indexed_items(tui, state, session, assets),
        _ => {
            let scans = tui.media.scans.borrow();
            match scans.iter().find(|scan| scan.session == *session && scan.current(state)) {
                Some(scan) => scan.items(tui, state),
                None => window(tui, state, session, usize::MAX),
            }
        }
    })
}

/// Whether `session` may show media: exact once `session_asset` is loaded; otherwise loaded media, unchecked reply
/// videos, a legacy scan hit, or unread pages.
pub(crate) fn has_media(tui: &Tui, session: &SessionID) -> bool {
    tui.data.read(|state| match state.assets(session) {
        AssetStatus::Ready(assets, _) => !indexed_items(tui, state, session, assets).is_empty(),
        _ => {
            let scans = tui.media.scans.borrow();
            !window(tui, state, session, 1).is_empty()
                || !unchecked(tui, state, session).is_empty()
                || match scans.iter().find(|scan| scan.session == *session && scan.current(state)) {
                    Some(scan) => scan.next.is_some() || scan.groups.iter().any(|(_, items)| items.is_some()),
                    None => state.has_more_messages(session) || state.has_newer_messages(session),
                }
        }
    })
}

/// Opens the viewer over the gallery of `session` at `item`, each file once. Uses `session_asset` lazily when available,
/// opening immediately on loaded media while the index syncs and falling back to the legacy page walker on `Unavailable`.
pub fn open_gallery(tui: &Rc<Tui>, session: &SessionID, item: Option<&MediaItem>) {
    // A tile of a message the gallery hides, such as a queued prompt, shows its own item at once: no page holds it.
    if let Some(item) = item.filter(|item| {
        let message = item.id.split(':').next().unwrap_or_default();
        tui.data.read(|state| hidden(state, session).contains(message))
    }) {
        return viewer::open(tui, vec![item.clone()], 0, viewer::Playback::default());
    }
    enum Mode {
        Ready(Vec<MediaItem>, bool),
        Load(Vec<MediaItem>),
        Legacy,
    }
    let mode = tui.data.read(|state| match state.assets(session) {
        AssetStatus::Ready(assets, refreshing) => Mode::Ready(indexed_items(tui, state, session, assets), refreshing),
        AssetStatus::Unavailable => Mode::Legacy,
        AssetStatus::Unloaded | AssetStatus::Loading => Mode::Load(window(tui, state, session, usize::MAX)),
    });
    match mode {
        Mode::Ready(gallery, refreshing) => {
            let found = holds(&gallery, item);
            if (gallery.is_empty() || !found) && refreshing {
                *tui.media.pending_open.borrow_mut() = Some((session.clone(), item.cloned()));
                return;
            }
            *tui.media.pending_open.borrow_mut() = None;
            if gallery.is_empty() {
                return tui.toasts.show(ToastOptions::new(Variant::Info, "No media in this session"));
            }
            let (items, index) = select_viewer_media(&gallery, item.filter(|_| found));
            open_viewer(tui, session, items, index, refreshing);
        }
        Mode::Load(loaded) => {
            let started = tui.data.asset_sync(session);
            if !loaded.is_empty() && holds(&loaded, item) {
                *tui.media.pending_open.borrow_mut() = None;
                let (items, index) = select_viewer_media(&loaded, item);
                open_viewer(tui, session, items, index, true);
            } else if started || tui.data.read(|state| matches!(state.assets(session), AssetStatus::Loading)) {
                *tui.media.pending_open.borrow_mut() = Some((session.clone(), item.cloned()));
            }
        }
        Mode::Legacy => {
            let gallery = gallery(tui, session);
            if gallery.is_empty() || !holds(&gallery, item) {
                return start(tui, session, Some(item.cloned()));
            }
            start(tui, session, None);
            let (items, index) = select_viewer_media(&gallery, item);
            open_viewer(tui, session, items, index, reading(tui, session));
        }
    }
}

/// Pushes indexed asset and pending-inbox updates into an open viewer or a pending `open_gallery` request.
pub(crate) fn sync(tui: &Tui, changes: &Changes) {
    let viewer = tui.media.viewer.borrow().clone().and_then(|viewer| viewer.session().map(|session| (viewer, session)));
    let pending = tui.media.pending_open.borrow().as_ref().map(|(session, _)| session.clone());
    if viewer.is_none() && pending.is_none() {
        return;
    }
    let Some(tui) = tui.weak().upgrade() else { return };
    let bits = Touched::ASSETS | Touched::PENDING;
    if let Some((viewer, session)) = viewer
        && changes.has(&session, bits)
    {
        sync_viewer(&tui, &viewer, &session, changes.has(&session, Touched::ASSETS));
    }
    if let Some(session) = pending
        && changes.has(&session, bits)
    {
        sync_pending(&tui, &session);
    }
}

fn sync_viewer(tui: &Rc<Tui>, viewer: &Rc<viewer::Viewer>, session: &SessionID, assets_changed: bool) {
    enum Action {
        Update(Vec<MediaItem>, bool),
        Fallback,
        ClearScanning,
    }
    let action = tui.data.read(|state| match state.assets(session) {
        AssetStatus::Ready(assets, refreshing) => {
            Some(Action::Update(indexed_items(tui, state, session, assets), refreshing))
        }
        AssetStatus::Unavailable if assets_changed => Some(Action::Fallback),
        AssetStatus::Unloaded if state.asset_error(session).is_some() => Some(Action::ClearScanning),
        _ => None,
    });
    match action {
        Some(Action::Update(gallery, refreshing)) => {
            let (items, _) = select_viewer_media(&gallery, None);
            viewer.update_items(tui, items, refreshing);
        }
        Some(Action::Fallback) => start(tui, session, None),
        Some(Action::ClearScanning) => {
            let (items, _) = select_viewer_media(&gallery(tui, session), None);
            viewer.update_items(tui, items, false);
        }
        None => {}
    }
}

fn sync_pending(tui: &Rc<Tui>, session: &SessionID) {
    if tui.media.viewer_open() || tui.dialogs.is_open() || !tui.rich_media() {
        *tui.media.pending_open.borrow_mut() = None;
        return;
    }
    if !matches!(&*tui.route(), Route::Session { id } if id == session) {
        return;
    }
    enum Outcome {
        Wait,
        Ready(Vec<MediaItem>, bool),
        Unavailable,
        Failed(String),
        Gone,
    }
    let outcome = tui.data.read(|state| match state.assets(session) {
        AssetStatus::Loading => Outcome::Wait,
        AssetStatus::Ready(assets, refreshing) => {
            Outcome::Ready(indexed_items(tui, state, session, assets), refreshing)
        }
        AssetStatus::Unavailable => Outcome::Unavailable,
        AssetStatus::Unloaded => match state.asset_error(session) {
            Some(error) => Outcome::Failed(error.tui_message()),
            None => Outcome::Gone,
        },
    });
    match outcome {
        Outcome::Wait => {}
        Outcome::Ready(gallery, refreshing) => {
            let target = tui.media.pending_open.borrow().as_ref().and_then(|(_, item)| item.clone());
            let found = holds(&gallery, target.as_ref());
            if (gallery.is_empty() || !found) && refreshing {
                return;
            }
            *tui.media.pending_open.borrow_mut() = None;
            if gallery.is_empty() {
                return tui.toasts.show(ToastOptions::new(Variant::Info, "No media in this session"));
            }
            let (items, index) = select_viewer_media(&gallery, target.as_ref().filter(|_| found));
            open_viewer(tui, session, items, index, refreshing);
        }
        Outcome::Unavailable => {
            let target = tui.media.pending_open.borrow_mut().take().and_then(|(_, item)| item);
            start(tui, session, Some(target));
        }
        Outcome::Failed(message) => {
            *tui.media.pending_open.borrow_mut() = None;
            tui.toasts.error(message);
        }
        Outcome::Gone => *tui.media.pending_open.borrow_mut() = None,
    }
}

fn indexed_items(tui: &Tui, state: &State, session: &SessionID, assets: &[SessionAssetInfo]) -> Vec<MediaItem> {
    let (location, local) = (location(state, session), tui.startup.args.local);
    let mut items = Vec::with_capacity(assets.len());
    for asset in assets {
        let Some(item) = model::from_asset(session, asset, location.as_ref(), local) else { continue };
        if let Some(ms) = asset.duration_ms.filter(|ms| ms.is_finite() && *ms > 0.0) {
            tui.media.note_duration(&item, Duration::from_secs_f64(ms / 1000.0));
        }
        items.push(item);
    }
    if boundary(state, session).is_none() {
        let queued = queued::queued_ids(state, session);
        for row in history::pending_rows(state, session) {
            if !queued.contains(row.id()) {
                items.extend(model::message_media(&row, location.as_ref(), local));
            }
        }
    }
    items
}

fn find_item(items: &[MediaItem], target: &MediaItem) -> Option<usize> {
    let source = model::media_source(target);
    items
        .iter()
        .position(|known| model::media_source(known) == source)
        .or_else(|| items.iter().position(|known| known.id == target.id))
}

fn select_viewer_media(gallery: &[MediaItem], target: Option<&MediaItem>) -> (Vec<MediaItem>, usize) {
    let (items, index) = model::viewer_media(gallery, target);
    let index = target.and_then(|target| find_item(&items, target)).unwrap_or(index);
    (items, index)
}

fn holds(gallery: &[MediaItem], item: Option<&MediaItem>) -> bool {
    item.is_none_or(|item| find_item(gallery, item).is_some())
}

fn open_viewer(tui: &Rc<Tui>, session: &SessionID, items: Vec<MediaItem>, index: usize, scanning: bool) {
    viewer::open(tui, items, index, viewer::Playback::default());
    let viewer = tui.media.viewer.borrow().clone();
    if let Some(viewer) = viewer {
        viewer.follow(session, scanning);
    }
}

/// Whether `session`'s asset index is syncing or a current legacy scan reads a page or checks videos.
fn reading(tui: &Tui, session: &SessionID) -> bool {
    tui.data.read(|state| match state.assets(session) {
        AssetStatus::Loading | AssetStatus::Ready(_, true) => true,
        AssetStatus::Ready(_, false) => false,
        AssetStatus::Unloaded | AssetStatus::Unavailable => {
            let scans = tui.media.scans.borrow();
            scans.iter().any(|scan| {
                scan.session == *session && (scan.task.is_some() || scan.check.is_some()) && scan.current(state)
            })
        }
    })
}

/// Reads on the pages of `session` a current scan has not, one at a time, and checks the videos loaded replies name.
/// `open`, when given, waits for the viewer to open once media turns up, or says there is none.
fn start(tui: &Rc<Tui>, session: &SessionID, open: Option<Option<MediaItem>>) {
    let current = tui
        .data
        .read(|state| tui.media.scans.borrow().iter().position(|scan| scan.session == *session && scan.current(state)));
    let mut scan = match current {
        Some(index) => tui.media.scans.borrow_mut().remove(index),
        None => {
            tui.media.scans.borrow_mut().retain(|scan| scan.session != *session);
            tui.data.read(|state| Scan::new(state, session))
        }
    };
    scan.open = open;
    if scan.check.is_none() {
        scan.check = check_loaded(tui, session);
    }
    let idle = scan.task.is_none();
    let mut scans = tui.media.scans.borrow_mut();
    scans.push(scan);
    if scans.len() > SESSIONS {
        scans.remove(0);
    }
    drop(scans);
    *tui.media.has_media.borrow_mut() = None;
    if idle {
        step(tui, session);
    }
    show(tui, session);
}

/// Stops reading pages and checking videos, as the route leaves the session or rich media goes off: asking again reads
/// on.
pub(crate) fn pause(tui: &Tui) {
    *tui.media.pending_open.borrow_mut() = None;
    for scan in tui.media.scans.borrow_mut().iter_mut() {
        scan.open = None;
        for task in [scan.task.take(), scan.check.take()].into_iter().flatten() {
            task.abort();
        }
    }
}

/// Reads the next page of the scan of `session`, if any is left.
fn step(tui: &Rc<Tui>, session: &SessionID) {
    let mut scans = tui.media.scans.borrow_mut();
    let Some(scan) = scans.iter_mut().find(|scan| scan.session == *session) else { return };
    let Some(cursor) = scan.next.clone() else { return };
    // A scan the store has moved past, as when the window dropped messages it met, starts over.
    if !tui.data.read(|state| scan.current(state)) {
        let open = scan.open.take();
        drop(scans);
        return start(tui, session, open);
    }
    let place = Place {
        location: tui.data.read(|state| location(state, session)),
        local: tui.startup.args.local,
        home: super::mentioned(tui, &|_, _| false).home.map(str::to_owned),
        known: checks::found_files(tui),
    };
    let client = tui.data.remote().media().clone();
    let read = read(client, session.clone(), cursor, scan.revert.clone(), place);
    let session = session.clone();
    scan.task = Some(tui.app.spawn(read, bind!(tui, |tui, _, result| merge(&tui, &session, result))));
}

/// Where the session is, and the files replies name that are known to exist.
struct Place {
    location: Option<LocationRef>,
    local: bool,
    home: Option<String>,
    known: HashSet<String>,
}

/// What a page added: the groups it kept, its newest message, the revert after it, the next page, and the files its
/// replies name that turned out to exist.
struct Page {
    groups: Vec<Group>,
    head: Option<String>,
    revert: Revert,
    next: Option<(String, bool)>,
    found: Vec<String>,
}

/// Reads the page at `cursor` into groups that keep no inline bytes.
async fn read(
    client: Client,
    session: SessionID,
    cursor: Option<(String, bool)>,
    mut revert: Revert,
    place: Place,
) -> Result<Page, Error> {
    let (messages, next) = history::page(&client, &session, cursor, None).await?;
    let (location, home) = (place.location.as_ref(), place.home.as_deref());
    // The videos replies name are checked first, so that a group holds those that exist.
    let found = match location {
        Some(location) => {
            let named = std::sync::Mutex::new(HashSet::new());
            let ask = |file: &str, _: &LocationRef| {
                if !place.known.contains(file) {
                    named.lock().unwrap_or_else(|poison| poison.into_inner()).insert(file.to_owned());
                }
                false
            };
            for reply in messages.iter().filter_map(|message| match message {
                SessionMessageInfo::Assistant(reply) => Some(reply),
                _ => None,
            }) {
                model::reply_media(reply, location, &model::Mentioned { home, exists: &ask });
            }
            let named = named.into_inner().unwrap_or_else(|poison| poison.into_inner());
            let answers = check(&client, named, location, place.local).await;
            answers.into_iter().filter_map(|(file, found)| found.then_some(file)).collect()
        }
        None => Vec::new(),
    };
    let exists = |file: &str, _: &LocationRef| place.known.contains(file) || found.iter().any(|known| known == file);
    let mentioned = model::Mentioned { home, exists: &exists };
    let mut groups = Vec::new();
    for message in &messages {
        let media = model::message_media(message, location, place.local);
        let mut items: Vec<MediaItem> = media.into_iter().map(|item| compact(&session, item)).collect();
        if let (SessionMessageInfo::Assistant(reply), Some(location)) = (message, location) {
            items.extend(model::reply_media(reply, location, &mentioned));
        }
        revert.feed((message.id().to_owned(), Some(items)), &mut groups);
    }
    let head = messages.first().map(|message| message.id().to_owned());
    Ok(Page { groups, head, revert, next, found })
}

/// `item` without the bytes of a data URI, which its message keeps.
fn compact(session: &SessionID, item: MediaItem) -> MediaItem {
    match item.uri.starts_with("data:").then(|| data_uri(&item.uri)).flatten() {
        Some(bytes) => MediaItem { uri: model::lazy_uri(&session.0, &bytes).into(), ..item },
        None => item,
    }
}

/// Whether each of `files` exists, a few checked at a time, leaving out those the server gave no answer for.
async fn check(client: &Client, files: HashSet<String>, location: &LocationRef, local: bool) -> Vec<(String, bool)> {
    futures_util::stream::iter(files)
        .map(|file| {
            let exists = checks::server_file_exists(client.clone(), file.clone(), location.clone(), local);
            async move { exists.await.ok().map(|found| (file, found)) }
        })
        .buffer_unordered(CHECKS)
        .filter_map(std::future::ready)
        .collect()
        .await
}

/// The videos the loaded replies of `session` name that no check has answered for.
fn unchecked(tui: &Tui, state: &State, session: &SessionID) -> HashSet<String> {
    let Some(location) = location(state, session) else { return HashSet::new() };
    let named = RefCell::new(HashSet::new());
    let ask = |file: &str, _: &LocationRef| {
        if !checks::known(tui, file) {
            named.borrow_mut().insert(file.to_owned());
        }
        false
    };
    for message in state.messages(session) {
        if let SessionMessageInfo::Assistant(reply) = message {
            model::reply_media(reply, &location, &super::mentioned(tui, &ask));
        }
    }
    named.into_inner()
}

/// Checks the videos loaded replies name that no check has answered for: a reply checks its own only while it shows.
fn check_loaded(tui: &Rc<Tui>, session: &SessionID) -> Option<TaskHandle> {
    let (named, location) = tui.data.read(|state| Some((unchecked(tui, state, session), location(state, session)?)))?;
    if named.is_empty() {
        return None;
    }
    let (client, local, session) = (tui.data.client().clone(), tui.startup.args.local, session.clone());
    let task = tui.app.spawn(
        async move { check(&client, named, &location, local).await },
        bind!(tui, |tui, _, answers| {
            let mut scans = tui.media.scans.borrow_mut();
            if let Some(scan) = scans.iter_mut().find(|scan| scan.session == session) {
                scan.check = None;
            }
            drop(scans);
            for (file, exists) in answers {
                checks::note(&tui, file, exists);
            }
            *tui.media.has_media.borrow_mut() = None;
            show(&tui, &session);
        }),
    );
    Some(task)
}

/// Takes in the page a step of the scan of `session` read, and reads the next.
fn merge(tui: &Rc<Tui>, session: &SessionID, result: Result<Page, Error>) {
    let mut scans = tui.media.scans.borrow_mut();
    let Some(scan) = scans.iter_mut().find(|scan| scan.session == *session) else { return };
    scan.task = None;
    let page = match result {
        Ok(page) => page,
        // Asking again reads on from this page.
        Err(error) => {
            let open = scan.open.take().is_some();
            drop(scans);
            if open {
                tui.toasts.error(error.tui_message());
            } else {
                log::warn!("media scan: {error}");
            }
            return show(tui, session);
        }
    };
    scan.groups.extend(page.groups);
    scan.head = scan.head.take().or(page.head);
    scan.revert = page.revert;
    scan.next = page.next.map(Some);
    if scan.next.is_none() {
        scan.revert.end(&mut scan.groups);
    }
    drop(scans);
    for file in page.found {
        checks::note(tui, file, true);
    }
    *tui.media.has_media.borrow_mut() = None;
    step(tui, session);
    show(tui, session);
}

/// Shows what is known of the gallery of `session`: in the viewer that follows it, or in one that waits to open.
fn show(tui: &Rc<Tui>, session: &SessionID) {
    let viewer = tui.media.viewer.borrow().clone();
    if let Some(viewer) = viewer.filter(|viewer| viewer.follows(session)) {
        let (items, _) = model::viewer_media(&gallery(tui, session), None);
        return viewer.update_items(tui, items, reading(tui, session));
    }
    let mut scans = tui.media.scans.borrow_mut();
    let Some(scan) = scans.iter_mut().find(|scan| scan.session == *session && scan.open.is_some()) else { return };
    // Another viewer or a dialog took the screen, or rich media went off: nothing waits any more.
    if tui.media.viewer_open() || tui.dialogs.is_open() || !tui.rich_media() {
        scan.open = None;
        return;
    }
    let target = scan.open.clone().flatten();
    drop(scans);
    if !matches!(&*tui.route(), Route::Session { id } if id == session) {
        return;
    }
    let gallery = gallery(tui, session);
    let found = holds(&gallery, target.as_ref());
    if (gallery.is_empty() || !found) && reading(tui, session) {
        return;
    }
    for scan in tui.media.scans.borrow_mut().iter_mut().filter(|scan| scan.session == *session) {
        scan.open = None;
    }
    if gallery.is_empty() {
        return tui.toasts.show(ToastOptions::new(Variant::Info, "No media in this session"));
    }
    let (items, index) = select_viewer_media(&gallery, target.as_ref().filter(|_| found));
    open_viewer(tui, session, items, index, reading(tui, session));
}

/// The media of the loaded messages of `session`, as far as `limit` messages with some from the newest.
fn window(tui: &Tui, state: &State, session: &SessionID, limit: usize) -> Vec<MediaItem> {
    let mut revert = Revert { boundary: boundary(state, session), held: Vec::new() };
    let mut kept = Vec::new();
    for (id, items) in loaded(tui, state, session) {
        revert.feed((id, Some(items)), &mut kept);
        if kept.len() == limit {
            break;
        }
    }
    if !state.has_more_messages(session) && !state.has_newer_messages(session) {
        revert.end(&mut kept);
    }
    kept.into_iter().rev().flat_map(|(_, items)| items.unwrap_or_default()).collect()
}

/// The media of each loaded message of `session` the transcript shows, newest first.
fn loaded<'a>(
    tui: &'a Tui,
    state: &'a State,
    session: &SessionID,
) -> impl Iterator<Item = (String, Vec<MediaItem>)> + 'a {
    let (location, hidden, local) = (location(state, session), hidden(state, session), tui.startup.args.local);
    let messages = state.messages(session).iter().rev().filter(move |message| !hidden.contains(message.id()));
    messages.map(move |message| {
        let mut items = model::message_media(message, location.as_ref(), local);
        if let (SessionMessageInfo::Assistant(reply), Some(location)) = (message, location.as_ref()) {
            let found = |file: &str, _: &LocationRef| checks::found(tui, file);
            let mentioned = super::mentioned(tui, &found);
            items.extend(model::reply_media(reply, location, &mentioned));
        }
        (message.id().to_owned(), items)
    })
}

/// The prompts waiting in the inbox the transcript hides: the queued ones, or all while a revert is staged.
fn hidden(state: &State, session: &SessionID) -> HashSet<String> {
    match boundary(state, session) {
        Some(_) => state.pending(session).iter().map(|item| item.id().to_owned()).collect(),
        None => queued::queued_ids(state, session),
    }
}

fn boundary(state: &State, session: &SessionID) -> Option<String> {
    state.session(session)?.revert.as_ref().map(|revert| revert.message_id.0.clone())
}

fn location(state: &State, session: &SessionID) -> Option<LocationRef> {
    state.session(session).map(|info| LocationRef { directory: info.location.directory.clone(), workspace_id: None })
}

#[cfg(test)]
mod tests {
    use super::super::model::{MediaItem, MediaKind, viewer_media};

    fn image(id: &str) -> MediaItem {
        let kind = MediaKind::Image;
        MediaItem {
            id: id.into(),
            kind,
            mime: "image/png".into(),
            uri: id.into(),
            name: None,
            path: None,
            source: None,
            location: None,
        }
    }

    /// The loaded messages keep their place among the groups: one the scan met without media, which has some now, stays
    /// after them, and a waiting prompt comes last.
    #[test]
    fn the_window_keeps_its_place_among_the_groups() {
        let live = |id: &str| (id.to_owned(), vec![image(id)]);
        let groups = [("msg_1".to_owned(), Some(vec![image("msg_1")]))];
        let items = super::arrange(&groups, Some("msg_3"), None, &[live("row")], &[live("msg_4"), live("msg_3")]);
        assert_eq!(items.into_iter().map(|item| item.id).collect::<Vec<_>>(), ["msg_1", "msg_3", "msg_4", "row"]);
    }

    /// An inline image and the compact item of its bytes on an unloaded page are one file.
    #[test]
    fn an_image_is_one_file_loaded_or_not() {
        let inline = MediaItem { uri: "data:image/png;base64,iVBORw0KGgo=".into(), ..image("msg_1:file:0") };
        let compact = super::compact(&"ses:a".into(), MediaItem { id: "msg_2:file:0".into(), ..inline.clone() });
        assert_eq!(viewer_media(&[inline, compact], None).0.len(), 1);
    }

    /// A staged revert hides its message and those fed before it, by position: `msg_5` sorts after `msg_1` and stays.
    #[test]
    fn a_revert_hides_by_position() {
        for (boundary, end, shown) in
            [("msg_1", false, &["msg_5"][..]), ("gone", false, &[]), ("gone", true, &["msg_9", "msg_1", "msg_5"])]
        {
            let (mut revert, mut kept) =
                (super::Revert { boundary: Some(boundary.into()), held: Vec::new() }, Vec::new());
            ["msg_9", "msg_1", "msg_5"].iter().for_each(|id| revert.feed(((*id).into(), None), &mut kept));
            if end {
                revert.end(&mut kept);
            }
            assert_eq!(kept.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), shown);
        }
    }
}
