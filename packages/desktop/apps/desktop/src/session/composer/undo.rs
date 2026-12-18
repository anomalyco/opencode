//! One way back for what the app lets a person throw away, beyond Desktop (which has none of
//! these): a draft tab closed with words or files in it, a window closed with its tabs, a session
//! archived or deleted, a server removed, a tab snoozed. Each is offered back for as long as its toast shows (8 s,
//! held while the pointer is on it): its `Undo` runs the inverse. Each is done at once, as
//! Desktop does it, except a delete, which the server can't undo: it's only hidden until the toast
//! goes, sent then (at once when the app quits), and Undo shows it again. A closed draft tab and a
//! closed window stay reopenable after the toast (⇧⌘T, Reopen closed window), across a restart
//! too; archives stay for ⌘Z and ⇧⌘Z a while longer (`archive_trail`), and archives made while
//! their toast shows join it; the others' way back ends with their toast.
//!
//! One machine for every window's offers: an offer lives exactly as long as its toast.

use opencode_kit::servers::ServerKey;
use rune::{KeyEvent, Tx};

use crate::App;
use crate::archive_trail::{self, Archived, Batch, TabWas};

/// How long an offer's toast shows.
pub const SECS: f64 = 8.0;

/// What an offer puts back.
#[derive(Clone, Debug)]
pub(crate) enum Undoable {
    /// Draft tab `draft`, closed: it reopens in its place with everything in it.
    DraftTab { draft: String },
    /// Window `id`, closed while others stayed: it opens again with its tabs and drafts.
    #[cfg(not(target_arch = "wasm32"))]
    Window { id: String },
    /// Sessions archived while one toast showed: they come back, with their tabs. The batch is
    /// `archive_trail`'s, named by the toast's id.
    Archived,
    /// A server added by address, removed: it's listed again where it was, password and all.
    Server { server: crate::servers::Server, index: usize },
    /// Session `session` on `server` and its subagents (`hidden`), deleted: off the list and
    /// tabs at once, the delete sent only when the toast goes (`session_menu::delete`). Undo
    /// lists them again and restores any hidden tabs (`tabs`).
    Deleted {
        server: ServerKey,
        session: String,
        hidden: Vec<opencode_kit::model::SessionInfo>,
        tabs: Vec<crate::session_menu::DeletedTab>,
    },
    /// A queued prompt of `session` on `server`, removed: it goes back into the queue where it
    /// was (into the composer once the session's turn has ended).
    Unqueued { server: ServerKey, session: String, removed: opencode_feature_inbox::queue::Removed },
    /// A comment box closed with words in it (`what` says which): it opens again with them.
    Comment(crate::line_comments::Discarded),
    /// Side tab sections as they were before one was removed: they come back, tabs and all.
    Sections(Box<crate::tabs::sections::Doc>),
    /// Several sessions deleted at once (`tabs::sections::delete`, sidebar bulk delete), each on
    /// its server with its subagents and hidden tabs: as `Deleted`, sent only when the toast goes.
    DeletedMany(Vec<crate::session_menu::DeletedEntry>),
    /// Tab `uid`, snoozed (`tabs::snooze`): it comes back in its place, shown if it was.
    Snoozed { uid: String, shown: bool },
}

impl Undoable {
    /// Done only when its toast goes, not when it's offered.
    fn deferred(&self) -> bool {
        matches!(self, Undoable::Deleted { .. } | Undoable::DeletedMany(_))
    }
}

/// One offer: `what` goes back if toast `toast`'s Undo is pressed.
#[derive(Debug)]
struct Offer {
    toast: u64,
    what: Undoable,
}

#[derive(Default)]
pub(crate) struct Undos {
    offers: Vec<Offer>,
    /// The archives ⌘Z and ⇧⌘Z walk through.
    trail: archive_trail::Trail,
}

/// Who made an archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum By {
    /// A person (or the app for them): it starts a new line, so ⇧⌘Z has nothing to redo.
    Person,
    /// ⇧⌘Z, archiving an undone batch again: what's left to redo stays.
    Redo,
}

pub(crate) enum Event {
    /// `what` was done and toast `toast` offers it back.
    Offered { toast: u64, what: Undoable },
    /// The toast went (its time ran out, it was dismissed or replaced): what was done stays done.
    ToastClosed(u64),
    /// Its Undo was pressed.
    UndoPressed(u64),
}

