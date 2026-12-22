//! Cached narrow `SessionInfo` stamp for the Sidebar's sessions list.
//!
//! Replaces raw `sessions_structural_version(s)` in `sidebar_sessions_stamp` so steady streaming
//! `session.updated` bumps on an already-top working session within the same displayed relative-age
//! bucket do not bust `"sidebar-contents"` (`~1.64 MiB` / `3,500` allocs per rebuild), while any
//! reordering, tie change, cross-server overtake, pinned-child update, title/badge/unread/archived/
//! cutoff change, or relative-age boundary crossing invalidates immediately.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};

use opencode_kit::model::{OptTimestamp, Pending, SessionInfo, SessionOutcome};
use rune::Tracked;
use rustc_hash::{FxHashMap, FxHasher};

use crate::{App, Source};

const CACHE_CAP: usize = 16;

/// Displayed relative-age bucket for `ts` relative to `now_min`, matching `inbox_model::age`
/// and `switcher::relative_time` thresholds (`< 60 s` -> "now"/"Just now",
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

#[derive(Clone, Copy, PartialEq, Eq)]
struct BaseKey {
    structural: (u64, u64),
    recent_page: (u64, u64),
    now_min: i64,
    include_subagents: bool,
    other_servers_hash: Option<u64>,
    parked_nav_stamp: u64,
    archives_len: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct EphemeralKey {
    running_ver: (u64, u64),
    working_jobs: u64,
    requests_ver: (u64, u64),
    pending_ver: (u64, u64),
    inboxes_ver: (u64, u64),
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

#[derive(Clone, Copy, PartialEq, Eq)]
struct WorkingJobsKey {
    jobs: (u64, u64),
    checkout: (u64, u64),
    /// Only `Source::Fixture` remaps the active server's job scope to `""` (`job_tracker_on`);
    /// storing its `Tracked::id` catches both `Fixture <-> Live` flips and temporary `with_server`
    /// swaps that rotate `checkout.slot.active` without bumping `checkout.state`.
    fixture_source: Option<u64>,
}

/// Cached per-row inputs and derived values stored in sorted display order so `structural`,
/// `recent_page`, `now_min`, or `parked_bounds` bumps reuse `recent_page.time`, `age_bucket`,
/// `partition_point`, and `base_digest` whenever visible row state and order are unchanged.
#[derive(Clone, Copy)]
struct CachedRow {
    row_idx: usize,
    ts: i64,
    updated: i64,
    created: i64,
    age: i64,
    updated_age: i64,
    parked_lo: usize,
    parked_hi: usize,
    text_hash: u64,
    busy: OptTimestamp,
    idle: OptTimestamp,
    archived: OptTimestamp,
    unread: bool,
    outcome: SessionOutcome,
    tied_with_prev: bool,
}

struct StampCache {
    base_key: BaseKey,
    ephemeral_key: EphemeralKey,
    lineage: (u64, u64),
    rows: Vec<CachedRow>,
    parked_bounds: ParkedNavBounds,
    base_digest: Option<u64>,
    digest: u64,
}

thread_local! {
    static CACHE: RefCell<VecDeque<StampCache>> = const { RefCell::new(VecDeque::new()) };
    static LAST_ACTIVE: Cell<u64> = const { Cell::new(0) };
    static WORKING_JOBS_DIGEST: Cell<Option<(WorkingJobsKey, u64)>> = const { Cell::new(None) };
}

#[inline]
fn cmp_row(sessions: &[SessionInfo], a: &CachedRow, b: &CachedRow) -> Ordering {
    b.ts.cmp(&a.ts)
        .then_with(|| sessions[a.row_idx].id.as_str().cmp(sessions[b.row_idx].id.as_str()))
}

#[inline]
fn parked_rank(bounds: &[i64], ts: i64) -> (usize, usize) {
    let lo = bounds.partition_point(|&t| t > ts);
    // `refresh_parked_nav_bounds` sorts `bounds` strictly descending (`sort_unstable_by` + `dedup`).
    (lo, lo + usize::from(bounds.get(lo) == Some(&ts)))
}

#[inline]
fn row_text_hash(i: &SessionInfo) -> u64 {
    let mut h = FxHasher::default();
    (&*i.title).hash(&mut h);
    if i.outcome == SessionOutcome::Custom {
        i.outcome_str().hash(&mut h);
    }
    h.finish()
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
                if sessions.is_empty() {
                    return;
                }
                let has_parked = !running.is_empty()
                    || !requests.is_empty()
                    || inboxes.values().any(|ib| !ib.items.is_empty() || ib.compaction.is_some())
                    || pending.iter().any(|p| matches!(p, Pending::Permission { .. }))
                    || s.working_jobs_on(key).next().is_some();
                if !has_parked {
                    return;
                }
                let mut by_id: FxHashMap<&str, &SessionInfo> =
                    FxHashMap::with_capacity_and_hasher(sessions.len(), Default::default());
                for i in sessions {
                    by_id.entry(i.id.as_str()).or_insert(i);
                }
                let push_chain = |sid: &str, dest: &mut Vec<i64>| {
                    let mut cur = by_id.get(sid).copied();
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
                        cur = by_id.get(parent).copied();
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

/// SplitMix64 finalizer applied before summing per-entry `FxHasher` outputs so linear swaps
/// (for example, swapping trailing fields between two entries) cannot cancel out.
#[inline]
fn mix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Order-independent untracked digest of the active background-job fields read by the sidebar
/// and navigation (`server`, `session_id`, normalized `time.started`, and active count).
///
/// `working_jobs_on` already filters to running background jobs (`CodeMode` / non-persistent
/// `Shell`), so unrelated `WORKING_JOBS` slot bumps do not invalidate the sidebar or nav cache.
/// Memoized per thread on the untracked `(cell_id, version)` of `WORKING_JOBS` and `checkout`
/// (plus the active `Source::Fixture` cell id) so repeated calls within a frame stay O(1) without
/// registering any `Tracked` reads.
pub(crate) fn working_jobs_sidebar_digest(s: &App) -> u64 {
    let checkout = s.checkout.tracked();
    let key = WorkingJobsKey {
        jobs: (
            s.kernel.slots.cell_id(&crate::subagents::WORKING_JOBS),
            s.kernel.slots.version(&crate::subagents::WORKING_JOBS),
        ),
        checkout: (Tracked::id(checkout), Tracked::version(checkout)),
        fixture_source: matches!(Tracked::untracked(&s.source), Source::Fixture)
            .then(|| Tracked::id(&s.source)),
    };
    if let Some((cached_key, digest)) = WORKING_JOBS_DIGEST.with(Cell::get)
        && cached_key == key
    {
        return digest;
    }
    let mut sum = 0u64;
    let mut count = 0usize;
    for server in s.checkout.keys_untracked_ref() {
        let server_key = server.as_str();
        for job in s.working_jobs_on(server) {
            let mut h = FxHasher::default();
            (server_key, job.session_id.as_str(), job.time.started.max(0)).hash(&mut h);
            sum = sum.wrapping_add(mix64(h.finish()));
            count += 1;
        }
    }
    let digest = if count == 0 {
        0
    } else {
        let mut h = FxHasher::default();
        (count, sum).hash(&mut h);
        h.finish()
    };
    WORKING_JOBS_DIGEST.with(|cell| cell.set(Some((key, digest))));
    digest
}

fn hash_updated_order(
    s: &App,
    ids: impl Iterator<Item = impl AsRef<str>>,
    remote_bounds: &[i64],
    h: &mut FxHasher,
) {
    let mut rows: Vec<(i64, &str)> = Vec::new();
    for raw in ids {
        let sid = raw.as_ref();
        if let Some(info) = s.session_untracked(sid) {
            rows.push((info.updated, info.id.as_str()));
        }
        let root = s.root_of(sid);
        if root != sid
            && let Some(info) = s.session_untracked(root)
        {
            rows.push((info.updated, info.id.as_str()));
        }
    }
    if rows.len() > 1 {
        rows.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
        rows.dedup();
    }
    if rows.is_empty() || (rows.len() == 1 && remote_bounds.is_empty()) {
        return;
    }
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

/// Computes `(lineage_cell_id, digest)` for the sessions list without touching any `Tracked`
/// cells outside `sidebar-contents`'s own subscriptions.
pub(crate) fn stamp(s: &App) -> (u8, u64, u64) {
    let lineage = crate::session_cost::sessions_lineage_version(s);
    let structural = crate::session_cost::sessions_structural_version(s);
    let recent_page_ver = (Tracked::id(&s.recent_page), Tracked::version(&s.recent_page));
    let now_min = match *s.kernel.slots.untracked(&crate::tick::NOW_MINUTE) {
        Some(min) => min * 60_000,
        None => s.now_ms.div_euclid(60_000) * 60_000,
    };
    let settings = Tracked::untracked(&s.settings);
    let include_subagents = settings.new_navigation.subagents;
    let inbox_state = s.sidebar_inbox.state_untracked();
    let parked_nav_stamp = s.checkout.parked_nav_stamp(s);
    let archives_len: usize = inbox_state.archives.values().map(|a| a.list.len()).sum();
    let servers_digest = crate::servers::runtime::servers_semantic_digest();
    let other_servers_hash = (parked_nav_stamp != 0 || servers_digest != 0 || archives_len != 0).then(|| {
        parked_nav_stamp
            ^ servers_digest.wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ (archives_len as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9)
    });
    let base_key = BaseKey {
        structural,
        recent_page: recent_page_ver,
        now_min,
        include_subagents,
        other_servers_hash,
        parked_nav_stamp,
        archives_len,
    };
    let ephemeral_key = EphemeralKey {
        running_ver: (Tracked::id(&s.running), Tracked::version(&s.running)),
        working_jobs: working_jobs_sidebar_digest(s),
        requests_ver: (Tracked::id(&s.requests), Tracked::version(&s.requests)),
        pending_ver: (Tracked::id(&s.pending), Tracked::version(&s.pending)),
        inboxes_ver: (Tracked::id(&s.inboxes), Tracked::version(&s.inboxes)),
    };

    let digest = CACHE.with_borrow_mut(|entries| {
        let pos = entries.iter().position(|c| c.lineage.0 == lineage.0);
        if let Some(i) = pos
            && entries[i].base_digest.is_some()
            && entries[i].lineage == lineage
            && entries[i].base_key == base_key
            && entries[i].ephemeral_key == ephemeral_key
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
                    base_key,
                    ephemeral_key,
                    lineage: (0, 0),
                    rows: Vec::new(),
                    parked_bounds: ParkedNavBounds::default(),
                    base_digest: None,
                    digest: 0,
                });
                entries.len() - 1
            }
        };
        let cache = &mut entries[idx];
        let base_digest = if let Some(bd) = cache.base_digest
            && cache.lineage == lineage
            && cache.base_key == base_key
        {
            bd
        } else {
            let sessions = Tracked::untracked(&s.sessions);
            let recent_page = Tracked::untracked(&s.recent_page);
            let same_shape = cache.base_digest.is_some()
                && cache.lineage == lineage
                && cache.base_key.include_subagents == base_key.include_subagents;
            let same_structural = same_shape && cache.base_key.structural == structural;
            let same_recent_page = same_shape && cache.base_key.recent_page == recent_page_ver;
            let same_now_min = same_shape && cache.base_key.now_min == now_min;
            let had_parked_activity = same_shape && !cache.parked_bounds.activity.is_empty();
            let parked_refreshed = cache.parked_bounds.stamp != parked_nav_stamp
                || cache.parked_bounds.include_subagents != include_subagents
                || cache.parked_bounds.archives_len != archives_len;
            if parked_refreshed {
                refresh_parked_nav_bounds(
                    s,
                    include_subagents,
                    parked_nav_stamp,
                    archives_len,
                    &mut cache.parked_bounds,
                );
            }
            let activity = &cache.parked_bounds.activity;
            let has_parked_activity = !activity.is_empty();
            let same_parked_activity = same_shape && !parked_refreshed && had_parked_activity;
            let mut dirty = !same_shape
                || cache.base_key.other_servers_hash != other_servers_hash
                || had_parked_activity != has_parked_activity;
            let mut sorted = true;
            if !same_shape {
                cache.rows.clear();
                cache.rows.extend(
                    sessions
                        .iter()
                        .enumerate()
                        .filter(|(_, i)| include_subagents || i.parent.is_none())
                        .map(|(row_idx, i)| {
                            let ts = recent_page.time(i);
                            let age = age_bucket(now_min, ts);
                            let updated_age =
                                if i.updated == ts { age } else { age_bucket(now_min, i.updated) };
                            let (parked_lo, parked_hi) = if has_parked_activity {
                                parked_rank(activity, ts)
                            } else {
                                (0, 0)
                            };
                            CachedRow {
                                row_idx,
                                ts,
                                updated: i.updated,
                                created: i.created,
                                age,
                                updated_age,
                                parked_lo,
                                parked_hi,
                                text_hash: row_text_hash(i),
                                busy: i.busy,
                                idle: i.idle,
                                archived: i.archived(),
                                unread: i.unread(),
                                outcome: i.outcome,
                                tied_with_prev: false,
                            }
                        }),
                );
                if cache.rows.capacity() > cache.rows.len().saturating_mul(2).saturating_add(64) {
                    cache.rows.shrink_to(cache.rows.len());
                }
                sorted = cache
                    .rows
                    .is_sorted_by(|a, b| cmp_row(sessions, a, b) != Ordering::Greater);
            } else if same_structural && same_recent_page {
                if !same_now_min || (has_parked_activity && !same_parked_activity) {
                    for row in &mut cache.rows {
                        let age = if same_now_min { row.age } else { age_bucket(now_min, row.ts) };
                        let updated_age = if row.updated == row.ts {
                            age
                        } else if same_now_min {
                            row.updated_age
                        } else {
                            age_bucket(now_min, row.updated)
                        };
                        let (parked_lo, parked_hi) = if !has_parked_activity {
                            (0, 0)
                        } else if same_parked_activity {
                            (row.parked_lo, row.parked_hi)
                        } else {
                            parked_rank(activity, row.ts)
                        };
                        if age != row.age
                            || updated_age != row.updated_age
                            || (has_parked_activity
                                && (parked_lo != row.parked_lo || parked_hi != row.parked_hi))
                        {
                            dirty = true;
                        }
                        row.age = age;
                        row.updated_age = updated_age;
                        row.parked_lo = parked_lo;
                        row.parked_hi = parked_hi;
                    }
                }
            } else {
                // `sessions` has no single-row dirty marker, so scan every visible row to avoid
                // missing edits to non-top rows while skipping SipHash `recent_page.time`,
                // `age_bucket`, `partition_point`, and `project`/`id` reads on unchanged fields.
                let mut prev_ts: Option<i64> = None;
                let mut prev_idx = 0usize;
                let mut prev_ts_changed = false;
                for row in &mut cache.rows {
                    let i = &sessions[row.row_idx];
                    let ts = if same_recent_page && i.idle == row.idle && i.created == row.created {
                        row.ts
                    } else {
                        recent_page.time(i)
                    };
                    let ts_changed = ts != row.ts;
                    let (updated, updated_changed) = if same_structural {
                        (row.updated, false)
                    } else {
                        (i.updated, i.updated != row.updated)
                    };
                    let age =
                        if same_now_min && !ts_changed { row.age } else { age_bucket(now_min, ts) };
                    let updated_age = if updated == ts {
                        age
                    } else if same_now_min && !updated_changed {
                        row.updated_age
                    } else {
                        age_bucket(now_min, updated)
                    };
                    let (parked_lo, parked_hi) = if !has_parked_activity {
                        (0, 0)
                    } else if same_parked_activity && !ts_changed {
                        (row.parked_lo, row.parked_hi)
                    } else {
                        parked_rank(activity, ts)
                    };
                    let mut row_dirty = age != row.age
                        || updated_age != row.updated_age
                        || (has_parked_activity
                            && (parked_lo != row.parked_lo || parked_hi != row.parked_hi));
                    if !same_structural {
                        let archived = i.archived();
                        let unread = i.unread();
                        let text_hash = row_text_hash(i);
                        row_dirty |= i.created != row.created
                            || i.busy != row.busy
                            || i.idle != row.idle
                            || archived != row.archived
                            || unread != row.unread
                            || i.outcome != row.outcome
                            || text_hash != row.text_hash;
                        row.created = i.created;
                        row.busy = i.busy;
                        row.idle = i.idle;
                        row.archived = archived;
                        row.unread = unread;
                        row.outcome = i.outcome;
                        row.text_hash = text_hash;
                        row.updated = updated;
                    }
                    row.ts = ts;
                    row.age = age;
                    row.updated_age = updated_age;
                    row.parked_lo = parked_lo;
                    row.parked_hi = parked_hi;
                    if let Some(pts) = prev_ts {
                        if sorted
                            && (ts > pts
                                || (ts == pts
                                    && (ts_changed || prev_ts_changed)
                                    && sessions[prev_idx].id.as_str() > i.id.as_str()))
                        {
                            sorted = false;
                        }
                        let tied = ts == pts;
                        if tied != row.tied_with_prev {
                            row.tied_with_prev = tied;
                            row_dirty = true;
                        }
                    }
                    dirty |= row_dirty;
                    prev_ts = Some(ts);
                    prev_idx = row.row_idx;
                    prev_ts_changed = ts_changed;
                }
            }
            if !sorted {
                cache.rows.sort_unstable_by(|a, b| cmp_row(sessions, a, b));
                dirty = true;
            }
            let bd = if let Some(prev_bd) = cache.base_digest
                && !dirty
            {
                prev_bd
            } else {
                let mut bh = FxHasher::default();
                (lineage, include_subagents, other_servers_hash, cache.rows.len()).hash(&mut bh);
                let mut prev_ts: Option<i64> = None;
                for row in &mut cache.rows {
                    let i = &sessions[row.row_idx];
                    let tied_with_prev = prev_ts == Some(row.ts);
                    row.tied_with_prev = tied_with_prev;
                    prev_ts = Some(row.ts);
                    (
                        row.row_idx,
                        tied_with_prev,
                        i.project.as_str(),
                        &*i.title,
                        row.archived,
                        row.created,
                        row.busy,
                        row.idle,
                        row.unread,
                        i.outcome_str(),
                        row.age,
                        row.updated_age,
                    )
                        .hash(&mut bh);
                    if has_parked_activity {
                        (row.parked_lo, row.parked_hi).hash(&mut bh);
                    }
                }
                bh.finish()
            };
            cache.base_key = base_key;
            cache.lineage = lineage;
            cache.base_digest = Some(bd);
            bd
        };

        let mut h = FxHasher::default();
        (base_digest, ephemeral_key.working_jobs).hash(&mut h);
        {
            let running = Tracked::untracked(&s.running);
            let inboxes = Tracked::untracked(&s.inboxes);
            let pending = Tracked::untracked(&s.pending);
            let working_iter = running
                .iter()
                .map(String::as_str)
                .chain(s.working_jobs_on(s.checkout.active_untracked()).map(|j| j.session_id.as_str()))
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
                let mut rh = FxHasher::default();
                let proj = s.session_untracked(sid).map(|i| i.project.as_str());
                (sid.as_str(), proj).hash(&mut rh);
                req_sum = req_sum.wrapping_add(mix64(rh.finish()));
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
        cache.ephemeral_key = ephemeral_key;
        cache.digest = digest;
        digest
    });
    LAST_ACTIVE.with(|last| last.set(lineage.0));
    (3, lineage.0, digest)
}

/// Evicts stale server sidebar list-stamp entries and shrinks excess vector capacity on
/// single-window idle rest or periodic maintenance while keeping the active server's entry
/// warm so steady commits do not re-sort the session list.
pub(crate) fn rest_trim(active_lineage_cell: u64) {
    WORKING_JOBS_DIGEST.with(|cell| cell.set(None));
    let warm = LAST_ACTIVE.with(|last| last.get() == active_lineage_cell);
    CACHE.with(|cell| {
        if let Ok(mut entries) = cell.try_borrow_mut() {
            entries.retain_mut(|c| {
                let keep = warm && c.lineage.0 == active_lineage_cell;
                if !keep {
                    return false;
                }
                if c.rows.capacity() > c.rows.len().saturating_mul(2).saturating_add(64) {
                    c.rows.shrink_to_fit();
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

/// Owned heap bytes retained by the sidebar list-stamp TLS cache (`rows` and `parked_bounds`
/// vectors).
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes() -> usize {
    CACHE.with(|cell| {
        let Ok(entries) = cell.try_borrow() else { return 0 };
        entries.iter().fold(
            entries.capacity().saturating_mul(size_of::<StampCache>()),
            |acc, c| {
                acc.saturating_add(c.rows.capacity().saturating_mul(size_of::<CachedRow>()))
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
