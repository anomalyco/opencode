//! Narrow O(1) gates and per-strip UID/data/memo cache for [`super`].
//!
//! Splits the strip cache gate into `StripDataGateKey` (tab faces, marks, mute, draft, selection)
//! and `StripViewGateKey` (route, active index, menu owner, viewport, palette, hints, audio) so
//! switching tabs or updating view-only chrome reuses cached per-tab metadata and `base_hash` in
//! O(1) without calling `marks_snapshot`, `compute_tab_meta`, or hashing all `N` tabs, while
//! preserving exact reactive subscriptions for the enclosing `titlebar`/`sidebar` region.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_kernel::Slot;
use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use rune::{Spring, Tracked};
use rune_kit::shell::TabItemStatus;
use rustc_hash::FxHasher;

use super::super::sidebar;
use crate::App;

pub(super) type CellVer = (u64, u64);
type PalKey = (usize, u64, bool, bool, bool, u16);

pub(super) const CAP: usize = 16;

#[inline]
pub(super) fn cell_ver<T>(t: &Tracked<T>) -> CellVer {
    (Tracked::id(t), Tracked::version(t))
}

#[inline]
pub(super) fn slot_ver<T: 'static>(s: &App, slot: &'static Slot<T>) -> CellVer {
    (s.kernel.slots.cell_id(slot), s.kernel.slots.version(slot))
}

/// Non-delta transcript signal version while `App::unsent` retains any entry, so
/// `App::run_expected` / `prompt_in_flight` transitions (such as `session.shell.started`
/// appending a `Message::Note`) invalidate cached busy marks without waking on intra-step
/// streaming deltas or when the outbox is empty.
#[inline]
pub(super) fn transcript_signal_version(s: &App) -> Option<CellVer> {
    if Tracked::untracked(&s.unsent).session_ids().next().is_none() {
        return None;
    }
    let (cell, ver) = cell_ver(&s.transcripts);
    Some(s.transcript_edits.session_signal_version(cell, ver))
}

#[inline]
pub(super) fn shrink_if_excess<T>(v: &mut Vec<T>) {
    if v.capacity() > v.len().saturating_mul(2).saturating_add(8) {
        v.shrink_to_fit();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RequestsExtraVer {
    perm_sent: CellVer,
    settings: CellVer,
    sidebar_inbox: CellVer,
}

/// Narrow O(1) gate key covering route-independent per-tab metadata (`tab_face`, status marks,
/// mute, inactive draft flag, multi-selection) and their `base_hash`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct StripDataGateKey {
    tabs_ver: u64,
    tabs_sessions_stamp: u64,
    sessions_lineage: CellVer,
    session_states_ver: CellVer,
    projects_ver: CellVer,
    new_worktree_ver: CellVer,
    sandboxes_ver: u64,
    checkout_ver: CellVer,
    running_ver: CellVer,
    working_jobs: CellVer,
    inboxes_ver: CellVer,
    requests_ver: CellVer,
    pending_ver: CellVer,
    requests_extra: Option<RequestsExtraVer>,
    stops_ver: CellVer,
    starts_ver: CellVer,
    unsent_ver: CellVer,
    transcript_signal: Option<CellVer>,
    unread_ready: bool,
    prefs_gen: u64,
    unread_gen: u64,
    sel_ver: Option<CellVer>,
    draft_stamp: (u64, bool),
    settings_open: bool,
    shown_when_settings: Option<u64>,
    vertical: bool,
    hide_avatars: bool,
    locale_id: &'static str,
}

/// Narrow O(1) gate key covering route, active tab, menu owner, and strip-wide visual chrome so a
/// change here hits [`CachedStripData`] without recomputing `compute_tab_meta` across all `N` tabs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct StripViewGateKey {
    route_ver: CellVer,
    active_index: Option<usize>,
    menu_owner_idx: Option<usize>,
    track_layout: bool,
    viewport_bits: Option<u32>,
    has_trailing: bool,
    keymap_ver: Option<u64>,
    width_lock_bits: Option<u32>,
    sidebar_w_bits: Option<u32>,
    pal_key: PalKey,
    icons_ver: CellVer,
    scale_bits: u32,
    switching: bool,
    spring_bits: Option<(u32, u32)>,
    show_hints: bool,
    sel_on: bool,
    sel_mod: bool,
    sel_active: bool,
    can_tear: bool,
    touch_controls: bool,
    hover_none: bool,
    heard: u64,
}

