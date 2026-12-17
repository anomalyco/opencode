//! Cached narrow `SessionInfo` stamp for full-list sidebar surfaces (`Inbox`, `Customize`,
//! `Recent`, `ConsolidatedList`, `NewNavSessions`).
//!
//! Replaces raw `sessions_structural_version(s)` in `sidebar_sessions_stamp` so steady streaming
//! `session.updated` bumps on an already-top working session within the same displayed relative-age
//! bucket do not bust `"sidebar-contents"` (`~1.64 MiB` / `3,500` allocs per rebuild), while any
//! reordering, tie change, cross-server overtake, pinned-child update, title/badge/unread/archived/
//! cutoff change, or relative-age boundary crossing invalidates immediately.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::{Pending, SessionInfo};
use rune::Tracked;

use super::recent_view::{self, Direction, GroupBy, RECENT_VIEW};
use crate::App;
use crate::tabs::actions::NavSurface;
use crate::tabs::pins::{PINS, PinItem};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const CACHE_CAP: usize = 16;

/// Displayed relative-age bucket for `ts` relative to `now_min`, matching `inbox_model::age`,
/// `recent_view::meta_label`, and `switcher::relative_time` thresholds (`< 60 s` -> "now"/"Just now",
/// then minutes, hours, days, and minute-granular local date past 7 days).
#[inline]
fn age_bucket(now_min: i64, ts: i64) -> i64 {
    if ts <= 0 {
        return i64::MIN;
    }
    let secs = (now_min - ts).div_euclid(1000);
    if secs < 60 {
        0
    } else if secs < 3_600 {
        1 + secs / 60
    } else if secs < 86_400 {
        100 + secs / 3_600
    } else if secs < 7 * 86_400 {
        200 + secs / 86_400
    } else {
        // Past 7 days, preserve both integer-day and local calendar date/DST boundaries.
        1_000 + (now_min - ts).div_euclid(60_000)
    }
}

