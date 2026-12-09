//! The media of a whole session (`<leader>i`, and a tile's viewer) beyond its loaded messages: the pages they leave
//! out, read newest first in the background and kept for the last few sessions. An inline file of an unloaded message
//! keeps the hash of its bytes rather than the bytes ([`model::lazy_uri`]), which [`super::files`] reads back from the
//! message once shown.

use std::collections::HashSet;

use futures_util::StreamExt;
use opencode_api::client::Client;
use opencode_api::error::Error;
use opencode_api::generated::LocationRef;
use opencode_store::State;
use opencode_ui::prompt_input::attach::data_uri;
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
    /// The messages it met, newest first.
    groups: Vec<Group>,
    /// The newest message it met: the loaded messages after it came later.
    head: Option<String>,
    revert: Revert,
    /// The page to read next, from the newest without a cursor; `None` once all are read.
    next: Option<Option<(String, bool)>>,
    /// The prompts waiting in the inbox, newest first, which come before the newest page.
    rows: Vec<SessionMessageInfo>,
    task: Option<TaskHandle>,
    /// `<leader>i` found no media loaded: the viewer opens once a page shows some.
    open: bool,
}

impl Drop for Scan {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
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
            groups: Vec::new(),
            head: None,
            revert,
            next: Some(None),
            rows: Vec::new(),
            task: None,
            open: false,
        };
        if !history::reaches_tail(state, session) {
            if scan.boundary.is_none() {
                let queued = queued::queued_ids(state, session);
                let rows = history::pending_rows(state, session).into_iter().rev();
                scan.rows = rows.filter(|row| !queued.contains(row.id())).collect();
            }
            return scan;
        }
        // The loaded messages, which keep their media in the store, lead to the older pages.
        let hidden = hidden(state, session);
        for id in state.messages(session).iter().map(SessionMessageInfo::id).filter(|id| !hidden.contains(*id)).rev() {
            scan.head.get_or_insert_with(|| id.to_owned());
            scan.revert.feed((id.to_owned(), None), &mut scan.groups);
        }
        scan.next = state.older_messages(session).map(|(cursor, asc)| Some((cursor.to_owned(), asc)));
        if scan.next.is_none() {
            scan.revert.end(&mut scan.groups);
        }
        scan
    }

    /// Whether it still holds for what the store has: the same revert, the loaded messages it met still loaded, and
    /// none missed between its newest and the loaded ones.
    fn current(&self, state: &State) -> bool {
        let loaded: HashSet<&str> = state.messages(&self.session).iter().map(SessionMessageInfo::id).collect();
        let kept = |id: &String| loaded.contains(id.as_str());
        self.boundary == boundary(state, &self.session)
            && self.groups.iter().chain(&self.revert.held).all(|(id, items)| items.is_some() || kept(id))
            && (!history::reaches_tail(state, &self.session) || self.head.as_ref().is_none_or(kept))
    }

    /// Its gallery: the media of the messages it met, as the store has it for a loaded one, after the loaded messages
    /// it has yet to reach and before those that came after it.
    fn items(&self, tui: &Tui, state: &State) -> Vec<MediaItem> {
        let live: Vec<(String, Vec<MediaItem>)> = loaded(tui, state, &self.session).collect();
        let media: HashMap<&str, &Vec<MediaItem>> = live.iter().map(|(id, items)| (id.as_str(), items)).collect();
        let met: HashSet<&str> = self.groups.iter().map(|(id, _)| id.as_str()).collect();
        let split = match &self.head {
            Some(head) => live.iter().position(|(id, _)| id == head).unwrap_or(0),
            None => live.len(),
        };
        // The loaded messages before the staged revert show where the scan has not reached them yet.
        let mut revert = Revert { boundary: self.boundary.clone(), held: Vec::new() };
        let mut before = Vec::new();
        for (id, _) in &live {
            revert.feed((id.clone(), None), &mut before);
        }
        let before: HashSet<String> = before.into_iter().map(|(id, _)| id).collect();
        let unmet = |(id, _): &&(String, Vec<MediaItem>)| !met.contains(id.as_str());
        let newer = live[..split].iter().filter(|_| self.boundary.is_none()).filter(unmet);
        let scanned = self.groups.iter().filter_map(|(id, items)| media.get(id.as_str()).copied().or(items.as_ref()));
        let older = live[split..].iter().filter(|(id, _)| before.contains(id)).filter(unmet);
        let newest_first: Vec<&Vec<MediaItem>> =
            newer.map(|(_, items)| items).chain(scanned).chain(older.map(|(_, items)| items)).collect();
        newest_first.into_iter().rev().flatten().cloned().collect()
    }
}