pub(crate) enum Effect {
    /// Put `what` back.
    Run(Undoable),
    /// Do `what` now: its toast went, was replaced in place, or the app quits while it was waiting.
    Commit(Undoable),
}

/// Offers in flight at most; older ones' toasts are gone by then anyway.
const MAX: usize = 8;

impl Undos {
    pub(crate) fn step(&mut self, event: Event) -> Option<Effect> {
        match event {
            Event::Offered { toast, what } => {
                // `status_toast::show` updates a matching toast in place without closing it,
                // reusing its id. Replacing a pending deferred offer (e.g. consecutive session
                // deletes) must commit the previous one rather than dropping it while its
                // sessions remain hidden.
                let at = self.offers.iter().position(|o| o.toast == toast);
                let replaced = at.map(|i| self.offers.remove(i).what).filter(Undoable::deferred);
                self.offers.push(Offer { toast, what });
                // Kept by count only while nothing waits on them: a deferred one goes when its toast does.
                let over = self.offers.len().saturating_sub(MAX);
                let mut dropped = 0;
                self.offers.retain(|o| {
                    let drop = dropped < over && !o.what.deferred();
                    dropped += usize::from(drop);
                    !drop
                });
                replaced.map(Effect::Commit)
            }
            Event::ToastClosed(toast) => {
                let at = self.offers.iter().position(|o| o.toast == toast)?;
                let offer = self.offers.remove(at);
                offer.what.deferred().then_some(Effect::Commit(offer.what))
            }
            Event::UndoPressed(toast) => {
                let at = self.offers.iter().position(|o| o.toast == toast)?;
                Some(Effect::Run(self.offers.remove(at).what))
            }
        }
    }

    /// Whether toast `toast` offers something back.
    pub(crate) fn offers(&self, toast: u64) -> bool {
        self.offers.iter().any(|o| o.toast == toast)
    }
}

/// `what` was just done: a toast titled `title` offers it back. A run with no server to undo
/// against (a story, a fixture) offers nothing and does a deferred `what` at once.
pub(crate) fn offer(s: &mut App, title: &str, what: Undoable) {
    let _ = offer_tracked(s, title, what);
}

fn record_offer(s: &mut App, toast: u64, what: Undoable) {
    if let Some(Effect::Commit(prev)) = s.composer_ext.undos.step(Event::Offered { toast, what }) {
        commit(s, prev, &mut Tx::default());
    }
}

/// Like [`offer`], returning the toast id when a toast was posted so a keyboard undo stack can
/// dismiss it if ⌘Z runs first.
pub(crate) fn offer_tracked(s: &mut App, title: &str, what: Undoable) -> Option<u64> {
    if !s.live() {
        commit(s, what, &mut Tx::default());
        return None;
    }
    let toast = crate::status_toast::undoable(s, title);
    if toast == 0 {
        commit(s, what, &mut Tx::default());
        return None;
    }
    record_offer(s, toast, what);
    Some(toast)
}

/// Drops a pending non-deferred offer and closes its toast after keyboard ⌘Z handled it.
pub(crate) fn dismiss_offer(s: &mut App, toast: u64) {
    let _ = s.composer_ext.undos.step(Event::ToastClosed(toast));
    crate::status_toast::dismiss_id(s, toast);
}

/// [`offer`] in every run, a story's too: for what is done at once and put back without a
/// server.
pub(crate) fn offer_now(s: &mut App, title: &str, what: Undoable) {
    debug_assert!(!what.deferred());
    let toast = crate::status_toast::undoable(s, title);
    if toast != 0 {
        record_offer(s, toast, what);
    }
}

