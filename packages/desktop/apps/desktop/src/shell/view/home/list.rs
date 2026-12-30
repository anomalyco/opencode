//! What Home's session list shows, and in what order:
//! - Sessions an automation made (Flow's `flow: …`) don't get rows of their own: each day group
//!   ends in one quiet row per automation, "Flow · 12 running · 400 done", that opens to them.
//!   Search still finds them.
//! - While the pointer is on the list, its order holds: a session that updates keeps its row and
//!   its day, and one that's new joins the end of its group. When the pointer leaves, the rows
//!   move to their new places on the layout spring.

use std::collections::{HashMap, HashSet};

use opencode_kit::model::{Project, SessionInfo};
use opencode_i18n::t;
use rune::{El, Tx, row};
use rustc_hash::FxHashSet;

use crate::App;
use crate::palette::Pal;

/// Precomputed per-build snapshot of open tabs and `MarksSnapshot` for Home rows and search
/// results, sharing `session/meta/status.rs` as the single source of truth without rescanning
/// `tabs`, `requests`, `pending`, `running`, and `inboxes` per row.
pub(super) struct HomeStatusSnap<'a> {
    open_tabs: FxHashSet<&'a str>,
    marks: crate::session::meta::status::MarksSnapshot<'a>,
}

impl<'a> HomeStatusSnap<'a> {
    pub(super) fn of(s: &'a App) -> Self {
        let active_server = crate::servers::runtime::active(s);
        let open_tabs = s
            .tabs
            .iter()
            .filter(|t| !t.is_draft() && t.server == *active_server && !crate::tabs::strip_motion::closing(s, t))
            .map(|t| t.id.as_str())
            .collect();
        Self { open_tabs, marks: s.marks_snapshot() }
    }

    pub(super) fn is_open(&self, id: &str) -> bool {
        self.open_tabs.contains(id)
    }

    pub(super) fn marks(&self, id: &str) -> crate::session::meta::status::Marks {
        self.marks.marks_for_root(id)
    }
}

/// Title prefixes of sessions an automation creates, with the name its fold shows.
const AUTOMATIONS: &[(&str, &str)] = &[("flow:", "Flow")];

/// An open fold shows at most as many sessions as Home first lists of a person's.
const LIMIT: usize = crate::home_search::HOME_SESSION_LIMIT;

/// Bucket fold count above which automation-name lookup promotes to a SipHash map.
const INDEX_THRESHOLD: usize = 16;

/// The automation that made a session titled `title`, by name.
pub(crate) fn automation(title: &str) -> Option<&'static str> {
    AUTOMATIONS.iter().find(|(prefix, _)| title.starts_with(prefix)).map(|(_, name)| *name)
}

pub(crate) fn is_automation(title: &str) -> bool {
    automation(title).is_some()
}

/// One automation's sessions in a day group.
pub(crate) struct Fold<'a> {
    pub name: &'static str,
    /// Newest first (held while the pointer is on the list), at most `LIMIT`.
    pub sessions: Vec<&'a SessionInfo>,
    pub running: usize,
    pub total: usize,
}

/// A day group: Today, Yesterday, then the rest.
pub(crate) struct Group<'a> {
    pub title: &'static str,
    /// 0 today, 1 yesterday, 2 before.
    pub day: usize,
    pub rows: Vec<&'a SessionInfo>,
    pub folds: Vec<Fold<'a>>,
}

impl Group<'_> {
    /// The rows in the order they show, an open fold's after the person's own.
    pub fn shown_ids(&self, open: bool) -> impl Iterator<Item = &str> {
        let folded = self.folds.iter().filter(move |_| open).flat_map(|f| f.sessions.iter());
        self.rows.iter().chain(folded).map(|s| s.id.as_str())
    }
}

/// Home's day groups, and whether there are older sessions than the ones they hold.
pub(crate) struct Groups<'a> {
    pub days: Vec<Group<'a>>,
    pub more: bool,
}

pub(crate) use crate::home_search::HomeHold as Hold;

