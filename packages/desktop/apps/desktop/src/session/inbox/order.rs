//! The inbox's rows in order, owned and kept while what they're read from holds: Dax's model
//! (`inbox_model`: `App::inbox_sections`, Recent ranked by the session list's times) read once
//! per change, not on every poll and every view. The view builds only the rows in sight
//! (`view::inbox`, a virtual list): each row is its server and session, and its card reads the
//! rest live (`App::inbox_entry_of`).

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use opencode_kit::servers::ServerKey;
use rune::Tracked;

use crate::App;
use crate::inbox_model::{Entry, RECENT_LIMIT, Sections};

/// Which of the inbox's groups a row is in, in the order they show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    /// The open session when no group shows it: unheaded, first.
    Current,
    Needs,
    /// The pinned sessions, then the settled ones, under the Recent header (`opencode#66494`).
    Recent,
    /// The shelf below the list, or a group in it (`workingPlacement`).
    Working,
    Snoozed,
    /// Under a header that folds, shut at first.
    Archived,
}

impl Group {
    pub const ALL: [Group; 6] = [Group::Current, Group::Needs, Group::Recent, Group::Working, Group::Snoozed, Group::Archived];
}

/// Which of the list's folds are open (`recentExpanded`, `workingExpanded`, `snoozedExpanded`, `archivedExpanded`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Folds {
    pub recent: bool,
    pub working: bool,
    pub snoozed: bool,
    pub archived: bool,
}

impl From<crate::restore::InboxUi> for Folds {
    fn from(ui: crate::restore::InboxUi) -> Folds {
        Folds { recent: ui.recent_expanded, working: ui.working_expanded, snoozed: ui.snoozed_expanded, archived: ui.archived_expanded }
    }
}

/// One row: its session, on its server.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub server: ServerKey,
    pub id: String,
    pub directory: String,
    pub working: bool,
    /// Its card's key (`ib-` and `Entry::key`), made once per reading.
    pub key: String,
}

impl Shown {
    /// The row's navigation key (`Entry::key`), without the `ib-` card prefix.
    pub fn uid(&self) -> &str {
        self.key.strip_prefix("ib-").unwrap_or(&self.key)
    }
}

/// The rows, grouped in order, and what shows around them.
#[derive(Debug, Default, PartialEq)]
pub struct Order {
    pub rows: Rc<[Shown]>,
    /// Where each group's rows are in `rows`, in [`Group::ALL`]'s order.
    pub groups: [Range<usize>; 6],
    /// How many of Recent's rows are pinned: they lead it, whatever Show more says.
    pub pinned: usize,
    /// Recent has more than it shows shut.
    pub more: bool,
    /// The open session's place in `rows`, in Recent or Archived: a fold that hides it (Recent
    /// shut shows its pins and its first [`RECENT_LIMIT`]) shows it as the current row.
    pub open: Option<usize>,
    /// The selected working session's place in `rows`, if any: kept visible in the collapsed
    /// Working section so the open session never drops out of the list (`opencode#66500`).
    pub selected_working: Option<usize>,
    pub selected_snoozed: Option<usize>,
    /// The selected archived session's place in `rows`, if any: kept visible in the collapsed
    /// Archived section instead of lifting it to the top (`packages/app/src/shell/titlebar/inbox.tsx:188-196`, `opencode#67280`).
    pub selected_archived: Option<usize>,
    /// Which reading this is: a new one has a new number.
    pub generation: u64,
}

impl Order {
    pub fn group(&self, g: Group) -> &[Shown] {
        &self.rows[self.groups[g as usize].clone()]
    }