/// `session` was just archived (`by`), having shown as `was`: the toast offering the newest
/// archives back counts it in while it shows, else a toast of its own offers it. A story's
/// archive, which goes nowhere, is offered too (its Undo puts it back in the story); a fixture's
/// isn't.
pub(crate) fn archived(s: &mut App, session: Archived, was: TabWas, by: By) {
    if !s.live() && s.fixture_run.stage.is_none() {
        return;
    }
    let open = s.composer_ext.undos.trail.newest().map(|(t, _)| t).filter(|t| s.composer_ext.undos.offers(*t));
    let toast = open.unwrap_or_else(|| {
        let toast = crate::status_toast::undoable(s, &archived_title(1));
        if toast != 0 {
            record_offer(s, toast, Undoable::Archived);
        }
        toast
    });
    let now = *s.clock;
    let event = archive_trail::Event::Archived { toast, session, was, redo: by == By::Redo, now };
    if let Some(archive_trail::Effect::Count { count, .. }) = s.composer_ext.undos.trail.step(event)
        && open.is_some()
    {
        crate::status_toast::retitle(s, toast, &archived_title(count), SECS);
    }
}

fn archived_title(count: usize) -> String {
    match count {
        1 => opencode_i18n::t!("rune.undo.sessionArchived").to_owned(),
        _ => opencode_i18n::t!("rune.undo.sessionsArchived", count = count),
    }
}

/// The archive of `session` on `server` didn't hold (its server refused it): it leaves its
/// batch, and a batch left with nothing goes, with its toast.
pub(crate) fn withdraw_archived(s: &mut App, server: &ServerKey, session: &str) {
    let refused = archive_trail::Event::Refused((server.clone(), session.to_owned()));
    let Some(archive_trail::Effect::Count { toast, count }) = s.composer_ext.undos.trail.step(refused) else { return };
    if count > 0 {
        crate::status_toast::retitle(s, toast, &archived_title(count), SECS);
        return;
    }
    let _ = s.composer_ext.undos.step(Event::ToastClosed(toast));
    crate::status_toast::dismiss_id(s, toast);
}

/// Toast `toast`'s Undo.
pub(crate) fn pressed(s: &mut App, toast: u64, tx: &mut Tx) {
    let Some(Effect::Run(what)) = s.composer_ext.undos.step(Event::UndoPressed(toast)) else { return };
    if let Undoable::Archived = what {
        if let Some(archive_trail::Effect::Unarchive(batch)) = s.composer_ext.undos.trail.step(archive_trail::Event::UndoPressed { toast }) {
            restore(s, batch, tx);
        }
        return;
    }
    run(s, what, toast, tx);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Archive,
    Sections,
}

/// ⌘Z or ⇧⌘Z (Edit › Undo and Redo send them) with no text field to take it: runs the newest
/// undoable action across archived sessions and side tab sections. A held key's repeats do
/// nothing, so holding ⌘Z can't empty the stack. Whether it took the key.
pub(crate) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(redo) = undo_chord(ev) else { return false };
    // Settings, a dialog, a menu, a model picker, a lightbox, a plugin's popover or Search
    // sessions has the keys: ⌘Z is theirs, or nothing.
    if s.settings_open() || !s.kernel.overlays.is_empty() || crate::popup::modal_open_below_popup(s) || s.plugins.overlay.is_open() {
        return false;
    }
    let now = *s.clock;
    let candidates = [
        s.composer_ext.undos.trail.latest_at(redo, now).map(|at| (at, Source::Archive)),
        crate::tabs::sections::undo_at(s, redo).map(|at| (at, Source::Sections)),
    ];
    let Some((_, winner)) = candidates.into_iter().flatten().max_by(|(a, _), (b, _)| a.total_cmp(b)) else {
        return false;
    };
    if tx.key_repeat() {
        return true;
    }
    if winner == Source::Sections {
        return crate::tabs::sections::run_undo(s, redo, tx);
    }
    if redo {
        if let Some(archive_trail::Effect::Archive(sessions)) = s.composer_ext.undos.trail.step(archive_trail::Event::Redo) {
            for (server, id) in sessions {
                crate::servers::runtime::with_server(s, &server, |s| s.archive_session_as(&id, By::Redo, tx));
            }
        }
        return true;
    }
    if let Some(archive_trail::Effect::Unarchive(batch)) = s.composer_ext.undos.trail.step(archive_trail::Event::Undo { now }) {
        dismiss_offer(s, batch.toast);
        let count = batch.sessions.len();
        restore(s, batch, tx);
        let title = match count {
            1 => opencode_i18n::t!("rune.undo.sessionRestored").to_owned(),
            _ => opencode_i18n::t!("rune.undo.sessionsRestored", count = count),
        };
        crate::status_toast::say(s, title, "");
    }
    true
}

