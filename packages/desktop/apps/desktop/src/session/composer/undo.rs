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

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) mod split;

use std::collections::HashSet;

use opencode_kit::servers::ServerKey;
pub use opencode_runtime::machines::composer_undo::SECS;
pub(crate) use opencode_runtime::machines::composer_undo::By;
use opencode_runtime::machines::composer_undo::{self as machine, Deferrable};
use rune::{KeyEvent, Tx};

use crate::App;
use crate::archive_trail::{self, Archived, Batch, TabWas};

/// Minimum slice and probe count before building a SipHash set for pending-delete pruning.
const INDEX_THRESHOLD: usize = 8;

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

impl Deferrable for Undoable {
    fn deferred(&self) -> bool {
        matches!(self, Undoable::Deleted { .. } | Undoable::DeletedMany(_))
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
macro_rules! split_call { ($eager:ident, $sp:ident $(, $arg:expr)*) => { split::$sp($($arg),*) }; }
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
macro_rules! split_call { ($eager:ident, $sp:ident $(, $arg:expr)*) => { $eager($($arg),*) }; }

pub(crate) type Undos = machine::Undos<Undoable>;
type Event = machine::Event<Undoable>;
type Effect = machine::Effect<Undoable>;

/// `what` was just done: a toast titled `title` offers it back. A run with no server to undo
/// against (a story, a fixture) offers nothing and does a deferred `what` at once.
pub(crate) fn offer(s: &mut App, title: &str, what: Undoable) {
    let _ = offer_tracked(s, title, what);
}

fn record_offer(s: &mut App, toast: u64, what: Undoable) { split_call!(record_offer_impl, record_offer, s, toast, what); }
fn commit_now(s: &mut App, what: Undoable) { split_call!(commit_impl, commit, s, what); }

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn record_offer_impl(s: &mut App, toast: u64, what: Undoable) {
    if let Some(Effect::Commit(prev)) = s.composer_ext.undos.step(Event::Offered { toast, what }) {
        commit(s, prev, &mut Tx::default());
    }
}

/// Like [`offer`], returning the toast id when a toast was posted so a keyboard undo stack can
/// dismiss it if ⌘Z runs first.
pub(crate) fn offer_tracked(s: &mut App, title: &str, what: Undoable) -> Option<u64> {
    if !s.live() {
        commit_now(s, what);
        return None;
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if !split::can_accept() { split::schedule_restore(s, what); return None; }
    let toast = crate::status_toast::undoable(s, title);
    if toast == 0 {
        commit_now(s, what);
        return None;
    }
    record_offer(s, toast, what);
    Some(toast)
}

/// Drops a pending non-deferred offer and closes its toast after keyboard ⌘Z handled it.
pub(crate) fn dismiss_offer(s: &mut App, toast: u64) { split_call!(dismiss_offer_impl, dismiss_offer, s, toast); }
#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn dismiss_offer_impl(s: &mut App, toast: u64) {
    let _ = s.composer_ext.undos.step(Event::ToastClosed(toast));
    crate::status_toast::dismiss_id(s, toast);
}

/// [`offer`] in every run, a story's too: for what is done at once and put back without a
/// server.
pub(crate) fn offer_now(s: &mut App, title: &str, what: Undoable) {
    debug_assert!(!what.deferred());
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if !split::can_accept() { return; }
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
    if !s.live() && s.fixture_run.stage.is_none() { return; }
    let now = *s.clock;
    split_call!(archived_at_impl, archived_at, s, session, was, by, now);
}
#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn archived_at_impl(s: &mut App, session: Archived, was: TabWas, by: By, now: f64) {
    let open = s.composer_ext.undos.open_archive_toast();
    let toast = open.unwrap_or_else(|| {
        let toast = crate::status_toast::undoable(s, &archived_title(1));
        if toast != 0 {
            record_offer_impl(s, toast, Undoable::Archived);
        }
        toast
    });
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
pub(crate) fn withdraw_archived(s: &mut App, server: &ServerKey, session: &str) { split_call!(withdraw_archived_impl, withdraw_archived, s, server, session); }
#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn withdraw_archived_impl(s: &mut App, server: &ServerKey, session: &str) {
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
pub(crate) fn pressed(s: &mut App, toast: u64, tx: &mut Tx) { split_call!(pressed_impl, pressed, s, toast, tx); }
#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn pressed_impl(s: &mut App, toast: u64, tx: &mut Tx) {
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
pub(crate) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool { split_call!(key_impl, key, s, ev, tx) }
#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn key_impl(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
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
    if winner == Source::Sections { return crate::tabs::sections::run_undo(s, redo, tx); }
    archive_step_impl(s, redo, now, tx);
    true
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn archive_step_impl(s: &mut App, redo: bool, now: f64, tx: &mut Tx) {
    if redo {
        if let Some(archive_trail::Effect::Archive(sessions)) = s.composer_ext.undos.trail.step(archive_trail::Event::Redo) {
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            let _redo_at = split::enter_redo_at(now);
            for (server, id) in sessions {
                crate::servers::runtime::with_server(s, &server, |s| s.archive_session_as(&id, By::Redo, tx));
            }
        }
        return;
    }
    if let Some(archive_trail::Effect::Unarchive(batch)) = s.composer_ext.undos.trail.step(archive_trail::Event::Undo { now }) {
        dismiss_offer_impl(s, batch.toast);
        let count = batch.sessions.len();
        restore(s, batch, tx);
        let title = match count {
            1 => opencode_i18n::t!("rune.undo.sessionRestored").to_owned(),
            _ => opencode_i18n::t!("rune.undo.sessionsRestored", count = count),
        };
        crate::status_toast::say(s, title, "");
    }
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
pub(crate) fn toast_closed(s: &mut App, toast: u64) { split_call!(toast_closed_impl, toast_closed, s, toast); }
#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn toast_closed_impl(s: &mut App, toast: u64) {
    if let Some(Effect::Commit(what)) = s.composer_ext.undos.step(Event::ToastClosed(toast)) {
        commit(s, what, &mut Tx::default());
    }
}

/// Visits every tab currently detached in a pending (uncommitted) delete undo offer.
pub(crate) fn visit_pending_deleted_tabs<'a>(
    s: &'a App,
    mut f: impl FnMut(&'a crate::session_menu::DeletedTab),
) {
    for offer in s.composer_ext.undos.iter() {
        visit_deleted_tabs_in(&offer.what, &mut f);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    split::visit_pending_offers(s, |what| visit_deleted_tabs_in(what, &mut f));
}

fn visit_deleted_tabs_in<'a>(what: &'a Undoable, f: &mut impl FnMut(&'a crate::session_menu::DeletedTab)) {
    match what {
        Undoable::Deleted { tabs, .. } => { for item in tabs { f(item); } }
        Undoable::DeletedMany(all) => { for entry in all { for item in &entry.tabs { f(item); } } }
        _ => {}
    }
}

/// Whether `(server, id)` is currently hidden inside an uncommitted delete undo offer.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_pending_delete(s: &App, server: &ServerKey, id: &str) -> bool {
    let matches_one = |srv: &ServerKey, root: &str, hidden: &[opencode_kit::model::SessionInfo]| {
        crate::servers::runtime::same_peer_key(srv, server)
            && (root == id || hidden.iter().any(|info| info.id == id))
    };
    s.composer_ext.undos.iter().any(|offer| match &offer.what {
        Undoable::Deleted { server: srv, session, hidden, .. } => matches_one(srv, session, hidden),
        Undoable::DeletedMany(all) => all.iter().any(|e| matches_one(&e.server, &e.session, &e.hidden)),
        _ => false,
    })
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
    split_call!(prune_pending_deleted_impl, prune_pending_deleted, s, server, gone, &tab_matches)
}
#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn prune_pending_deleted_impl(
    s: &mut App,
    server: &ServerKey,
    gone: &[String],
    tab_matches: &dyn Fn(&crate::session_menu::DeletedTab) -> bool,
) -> bool {
    let undos = rune::Tracked::untracked(&s.composer_ext.undos);
    if !undos.any_offer(|what| matches!(what, Undoable::Deleted { .. } | Undoable::DeletedMany(_))) {
        return false;
    }
    let gone_set: Option<HashSet<&str>> = (gone.len() > INDEX_THRESHOLD && {
        let mut checks = 0usize;
        undos.any_offer(|what| match what {
            Undoable::Deleted { server: srv, hidden, .. } if *srv == *server => {
                checks = checks.saturating_add(1).saturating_add(hidden.len());
                checks > INDEX_THRESHOLD
            }
            Undoable::DeletedMany(all) => all.iter().any(|entry| {
                if entry.server == *server {
                    checks = checks.saturating_add(1).saturating_add(entry.hidden.len());
                }
                checks > INDEX_THRESHOLD
            }),
            _ => false,
        })
    })
    .then(|| gone.iter().map(String::as_str).collect());
    let is_gone = |id: &str| match &gone_set {
        Some(set) => set.contains(id),
        None => gone.iter().any(|g| g == id),
    };
    let any = undos.any_offer(|what| match what {
        Undoable::Deleted { server: srv, session, hidden, tabs } => {
            tabs.iter().any(tab_matches)
                || (*srv == *server && (is_gone(session.as_str()) || hidden.iter().any(|h| is_gone(h.id.as_str()))))
        }
        Undoable::DeletedMany(all) => all.iter().any(|entry| {
            entry.tabs.iter().any(tab_matches)
                || (entry.server == *server
                    && (is_gone(entry.session.as_str()) || entry.hidden.iter().any(|h| is_gone(h.id.as_str()))))
        }),
        _ => false,
    });
    if !any {
        return false;
    }
    let mut removed = false;
    let dismissed = s.composer_ext.undos.retain_offers_mut(|what| {
        prune_deleted_entry(what, server, tab_matches, &is_gone, &mut removed)
    });
    for toast in dismissed {
        crate::status_toast::dismiss_id(s, toast);
    }
    removed
}

fn prune_deleted_entry(
    what: &mut Undoable,
    server: &ServerKey,
    tab_matches: &dyn Fn(&crate::session_menu::DeletedTab) -> bool,
    is_gone: &dyn Fn(&str) -> bool,
    removed: &mut bool,
) -> bool {
    match what {
        Undoable::Deleted { server: srv, session, hidden, tabs } => {
            let (bt, bh) = (tabs.len(), hidden.len());
            tabs.retain(|item| !tab_matches(item));
            if *srv == *server {
                hidden.retain(|h| !is_gone(h.id.as_str()));
                if is_gone(session.as_str()) { *removed = true; return false; }
            }
            *removed |= tabs.len() != bt || hidden.len() != bh;
            true
        }
        Undoable::DeletedMany(all) => {
            let ba = all.len();
            all.retain_mut(|entry| {
                let (bt, bh) = (entry.tabs.len(), entry.hidden.len());
                entry.tabs.retain(|item| !tab_matches(item));
                if entry.server == *server {
                    entry.hidden.retain(|h| !is_gone(h.id.as_str()));
                    if is_gone(entry.session.as_str()) { *removed = true; return false; }
                }
                *removed |= entry.tabs.len() != bt || entry.hidden.len() != bh;
                true
            });
            *removed |= all.len() != ba;
            !all.is_empty()
        }
        _ => true,
    }
}

fn prune_matching(s: &mut App, pred: impl Fn(&Undoable) -> bool) {
    if !rune::Tracked::untracked(&s.composer_ext.undos).any_offer(&pred) {
        return;
    }
    let dismissed = s.composer_ext.undos.prune_offers(pred);
    for toast in dismissed {
        crate::status_toast::dismiss_id(s, toast);
    }
}

/// Drops pending [`Undoable::Unqueued`] offers belonging to `server` and dismisses their toasts.
pub(crate) fn prune_unqueued_for_server(s: &mut App, server: &ServerKey) { split_call!(prune_unqueued_for_server_impl, prune_unqueued_for_server, s, server); }
#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn prune_unqueued_for_server_impl(s: &mut App, server: &ServerKey) {
    prune_matching(s, |what| {
        matches!(what, Undoable::Unqueued { server: srv, .. } if crate::servers::runtime::same_peer_key(srv, server))
    });
}

