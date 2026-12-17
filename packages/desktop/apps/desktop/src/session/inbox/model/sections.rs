//! The Inbox's sidebar groups (`inbox.tsx` `sections`): Needs attention, Recent (pins first),
//! Working, Snoozed and Archived, with the selected row kept reachable while a group is collapsed.

use super::super::cutoff;
use super::{Entry, InboxStatus, RECENT_LIMIT, working_since};
use crate::App;

/// The sidebar's groups, in their order (`inbox.tsx` `sections`).
#[derive(Default)]
pub struct Sections<'a> {
    /// The open session when no group shows it (past Recent's cap): unheaded, first.
    pub current: Vec<Entry<'a>>,
    pub needs: Vec<Entry<'a>>,
    /// Pinned sessions in pin order, then settled ones newest first.
    pub recent: Vec<Entry<'a>>,
    /// How many of `recent` are pinned: they lead it, and Show more doesn't count them.
    pub pinned: usize,
    /// Recent has more settled sessions than `RECENT_LIMIT`.
    pub more: bool,
    /// On the shelf below the list, or a group between Recent and Archived (`workingPlacement`).
    pub working: Vec<Entry<'a>>,
    /// Selected session index in `working`, kept visible while collapsed (`opencode#66500`).
    pub selected_working: Option<usize>,
    /// Snoozed sessions, soonest wake first, with the selected row visible even when folded.
    pub snoozed: Vec<Entry<'a>>,
    pub selected_snoozed: Option<usize>,
    /// Selected session index in `archived`, kept visible while collapsed (`opencode#67280`).
    pub selected_archived: Option<usize>,
    /// Archived sessions, newest archived first: listed under a header that folds.
    pub archived: Vec<Entry<'a>>,
}

fn peek_slice<'s, 'a>(items: &'s [Entry<'a>], expanded: bool, selected: Option<usize>) -> &'s [Entry<'a>] {
    if expanded { items } else if let Some(at) = selected.filter(|&i| i < items.len()) { &items[at..=at] } else { &[] }
}

impl<'a> Sections<'a> {
    /// Reachable rows under `ui`: folded groups keep the selected row visible.
    pub fn rows(&self, ui: crate::restore::InboxUi) -> Vec<&Entry<'a>> {
        let working = peek_slice(&self.working, ui.working_expanded, self.selected_working);
        let snoozed = peek_slice(&self.snoozed, ui.snoozed_expanded, self.selected_snoozed);
        let archived = peek_slice(&self.archived, ui.archived_expanded, self.selected_archived);
        let list = self.current.iter().chain(&self.needs).chain(&self.recent);
        match ui.working_placement {
            crate::restore::WorkingPlacement::Shelf => list.chain(snoozed).chain(archived).chain(working).collect(),
            crate::restore::WorkingPlacement::Inline => list.chain(working).chain(snoozed).chain(archived).collect(),
        }
    }
}