impl App {
    /// Home's day groups for `selected` project (`groupSessions`); while Consolidated's inline
    /// search has text, its matches grouped the same way (`search.ts`'s `groups`), preserving
    /// Flow automation folding and hover-held order (`ours.md` §5.8).
    pub(crate) fn home_groups(&self, selected: Option<&Project>) -> Groups<'_> {
        if self.settings.home_search() && !self.search.text.trim().is_empty() {
            return self.home_groups_in(self.home_search_results(selected), LIMIT);
        }
        let mut groups = self.home_groups_in(self.home_roots(selected).collect(), self.home_list_len());
        if selected.is_some() {
            let (scope, _) = crate::home_search::home_search_scope(self);
            groups.more |= self.kernel.slots.get(&crate::home_search::HOME_SEARCH).project_sessions.may_have_more(&scope);
        }
        groups
    }

    fn home_groups_in<'a>(&'a self, roots: Vec<&'a SessionInfo>, limit: usize) -> Groups<'a> {
        let now_ms = self.now_minute_ms();
        let day = |ms: i64| crate::shell::navigation::view_model::dates::local_day_cached(ms, now_ms);
        let (today, yesterday) = (day(now_ms), day(now_ms.saturating_sub(86_400_000)));
        let hold = self.kernel.slots.get(&crate::home_search::HOME_SEARCH).hold.at();
        let bucket = |ses: &SessionInfo| {
            if let Some(&(_, b)) = hold.and_then(|h| h.get(ses.id.as_str())) {
                return b;
            }
            match day(self.recent_page.active_ms(ses)) {
                d if d == today => 0,
                d if d == yesterday => 1,
                _ => 2,
            }
        };
        let busy = self.busy_roots();
        let mut rows: [Vec<&SessionInfo>; 3] = Default::default();
        let mut folds: [Vec<Fold<'_>>; 3] = Default::default();
        let mut fold_idx: [Option<HashMap<&'static str, usize>>; 3] = Default::default();
        let mut people = 0;
        let mut more = false;
        for ses in roots {
            let b = bucket(ses);
            match automation(&ses.title) {
                None if people < limit => {
                    people += 1;
                    rows[b].push(ses);
                }
                None => more = true,
                Some(name) => {
                    let bucket_folds = &mut folds[b];
                    let slot = &mut fold_idx[b];
                    if slot.is_none() && bucket_folds.len() > INDEX_THRESHOLD {
                        *slot = Some(bucket_folds.iter().enumerate().map(|(i, f)| (f.name, i)).collect());
                    }
                    let idx = match slot {
                        Some(map) => *map.entry(name).or_insert_with(|| {
                            let i = bucket_folds.len();
                            bucket_folds.push(Fold { name, sessions: vec![], running: 0, total: 0 });
                            i
                        }),
                        None => match bucket_folds.iter().position(|f| f.name == name) {
                            Some(i) => i,
                            None => {
                                bucket_folds.push(Fold { name, sessions: vec![], running: 0, total: 0 });
                                bucket_folds.len() - 1
                            }
                        },
                    };
                    let fold = &mut bucket_folds[idx];
                    fold.total += 1;
                    fold.running += busy.contains(ses.id.as_str()) as usize;
                    fold.sessions.push(ses);
                }
            }
        }
        if let Some(h) = hold {
            let place = |ses: &&SessionInfo| h.get(ses.id.as_str()).map_or(usize::MAX, |&(at, _)| at);
            for list in rows.iter_mut().chain(folds.iter_mut().flat_map(|f| f.iter_mut().map(|f| &mut f.sessions))) {
                list.sort_by_key(place);
            }
        }
        for fold in folds.iter_mut().flatten() {
            fold.sessions.truncate(LIMIT);
        }
        let rest = if rows[0].is_empty() && folds[0].is_empty() && rows[1].is_empty() && folds[1].is_empty() {
            t!("sidebar.project.recentSessions")
        } else {
            t!("home.sessions.group.older")
        };
        let titles = [t!("home.sessions.group.today"), t!("home.sessions.group.yesterday"), rest];
        let days = rows
            .into_iter()
            .zip(folds)
            .zip(titles)
            .enumerate()
            .filter(|(_, ((rows, folds), _))| !rows.is_empty() || !folds.is_empty())
            .map(|(day, ((rows, folds), title))| Group { title, day, rows, folds })
            .collect();
        Groups { days, more }
    }

    /// Roots with something working in their family.
    fn busy_roots(&self) -> HashSet<&str> {
        self.running.iter().map(|id| self.root_of(id)).collect()
    }

    /// The pointer enters or leaves Home's list: entering holds its order, leaving lets it go.
    /// The rows glide to their places in the next frame's own commit, as the row the pointer left
    /// commits its hover at once in this one.
    pub(crate) fn hold_home_order(&mut self, inside: bool, tx: &mut Tx) {
        let enter_from_free = match (
            &self.kernel.slots.untracked(&crate::home_search::HOME_SEARCH).hold,
            inside,
        ) {
            (Hold::Free, false) | (Hold::Holding { .. }, true) => {
                tx.live_only();
                return;
            }
            (Hold::Leaving { .. }, false) => {
                tx.wake_after(std::time::Duration::ZERO);
                tx.live_only();
                return;
            }
            (Hold::Free, true) => true,
            (Hold::Leaving { .. }, true) | (Hold::Holding { .. }, false) => false,
        };
        if enter_from_free {
            let at = self.home_order();
            self.kernel.slots.get_mut(&crate::home_search::HOME_SEARCH).hold = Hold::Holding { at };
        } else {
            let hold = &mut self.kernel.slots.get_mut(&crate::home_search::HOME_SEARCH).hold;
            *hold = match std::mem::take(hold) {
                Hold::Leaving { at } if inside => Hold::Holding { at },
                Hold::Holding { at } if !inside => Hold::Leaving { at },
                other => other,
            };
            if !inside {
                tx.wake_after(std::time::Duration::ZERO);
            }
        }
        tx.live_only();
    }

    fn home_order(&self) -> HashMap<String, (usize, usize)> {
        let selected = self.home_selected();
        let mut at = HashMap::new();
        for group in self.home_groups(selected).days {
            for ses in group.rows.iter().chain(group.folds.iter().flat_map(|f| &f.sessions)) {
                let n = at.len();
                at.insert(ses.id.to_string(), (n, group.day));
            }
        }
        at
    }

    /// Home lists another page of older sessions.
    fn load_more_home(&mut self) {
        let (scope, _) = crate::home_search::home_search_scope(self);
        self.kernel.slots.get_mut(&crate::home_search::HOME_SEARCH).pages.load_more(scope);
    }

    /// Home's folds open or shut, all together.
    pub(crate) fn toggle_home_automations(&mut self) {
        let r = self.kernel.slots.get_mut(&crate::restore::RESTORE);
        r.inbox.home_automations = !r.inbox.home_automations;
    }
}

/// The list's last item while there are older sessions than it shows.
pub(super) fn load_more(p: &Pal) -> El {
    row().key("load-more").role("listitem").w_full().pt(12.0).center().child(
        crate::widgets::button(t!("common.loadMore"), rune_kit::ButtonVariant::GhostMuted)
            .on_press(|s: &mut App, tx: &mut Tx| {
                s.load_more_home();
                tx.instant();
            })
            .build(&crate::palette::kit(p))
            .key("home-load-more"),
    )
}

/// Settle delay after the last Home scroll/hover-through tick before committing hovered location.
const HOME_SCROLL_HOVER_SETTLE_SECS: f64 = 0.14;
const HOME_HOVER_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x686f_6d65_686f_7672);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScrollTarget {
    Home = 0,
    Search = 1,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum PendingHover {
    #[default]
    Unchanged,
    Set(Option<String>),
}

#[derive(Clone, Debug, Default, PartialEq)]
enum HomeHoverState {
    #[default]
    Idle,
    Scrolling {
        until: f64,
        pending: PendingHover,
        pending_activate: Option<String>,
    },
}

enum HomeHoverEvent<'a> {
    ScrollActivity { now: f64 },
    RowHover { id: &'a str, inside: bool, activate: bool, now: f64 },
    ClearSearchPending,
    Tick { now: f64, on_home: bool },
    Clear,
}

enum HomeHoverEffect {
    Immediate,
    Defer { wake_at: f64 },
    Settle { pending: PendingHover, pending_activate: Option<String> },
    CancelWake,
    None,
}

fn step_home_hover(state: &mut HomeHoverState, event: HomeHoverEvent<'_>) -> HomeHoverEffect {
    match event {
        HomeHoverEvent::ScrollActivity { now } => {
            let next_until = now + HOME_SCROLL_HOVER_SETTLE_SECS;
            match state {
                HomeHoverState::Idle => {
                    *state = HomeHoverState::Scrolling {
                        until: next_until,
                        pending: PendingHover::Unchanged,
                        pending_activate: None,
                    };
                    HomeHoverEffect::Defer { wake_at: next_until }
                }
                HomeHoverState::Scrolling { until, .. } => {
                    *until = (*until).max(next_until);
                    HomeHoverEffect::Defer { wake_at: *until }
                }
            }
        }
        HomeHoverEvent::RowHover { id, inside, activate, now } => match state {
            HomeHoverState::Idle => HomeHoverEffect::Immediate,
            HomeHoverState::Scrolling { until, .. } if now + 1e-6 >= *until => {
                *state = HomeHoverState::Idle;
                HomeHoverEffect::Immediate
            }
            HomeHoverState::Scrolling { until, pending, pending_activate } => {
                if inside {
                    *pending = PendingHover::Set(Some(id.to_owned()));
                    if activate {
                        *pending_activate = Some(id.to_owned());
                    }
                } else {
                    if matches!(pending, PendingHover::Unchanged)
                        || matches!(pending, PendingHover::Set(Some(cur)) if cur == id)
                    {
                        *pending = PendingHover::Set(None);
                    }
                    if activate && pending_activate.as_deref() == Some(id) {
                        *pending_activate = None;
                    }
                }
                *until = (*until).max(now + HOME_SCROLL_HOVER_SETTLE_SECS);
                HomeHoverEffect::Defer { wake_at: *until }
            }
        },
        HomeHoverEvent::ClearSearchPending => {
            if let HomeHoverState::Scrolling { pending_activate, .. } = state {
                *pending_activate = None;
            }
            HomeHoverEffect::None
        }
        HomeHoverEvent::Tick { now, on_home } => match state {
            HomeHoverState::Idle => HomeHoverEffect::None,
            HomeHoverState::Scrolling { .. } if !on_home => {
                *state = HomeHoverState::Idle;
                HomeHoverEffect::CancelWake
            }
            HomeHoverState::Scrolling { until, .. } if now + 1e-6 < *until => {
                HomeHoverEffect::Defer { wake_at: *until }
            }
            HomeHoverState::Scrolling { .. } => {
                let HomeHoverState::Scrolling { pending, pending_activate, .. } = std::mem::take(state) else {
                    unreachable!()
                };
                HomeHoverEffect::Settle { pending, pending_activate }
            }
        },
        HomeHoverEvent::Clear => {
            if matches!(state, HomeHoverState::Scrolling { .. }) {
                *state = HomeHoverState::Idle;
                HomeHoverEffect::CancelWake
            } else {
                HomeHoverEffect::None
            }
        }
    }
}

#[derive(Default)]
struct HomeHoverGate {
    state: HomeHoverState,
    offsets: [Option<[f32; 2]>; 2],
}

/// Untracked scroll-hover gate for Home's session list and search results (`Rc<RefCell<...>>` keeps
/// wheel, scroll-offset, and scroll-through hover transitions from bumping `Tracked` or rebuilding
/// Home per row).
#[derive(Default)]
pub(crate) struct HomeHover(std::rc::Rc<std::cell::RefCell<HomeHoverGate>>);

impl HomeHover {
    pub(crate) fn is_scrolling(&self) -> bool {
        matches!(self.0.borrow().state, HomeHoverState::Scrolling { .. })
    }
}

pub(crate) static HOME_HOVER: opencode_kernel::Slot<HomeHover> = opencode_kernel::Slot::new();

pub(super) fn on_home_wheel(s: &App, tx: &mut Tx) {
    s.clear_hover_prefetch(tx);
    let effect = {
        let mut gate = s.kernel.slots.untracked(&HOME_HOVER).0.borrow_mut();
        step_home_hover(&mut gate.state, HomeHoverEvent::ScrollActivity { now: tx.clock() })
    };
    if let HomeHoverEffect::Defer { wake_at } = effect {
        tx.wake_at_key(HOME_HOVER_WAKE_KEY, wake_at);
    }
}

/// Keeps scroll-hover suppression alive across native scroll ownership and trackpad momentum
/// frames by watching actual scroll-offset movement on Home and Home search scrollers.
pub(super) fn watch_home_scroll(s: &App, target: ScrollTarget) -> impl Fn(rune::ScrollPos) + 'static {
    let gate = s.kernel.slots.untracked(&HOME_HOVER).0.clone();
    let idx = target as usize;
    move |at: rune::ScrollPos| {
        let mut g = gate.borrow_mut();
        let moved = g.offsets[idx].is_some_and(|prev| {
            (prev[0] - at.offset[0]).abs() > 0.01 || (prev[1] - at.offset[1]).abs() > 0.01
        });
        g.offsets[idx] = Some(at.offset);
        if moved
            && matches!(
                at.source,
                rune::ScrollSource::Direct
                    | rune::ScrollSource::Momentum
                    | rune::ScrollSource::EdgeReturn
            )
        {
            let (_, _, now) = rune::scroll_watch_state();
            let _ = step_home_hover(&mut g.state, HomeHoverEvent::ScrollActivity { now });
        }
    }
}