/// Cached title source for one tab slot, avoiding heap allocation for clean single-line titles.
pub(super) enum CachedTitle {
    Fallback,
    TabTrimmed,
    SessionTrimmed(usize),
    Owned(Box<str>),
}

/// Cached project source for one tab slot, avoiding repeated `project_for_session` scans.
#[derive(Clone, Copy)]
pub(super) enum CachedProject {
    None,
    Active(usize),
    Parked,
}

/// Route-independent metadata for one tab slot inside [`CachedStripData`].
pub(super) struct CachedTabData {
    pub title: CachedTitle,
    pub dir_session: Option<usize>,
    pub project: CachedProject,
    pub mark_closed: Option<TabItemStatus>,
    pub mark_open: Option<TabItemStatus>,
    pub muted: bool,
    pub has_draft_inactive: bool,
    pub multi: bool,
}

/// Route-independent per-tab metadata and pre-hashed baseline digest shared across tab switches and
/// view-only chrome changes.
pub(super) struct CachedStripData {
    gate: StripDataGateKey,
    bare: Vec<bool>,
    labels: Vec<Option<String>>,
    pub tabs: Vec<CachedTabData>,
    pub base_hash: u64,
}

impl CachedStripData {
    pub(super) fn new(
        gate: StripDataGateKey,
        bare: Vec<bool>,
        labels: Vec<Option<String>>,
        tabs: Vec<CachedTabData>,
        base_hash: u64,
    ) -> Self {
        Self { gate, bare, labels, tabs, base_hash }
    }
}

struct StripMemoHit {
    gate: StripViewGateKey,
    previewed: Option<String>,
    shortcuts: Option<Vec<Option<usize>>>,
    strip_ver: u64,
}

struct StripCacheEntry {
    tabs_cell: u64,
    key: String,
    tabs_ver: u64,
    active: ServerKey,
    indices: Rc<[usize]>,
    nav_ids: Rc<[String]>,
    nav_ids_ver: u64,
    order_ver: u64,
    data: Option<Rc<CachedStripData>>,
    memo: Option<StripMemoHit>,
}

thread_local! {
    static STRIP_CACHE: RefCell<VecDeque<StripCacheEntry>> = const { RefCell::new(VecDeque::new()) };
}

pub(super) struct LookupHit {
    pub order: Rc<[usize]>,
    pub nav_ids: Rc<[String]>,
    pub nav_ids_ver: u64,
    pub order_ver: u64,
    pub data: Option<Rc<CachedStripData>>,
    pub strip_ver: Option<u64>,
}