/// Drops pending [`Undoable::Comment`] offers belonging to `server` and dismisses their toasts.
pub(crate) fn prune_comments_for_server(s: &mut App, server: &ServerKey) { split_call!(prune_comments_for_server_impl, prune_comments_for_server, s, server); }
#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn prune_comments_for_server_impl(s: &mut App, server: &ServerKey) {
    prune_matching(s, |what| {
        matches!(what, Undoable::Comment(discarded) if crate::servers::runtime::same_peer_key(discarded.server(), server))
    });
}

/// Rekeys member `from` to `to` in any pending [`Undoable::Sections`] toast offer.
pub(crate) fn rekey_sections(s: &mut App, from: &str, to: &str) { split_call!(rekey_sections_impl, rekey_sections, s, from, to); }
#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn rekey_sections_impl(s: &mut App, from: &str, to: &str) {
    if !rune::Tracked::untracked(&s.composer_ext.undos)
        .any_offer(|what| matches!(what, Undoable::Sections(doc) if doc.section_of(from).is_some()))
    {
        return;
    }
    let _ = s.composer_ext.undos.retain_offers_mut(|what| {
        if let Undoable::Sections(doc) = what { doc.rekey(from, to); }
        true
    });
}

/// The app quits: everything still waiting on its toast is done now.
pub(crate) fn commit_all(s: &mut App) { split_call!(commit_all_impl, commit_all, s); }
#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn commit_all_impl(s: &mut App) {
    for toast in s.composer_ext.undos.deferred_toasts() {
        toast_closed_impl(s, toast);
    }
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn commit_impl(s: &mut App, what: Undoable) { commit(s, what, &mut Tx::default()); }