pub(super) fn clear_home_search_pending(s: &App) {
    let mut gate = s.kernel.slots.untracked(&HOME_HOVER).0.borrow_mut();
    let _ = step_home_hover(&mut gate.state, HomeHoverEvent::ClearSearchPending);
}

pub(super) fn on_home_row_hover(s: &mut App, id: &str, inside: bool, activate: bool, tx: &mut Tx) -> bool {
    let effect = {
        let mut gate = s.kernel.slots.untracked(&HOME_HOVER).0.borrow_mut();
        step_home_hover(&mut gate.state, HomeHoverEvent::RowHover { id, inside, activate, now: tx.clock() })
    };
    match effect {
        HomeHoverEffect::Defer { wake_at } => {
            tx.wake_at_key(HOME_HOVER_WAKE_KEY, wake_at);
            false
        }
        HomeHoverEffect::Immediate => {
            let mut changed = false;
            if activate
                && inside
                && !s.kernel.slots.untracked(&crate::home_search::HOME_SEARCH).is_activated(id)
            {
                s.kernel.slots.get_mut(&crate::home_search::HOME_SEARCH).activate(id.to_owned());
                changed = true;
            }
            s.hover_prefetch(id, inside, tx);
            if cfg!(target_arch = "wasm32") {
                return changed;
            }
            if inside {
                if s.kernel.slots.untracked(&crate::home_search::HOME_SEARCH).hovered.as_deref() != Some(id) {
                    s.kernel.slots.get_mut(&crate::home_search::HOME_SEARCH).hovered = Some(id.to_owned());
                    changed = true;
                }
            } else if s.kernel.slots.untracked(&crate::home_search::HOME_SEARCH).hovered.as_deref() == Some(id) {
                s.kernel.slots.get_mut(&crate::home_search::HOME_SEARCH).hovered = None;
                changed = true;
            }
            changed
        }
        HomeHoverEffect::Settle { .. } | HomeHoverEffect::CancelWake | HomeHoverEffect::None => false,
    }
}