#[inline]
fn surface_tag(surface: NavSurface) -> u8 {
    match surface {
        NavSurface::Inbox => 1,
        NavSurface::Customize => 2,
        NavSurface::Recent => 3,
        NavSurface::ConsolidatedList => 4,
        NavSurface::NewNavSessions => 5,
        _ => 0,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CacheKey {
    structural: (u64, u64),
    recent_page: (u64, u64),
    now_min: i64,
    surface: u8,
    include_subagents: bool,
    cutoff_days: Option<i64>,
    inbox_cutoff: Option<i64>,
    other_servers_hash: Option<u64>,
    pins_ver: (u64, u64),
    running_ver: (u64, u64),
    working_jobs: u64,
    requests_ver: (u64, u64),
    pending_ver: (u64, u64),
    inboxes_ver: (u64, u64),
    recent_date_group: bool,
    recent_asc: bool,
}

#[derive(Default)]
struct ParkedNavBounds {
    stamp: u64,
    include_subagents: bool,
    archives_len: usize,
    activity: Vec<i64>,
    working_updated: Vec<i64>,
    request_updated: Vec<i64>,
}

struct StampCache {
    key: CacheKey,
    lineage: (u64, u64),
    order: Vec<usize>,
    settled_order: Vec<usize>,
    parked_bounds: ParkedNavBounds,
    digest: u64,
}

thread_local! {
    static CACHE: RefCell<VecDeque<StampCache>> = const { RefCell::new(VecDeque::new()) };
    static LAST_ACTIVE: Cell<(u64, u8)> = const { Cell::new((0, 0)) };
}

#[inline]
fn rank_ts(surface: NavSurface, recent_page: &crate::recent_page::Page, info: &SessionInfo) -> i64 {
    match surface {
        NavSurface::Inbox | NavSurface::Customize => recent_page.active_ms(info),
        NavSurface::Recent | NavSurface::ConsolidatedList | NavSurface::NewNavSessions => recent_page.time(info),
        _ => info.updated,
    }
}

fn ensure_sorted(order: &mut [usize], cmp: impl Fn(usize, usize) -> Ordering) {
    if !order.is_sorted_by(|&a, &b| cmp(a, b) != Ordering::Greater) {
        order.sort_unstable_by(|&a, &b| cmp(a, b));
    }
}

fn refresh_parked_nav_bounds(
    s: &App,
    include_subagents: bool,
    parked_stamp: u64,
    archives_len: usize,
    out: &mut ParkedNavBounds,
) {
    out.stamp = parked_stamp;
    out.include_subagents = include_subagents;
    out.archives_len = archives_len;
    out.activity.clear();
    out.working_updated.clear();
    out.request_updated.clear();
    if parked_stamp == 0 {
        return;
    }
    let here = s.checkout.active_untracked();
    let archives = &s.sidebar_inbox.state_untracked().archives;
    for key in s.checkout.keys_untracked_ref() {
        if key == here {
            continue;
        }
        s.checkout.with_parked_nav(key, |link, _, _, _, _| {
            link.with_nav_data(|_, sessions, recent_page, running, requests, pending, inboxes, _| {
                for info in sessions {
                    if include_subagents || info.parent.is_none() {
                        out.activity.push(recent_page.time(info));
                    }
                }
                if let Some(arch) = archives.get(key) {
                    for info in &arch.list {
                        if include_subagents || info.parent.is_none() {
                            out.activity.push(recent_page.time(info));
                        }
                    }
                }
                let push_chain = |sid: &str, dest: &mut Vec<i64>| {
                    let mut cur = sessions.iter().find(|i| i.id == sid);
                    for _ in 0..32 {
                        let Some(info) = cur else {
                            break;
                        };
                        dest.push(info.updated);
                        let Some(parent) = info.parent.as_deref() else {
                            break;
                        };
                        if parent == info.id.as_str() {
                            break;
                        }
                        cur = sessions.iter().find(|i| i.id == parent);
                    }
                };
                for job in s.working_jobs_on(key) {
                    push_chain(&job.session_id, &mut out.working_updated);
                }
                for rid in running {
                    push_chain(rid, &mut out.working_updated);
                }
                for (iid, ib) in inboxes {
                    if !ib.items.is_empty() || ib.compaction.is_some() {
                        push_chain(iid, &mut out.working_updated);
                    }
                }
                for p in pending {
                    if matches!(p, Pending::Permission { .. }) {
                        push_chain(p.session(), &mut out.working_updated);
                    }
                }
                for (sid, _) in requests {
                    push_chain(sid, &mut out.request_updated);
                }
            });
        });
    }
    for v in [&mut out.activity, &mut out.working_updated, &mut out.request_updated] {
        v.sort_unstable_by(|a, b| b.cmp(a));
        v.dedup();
    }
}

fn hash_updated_order(
    s: &App,
    ids: impl Iterator<Item = impl AsRef<str>>,
    remote_bounds: &[i64],
    h: &mut DefaultHasher,
) {
    let mut rows: Vec<(i64, &str)> = Vec::new();
    for raw in ids {
        let sid = raw.as_ref();
        for target in [sid, s.root_of(sid)] {
            if let Some(info) = s.session_untracked(target) {
                let id = info.id.as_str();
                if !rows.iter().any(|(_, existing)| *existing == id) {
                    rows.push((info.updated, id));
                }
            }
        }
    }
    if rows.is_empty() || (rows.len() == 1 && remote_bounds.is_empty()) {
        return;
    }
    rows.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    rows.len().hash(h);
    let mut prev_ts: Option<i64> = None;
    for (ts, id) in rows {
        let remote = (!remote_bounds.is_empty()).then(|| {
            (
                remote_bounds.partition_point(|&t| t > ts),
                remote_bounds.partition_point(|&t| t >= ts),
            )
        });
        (id, prev_ts == Some(ts), remote).hash(h);
        prev_ts = Some(ts);
    }
}

fn hash_pinned_session(s: &App, sid: &str, h: &mut DefaultHasher) {
    sid.hash(h);
    if let Some(i) = s.session_untracked(sid) {
        (
            true,
            i.project.as_str(),
            &*i.title,
            i.archived(),
            i.created,
            i.busy,
            i.idle,
            i.unread(),
            i.outcome_str(),
        )
            .hash(h);
    } else {
        false.hash(h);
    }
}

/// Computes `(lineage_cell_id, digest)` for list-based sidebar surfaces without touching any
/// `Tracked` cells outside `sidebar-contents`'s own subscriptions.
pub(crate) fn stamp(s: &App, surface: NavSurface) -> (u8, u64, u64) {
    let lineage = crate::session_cost::sessions_lineage_version(s);
    let structural = crate::session_cost::sessions_structural_version(s);
    let recent_page_ver = (Tracked::id(&s.recent_page), Tracked::version(&s.recent_page));
    let now_min = match *s.kernel.slots.untracked(&crate::tick::NOW_MINUTE) {
        Some(min) => min * 60_000,
        None => s.now_ms.div_euclid(60_000) * 60_000,
    };
    let settings = Tracked::untracked(&s.settings);
    let project_state = s.project_state.state_untracked();
    let include_subagents = match surface {
        NavSurface::Customize => project_state.customize.show.subagents,
        NavSurface::NewNavSessions => settings.new_navigation.subagents,
        _ => false,
    };
    let cutoff_days = if surface == NavSurface::NewNavSessions {
        crate::shell::navigation::view_model::show_window_days(&settings.new_navigation)
    } else {
        None
    };
    let here = s.checkout.active_untracked();
    let inbox_cutoff = if surface == NavSurface::Inbox {
        s.kernel
            .slots
            .untracked(&crate::restore::RESTORE)
            .inbox_server_cutoffs
            .as_ref()
            .and_then(|m| m.get(here.scope().as_str()).copied())
    } else {
        None
    };
    let inbox_state = s.sidebar_inbox.state_untracked();
    let mut parked_nav_stamp = 0u64;
    let mut archives_len = 0usize;
    let other_servers_hash = if surface == NavSurface::Inbox && inbox_state.has_other_servers() {
        let mut oh = DefaultHasher::new();
        inbox_state.other_servers_hash(&mut oh);
        Some(oh.finish())
    } else if surface == NavSurface::NewNavSessions {
        parked_nav_stamp = s.checkout.parked_nav_stamp(s);
        archives_len = inbox_state.archives.values().map(|a| a.list.len()).sum();
        let servers_digest = crate::servers::runtime::servers_semantic_digest();
        (parked_nav_stamp != 0 || servers_digest != 0 || archives_len != 0).then(|| {
            parked_nav_stamp
                ^ servers_digest.wrapping_mul(0x9e37_79b9_7f4a_7c15)
                ^ (archives_len as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9)
        })
    } else {
        None
    };
    let pins_ver = match surface {
        NavSurface::Recent => (s.project_state.state_id(), s.project_state.state_version()),
        NavSurface::ConsolidatedList => (s.kernel.slots.cell_id(&PINS), s.kernel.slots.version(&PINS)),
        _ => (0, 0),
    };
    let (recent_date_group, recent_asc) = if surface == NavSurface::ConsolidatedList {
        let view = &s.kernel.slots.untracked(&RECENT_VIEW).view;
        (view.group_by == GroupBy::Date, view.direction == Direction::Asc)
    } else {
        (false, false)
    };
    let key = CacheKey {
        structural,
        recent_page: recent_page_ver,
        now_min,
        surface: surface_tag(surface),
        include_subagents,
        cutoff_days,
        inbox_cutoff,
        other_servers_hash,
        pins_ver,
        running_ver: (Tracked::id(&s.running), Tracked::version(&s.running)),
        working_jobs: s.kernel.slots.version(&crate::subagents::WORKING_JOBS),
        requests_ver: (Tracked::id(&s.requests), Tracked::version(&s.requests)),
        pending_ver: (Tracked::id(&s.pending), Tracked::version(&s.pending)),
        inboxes_ver: (Tracked::id(&s.inboxes), Tracked::version(&s.inboxes)),
        recent_date_group,
        recent_asc,
    };

    let digest = CACHE.with_borrow_mut(|entries| {
        let pos = entries
            .iter()
            .position(|c| c.lineage.0 == lineage.0 && c.key.surface == key.surface);
        if let Some(i) = pos
            && entries[i].key == key
        {
            return entries[i].digest;
        }
        let idx = match pos {
            Some(i) => i,
            None => {
                if entries.len() >= CACHE_CAP {
                    entries.pop_front();
                }
                entries.push_back(StampCache {
                    key,
                    lineage: (0, 0),
                    order: Vec::new(),
                    settled_order: Vec::new(),
                    parked_bounds: ParkedNavBounds::default(),
                    digest: 0,
                });
                entries.len() - 1
            }
        };
        let cache = &mut entries[idx];
        let sessions = Tracked::untracked(&s.sessions);
        let recent_page = Tracked::untracked(&s.recent_page);
        let same_shape = cache.lineage == lineage
            && cache.key.surface == key.surface
            && cache.key.include_subagents == key.include_subagents;
        if !same_shape {
            cache.order.clear();
            cache.order.extend(
                sessions
                    .iter()
                    .enumerate()
                    .filter(|(_, i)| include_subagents || i.parent.is_none())
                    .map(|(i, _)| i),
            );
            if cache.order.capacity() > cache.order.len().saturating_mul(2).saturating_add(64) {
                cache.order.shrink_to(cache.order.len());
            }
            if surface == NavSurface::Inbox {
                cache.settled_order.clear();
                cache.settled_order.extend_from_slice(&cache.order);
                if cache.settled_order.capacity() > cache.settled_order.len().saturating_mul(2).saturating_add(64) {
                    cache.settled_order.shrink_to(cache.settled_order.len());
                }
            } else {
                cache.settled_order.clear();
                cache.settled_order.shrink_to_fit();
            }
        }
        ensure_sorted(&mut cache.order, |a, b| {
            let (sa, sb) = (&sessions[a], &sessions[b]);
            rank_ts(surface, recent_page, sb)
                .cmp(&rank_ts(surface, recent_page, sa))
                .then_with(|| sa.id.as_str().cmp(sb.id.as_str()))
        });
        if surface == NavSurface::Inbox {
            ensure_sorted(&mut cache.settled_order, |a, b| {
                let (sa, sb) = (&sessions[a], &sessions[b]);
                sb.idle
                    .unwrap_or(sb.updated)
                    .cmp(&sa.idle.unwrap_or(sa.updated))
                    .then_with(|| sa.id.as_str().cmp(sb.id.as_str()))
            });
        }
        let (remote_active, remote_settled) = if surface == NavSurface::Inbox && other_servers_hash.is_some() {
            inbox_state.other_server_rank_bounds()
        } else {
            (Vec::new(), Vec::new())
        };
        if surface == NavSurface::NewNavSessions
            && (cache.parked_bounds.stamp != parked_nav_stamp
                || cache.parked_bounds.include_subagents != include_subagents
                || cache.parked_bounds.archives_len != archives_len)
        {
            refresh_parked_nav_bounds(
                s,
                include_subagents,
                parked_nav_stamp,
                archives_len,
                &mut cache.parked_bounds,
            );
        }

        let mut h = DefaultHasher::new();
        (lineage, key.surface, include_subagents, recent_asc, other_servers_hash, cache.order.len(), key.working_jobs).hash(&mut h);
        let cutoff_1d = now_min.saturating_sub(DAY_MS);
        let cutoff_7d = now_min.saturating_sub(7 * DAY_MS);
        let cutoff_30d = now_min.saturating_sub(30 * DAY_MS);
        let cutoff_custom = cutoff_days.map(|d| now_min.saturating_sub(d.saturating_mul(DAY_MS)));

        let mut prev_ts: Option<i64> = None;
        for &row_idx in &cache.order {
            let i = &sessions[row_idx];
            let ts = rank_ts(surface, recent_page, i);
            let tied_with_prev = prev_ts == Some(ts);
            prev_ts = Some(ts);
            let age = age_bucket(now_min, ts);
            (
                row_idx,
                tied_with_prev,
                i.project.as_str(),
                &*i.title,
                i.archived(),
                i.created,
                i.busy,
                i.idle,
                i.unread(),
                i.outcome_str(),
                age,
            )
                .hash(&mut h);
            match surface {
                NavSurface::Inbox => {
                    let settled_ts = i.idle.unwrap_or(i.updated);
                    let passes = inbox_cutoff.is_none_or(|c| {
                        c <= 0 || settled_ts.max(i.updated).max(i.created) >= c
                    });
                    (age_bucket(now_min, settled_ts), age_bucket(now_min, i.updated), passes).hash(&mut h);
                    if !remote_active.is_empty() {
                        (
                            remote_active.partition_point(|&t| t > ts),
                            remote_active.partition_point(|&t| t >= ts),
                            remote_settled.partition_point(|&t| t > settled_ts),
                            remote_settled.partition_point(|&t| t >= settled_ts),
                        )
                            .hash(&mut h);
                    }
                }
                NavSurface::Recent => {
                    (ts >= cutoff_7d).hash(&mut h);
                }
                NavSurface::ConsolidatedList => {
                    let day = recent_date_group.then(|| recent_view::local_day_cached(ts, now_min));
                    (ts >= cutoff_7d, day).hash(&mut h);
                }
                NavSurface::NewNavSessions => {
                    let win_bits = u8::from(ts >= cutoff_1d)
                        | (u8::from(ts >= cutoff_7d) << 1)
                        | (u8::from(ts >= cutoff_30d) << 2)
                        | (u8::from(cutoff_custom.is_none_or(|c| ts >= c)) << 3);
                    (win_bits, age_bucket(now_min, i.updated)).hash(&mut h);
                    if !cache.parked_bounds.activity.is_empty() {
                        (
                            cache.parked_bounds.activity.partition_point(|&t| t > ts),
                            cache.parked_bounds.activity.partition_point(|&t| t >= ts),
                        )
                            .hash(&mut h);
                    }
                }
                _ => {}
            }
        }
        if surface == NavSurface::Inbox {
            let mut prev_settled: Option<i64> = None;
            for &row_idx in &cache.settled_order {
                let i = &sessions[row_idx];
                let settled_ts = i.idle.unwrap_or(i.updated);
                (row_idx, prev_settled == Some(settled_ts)).hash(&mut h);
                prev_settled = Some(settled_ts);
            }
        }
        // Always include pinned sessions (even pinned subagents with `parent.is_some()`).
        match surface {
            NavSurface::Recent => {
                for raw in &project_state.recent.pins {
                    if let Some((srv, sid)) = super::state::split(raw)
                        && srv == here.as_str()
                    {
                        hash_pinned_session(s, sid, &mut h);
                    }
                }
            }
            NavSurface::ConsolidatedList => {
                let pins = s.kernel.slots.untracked(&PINS);
                for item in &pins.doc.items {
                    match item {
                        PinItem::Session(r) if r.server == *here => hash_pinned_session(s, &r.session_id, &mut h),
                        PinItem::Group(g) => {
                            for r in &g.sessions {
                                if r.server == *here {
                                    hash_pinned_session(s, &r.session_id, &mut h);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        if surface == NavSurface::NewNavSessions {
            let running = Tracked::untracked(&s.running);
            let inboxes = Tracked::untracked(&s.inboxes);
            let pending = Tracked::untracked(&s.pending);
            let working_iter = running
                .iter()
                .map(String::as_str)
                .chain(s.working_jobs_on(here).map(|j| j.session_id.as_str()))
                .chain(
                    inboxes
                        .iter()
                        .filter(|(_, ib)| !ib.items.is_empty() || ib.compaction.is_some())
                        .map(|(id, _)| id.as_str()),
                )
                .chain(
                    pending
                        .iter()
                        .filter(|p| matches!(p, Pending::Permission { .. }))
                        .map(|p| p.session()),
                );
            hash_updated_order(s, working_iter, &cache.parked_bounds.working_updated, &mut h);
            let requests = Tracked::untracked(&s.requests);
            if requests.len() > 1
                || (!requests.is_empty() && !cache.parked_bounds.request_updated.is_empty())
            {
                hash_updated_order(
                    s,
                    requests.iter().map(|(sid, _)| sid),
                    &cache.parked_bounds.request_updated,
                    &mut h,
                );
            }
        }
        let requests = Tracked::untracked(&s.requests);
        if !requests.is_empty() {
            let mut req_sum = 0u64;
            for (sid, _) in requests {
                let mut rh = DefaultHasher::new();
                let proj = s.session_untracked(sid).map(|i| i.project.as_str());
                (sid.as_str(), proj).hash(&mut rh);
                req_sum = req_sum.wrapping_add(rh.finish());
            }
            req_sum.hash(&mut h);
        }
        let pending = Tracked::untracked(&s.pending);
        if !pending.is_empty() {
            for p in pending {
                let sid = p.session();
                let proj = s.session_untracked(sid).map(|i| i.project.as_str());
                (sid, proj).hash(&mut h);
            }
        }
        let digest = h.finish();
        cache.key = key;
        cache.lineage = lineage;
        cache.digest = digest;
        digest
    });
    LAST_ACTIVE.with(|last| last.set((lineage.0, key.surface)));
    (3, lineage.0, digest)
}

/// Evicts stale server/surface sidebar list-stamp entries and shrinks excess vector capacity on
/// single-window idle rest or periodic maintenance while keeping the active server's most recent
/// sidebar surface warm so steady commits do not re-sort the session list.
pub(crate) fn rest_trim(active_lineage_cell: u64) {
    let last_surface = LAST_ACTIVE.with(|last| {
        let (cell, surf) = last.get();
        (cell == active_lineage_cell && surf != 0).then_some(surf)
    });
    CACHE.with(|cell| {
        if let Ok(mut entries) = cell.try_borrow_mut() {
            entries.retain_mut(|c| {
                let keep = c.lineage.0 == active_lineage_cell
                    && last_surface.is_some_and(|surf| c.key.surface == surf);
                if !keep {
                    return false;
                }
                if c.order.capacity() > c.order.len().saturating_mul(2).saturating_add(64) {
                    c.order.shrink_to_fit();
                }
                if c.settled_order.capacity()
                    > c.settled_order.len().saturating_mul(2).saturating_add(64)
                {
                    c.settled_order.shrink_to_fit();
                }
                if c.parked_bounds.activity.capacity()
                    > c.parked_bounds.activity.len().saturating_mul(2).saturating_add(64)
                {
                    c.parked_bounds.activity.shrink_to_fit();
                }
                if c.parked_bounds.working_updated.capacity()
                    > c.parked_bounds.working_updated.len().saturating_mul(2).saturating_add(32)
                {
                    c.parked_bounds.working_updated.shrink_to_fit();
                }
                if c.parked_bounds.request_updated.capacity()
                    > c.parked_bounds.request_updated.len().saturating_mul(2).saturating_add(32)
                {
                    c.parked_bounds.request_updated.shrink_to_fit();
                }
                true
            });
            entries.shrink_to_fit();
        }
    });
}

/// Owned heap bytes retained by the sidebar list-stamp TLS cache (`order`, `settled_order`,
/// and `parked_bounds` vectors).
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes() -> usize {
    CACHE.with(|cell| {
        let Ok(entries) = cell.try_borrow() else { return 0 };
        entries.iter().fold(
            entries.capacity().saturating_mul(size_of::<StampCache>()),
            |acc, c| {
                acc.saturating_add(c.order.capacity().saturating_mul(size_of::<usize>()))
                    .saturating_add(c.settled_order.capacity().saturating_mul(size_of::<usize>()))
                    .saturating_add(
                        c.parked_bounds
                            .activity
                            .capacity()
                            .saturating_mul(size_of::<i64>()),
                    )
                    .saturating_add(
                        c.parked_bounds
                            .working_updated
                            .capacity()
                            .saturating_mul(size_of::<i64>()),
                    )
                    .saturating_add(
                        c.parked_bounds
                            .request_updated
                            .capacity()
                            .saturating_mul(size_of::<i64>()),
                    )
            },
        )
    })
}