impl App {
    /// The groups the sidebar shows (`SidebarInbox`'s `sections`).
    pub fn inbox_sections(&self) -> Sections<'_> {
        let ui = self.kernel.slots.get(&crate::restore::RESTORE).inbox;
        self.inbox_sections_with(ui.recent_expanded, ui.archived_expanded)
    }

    /// [`App::inbox_sections`] with Recent and Archived shut or open (`expanded`, `archived`)
    /// whatever the window's toggles say.
    pub fn inbox_sections_with(&self, expanded: bool, archived: bool) -> Sections<'_> {
        let list = self.inbox_entries();
        // Running, waiting and pinned rows stay here until expiry, Unsnooze or a send.
        // Pins keep their rank for when they return. The Recent cutoff never hides a snooze.
        let now_ms = *self.now_ms;
        let is_snoozed = |e: &Entry<'_>| !e.session.is_archived() && e.session.is_snoozed(now_ms);
        let mut snoozed: Vec<_> = list.iter().copied().filter(is_snoozed)
            .filter(|e| !crate::view::is_automation(&e.session.title)).collect();
        snoozed.sort_unstable_by(|a, b| a.session.snoozed_until().cmp(&b.session.snoozed_until())
            .then_with(|| a.server.cmp(b.server)).then_with(|| a.session.id.cmp(&b.session.id)));
        let selected_snoozed = snoozed.iter().position(|e| self.inbox_selected(e));
        let awake = || list.iter().filter(|e| !is_snoozed(e));
        // Pins are shared with the other sidebar layouts. They lead Recent in their own order,
        // whatever the session's state (`inbox.tsx` `sections`).
        let pins = &crate::tabs::pins::state(self).doc;
        let rank = |e: &Entry<'_>| pins.refs().position(|r| r.server == *e.server && r.session_id == e.session.id);
        let mut top: Vec<(usize, Entry<'_>)> = awake().filter_map(|e| rank(e).map(|at| (at, *e))).collect();
        top.sort_unstable_by_key(|(at, _)| *at);
        // An automation's sessions (Flow's) stay out of it; the open one still shows, as `current`.
        let rest: Vec<Entry<'_>> = awake().filter(|e| rank(e).is_none() && !crate::view::is_automation(&e.session.title)).copied().collect();
        let active = || rest.iter().filter(|e| !e.session.is_archived()).copied();
        // An archived session that asks for something joins Needs attention until it's answered,
        // then goes back to Archived (`inbox.tsx` `sections`, opencode#66327).
        let mut needs: Vec<_> = rest.iter().filter(|e| e.waiting()).copied().collect();
        needs.sort_unstable_by(|a, b| {
            a.since
                .unwrap_or(i64::MAX)
                .cmp(&b.since.unwrap_or(i64::MAX))
                .then_with(|| b.active_ms.cmp(&a.active_ms))
                .then_with(|| a.server.cmp(b.server))
                .then_with(|| a.session.id.cmp(&b.session.id))
        });
        let mut settled: Vec<(usize, Entry<'_>)> = active()
            .filter(|e| matches!(e.status, InboxStatus::Done | InboxStatus::Failed | InboxStatus::Ready | InboxStatus::Queued(_)) && cutoff::passes(e.session, e.since, cutoff::for_server(self, e.server)))
            .enumerate()
            .collect();
        fn settled_cmp((ia, a): &(usize, Entry<'_>), (ib, b): &(usize, Entry<'_>)) -> std::cmp::Ordering {
            b.since.unwrap_or(0).cmp(&a.since.unwrap_or(0)).then_with(|| ia.cmp(ib))
        }
        let more = settled.len() > RECENT_LIMIT;
        if !expanded && more {
            settled.select_nth_unstable_by(RECENT_LIMIT, settled_cmp);
            settled.truncate(RECENT_LIMIT);
        }
        settled.sort_unstable_by(settled_cmp);
        let pinned = top.len();
        let recent: Vec<_> = top.into_iter().map(|(_, e)| e).chain(settled.into_iter().map(|(_, e)| e)).collect();
        // `time.updated` moves with every message of a run, so Working keeps run-start order.
        let mut working: Vec<_> = active().filter(|e| e.status == InboxStatus::Working).collect();
        working.sort_unstable_by(|a, b| {
            let start = |e: &Entry<'_>| working_since(e.session).unwrap_or(i64::MAX);
            start(a).cmp(&start(b)).then_with(|| a.session.id.cmp(&b.session.id))
        });
        let mut filed: Vec<_> = rest.iter().filter(|e| e.session.is_archived() && !e.waiting() && (self.inbox_selected(e) || cutoff::archived_passes(e.session, cutoff::for_server(self, e.server)))).copied().collect();
        filed.sort_unstable_by(|a, b| {
            b.session
                .archived()
                .unwrap_or(0)
                .cmp(&a.session.archived().unwrap_or(0))
                .then_with(|| b.active_ms.cmp(&a.active_ms))
                .then_with(|| a.server.cmp(b.server))
                .then_with(|| a.session.id.cmp(&b.session.id))
        });
        let selected_archived = filed.iter().position(|e| self.inbox_selected(e));
        let listed = peek_slice(&filed, archived, selected_archived);
        let shown = |e: &Entry<'_>| [&needs[..], &recent[..], &working[..], &snoozed[..], listed].iter().any(|g| g.iter().any(|x| x.server == e.server && x.session.id == e.session.id));
        let selected_working = working.iter().position(|e| self.inbox_selected(e));
        let current = list.iter().find(|e| self.inbox_selected(e)).filter(|e| !shown(e)).copied().into_iter().collect();
        Sections { current, needs, recent, pinned, more, working, selected_working, snoozed, selected_snoozed, selected_archived, archived: filed }
    }
}
