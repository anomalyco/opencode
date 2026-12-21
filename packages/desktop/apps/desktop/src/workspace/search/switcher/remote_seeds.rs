//! Cached cross-server root-session snapshots for the switcher (`REMOTE_SEEDS_CACHE`).
//!
//! Empty-query opens request only the newest `limit` matching root sessions per parked server so
//! opening the palette after a parked-server SSE update skips cloning every `SessionInfo` and
//! building a full recency map on the input frame.

use std::cell::RefCell;
use std::sync::{Arc, OnceLock};

use opencode_feature_switcher::{SharedRemoteSeed, insert_top_k, is_automation};
use opencode_kernel::Slot;
use opencode_kit::client::Server;
use opencode_kit::model::{Project, SessionInfo, SharedStr};
use opencode_kit::servers::ServerKey;
use rustc_hash::FxHashMap;

use crate::App;

/// Small project lists are cheaper to clone directly than to index for subset filtering.
const SMALL_PROJECTS_LEN: usize = 16;

pub(super) static REMOTE_SEEDS_CACHE: Slot<RemoteSeedsCache> = Slot::new();

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProjectScope {
    Referenced,
    All,
}

struct SeedSlices {
    known: Arc<[SessionInfo]>,
    indexed: Arc<FxHashMap<SharedStr, (i64, i64)>>,
    projects: Arc<[Project]>,
}

impl Clone for SeedSlices {
    fn clone(&self) -> Self {
        Self {
            known: Arc::clone(&self.known),
            indexed: Arc::clone(&self.indexed),
            projects: Arc::clone(&self.projects),
        }
    }
}

enum CachedSeedBody {
    Recent {
        archived: bool,
        limit: usize,
        projects_scope: ProjectScope,
        slices: SeedSlices,
    },
    Full(SeedSlices),
}

struct CachedRemoteSeed {
    home_stamp: u64,
    base: String,
    body: CachedSeedBody,
    used_stamp: Option<u64>,
    used: Arc<[Project]>,
    other: Arc<[Project]>,
}

#[derive(Default)]
pub(super) struct RemoteSeedsCache {
    entries: RefCell<FxHashMap<ServerKey, CachedRemoteSeed>>,
}

type UsedProjects = (Arc<[Project]>, Arc<[Project]>);

struct CachedHit {
    slices: Option<SeedSlices>,
    used_other: Option<UsedProjects>,
    preserved_used: Option<(Option<u64>, UsedProjects)>,
}

fn parked_live_server(s: &mut App, key: &ServerKey) -> Option<Server> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::servers::runtime::live_server_for_key(s, key)
    }
    #[cfg(target_arch = "wasm32")]
    {
        crate::servers::runtime::with_server_no_snap(s, key, |s| match &*s.source {
            crate::Source::Live { server, .. } => Some(server.clone()),
            crate::Source::Fixture => None,
        })
        .flatten()
    }
}