pub(super) fn data_gate_key(
    s: &App,
    tabs_ver: u64,
    settings_open: bool,
    vertical: bool,
    sel_on: bool,
    hide_avatars: bool,
    locale_id: &'static str,
) -> StripDataGateKey {
    let reqs_non_empty = !Tracked::untracked(&s.requests).is_empty();
    let shown_when_settings = settings_open.then(|| {
        let r = s.kernel.slots.untracked(&crate::restore::RESTORE);
        let mut h = FxHasher::default();
        (r.shown.as_deref(), r.shown_server().map(ServerKey::as_str)).hash(&mut h);
        h.finish()
    });
    StripDataGateKey {
        tabs_ver,
        tabs_sessions_stamp: super::stamp::open_tabs_sessions_stamp(s, false),
        sessions_lineage: crate::session_cost::sessions_lineage_version(s),
        session_states_ver: cell_ver(&s.services.session_states),
        projects_ver: crate::session_cost::projects_structural_version(s),
        new_worktree_ver: slot_ver(s, &crate::new_worktree::NEW_WORKTREE),
        sandboxes_ver: opencode_kit::model::project_sandboxes_version(),
        checkout_ver: cell_ver(s.checkout.tracked()),
        running_ver: cell_ver(&s.running),
        working_jobs: slot_ver(s, &crate::subagents::WORKING_JOBS),
        inboxes_ver: cell_ver(&s.inboxes),
        requests_ver: cell_ver(&s.requests),
        pending_ver: cell_ver(&s.pending),
        requests_extra: reqs_non_empty.then(|| RequestsExtraVer {
            perm_sent: slot_ver(s, &crate::permission::PERMISSION_SENT),
            settings: cell_ver(&s.settings),
            sidebar_inbox: cell_ver(s.sidebar_inbox.state_tracked()),
        }),
        stops_ver: cell_ver(&s.stops),
        starts_ver: cell_ver(&s.queue.starts),
        unsent_ver: cell_ver(&s.unsent),
        transcript_signal: transcript_signal_version(s),
        unread_ready: crate::session_menu::unread::ready(s),
        prefs_gen: crate::session_menu::preferences::current_generation(),
        unread_gen: crate::session_menu::unread::current_generation(),
        sel_ver: sel_on.then(|| slot_ver(s, &sidebar::selection::SIDEBAR_SELECTION)),
        draft_stamp: sidebar::pins::draft_stamp(s),
        settings_open,
        shown_when_settings,
        vertical,
        hide_avatars,
        locale_id,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn view_gate_key(
    s: &App,
    active_index: Option<usize>,
    menu_owner_idx: Option<usize>,
    track_layout: bool,
    viewport_bits: Option<u32>,
    has_trailing: bool,
    keymap_ver: Option<u64>,
    width_lock_bits: Option<u32>,
    sidebar_w_bits: Option<u32>,
    pal_key: PalKey,
    icons_ver: CellVer,
    scale_bits: u32,
    switching: bool,
    spring: Option<Spring>,
    show_hints: bool,
    sel_on: bool,
    sel_mod: bool,
    sel_active: bool,
    can_tear: bool,
    touch_controls: bool,
    hover_none: bool,
    heard: u64,
) -> StripViewGateKey {
    StripViewGateKey {
        route_ver: cell_ver(&s.route),
        active_index,
        menu_owner_idx,
        track_layout,
        viewport_bits,
        has_trailing,
        keymap_ver,
        width_lock_bits,
        sidebar_w_bits,
        pal_key,
        icons_ver,
        scale_bits,
        switching,
        spring_bits: spring.map(|sp| (sp.duration.to_bits(), sp.bounce.to_bits())),
        show_hints,
        sel_on,
        sel_mod,
        sel_active,
        can_tear,
        touch_controls,
        hover_none,
        heard,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn lookup(
    tabs_cell: u64,
    key: &str,
    tabs_ver: u64,
    here: &ServerKey,
    indices: &[usize],
    data_gate: Option<StripDataGateKey>,
    view_gate: Option<StripViewGateKey>,
    bare: &[bool],
    labels: &[Option<String>],
    previewed: Option<&str>,
    shortcuts: Option<&[Option<usize>]>,
) -> Option<LookupHit> {
    STRIP_CACHE.with_borrow(|entries| {
        let e = entries.iter().find(|e| {
            e.tabs_cell == tabs_cell
                && e.key.as_str() == key
                && e.tabs_ver == tabs_ver
                && e.indices.as_ref() == indices
        })?;
        let matched_data = data_gate.filter(|_| e.active == *here).and_then(|dg| {
            e.data
                .as_ref()
                .filter(|d| d.gate == dg && d.bare.as_slice() == bare && d.labels.as_slice() == labels)
        });
        let strip_ver = matched_data.and_then(|_| {
            view_gate.and_then(|vg| {
                e.memo
                    .as_ref()
                    .filter(|m| {
                        m.gate == vg
                            && m.previewed.as_deref() == previewed
                            && m.shortcuts.as_deref() == shortcuts
                    })
                    .map(|m| m.strip_ver)
            })
        });
        let data = if strip_ver.is_some() { None } else { matched_data.map(Rc::clone) };
        Some(LookupHit {
            order: Rc::clone(&e.indices),
            nav_ids: Rc::clone(&e.nav_ids),
            nav_ids_ver: e.nav_ids_ver,
            order_ver: e.order_ver,
            data,
            strip_ver,
        })
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn store(
    tabs_cell: u64,
    key: &str,
    tabs_ver: u64,
    here: &ServerKey,
    order: &Rc<[usize]>,
    nav_ids: &Rc<[String]>,
    nav_ids_ver: u64,
    order_ver: u64,
    ids_from_cache: bool,
    data_from_cache: bool,
    data: Option<&Rc<CachedStripData>>,
    view_gate: Option<StripViewGateKey>,
    strip_ver: Option<u64>,
    previewed: Option<&str>,
    shortcuts: Option<&[Option<usize>]>,
) {
    let memo = view_gate.zip(strip_ver).map(|(g, ver)| StripMemoHit {
        gate: g,
        previewed: previewed.map(str::to_owned),
        shortcuts: shortcuts.map(<[Option<usize>]>::to_vec),
        strip_ver: ver,
    });
    STRIP_CACHE.with_borrow_mut(|entries| {
        if let Some(e) = entries.iter_mut().find(|e| e.tabs_cell == tabs_cell && e.key.as_str() == key) {
            if !ids_from_cache {
                e.tabs_ver = tabs_ver;
                e.indices = Rc::clone(order);
                e.nav_ids = Rc::clone(nav_ids);
                e.nav_ids_ver = nav_ids_ver;
                e.order_ver = order_ver;
                e.data = None;
                e.memo = None;
            }
            if !data_from_cache {
                e.data = data.map(Rc::clone);
                if e.data.is_some() && e.active != *here {
                    e.active = here.clone();
                }
            }
            e.memo = if e.data.is_some() { memo } else { None };
        } else {
            if entries.len() >= CAP {
                entries.pop_front();
            }
            let stored_data = data.map(Rc::clone);
            entries.push_back(StripCacheEntry {
                tabs_cell,
                key: key.to_owned(),
                tabs_ver,
                active: here.clone(),
                indices: Rc::clone(order),
                nav_ids: Rc::clone(nav_ids),
                nav_ids_ver,
                order_ver,
                memo: if stored_data.is_some() { memo } else { None },
                data: stored_data,
            });
        }
    });
}

/// Preserves the exact reactive subscriptions `compute_tab_meta` would establish on a full pass so
/// enclosing `titlebar`/`sidebar` regions still invalidate on status, project, or server updates.
///
/// `s.transcripts` is intentionally not read here (matching `App::last_settled_for`, which reads
/// it untracked) so intra-step streaming deltas never wake `titlebar`/`sidebar`; non-delta
/// transcript edits that can flip `App::run_expected` are forwarded via
/// [`transcript_signal_version`] in `StripDataGateKey` and `open_tabs_sessions_stamp`.
pub(super) fn subscribe_hit(s: &App, tabs_len: usize) {
    if tabs_len == 0 {
        return;
    }
    let _ = &*s.checkout;
    let _ = &*s.projects;
    let _ = s.kernel.slots.get(&crate::new_worktree::NEW_WORKTREE);
    let _ = &*s.running;
    let _ = s.kernel.slots.get(&crate::subagents::WORKING_JOBS);
    let _ = &*s.inboxes;
    let _ = &*s.requests;
    let _ = &*s.pending;
    let _ = &*s.stops;
    let _ = &*s.queue.starts;
    let _ = &*s.unsent;
    if !s.requests.is_empty() {
        let _ = s.kernel.slots.get(&crate::permission::PERMISSION_SENT);
        let _ = &*s.settings;
        let _ = &*s.sidebar_inbox;
    }
}

/// Evicts stale-window tab-strip cache entries and shrinks excess capacity on single-window idle
/// rest or periodic maintenance while keeping `active_tabs_cell` warm.
pub(crate) fn rest_trim(active_tabs_cell: u64) {
    STRIP_CACHE.with(|cell| {
        if let Ok(mut entries) = cell.try_borrow_mut() {
            entries.retain_mut(|e| {
                if e.tabs_cell != active_tabs_cell {
                    return false;
                }
                if let Some(d) = e.data.as_mut().and_then(Rc::get_mut) {
                    shrink_if_excess(&mut d.bare);
                    shrink_if_excess(&mut d.labels);
                    shrink_if_excess(&mut d.tabs);
                }
                if let Some(m) = &mut e.memo
                    && let Some(sc) = &mut m.shortcuts
                {
                    shrink_if_excess(sc);
                }
                true
            });
            entries.shrink_to_fit();
        }
    });
    super::stamp::rest_trim(active_tabs_cell);
}

/// Up to four strip-local tab positions whose derived `TabMeta` flags can differ from baseline
/// `(is_active = false, is_open = false, routed = false, menu_open = false)`.
#[derive(Clone, Copy)]
pub(super) struct StripOverlay {
    pub active_index: Option<usize>,
    pub open_idx: Option<usize>,
    pub routed_idx: Option<usize>,
    pub menu_owner_idx: Option<usize>,
}

#[inline]
fn title_to_cached(title: &Cow<'_, str>, is_fallback: bool, session_row: Option<usize>) -> CachedTitle {
    if is_fallback {
        return CachedTitle::Fallback;
    }
    match title {
        Cow::Owned(owned) => CachedTitle::Owned(owned.as_str().into()),
        Cow::Borrowed(_) => match session_row {
            Some(row) => CachedTitle::SessionTrimmed(row),
            None => CachedTitle::TabTrimmed,
        },
    }
}

#[inline]
fn project_to_cached(projects: &[Project], project: Option<&Project>) -> CachedProject {
    match project {
        None => CachedProject::None,
        Some(pr) => match projects.iter().position(|p| std::ptr::eq(p, pr)) {
            Some(idx) => CachedProject::Active(idx),
            None => CachedProject::Parked,
        },
    }
}

/// Builds route-independent per-tab metadata and its baseline digest on a `StripDataGateKey` miss.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_cached_strip_data(
    s: &App,
    here: &ServerKey,
    tabs_ref: &[crate::tabs::Tab],
    indices: &[usize],
    tabs_len: usize,
    vertical: bool,
    hide_avatars: bool,
    sel_on: bool,
    bare: &[bool],
    labels: &[Option<String>],
    gate: StripDataGateKey,
) -> CachedStripData {
    let sessions_ref: &[SessionInfo] = Tracked::untracked(&s.sessions);
    let projects_ref: &[Project] = Tracked::untracked(&s.projects);
    let marks_snap = (tabs_len > 0).then(|| s.marks_snapshot());
    let mut h = FxHasher::default();
    (vertical, hide_avatars).hash(&mut h);
    let mut cached_tabs = Vec::with_capacity(tabs_len);
    let mut idx = 0usize;
    for &tab_i in indices {
        let Some(t) = tabs_ref.get(tab_i) else { continue };
        let draft = t.is_draft();
        let (title_cow, title_cached, dir_session, dir, project, project_cached) = if draft {
            let project = super::draft_project(s, t);
            (
                Cow::Borrowed(opencode_i18n::t!("session.tab.session")),
                CachedTitle::Fallback,
                None,
                t.directory.as_str(),
                project,
                project_to_cached(projects_ref, project),
            )
        } else if t.server != *here {
            let (title_cow, is_fallback) = super::classify_tab_title(&t.title);
            let title_cached = title_to_cached(&title_cow, is_fallback, None);
            let project = s.checkout.project(&t.server, &t.id);
            let project_cached = if project.is_some() { CachedProject::Parked } else { CachedProject::None };
            (title_cow, title_cached, None, t.directory.as_str(), project, project_cached)
        } else {
            let row = (!sessions_ref.is_empty()).then(|| s.session_index(&t.id)).flatten();
            let info = row.and_then(|r| sessions_ref.get(r));
            let session_row = info.and(row);
            let raw_title = info.map_or(t.title.as_str(), |i| &*i.title);
            let (title_cow, is_fallback) = super::classify_tab_title(raw_title);
            let title_cached = title_to_cached(&title_cow, is_fallback, session_row);
            let dir = info.map_or(t.directory.as_str(), |i| i.directory.as_str());
            let project = super::active_project(s, info, dir);
            (title_cow, title_cached, session_row, dir, project, project_to_cached(projects_ref, project))
        };
        let uid = t.uid_str();
        let multi = sel_on
            && opencode_ui::virtual_key::with_prefixed_key("tab:", uid, |sel_key| {
                sidebar::selection::is_selected(s, sel_key)
            });
        let (mark_closed, mark_open) = match &marks_snap {
            Some(snap) => super::status_pair_with(s, here, t, snap),
            None => (None, None),
        };
        let muted = !draft
            && crate::session_menu::preferences::muted(&t.server, &t.id)
            && mark_closed != Some(TabItemStatus::Busy);
        let has_draft_inactive = !draft && sidebar::pins::session_has_draft(s, &t.server, &t.id, false);
        let hide_av = hide_avatars || bare.get(idx).copied().unwrap_or(false);
        let lbl = vertical
            .then(|| labels.get(idx).and_then(Option::as_deref).filter(|l| !l.is_empty()))
            .flatten();
        let project_key = project.map(|pr| {
            (pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str())
        });
        (
            tab_i,
            uid,
            draft,
            t.server.as_str(),
            hide_av,
            lbl,
            title_cow.as_ref(),
            dir,
            project_key,
            (mark_closed, mark_open, muted, has_draft_inactive, multi),
        )
            .hash(&mut h);
        cached_tabs.push(CachedTabData {
            title: title_cached,
            dir_session,
            project: project_cached,
            mark_closed,
            mark_open,
            muted,
            has_draft_inactive,
            multi,
        });
        idx += 1;
    }
    CachedStripData::new(gate, bare.to_vec(), labels.to_vec(), cached_tabs, h.finish())
}

/// Resolves one tab's [`super::TabMeta`] in O(1) from [`CachedTabData`] without rescanning
/// `sessions`, `projects`, `marks_snapshot`, mute preferences, or parked drafts.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_tab_meta<'a>(
    s: &'a App,
    sessions: &'a [SessionInfo],
    projects: &'a [Project],
    here: &ServerKey,
    open_session_id: Option<&str>,
    t: &'a crate::tabs::Tab,
    cached: &CachedTabData,
    is_active: bool,
    ctx: super::StripCtx<'a>,
) -> super::TabMeta<'a> {
    let title = match &cached.title {
        CachedTitle::Fallback => Cow::Borrowed(opencode_i18n::t!("session.tab.session")),
        CachedTitle::TabTrimmed => Cow::Borrowed(t.title.trim()),
        CachedTitle::SessionTrimmed(row) => sessions
            .get(*row)
            .map_or_else(|| super::tab_title_cow(&t.title), |i| Cow::Borrowed(i.title.trim())),
        CachedTitle::Owned(owned) => Cow::Owned(owned.as_ref().to_owned()),
    };
    let dir = cached
        .dir_session
        .and_then(|row| sessions.get(row))
        .map_or(t.directory.as_str(), |i| i.directory.as_str());
    let project = match cached.project {
        CachedProject::None => None,
        CachedProject::Active(idx) => projects.get(idx),
        CachedProject::Parked => super::project_of(s, t),
    };
    let is_open = open_session_id == Some(t.id.as_str()) && (t.is_draft() || t.server == *here);
    let mark = if is_open { cached.mark_open } else { cached.mark_closed };
    let menu_open = super::menu_matches_tab(ctx.menu_on, t);
    let routed = !t.is_draft()
        && ctx.routed_session.is_some_and(|(server, root)| *server == t.server && root == t.id);
    super::TabMeta {
        face: super::TabFace { title, session_title: None, dir, project },
        mark,
        muted: cached.muted,
        has_draft: !is_active && cached.has_draft_inactive,
        marked: menu_open || cached.multi,
        routed,
    }
}

/// Computes the strip's `rune::memo` version in O(1) from the cached `base_hash`, strip-wide
/// view header, and at most four overlay positions (plus `shortcuts` while Mod hints are shown).
#[allow(clippy::too_many_arguments)]
pub(super) fn compute_strip_ver(
    key: &str,
    vertical: bool,
    track_layout: bool,
    viewport_bits: Option<u32>,
    has_trailing: bool,
    keymap_ver: Option<u64>,
    sidebar_w_bits: Option<u32>,
    tabs_len: usize,
    base_hash: u64,
    overlay: StripOverlay,
    cached_tabs: &[CachedTabData],
    shortcuts: Option<&[Option<usize>]>,
    hide_avatars: bool,
    sel_active: bool,
    previewed: Option<&str>,
    ctx: super::StripCtx<'_>,
) -> u64 {
    let mut h = FxHasher::default();
    (
        (key, vertical, track_layout, viewport_bits, has_trailing, keymap_ver, tabs_len, base_hash),
        (ctx.pal_key, ctx.icons_ver, ctx.scale_bits, ctx.locale_id),
        (ctx.active_index, ctx.switching, ctx.spring.map(|sp| (sp.duration.to_bits(), sp.bounce.to_bits()))),
        (ctx.show_hints, ctx.sel_on, ctx.sel_mod, sel_active, hide_avatars),
        (ctx.can_tear, ctx.touch_controls, ctx.hover_none, ctx.width_lock_bits, previewed, sidebar_w_bits),
        ctx.heard,
        (overlay.active_index, overlay.open_idx, overlay.routed_idx, overlay.menu_owner_idx),
    )
        .hash(&mut h);
    for idx in [overlay.active_index, overlay.open_idx, overlay.routed_idx, overlay.menu_owner_idx]
        .into_iter()
        .flatten()
    {
        if let Some(c) = cached_tabs.get(idx) {
            let is_active = overlay.active_index == Some(idx);
            let is_open = overlay.open_idx == Some(idx);
            let menu_open = overlay.menu_owner_idx == Some(idx);
            let routed = overlay.routed_idx == Some(idx);
            let mark = if is_open { c.mark_open } else { c.mark_closed };
            (idx, mark, c.muted, !is_active && c.has_draft_inactive, menu_open || c.multi, menu_open, routed)
                .hash(&mut h);
        }
    }
    if let Some(sc) = shortcuts {
        sc.hash(&mut h);
    }
    h.finish()
}

/// Owned heap bytes retained by the tab-strip TLS UID/data/memo/stamp caches, deduplicating shared
/// `Rc<[String]>` nav-id slices.
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes() -> usize {
    let strip_bytes = STRIP_CACHE.with(|cell| {
        let Ok(entries) = cell.try_borrow() else { return 0 };
        let mut seen_nav = std::collections::HashSet::new();
        entries.iter().fold(
            entries.capacity().saturating_mul(size_of::<StripCacheEntry>()),
            |acc, e| {
                let mut total = acc
                    .saturating_add(e.key.capacity())
                    .saturating_add(e.indices.len().saturating_mul(size_of::<usize>()));
                if !e.nav_ids.is_empty()
                    && seen_nav.insert(Rc::as_ptr(&e.nav_ids).cast::<()>().addr())
                {
                    total = total
                        .saturating_add(e.nav_ids.len().saturating_mul(size_of::<String>()))
                        .saturating_add(
                            e.nav_ids
                                .iter()
                                .fold(0usize, |a, s| a.saturating_add(s.capacity())),
                        );
                }
                if let Some(d) = &e.data {
                    total = total
                        .saturating_add(size_of::<CachedStripData>())
                        .saturating_add(d.bare.capacity().saturating_mul(size_of::<bool>()))
                        .saturating_add(
                            d.labels
                                .capacity()
                                .saturating_mul(size_of::<Option<String>>()),
                        )
                        .saturating_add(d.labels.iter().fold(0usize, |a, l| {
                            a.saturating_add(l.as_ref().map_or(0, String::capacity))
                        }))
                        .saturating_add(d.tabs.capacity().saturating_mul(size_of::<CachedTabData>()))
                        .saturating_add(d.tabs.iter().fold(0usize, |a, t| match &t.title {
                            CachedTitle::Owned(s) => a.saturating_add(s.len()),
                            _ => a,
                        }));
                }
                if let Some(m) = &e.memo {
                    total = total
                        .saturating_add(m.previewed.as_ref().map_or(0, String::capacity))
                        .saturating_add(m.shortcuts.as_ref().map_or(0, |v| {
                            v.capacity().saturating_mul(size_of::<Option<usize>>())
                        }));
                }
                total
            },
        )
    });
    strip_bytes.saturating_add(super::stamp::estimated_bytes())
}