pub(crate) fn clear_home_hover(s: &App, tx: &mut Tx) {
    let effect = {
        let mut gate = s.kernel.slots.untracked(&HOME_HOVER).0.borrow_mut();
        step_home_hover(&mut gate.state, HomeHoverEvent::Clear)
    };
    if matches!(effect, HomeHoverEffect::CancelWake) {
        tx.cancel_wake(HOME_HOVER_WAKE_KEY);
    }
}

pub(crate) fn poll_home_hover(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let on_home = *s.route == crate::Route::Home;
    let effect = {
        let mut gate = s.kernel.slots.untracked(&HOME_HOVER).0.borrow_mut();
        step_home_hover(&mut gate.state, HomeHoverEvent::Tick { now, on_home })
    };
    match effect {
        HomeHoverEffect::Defer { wake_at } => {
            tx.wake_at_key(HOME_HOVER_WAKE_KEY, wake_at);
            false
        }
        HomeHoverEffect::CancelWake => {
            tx.cancel_wake(HOME_HOVER_WAKE_KEY);
            false
        }
        HomeHoverEffect::Settle { pending, pending_activate } => {
            tx.cancel_wake(HOME_HOVER_WAKE_KEY);
            let mut changed = false;
            if let Some(ref id) = pending_activate
                && s.home_search_open()
                && !s.kernel.slots.untracked(&crate::home_search::HOME_SEARCH).is_activated(id)
            {
                s.kernel.slots.get_mut(&crate::home_search::HOME_SEARCH).activate(id.clone());
                changed = true;
            }
            if let PendingHover::Set(hovered) = pending {
                if let Some(ref id) = hovered {
                    s.hover_prefetch(id, true, tx);
                }
                if !cfg!(target_arch = "wasm32")
                    && s.kernel.slots.untracked(&crate::home_search::HOME_SEARCH).hovered != hovered
                {
                    s.kernel.slots.get_mut(&crate::home_search::HOME_SEARCH).hovered = hovered;
                    changed = true;
                }
            }
            if changed {
                tx.instant();
                return true;
            }
            false
        }
        HomeHoverEffect::Immediate | HomeHoverEffect::None => false,
    }
}