fn empty_projects_arc() -> Arc<[Project]> {
    static EMPTY: OnceLock<Arc<[Project]>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

fn read_parked_used_projects(s: &mut App, key: &ServerKey) -> UsedProjects {
    crate::servers::runtime::with_server_no_snap(s, key, |s| {
        let used: Arc<[Project]> =
            Arc::from(s.used_projects().into_iter().cloned().collect::<Vec<_>>());
        let other: Arc<[Project]> =
            Arc::from(s.other_projects().into_iter().cloned().collect::<Vec<_>>());
        (used, other)
    })
    .unwrap_or_else(|| (empty_projects_arc(), empty_projects_arc()))
}

fn body_slices(
    body: &CachedSeedBody,
    archived: bool,
    need_all_projects: bool,
    recent_limit: Option<usize>,
) -> Option<&SeedSlices> {
    match (body, recent_limit) {
        (CachedSeedBody::Full(slices), _) => Some(slices),
        (
            CachedSeedBody::Recent {
                archived: a,
                limit,
                projects_scope,
                slices,
            },
            Some(req_limit),
        ) if *a == archived
            && *limit >= req_limit
            && (!need_all_projects || *projects_scope == ProjectScope::All) =>
        {
            Some(slices)
        }
        _ => None,
    }
}

fn body_slices_clone(body: &CachedSeedBody) -> SeedSlices {
    match body {
        CachedSeedBody::Recent { slices, .. } | CachedSeedBody::Full(slices) => slices.clone(),
    }
}

fn projects_for_sessions(projects: &[Project], sessions: &[SessionInfo]) -> Arc<[Project]> {
    if projects.is_empty() || sessions.is_empty() {
        return empty_projects_arc();
    }
    let mut by_dir: FxHashMap<&str, usize> =
        FxHashMap::with_capacity_and_hasher(projects.len(), Default::default());
    for (idx, p) in projects.iter().enumerate() {
        // Preserve `Iterator::find`'s first-match semantics on duplicate directories.
        by_dir
            .entry(opencode_kit::path::trim(p.directory.trim()))
            .or_insert(idx);
    }
    let mut by_id: Option<FxHashMap<&str, usize>> = None;
    let mut keep: Vec<usize> = Vec::with_capacity(sessions.len());
    for s in sessions {
        let dir = opencode_kit::path::trim(s.directory.trim());
        let matched = by_dir.get(dir).copied().or_else(|| {
            if s.project == "global" {
                return None;
            }
            let map = by_id.get_or_insert_with(|| {
                let mut map =
                    FxHashMap::with_capacity_and_hasher(projects.len(), Default::default());
                for (idx, p) in projects.iter().enumerate() {
                    map.entry(p.id.as_str()).or_insert(idx);
                }
                map
            });
            map.get(s.project.as_str()).copied()
        });
        if let Some(idx) = matched
            && !keep.contains(&idx)
        {
            keep.push(idx);
        }
    }
    keep.sort_unstable();
    Arc::from(
        keep.into_iter()
            .map(|idx| projects[idx].clone())
            .collect::<Vec<_>>(),
    )
}

fn build_body(
    projects: &[Project],
    sessions: &[SessionInfo],
    recent_page: &crate::recent_page::Page,
    archived: bool,
    need_all_projects: bool,
    recent_limit: Option<usize>,
) -> CachedSeedBody {
    match recent_limit {
        Some(limit) => {
            let cmp = |a: &(i64, &SessionInfo), b: &(i64, &SessionInfo)| {
                b.0.cmp(&a.0)
                    .then_with(|| a.1.id.as_str().cmp(b.1.id.as_str()))
            };
            let mut top: Vec<(i64, &SessionInfo)> = Vec::with_capacity(limit.min(sessions.len()));
            for s in sessions {
                if s.parent.is_none() && s.is_archived() == archived && !is_automation(&s.title) {
                    insert_top_k(&mut top, limit, (recent_page.active_ms(s), s), cmp);
                }
            }
            let mut indexed: FxHashMap<SharedStr, (i64, i64)> =
                FxHashMap::with_capacity_and_hasher(top.len(), Default::default());
            let mut known_vec: Vec<SessionInfo> = Vec::with_capacity(top.len());
            for (active_ms, s) in top {
                indexed.insert(s.id.clone(), (active_ms, s.idle.unwrap_or(0)));
                known_vec.push(s.clone());
            }
            let (projects_scope, projects) =
                if need_all_projects || projects.len() <= SMALL_PROJECTS_LEN {
                    (ProjectScope::All, Arc::from(projects.to_vec()))
                } else {
                    (
                        ProjectScope::Referenced,
                        projects_for_sessions(projects, &known_vec),
                    )
                };
            CachedSeedBody::Recent {
                archived,
                limit,
                projects_scope,
                slices: SeedSlices {
                    known: Arc::from(known_vec),
                    indexed: Arc::new(indexed),
                    projects,
                },
            }
        }
        None => {
            let known_vec: Vec<SessionInfo> = sessions
                .iter()
                .filter(|i| i.parent.is_none())
                .cloned()
                .collect();
            let mut indexed: FxHashMap<SharedStr, (i64, i64)> =
                FxHashMap::with_capacity_and_hasher(known_vec.len(), Default::default());
            for i in &known_vec {
                indexed.insert(
                    i.id.clone(),
                    (recent_page.active_ms(i), i.idle.unwrap_or(0)),
                );
            }
            let projects: Arc<[Project]> = Arc::from(projects.to_vec());
            CachedSeedBody::Full(SeedSlices {
                known: Arc::from(known_vec),
                indexed: Arc::new(indexed),
                projects,
            })
        }
    }
}

pub(super) fn collect(
    app: &mut App,
    archived: bool,
    include_used_projects: bool,
    recent_limit: Option<usize>,
) -> Vec<SharedRemoteSeed> {
    let visible = crate::servers::registry::visible(app);
    let active = crate::servers::runtime::active(app).clone();
    let usable: Vec<ServerKey> = visible.iter().map(|e| e.key()).collect();
    let count = usable.len();
    if let Some(cache) = app.kernel.slots.try_untracked(&REMOTE_SEEDS_CACHE) {
        cache.entries.borrow_mut().retain(|k, _| usable.contains(k));
    }
    let checkout_home_stamp = include_used_projects.then(|| app.checkout.home_data_stamp());
    // Quick Open renders `Action::Project` avatars from `r.projects`, and Archived immediately
    // sends an empty-query remote fetch whose replies resolve project metadata from `r.projects`.
    let need_all_projects = include_used_projects || archived;
    let mut out = Vec::new();
    for key in usable.into_iter().filter(|k| *k != active) {
        let Some(conn) = parked_live_server(app, &key) else {
            continue;
        };
        let Some(home_stamp) = app
            .checkout
            .with_parked_nav(&key, |link, _, _, _, _| link.home_data_stamp())
        else {
            continue;
        };
        let tag = (count >= 2 && !crate::servers::runtime::is_local_sidecar(&key))
            .then(|| crate::servers::registry::label_of(app, &key));
        let cached_hit = app
            .kernel
            .slots
            .try_untracked(&REMOTE_SEEDS_CACHE)
            .and_then(|cache| {
                let map = cache.entries.borrow();
                let entry = map.get(&key)?;
                if entry.home_stamp != home_stamp || entry.base != conn.base {
                    return None;
                }
                let used_other = if !include_used_projects {
                    Some((empty_projects_arc(), empty_projects_arc()))
                } else if entry.used_stamp == checkout_home_stamp {
                    Some((Arc::clone(&entry.used), Arc::clone(&entry.other)))
                } else {
                    None
                };
                let slices =
                    body_slices(&entry.body, archived, need_all_projects, recent_limit).cloned();
                let preserved_used =
                    (slices.is_none() && !include_used_projects && entry.used_stamp.is_some())
                        .then(|| {
                            (
                                entry.used_stamp,
                                (Arc::clone(&entry.used), Arc::clone(&entry.other)),
                            )
                        });
                Some(CachedHit {
                    slices,
                    used_other,
                    preserved_used,
                })
            });
        let (slices, used, other) = if let Some(CachedHit {
            slices: Some(slices),
            used_other,
            ..
        }) = cached_hit
        {
            match used_other {
                Some((used, other)) => (slices, used, other),
                None => {
                    let (used, other) = read_parked_used_projects(app, &key);
                    if let Some(cache) = app.kernel.slots.try_untracked(&REMOTE_SEEDS_CACHE)
                        && let Some(entry) = cache.entries.borrow_mut().get_mut(&key)
                    {
                        entry.used_stamp = checkout_home_stamp;
                        entry.used = Arc::clone(&used);
                        entry.other = Arc::clone(&other);
                    }
                    (slices, used, other)
                }
            }
        } else {
            let (reused_used, preserved_used) = match cached_hit {
                Some(hit) => (hit.used_other, hit.preserved_used),
                None => (None, None),
            };
            let Some(body) = app
                .checkout
                .with_parked_nav(&key, |link, _, _, _, _| {
                    link.with_nav_data(|projects, sessions, recent_page, _, _, _, _, _| {
                        build_body(
                            projects,
                            sessions,
                            recent_page,
                            archived,
                            need_all_projects,
                            recent_limit,
                        )
                    })
                })
                .flatten()
            else {
                continue;
            };
            let (used, other) = if !include_used_projects {
                (empty_projects_arc(), empty_projects_arc())
            } else if let Some((used, other)) = reused_used {
                (used, other)
            } else {
                read_parked_used_projects(app, &key)
            };
            let (stored_stamp, stored_used, stored_other) = if include_used_projects {
                (checkout_home_stamp, Arc::clone(&used), Arc::clone(&other))
            } else if let Some((stamp, (u, o))) = preserved_used {
                (stamp, u, o)
            } else {
                (None, empty_projects_arc(), empty_projects_arc())
            };
            let slices = body_slices_clone(&body);
            if let Some(cache) = app.kernel.slots.try_untracked(&REMOTE_SEEDS_CACHE) {
                cache.entries.borrow_mut().insert(
                    key.clone(),
                    CachedRemoteSeed {
                        home_stamp,
                        base: conn.base.clone(),
                        body,
                        used_stamp: stored_stamp,
                        used: stored_used,
                        other: stored_other,
                    },
                );
            }
            (slices, used, other)
        };
        out.push(SharedRemoteSeed {
            server: key,
            tag,
            conn,
            known: slices.known,
            indexed: slices.indexed,
            projects: slices.projects,
            used,
            other,
        });
    }
    out
}