fn commit(s: &mut App, what: Undoable, tx: &mut Tx) {
    match what {
        Undoable::Deleted { server, session, hidden, tabs } => s.send_delete(server, session, hidden, tabs, tx),
        Undoable::DeletedMany(all) => s.send_deletes_bulk(all, tx),
        _ => {}
    }
}

fn restore_deferred(s: &mut App, what: Undoable, tx: &mut Tx) {
    match what {
        Undoable::Deleted { server, session, hidden, tabs } => s.undelete(&server, &session, hidden, tabs, tx),
        Undoable::DeletedMany(all) => {
            for entry in all.into_iter().rev() { s.undelete(&entry.server, &entry.session, entry.hidden, entry.tabs, tx); }
        }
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
        Undoable::Server { server, index } => crate::servers::put_back(s, server, index),
        other @ (Undoable::Deleted { .. } | Undoable::DeletedMany(_)) => restore_deferred(s, other, tx),
        Undoable::Unqueued { server, session, removed } => {
            let _ = crate::servers::runtime::with_server(s, &server, |s| s.unwithdraw(&session, removed));
        }
        Undoable::Comment(discarded) => s.restore_discarded_comment(discarded, tx),
        Undoable::Sections(doc) => crate::tabs::sections::put_back(s, *doc, toast),
        Undoable::Snoozed { uid, shown } => crate::tabs::snooze::wake(s, &uid, crate::tabs::snooze::How::Undone { shown }, tx),
    }
}