/// Every image and video of `session`, in order, without the reverted and queued messages it hides: of its loaded
/// messages, and of the pages a current scan read around them.
pub fn gallery(tui: &Tui, session: &SessionID) -> Vec<MediaItem> {
    tui.data.read(|state| {
        let scans = tui.media.scans.borrow();
        match scans.iter().find(|scan| scan.session == *session && scan.current(state)) {
            Some(scan) => scan.items(tui, state),
            None => window(tui, state, session, usize::MAX),
        }
    })
}

/// Whether `session` may show media: its loaded messages show some, a scan found some, or pages no scan has read are
/// left.
pub(crate) fn has_media(tui: &Tui, session: &SessionID) -> bool {
    tui.data.read(|state| {
        let scans = tui.media.scans.borrow();
        !window(tui, state, session, 1).is_empty()
            || match scans.iter().find(|scan| scan.session == *session && scan.current(state)) {
                Some(scan) => scan.next.is_some() || scan.groups.iter().any(|(_, items)| items.is_some()),
                None => state.has_more_messages(session) || state.has_newer_messages(session),
            }
    })
}

/// Opens the viewer over the gallery of `session` at `item`, each file once, with what it has, and reads the pages it
/// lacks behind it. With no media loaded, the viewer opens once a page shows some.
pub fn open_gallery(tui: &Rc<Tui>, session: &SessionID, item: Option<&MediaItem>) {
    let (items, index) = model::viewer_media(&gallery(tui, session), item);
    start(tui, session, items.is_empty());
    open_viewer(tui, session, items, index);
}

fn open_viewer(tui: &Rc<Tui>, session: &SessionID, items: Vec<MediaItem>, index: usize) {
    viewer::open(tui, items, index, viewer::Playback::default());
    let viewer = tui.media.viewer.borrow().clone();
    if let Some(viewer) = viewer {
        viewer.follow(session, reading(tui, session));
    }
}

fn reading(tui: &Tui, session: &SessionID) -> bool {
    tui.media.scans.borrow().iter().any(|scan| scan.session == *session && scan.next.is_some())
}

/// Reads on the pages of `session` a current scan has not, one at a time; `open` opens the viewer once media turns
/// up, or says there is none.
fn start(tui: &Rc<Tui>, session: &SessionID, open: bool) {
    let current = tui
        .data
        .read(|state| tui.media.scans.borrow().iter().position(|scan| scan.session == *session && scan.current(state)));
    let mut scan = match current {
        Some(index) => tui.media.scans.borrow_mut().remove(index),
        None => {
            tui.media.scans.borrow_mut().retain(|scan| scan.session != *session);
            check_loaded(tui, session);
            tui.data.read(|state| Scan::new(state, session))
        }
    };
    scan.open |= open;
    let idle = scan.task.is_none();
    let mut scans = tui.media.scans.borrow_mut();
    scans.push(scan);
    if scans.len() > SESSIONS {
        scans.remove(0);
    }
    drop(scans);
    *tui.media.has_media.borrow_mut() = None;
    show(tui, session);
    if idle {
        step(tui, session);
    }
}