/// Whether `ev` is Undo (`Some(false)`) or Redo: ⌘Z and ⇧⌘Z, and Ctrl+Y off macOS.
pub(crate) fn undo_chord(ev: &KeyEvent) -> Option<bool> {
    match ev.edit_command()? {
        'z' => Some(ev.mods.shift),
        'y' if !cfg!(target_os = "macos") => Some(true),
        _ => None,
    }
}

/// Brings `batch` back, each session as it showed: a tab behind the page goes back in its
/// place, a session with no tab is only listed again, and the page shown opens again (the first
/// archived, as it did). The Inbox layout keeps no tabs: its page opens as its row would. A tab
/// comes back a moment after its page, its slot opening as it fades in (`tabs::strip_motion`).
fn restore(s: &mut App, batch: Batch, tx: &mut Tx) {
    for ((server, session), was) in batch.sessions.into_iter().rev() {
        crate::servers::runtime::with_server(s, &server, |s| s.unarchive_session(&session));
        crate::tabs::strip_motion::restore(s, &server, &session, was, tx);
    }
}

/// Toast `toast` went: what it held back is done now (the next poll wakes for its answer).
pub(crate) fn toast_closed(s: &mut App, toast: u64) {
    if let Some(Effect::Commit(what)) = s.composer_ext.undos.step(Event::ToastClosed(toast)) {
        commit(s, what, &mut Tx::default());
    }
}