    /// The places in `rows` group `g` shows under `folds`.
    pub fn shows(&self, g: Group, folds: Folds) -> Vec<usize> {
        let range = self.groups[g as usize].clone();
        match g {
            Group::Recent if !folds.recent => range.take(self.pinned + RECENT_LIMIT).collect(),
            // Collapsed Working still shows the selected session (`inbox.tsx:176-184`, `opencode#66500`).
            Group::Working if !folds.working => self.selected_working.into_iter().collect(),
            Group::Snoozed if !folds.snoozed => self.selected_snoozed.into_iter().collect(),
            // Collapsed Archived still shows the selected session (`inbox.tsx:188-196`, `opencode#67280`).
            Group::Archived if !folds.archived => self.selected_archived.into_iter().collect(),
            Group::Current => {
                let r = &self.groups[Group::Recent as usize];
                let recent_end = if folds.recent { r.end } else { r.end.min(r.start + self.pinned + RECENT_LIMIT) };
                let shown_elsewhere = |&at: &usize| {
                    (r.start..recent_end).contains(&at)
                        || if folds.archived { self.groups[Group::Archived as usize].contains(&at) } else { self.selected_archived == Some(at) }
                };
                range.chain(self.open.filter(|at| !shown_elsewhere(at))).collect()
            }
            _ => range.collect(),
        }
    }

    /// Visible inbox row UIDs (drafts followed by each shown group's `Entry::key`) in exact
    /// top-to-bottom display order, matching `view::inbox::items` and the Working shelf.
    pub fn visible_uids(&self, ui: crate::restore::InboxUi, drafts: &[String]) -> Vec<String> {
        let folds = Folds::from(ui);
        let mut out = Vec::with_capacity(drafts.len() + self.rows.len());
        out.extend(drafts.iter().cloned());
        let mut push_group = |g: Group| {
            out.extend(self.shows(g, folds).into_iter().map(|at| self.rows[at].uid().to_owned()));
        };
        push_group(Group::Current);
        push_group(Group::Needs);
        push_group(Group::Recent);
        if ui.working_placement == crate::restore::WorkingPlacement::Inline {
            push_group(Group::Working);
        }
        push_group(Group::Snoozed);
        push_group(Group::Archived);
        if ui.working_placement == crate::restore::WorkingPlacement::Shelf {
            push_group(Group::Working);
        }
        out
    }

    /// Nothing to list, Working included.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn of(app: &App, sections: &Sections<'_>) -> Order {
        let mut rows = Vec::new();
        let mut groups: [Range<usize>; 6] = Default::default();
        for (g, entries) in [&sections.current, &sections.needs, &sections.recent, &sections.working, &sections.snoozed, &sections.archived].into_iter().enumerate() {
            let start = rows.len();
            rows.extend(entries.iter().map(shown));
            groups[g] = start..rows.len();
        }
        // Read with Recent and Archived open: shut, the open session they hide stands first, unheaded.
        let open = [(Group::Recent, &sections.recent), (Group::Archived, &sections.archived)]
            .into_iter()
            .find_map(|(g, entries)| entries.iter().position(|e| app.inbox_selected(e)).map(|k| groups[g as usize].start + k));
        let selected_working = sections.selected_working.map(|k| groups[Group::Working as usize].start + k);
        let selected_snoozed = sections.selected_snoozed.map(|k| groups[Group::Snoozed as usize].start + k);
        let selected_archived = sections.selected_archived.map(|k| groups[Group::Archived as usize].start + k);
        GENERATION.set(GENERATION.get() + 1);
        Order { rows: Rc::from(rows), groups, pinned: sections.pinned, more: sections.more, open, selected_working, selected_snoozed, selected_archived, generation: GENERATION.get() }
    }
}

/// The row to open after `key` leaves the inbox: the nearest available one below it in `keys`
/// (the list as it showed before the row left), or the nearest one above when nothing below is
/// left (`packages/app/src/shell/titlebar/inbox-successor.ts`, `opencode#66558`).
pub fn inbox_successor(keys: &[String], key: &str, available: impl Fn(&str) -> bool) -> Option<String> {
    let index = keys.iter().position(|k| k == key)?;
    keys[index + 1..]
        .iter()
        .find(|k| available(k))
        .or_else(|| keys[..index].iter().rev().find(|k| available(k)))
        .cloned()
}

fn shown(e: &Entry<'_>) -> Shown {
    Shown { server: e.server.clone(), id: e.session.id.to_string(), directory: e.session.directory.clone(), working: e.status == crate::inbox_model::InboxStatus::Working, key: format!("ib-{}", e.key()) }
}