/// Stops reading pages, as the route leaves the session: asking again reads on.
pub(crate) fn pause(tui: &Tui) {
    for scan in tui.media.scans.borrow_mut().iter_mut() {
        scan.open = false;
        if let Some(task) = scan.task.take() {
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
        let open = scan.open;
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
    let read = read(client, session.clone(), cursor, scan.rows.clone(), scan.revert.clone(), place);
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

/// Reads the page at `cursor`, after `rows`, into groups that keep no inline bytes.
async fn read(
    client: Client,
    session: SessionID,
    cursor: Option<(String, bool)>,
    rows: Vec<SessionMessageInfo>,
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
            check(&client, named, location, place.local).await
        }
        None => Vec::new(),
    };
    let exists = |file: &str, _: &LocationRef| place.known.contains(file) || found.iter().any(|known| known == file);
    let mentioned = model::Mentioned { home, exists: &exists };
    let mut groups = Vec::new();
    for row in &rows {
        revert.feed((row.id().to_owned(), Some(model::message_media(row, location, place.local))), &mut groups);
    }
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

/// The `files` that exist, a few checked at a time.
async fn check(client: &Client, files: HashSet<String>, location: &LocationRef, local: bool) -> Vec<String> {
    futures_util::stream::iter(files)
        .map(|file| {
            let exists = checks::server_file_exists(client.clone(), file.clone(), location.clone(), local);
            async move { exists.await.is_ok_and(|found| found).then_some(file) }
        })
        .buffer_unordered(CHECKS)
        .filter_map(std::future::ready)
        .collect()
        .await
}

/// Checks the videos the loaded replies name that no check has found: a reply checks its own only while it shows.
fn check_loaded(tui: &Rc<Tui>, session: &SessionID) {
    let named = tui.data.read(|state| {
        let location = location(state, session)?;
        let named = RefCell::new(HashSet::new());
        let ask = |file: &str, _: &LocationRef| {
            if !checks::found(tui, file) {
                named.borrow_mut().insert(file.to_owned());
            }
            false
        };
        for message in state.messages(session) {
            if let SessionMessageInfo::Assistant(reply) = message {
                model::reply_media(reply, &location, &super::mentioned(tui, &ask));
            }
        }
        Some((named.into_inner(), location)).filter(|(named, _)| !named.is_empty())
    });
    let Some((named, location)) = named else { return };
    let (client, local, session) = (tui.data.client().clone(), tui.startup.args.local, session.clone());
    tui.app.spawn(
        async move { check(&client, named, &location, local).await },
        bind!(tui, |tui, _, found| {
            for file in found {
                checks::note_found(&tui, file);
            }
            *tui.media.has_media.borrow_mut() = None;
            show(&tui, &session);
        }),
    );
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
            let open = std::mem::take(&mut scan.open);
            drop(scans);
            return if open { tui.toasts.error(error.tui_message()) } else { log::warn!("media scan: {error}") };
        }
    };
    scan.groups.extend(page.groups);
    scan.head = scan.head.take().or(page.head);
    scan.revert = page.revert;
    scan.rows.clear();
    scan.next = page.next.map(Some);
    if scan.next.is_none() {
        scan.revert.end(&mut scan.groups);
    }
    drop(scans);
    for file in page.found {
        checks::note_found(tui, file);
    }
    *tui.media.has_media.borrow_mut() = None;
    show(tui, session);
    step(tui, session);
}

/// Shows what is known of the gallery of `session`: in the viewer that follows it, or in one `<leader>i` waits for.
fn show(tui: &Rc<Tui>, session: &SessionID) {
    let viewer = tui.media.viewer.borrow().clone();
    if let Some(viewer) = viewer.filter(|viewer| viewer.follows(session)) {
        let (items, _) = model::viewer_media(&gallery(tui, session), None);
        return viewer.update_items(tui, items, reading(tui, session));
    }
    let waiting = tui.media.scans.borrow().iter().any(|scan| scan.session == *session && scan.open);
    let routed = matches!(&*tui.route(), Route::Session { id } if id == session);
    if !waiting || !routed || tui.media.viewer_open() || tui.dialogs.is_open() {
        return;
    }
    let (items, index) = model::viewer_media(&gallery(tui, session), None);
    if items.is_empty() && reading(tui, session) {
        return;
    }
    for scan in tui.media.scans.borrow_mut().iter_mut().filter(|scan| scan.session == *session) {
        scan.open = false;
    }
    if items.is_empty() {
        return tui.toasts.show(ToastOptions::new(Variant::Info, "No media in this session"));
    }
    open_viewer(tui, session, items, index);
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