/// Visits every tab currently detached in a pending (uncommitted) delete undo offer.
pub(crate) fn visit_pending_deleted_tabs<'a>(
    s: &'a App,
    mut f: impl FnMut(&'a crate::session_menu::DeletedTab),
) {
    for offer in &s.composer_ext.undos.offers {
        match &offer.what {
            Undoable::Deleted { tabs, .. } => {
                for item in tabs {
                    f(item);
                }
            }
            Undoable::DeletedMany(all) => {
                for entry in all {
                    for item in &entry.tabs {
                        f(item);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Drops matching `(server, gone)` hidden sessions and detached tabs from pending (uncommitted)
/// delete undo offers so an external deletion during the undo window is neither re-persisted by
/// `save_tabs` nor resurrected by Undo or a failed deferred delete.
pub(crate) fn prune_pending_deleted(
    s: &mut App,
    server: &ServerKey,
    gone: &[String],
    tab_matches: impl Fn(&crate::session_menu::DeletedTab) -> bool,
) -> bool {
    let is_gone = |id: &str| gone.iter().any(|g| g == id);
    let any = rune::Tracked::untracked(&s.composer_ext.undos).offers.iter().any(|offer| match &offer.what {
        Undoable::Deleted { server: srv, session, hidden, tabs } => {
            tabs.iter().any(&tab_matches)
                || (*srv == *server && (is_gone(session.as_str()) || hidden.iter().any(|h| is_gone(h.id.as_str()))))
        }
        Undoable::DeletedMany(all) => all.iter().any(|entry| {
            entry.tabs.iter().any(&tab_matches)
                || (entry.server == *server
                    && (is_gone(entry.session.as_str()) || entry.hidden.iter().any(|h| is_gone(h.id.as_str()))))
        }),
        _ => false,
    });
    if !any {
        return false;
    }
    let mut removed = false;
    let mut dismissed = Vec::new();
    s.composer_ext.undos.offers.retain_mut(|offer| match &mut offer.what {
        Undoable::Deleted { server: srv, session, hidden, tabs } => {
            let (bt, bh) = (tabs.len(), hidden.len());
            tabs.retain(|item| !tab_matches(item));
            if *srv == *server {
                hidden.retain(|h| !is_gone(h.id.as_str()));
                if is_gone(session.as_str()) {
                    dismissed.push(offer.toast);
                    removed = true;
                    return false;
                }
            }
            removed |= tabs.len() != bt || hidden.len() != bh;
            true
        }
        Undoable::DeletedMany(all) => {
            let ba = all.len();
            all.retain_mut(|entry| {
                let (bt, bh) = (entry.tabs.len(), entry.hidden.len());
                entry.tabs.retain(|item| !tab_matches(item));
                if entry.server == *server {
                    entry.hidden.retain(|h| !is_gone(h.id.as_str()));
                    if is_gone(entry.session.as_str()) {
                        removed = true;
                        return false;
                    }
                }
                removed |= entry.tabs.len() != bt || entry.hidden.len() != bh;
                true
            });
            removed |= all.len() != ba;
            if all.is_empty() {
                dismissed.push(offer.toast);
                return false;
            }
            true
        }
        _ => true,
    });
    for toast in dismissed {
        crate::status_toast::dismiss_id(s, toast);
    }
    removed
}

/// Drops pending [`Undoable::Unqueued`] offers belonging to `server` and dismisses their toasts.
pub(crate) fn prune_unqueued_for_server(s: &mut App, server: &ServerKey) {
    use crate::servers::runtime::same_peer_key;
    let any = rune::Tracked::untracked(&s.composer_ext.undos).offers.iter().any(|offer| {
        matches!(&offer.what, Undoable::Unqueued { server: srv, .. } if same_peer_key(srv, server))
    });
    if !any {
        return;
    }
    let mut dismissed = Vec::new();
    s.composer_ext.undos.offers.retain(|offer| {
        if matches!(&offer.what, Undoable::Unqueued { server: srv, .. } if same_peer_key(srv, server)) {
            dismissed.push(offer.toast);
            false
        } else {
            true
        }
    });
    for toast in dismissed {
        crate::status_toast::dismiss_id(s, toast);
    }
}

/// Drops pending [`Undoable::Comment`] offers belonging to `server` and dismisses their toasts.
pub(crate) fn prune_comments_for_server(s: &mut App, server: &ServerKey) {
    use crate::servers::runtime::same_peer_key;
    let any = rune::Tracked::untracked(&s.composer_ext.undos).offers.iter().any(|offer| {
        matches!(&offer.what, Undoable::Comment(discarded) if same_peer_key(discarded.server(), server))
    });
    if !any {
        return;
    }
    let mut dismissed = Vec::new();
    s.composer_ext.undos.offers.retain(|offer| {
        if matches!(&offer.what, Undoable::Comment(discarded) if same_peer_key(discarded.server(), server)) {
            dismissed.push(offer.toast);
            false
        } else {
            true
        }
    });
    for toast in dismissed {
        crate::status_toast::dismiss_id(s, toast);
    }
}

/// The app quits: everything still waiting on its toast is done now.
pub(crate) fn commit_all(s: &mut App) {
    let toasts: Vec<u64> = s.composer_ext.undos.offers.iter().filter(|o| o.what.deferred()).map(|o| o.toast).collect();
    for toast in toasts {
        toast_closed(s, toast);
    }
}

fn commit(s: &mut App, what: Undoable, tx: &mut Tx) {
    match what {
        Undoable::Deleted { server, session, hidden, tabs } => s.send_delete(server, session, hidden, tabs, tx),
        Undoable::DeletedMany(all) => s.send_deletes_bulk(all, tx),
        _ => {}
    }
}

fn run(s: &mut App, what: Undoable, toast: u64, tx: &mut Tx) {
    match what {
        Undoable::DraftTab { draft } => s.reopen_closed(Some(&draft), false, tx),
        #[cfg(not(target_arch = "wasm32"))]
        Undoable::Window { id } => crate::windows::reopen(s, &id),
        // Its batch is the trail's (`pressed`).
        Undoable::Archived => {}
        Undoable::Server { server, index } => crate::servers::put_back(server, index),
        Undoable::Deleted { server, session, hidden, tabs } => s.undelete(&server, &session, hidden, tabs, tx),
        Undoable::Unqueued { server, session, removed } => {
            let _ = crate::servers::runtime::with_server(s, &server, |s| s.unwithdraw(&session, removed));
        }
        Undoable::Comment(discarded) => s.restore_discarded_comment(discarded, tx),
        Undoable::Sections(doc) => crate::tabs::sections::put_back(s, *doc, toast),
        Undoable::DeletedMany(all) => {
            for entry in all.into_iter().rev() {
                s.undelete(&entry.server, &entry.session, entry.hidden, entry.tabs, tx);
            }
        }
        Undoable::Snoozed { uid, shown } => crate::tabs::snooze::wake(s, &uid, crate::tabs::snooze::How::Undone { shown }, tx),
    }
}