thread_local! {
    static GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Route-independent inbox rows and group slices cached while `inbox_entries_key` holds.
/// Only stored when `Group::Current` is empty and no archived row bypassed its server cutoff solely
/// because it was selected, so any route landing on an existing row can derive selection indices in
/// O(N) without rebuilding `inbox_entries()` or cloning row strings.
struct CachedEntries {
    key: u64,
    rows: Rc<[Shown]>,
    groups: [Range<usize>; 6],
    pinned: usize,
    more: bool,
}

struct CachedOrder {
    key: (u64, u64),
    order: Rc<Order>,
}

struct LocatedSelection {
    open: Option<usize>,
    selected_working: Option<usize>,
    selected_snoozed: Option<usize>,
    selected_archived: Option<usize>,
    found: bool,
}

fn locate_selected(
    rows: &[Shown],
    groups: &[Range<usize>; 6],
    selected: Option<(&ServerKey, &str)>,
) -> LocatedSelection {
    let Some((server, root)) = selected else {
        return LocatedSelection { open: None, selected_working: None, selected_snoozed: None, selected_archived: None, found: true };
    };
    let is_selected = |r: &Shown| &r.server == server && r.id.as_str() == root;
    let find_in = |g: Group| {
        let range = &groups[g as usize];
        rows[range.clone()].iter().position(is_selected).map(|k| range.start + k)
    };
    let in_recent = find_in(Group::Recent);
    let selected_snoozed = find_in(Group::Snoozed);
    let selected_archived = find_in(Group::Archived);
    let open = in_recent.or(selected_archived);
    let selected_working = find_in(Group::Working);
    let found = open.is_some() || selected_working.is_some() || selected_snoozed.is_some() || find_in(Group::Needs).is_some();
    LocatedSelection { open, selected_working, selected_snoozed, selected_archived, found }
}

/// The order last read, and what it was read from.

#[derive(Default)]
pub struct Kept {
    order: RefCell<Option<CachedOrder>>,
    entries: RefCell<Option<CachedEntries>>,
    shown: Cell<Option<ShownInputs>>,
}

impl Kept {
    /// Approximate heap bytes retained by cached inbox row ordering and route-independent entries,
    /// deduplicating shared `Rc<[Shown]>` slices and `ServerKey` arcs via `seen_bytes`.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut std::collections::HashSet<usize>) -> usize {
        let mut shown_slice_bytes = |rows: &Rc<[Shown]>| -> usize {
            if rows.is_empty() || !seen_bytes.insert(Rc::as_ptr(rows).cast::<()>().addr()) {
                return 0;
            }
            let base = rows.len().saturating_mul(size_of::<Shown>());
            rows.iter().fold(base, |acc, r| {
                let srv = if seen_bytes.insert(std::sync::Arc::as_ptr(&r.server.0).cast::<()>().addr()) {
                    r.server.0.len()
                } else {
                    0
                };
                acc.saturating_add(srv)
                    .saturating_add(r.id.capacity())
                    .saturating_add(r.directory.capacity())
                    .saturating_add(r.key.capacity())
            })
        };
        let mut total = 0usize;
        if let Ok(order) = self.order.try_borrow()
            && let Some(cached) = order.as_ref()
        {
            total = total.saturating_add(shown_slice_bytes(&cached.order.rows));
        }
        if let Ok(entries) = self.entries.try_borrow()
            && let Some(cached) = entries.as_ref()
        {
            total = total.saturating_add(shown_slice_bytes(&cached.rows));
        }
        total
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ShownInputs {
    generation: u64,
    ui: crate::restore::InboxUi,
    surface: crate::tabs::actions::NavSurface,
    // Draft membership depends on tabs, parked drafts, live composer contents, and server
    // visibility: use their tracked owners rather than allocating the draft IDs to compare.
    versions: [u64; 9],
}

impl App {
    /// Snapshots the inbox's visible row order while the open session is non-archived and visible,
    /// so archiving or deleting it opens the row below it rather than falling back to tab order
    /// (`packages/app/src/shell/titlebar/inbox.tsx:212-248`, `opencode#66558`).
    pub(crate) fn record_inbox_shown(&mut self) {
        if self.tab_layout() != crate::layout_state::TabLayout::Inbox {
            return;
        }
        let order = self.inbox_order();
        self.record_inbox_shown_with(&order);
    }

    /// Like [`Self::record_inbox_shown`], reusing a pre-computed [`Order`] so callers such as
    /// `inbox_model::poll` compute `inbox_order()` once instead of twice.
    pub(crate) fn record_inbox_shown_with(&mut self, order: &Order) {
        if self.tab_layout() != crate::layout_state::TabLayout::Inbox {
            return;
        }
        let inputs = ShownInputs {
            generation: order.generation,
            ui: self.kernel.slots.get(&crate::restore::RESTORE).inbox,
            surface: self.nav_surface(),
            versions: [
                Tracked::version(&self.route), Tracked::version(&self.tabs),
                self.kernel.slots.version(&crate::restore::RESTORE),
                Tracked::version(&self.composer), Tracked::version(self.composer_ext.attach.queue_tracked()),
                self.kernel.slots.version(&crate::quote::QUOTE),
                self.kernel.slots.version(&crate::projects::HOME_STATE),
                Tracked::version(&self.settings), self.project_state.state_version(),
            ],
        };
        let kept = &self.sidebar_inbox.state_untracked().order.shown;
        if kept.replace(Some(inputs)) == Some(inputs) {
            return;
        }
        let Some(current) = self.nav_current() else { return };
        let keys = self.nav_order();
        if !keys.contains(&current) {
            return;
        }
        let (server, sid) = self.inbox_target(&current);
        let archived = if server == *crate::servers::runtime::active(self) {
            self.session(&sid).is_some_and(|s| s.is_archived()) || self.inbox_archived().iter().any(|a| a.id == sid)
        } else {
            self.sidebar_inbox.servers.iter().find(|(s, _)| s == &server).is_some_and(|(_, rows)| rows.iter().any(|r| r.session.id == sid && r.session.is_archived()))
                || self.sidebar_inbox.archives.get(&server).is_some_and(|a| a.list.iter().any(|s| s.id == sid))
        };
        if archived && self.sidebar_inbox.shown.as_ref().is_some_and(|(k, _)| k == &current) {
            return;
        }
        if self.sidebar_inbox.state_untracked()
            .shown
            .as_ref()
            .is_none_or(|(k, ks)| *k != current || *ks != keys)
        {
            self.sidebar_inbox.shown = Some((current, keys));
        }
        let card_order = super::focus::visible_card_keys(self);
        self.inbox_focus.note_order(card_order);
    }

    /// Picks the inbox successor row after `gone` (sessions on `server`) left the list
    /// (`inbox.tsx:226-248`, `opencode#66558`).
    pub(crate) fn pick_inbox_successor(&self, server: &ServerKey, gone: &[String]) -> Option<String> {
        if self.tab_layout() != crate::layout_state::TabLayout::Inbox {
            return None;
        }
        let (shown_key, shown_keys) = self.sidebar_inbox.shown.as_ref()?;
        let is_gone = |k: &str| {
            let (s, id) = self.inbox_target(k);
            s == *server && gone.iter().any(|g| g == &id)
        };
        if !is_gone(shown_key) {
            return None;
        }
        let visible: std::collections::HashSet<String> = self.nav_order().into_iter().collect();
        inbox_successor(shown_keys, shown_key, |k| {
            visible.contains(k) && !is_gone(k) && !self.tab(k).is_some_and(crate::tabs::Tab::is_draft)
        })
    }

    /// Handles server-pushed `session.archived` / `session.deleted` removals in Inbox layout:
    /// if the removed session is currently open, opens its inbox successor before dropping its tab
    /// (`packages/app/src/shell/tabs/tabs.tsx:739-810`, `inbox.tsx:226-248`, `opencode#66558`).
    /// Returns `true` when this handler took over navigation for the removed session.
    pub(crate) fn on_server_inbox_removed(&mut self, server: &ServerKey, id: &str, deleted: &[String], archived: bool, tx: &mut rune::Tx) -> bool {
        if self.tab_layout() != crate::layout_state::TabLayout::Inbox {
            return false;
        }
        let open_gone = matches!(
            &*self.route,
            crate::Route::Session { id: open, server: on } if on == server && (open == id || deleted.iter().any(|d| d == open) || self.root_of(open) == id)
        );
        let tab = self.tabs.iter().find(|t| t.is(server, id) && !t.is_draft()).map(crate::tabs::Tab::uid);
        if !open_gone {
            if let Some(uid) = tab {
                self.close_tab(&uid, tx);
            }
            return false;
        }
        let single = [id.to_owned()];
        let gone = if deleted.is_empty() { &single[..] } else { deleted };
        if let Some(next) = self.pick_inbox_successor(server, gone) {
            self.open_inbox_session(&next, tx);
            if let Some(uid) = tab {
                self.close_tab(&uid, tx);
            } else {
                self.tabs.retain(|t| t.is_draft() || !t.is(server, id));
                self.save_tabs();
            }
            return true;
        }
        if archived {
            if let Some(uid) = tab {
                self.close_tab(&uid, tx);
            } else {
                self.go_home(tx);
            }
            return true;
        }
        false
    }

    /// Handles a server-pushed `session.archived` event for session `id` on `server`.
    /// Preserves [`Self::on_server_inbox_removed`] in Inbox layout; in tab-strip layouts, skips
    /// sessions with an archive or unarchive move still in flight (so an Archive followed by Undo
    /// before its SSE echo arrives does not re-close the restored tab) and queues matching open
    /// non-draft session tabs not already pending close through
    /// [`crate::tabs::strip_motion::close`] so the active page switches away and closed tabs
    /// remain recoverable via recently closed (`⇧⌘T`). Returns `(moved, closed)`: `moved` is
    /// `true` only when navigation switched away from the archived session (matching
    /// [`Self::on_server_inbox_removed`]), and `closed` is `true` when at least one matching
    /// tab-strip tab was queued for close or closed (`false` in Inbox layout).
    pub(crate) fn on_server_session_archived(&mut self, server: &ServerKey, id: &str, tx: &mut rune::Tx) -> (bool, bool) {
        if self.tab_layout() == crate::layout_state::TabLayout::Inbox {
            return (self.on_server_inbox_removed(server, id, &[], true, tx), false);
        }
        if self.sidebar_inbox.moves.pending(server, id) {
            return (false, false);
        }
        let uids: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| !t.is_draft() && t.server == *server && t.id == id && !crate::tabs::strip_motion::closing(self, t))
            .map(crate::tabs::Tab::uid)
            .collect();
        if uids.is_empty() {
            return (false, false);
        }
        let moved = self.current_tab_str().is_some_and(|cur| uids.iter().any(|u| u.as_str() == cur));
        for uid in &uids {
            crate::tabs::strip_motion::close(self, uid, tx);
        }
        (moved, true)
    }

    /// Whether the inbox shows root session `id` of `server` on its Working shelf: Working is
    /// placed there and the session is in `inbox_sections`' Working group (running, and not
    /// archived, pinned or an automation's). One session's lookup rather than the whole order, so
    /// the tab strip can ask in any layout.
    pub(crate) fn inbox_on_shelf(&self, server: &ServerKey, id: &str) -> bool {
        if self.kernel.slots.get(&crate::restore::RESTORE).inbox.working_placement != crate::restore::WorkingPlacement::Shelf {
            return false;
        }
        if crate::tabs::pins::state(self).doc.is_pinned(&crate::tabs::pins::PinRef::new(server.clone(), id)) {
            return false;
        }
        self.inbox_entry_of(server, id).is_some_and(|e| {
            e.status == crate::inbox_model::InboxStatus::Working && !e.session.is_archived() && !e.session.is_snoozed(*self.now_ms) && !crate::view::is_automation(&e.session.title)
        })
    }

    /// The inbox's rows in order (`inbox_sections`), read again only when something they're read
    /// from changed. Route-only changes derive `(open, selected_working, selected_snoozed, selected_archived)` in O(N)
    /// over the cached route-independent `rows` slice without re-sorting or cloning row strings.
    pub fn inbox_order(&self) -> Rc<Order> {
        let entries_key = self.inbox_entries_key();
        let route_ver = Tracked::version(&self.route);
        let key = (entries_key, route_ver);
        if let Some(cached) = &*self.sidebar_inbox.order.order.borrow()
            && cached.key == key
        {
            return cached.order.clone();
        }
        let derived = {
            let entries = self.sidebar_inbox.order.entries.borrow();
            entries.as_ref().filter(|c| c.key == entries_key).and_then(|c| {
                let selected = match &*self.route {
                    crate::Route::Session { id, server } if !self.settings_open() => Some((server, self.root_of(id))),
                    _ => None,
                };
                let loc = locate_selected(&c.rows, &c.groups, selected);
                loc.found.then(|| {
                    GENERATION.set(GENERATION.get() + 1);
                    Rc::new(Order {
                        rows: c.rows.clone(),
                        groups: c.groups.clone(),
                        pinned: c.pinned,
                        more: c.more,
                        open: loc.open,
                        selected_working: loc.selected_working,
                        selected_snoozed: loc.selected_snoozed,
                        selected_archived: loc.selected_archived,
                        generation: GENERATION.get(),
                    })
                })
            })
        };
        if let Some(order) = derived {
            *self.sidebar_inbox.order.order.borrow_mut() = Some(CachedOrder { key, order: order.clone() });
            return order;
        }
        let sections = self.inbox_sections_with(true, true);
        let order = Rc::new(Order::of(self, &sections));
        let pure = sections.current.is_empty()
            && sections.selected_archived.is_none_or(|i| {
                let e = &sections.archived[i];
                super::cutoff::archived_passes(e.session, super::cutoff::for_server(self, e.server))
            });
        {
            let mut entries = self.sidebar_inbox.order.entries.borrow_mut();
            if pure {
                *entries = Some(CachedEntries {
                    key: entries_key,
                    rows: order.rows.clone(),
                    groups: order.groups.clone(),
                    pinned: order.pinned,
                    more: order.more,
                });
            } else if entries.as_ref().is_some_and(|c| c.key != entries_key) {
                *entries = None;
            }
        }
        *self.sidebar_inbox.order.order.borrow_mut() = Some(CachedOrder { key, order: order.clone() });
        order
    }

    /// Everything route-independent `inbox_sections` reads: the app's versions of what's tracked
    /// (excluding `self.route`), and of the inbox's own state what a row's place depends on
    /// (another server's rows, the requests' ages, the archived list). The tick and the laid-out
    /// height move it every second while something works, so the inbox's state isn't read by
    /// version.
    fn inbox_entries_key(&self) -> u64 {
        let mut h = DefaultHasher::new();
        (
            crate::session_cost::sessions_structural_version(self),
            Tracked::version(&self.recent_page),
            Tracked::version(&self.running),
            Tracked::version(&self.requests),
            Tracked::version(&self.pending),
            self.kernel.slots.version(&crate::permission::PERMISSION_SENT),
            Tracked::version(&self.inboxes),
            Tracked::version(&self.projects),
            Tracked::version(&self.settings),
            self.kernel.slots.version(&crate::settings::SETTINGS_SCREEN),
            self.kernel.slots.version(&crate::session_menu::MENUS),
        )
            .hash(&mut h);
        self.kernel.slots.version(&crate::tabs::pins::PINS).hash(&mut h);
        self.kernel.slots.get(&crate::restore::RESTORE).inbox_server_cutoffs.hash(&mut h);
        crate::servers::runtime::active(self).hash(&mut h);
        crate::servers::runtime::version().hash(&mut h);
        let inbox = &*self.sidebar_inbox;
        inbox.snooze_epoch.get().hash(&mut h);
        // The requests' ages, whatever order the map keeps them in.
        inbox.asked.len().hash(&mut h);
        inbox.asked.iter().fold(0u64, |acc, kv| {
            let mut one = DefaultHasher::new();
            kv.hash(&mut one);
            acc ^ one.finish()
        }).hash(&mut h);
        self.inbox_archived().iter().map(|a| (&a.id, &a.title, a.archived())).for_each(|a| a.hash(&mut h));
        inbox.other_servers_hash(&mut h);
        h.finish()
    }
}
