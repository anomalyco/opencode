//! Desktop-typed per-server half payload ([`DesktopHalfFields`]) and desktop-only [`Checkout`]
//! / parked-server inspection helpers backing [`super`].

#![forbid(unsafe_code)]

use std::any::Any;
use std::collections::{HashMap, HashSet};

use opencode_kit::model::{Inbox, Pending, Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use opencode_pickers::PickerCatalog;
use rune::Tracked;

#[cfg(not(target_arch = "wasm32"))]
use super::super::half::half_rpc_ver;
use super::super::half::{Checkout, HalfWindowData};
use super::super::host::ServerRuntimeHost;
use crate::Source;
use crate::windows::peer;

/// Desktop-typed reactive fields owned by each [`super::super::half::Half`] behind
/// [`HalfWindowData`] so `half.rs` stays free of desktop app/store types (except `branches`,
/// which stays on `Half` while untouched `remove.rs` accesses `half.branches` directly).
pub(super) struct DesktopHalfFields {
    pub(super) source: Tracked<Source>,
    /// Its file reader, in-flight reads and cached pictures belong to this server.
    pub(super) media: Tracked<crate::attachments::MediaStore>,
    pub(super) pages: Tracked<crate::session_pages::State>,
    pub(super) opening: Tracked<Option<crate::session_pages::Opening>>,
    pub(super) store: Tracked<Box<peer::Link>>,
    pub(super) jobs: crate::jobs::ServerJobs,
    /// Per-server worktree inventory, managed worktrees, last-used worktree, and branch picker.
    pub(super) new_worktree: Tracked<crate::new_worktree::NewWorktree>,
}

impl HalfWindowData for DesktopHalfFields {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn park_media(&mut self) {
        self.media.park();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn has_session(&self, sid: &str) -> bool {
        Tracked::untracked(&self.store).has_session(sid)
    }

    fn has_session_untracked(&self, sid: &str) -> bool {
        Tracked::untracked(&self.store).has_session_untracked(sid)
    }

    fn visit_user_message_ids(&self, mut visit: &mut dyn FnMut(&str)) {
        Tracked::untracked(&self.pages).visit_user_message_ids(&mut visit);
        Tracked::untracked(&self.store).visit_local_user_message_ids(&mut visit);
    }
}

#[inline]
pub(super) fn desktop(data: &dyn HalfWindowData) -> &DesktopHalfFields {
    let Some(fields) = data.as_any().downcast_ref::<DesktopHalfFields>() else {
        unreachable!("HalfWindowData was not DesktopHalfFields");
    };
    fields
}

#[inline]
pub(super) fn desktop_mut(data: &mut dyn HalfWindowData) -> &mut DesktopHalfFields {
    let Some(fields) = data.as_any_mut().downcast_mut::<DesktopHalfFields>() else {
        unreachable!("HalfWindowData was not DesktopHalfFields");
    };
    fields
}

type BrowserRpcVisit<'a> = dyn FnMut(
        bool,
        &HashSet<String>,
        &HashMap<String, Inbox>,
        &[Pending],
        &HashSet<(String, String)>,
    ) + 'a;

type ParkedNavVisit<'a> = dyn FnMut(
        &peer::Link,
        &[String],
        &crate::inbox_model::Branches,
        &crate::new_worktree::NewWorktree,
        (u64, u64),
    ) + 'a;

type ParkedVisit<'a> = dyn FnMut(
        &peer::Link,
        &crate::session_pages::State,
        &PickerCatalog,
        &crate::inbox_model::Branches,
    ) + 'a;

/// Reads a parked server's `sessions` and `running` without swapping checkouts or subscribing.
#[inline]
pub(crate) fn with_parked_session_data<R>(
    host: &dyn ServerRuntimeHost,
    key: &ServerKey,
    f: impl FnOnce(&[SessionInfo], &HashSet<String>) -> R,
) -> Option<R> {
    let mut f = Some(f);
    let mut out = None;
    with_parked_session_data_dyn(host, key, &mut |sessions, running| {
        if let Some(cb) = f.take() {
            out = Some(cb(sessions, running));
        }
    });
    out
}

#[inline(never)]
fn with_parked_session_data_dyn(
    host: &dyn ServerRuntimeHost,
    key: &ServerKey,
    f: &mut dyn FnMut(&[SessionInfo], &HashSet<String>),
) {
    if let Some((_, _, half)) = host.checkout().slot.parked.iter().find(|(k, ..)| k == key) {
        Tracked::untracked(&desktop(half.data.as_ref()).store).with_server_data(f);
    }
}

/// Reads a parked server's browser-RPC activity cells (`synced`, `running`, `inboxes`, `pending`,
/// `requests`) without swapping checkouts or subscribing.
#[inline]
pub(crate) fn with_parked_browser_rpc_data<R>(
    host: &dyn ServerRuntimeHost,
    key: &ServerKey,
    f: impl FnOnce(
        bool,
        &HashSet<String>,
        &HashMap<String, Inbox>,
        &[Pending],
        &HashSet<(String, String)>,
    ) -> R,
) -> Option<R> {
    let mut f = Some(f);
    let mut out = None;
    with_parked_browser_rpc_data_dyn(
        host,
        key,
        &mut |synced, running, inboxes, pending, requests| {
            if let Some(cb) = f.take() {
                out = Some(cb(synced, running, inboxes, pending, requests));
            }
        },
    );
    out
}

#[inline(never)]
fn with_parked_browser_rpc_data_dyn(
    host: &dyn ServerRuntimeHost,
    key: &ServerKey,
    f: &mut BrowserRpcVisit<'_>,
) {
    if let Some((_, _, half)) = host.checkout().slot.parked.iter().find(|(k, ..)| k == key) {
        Tracked::untracked(&desktop(half.data.as_ref()).store).with_browser_rpc_data(f);
    }
}

impl Checkout {
    pub(crate) fn parked_stop_timeout(&self, now_ms: i64) -> Option<f64> {
        self.slot
            .parked
            .iter()
            .filter_map(|(_, _, half)| {
                Tracked::untracked(&desktop(half.data.as_ref()).store).next_stop_timeout(now_ms)
            })
            .reduce(f64::min)
    }

    /// Visits project `id` on a parked `server` by reference without cloning or swapping checkouts.
    #[inline]
    pub(crate) fn with_parked_project<R>(
        &self,
        server: &ServerKey,
        id: &str,
        f: impl FnOnce(Option<&Project>) -> R,
    ) -> R {
        let _ = &*self.state;
        let mut f = Some(f);
        let mut out = None;
        self.with_parked_project_dyn(server, id, &mut |project| {
            if let Some(cb) = f.take() {
                out = Some(cb(project));
            }
        });
        if let Some(out) = out {
            return out;
        }
        match f {
            Some(cb) => cb(None),
            None => unreachable!("with_home_data dropped closure result after invoking it"),
        }
    }

    #[inline(never)]
    fn with_parked_project_dyn(
        &self,
        server: &ServerKey,
        id: &str,
        f: &mut dyn FnMut(Option<&Project>),
    ) {
        if let Some((_, _, half)) = self.slot.parked.iter().find(|(k, ..)| k == server) {
            Tracked::untracked(&desktop(half.data.as_ref()).store).with_home_data(
                |projects, _, _, _, _| {
                    f(projects.iter().find(|p| p.id == id));
                },
            );
        }
    }

    /// Looks up project `id` on a parked `server` without swapping checkouts.
    pub(crate) fn parked_project(&self, server: &ServerKey, id: &str) -> Option<Project> {
        self.with_parked_project(server, id, |p| p.cloned())
    }

    /// Resolves a session's project on a parked `server` by id, exact/worktree directory, or
    /// longest containing project root without swapping checkouts.
    pub(crate) fn parked_project_for_dir(
        &self,
        server: &ServerKey,
        project_id: Option<&str>,
        directory: &str,
    ) -> Option<Project> {
        let _ = &*self.state;
        let (_, _, half) = self.slot.parked.iter().find(|(k, ..)| k == server)?;
        let data = desktop(half.data.as_ref());
        let nw = Tracked::untracked(&data.new_worktree);
        let dir = opencode_kit::path::trim(directory.trim());
        let pid = project_id.unwrap_or("");
        Tracked::untracked(&data.store)
            .with_home_data(|projects, _, _, _, _| {
                if !dir.is_empty() {
                    let exact = |p: &&Project| opencode_kit::path::same(opencode_kit::path::trim(&p.directory), dir);
                    let worktree = |p: &&Project| {
                        nw.has_listed_worktree(&p.id, dir)
                            || opencode_kit::project::with_project_scope(server.as_str(), || {
                                opencode_kit::project::project_has_sandbox(&p.id, dir)
                            })
                    };
                    if let Some(p) = (!pid.is_empty())
                        .then(|| projects.iter().find(|p| p.id == pid))
                        .flatten()
                        .filter(|p| exact(p) || worktree(p))
                        .or_else(|| projects.iter().find(exact))
                        .or_else(|| projects.iter().find(worktree))
                    {
                        return Some(p.clone());
                    }
                }
                if !pid.is_empty()
                    && pid != "global"
                    && let Some(p) = projects.iter().find(|p| p.id == pid)
                {
                    return Some(p.clone());
                }
                projects
                    .iter()
                    .filter(|p| p.id != "global" && opencode_kit::path::contains(&p.directory, dir))
                    .max_by_key(|p| p.directory.len())
                    .cloned()
            })
            .flatten()
    }

    /// Visits parked server `key`'s navigation data inputs without swapping or subscribing.
    #[inline]
    pub(crate) fn with_parked_nav<R>(
        &self,
        key: &ServerKey,
        f: impl FnOnce(
            &peer::Link,
            &[String],
            &crate::inbox_model::Branches,
            &crate::new_worktree::NewWorktree,
            (u64, u64),
        ) -> R,
    ) -> Option<R> {
        let mut f = Some(f);
        let mut out = None;
        self.with_parked_nav_dyn(key, &mut |link, closed, branches, new_worktree, nw_ver| {
            if let Some(cb) = f.take() {
                out = Some(cb(link, closed, branches, new_worktree, nw_ver));
            }
        });
        out
    }

    #[inline(never)]
    fn with_parked_nav_dyn(&self, key: &ServerKey, f: &mut ParkedNavVisit<'_>) {
        let Some((_, _, half)) = self.slot.parked.iter().find(|(k, ..)| k == key) else {
            return;
        };
        let data = desktop(half.data.as_ref());
        f(
            Tracked::untracked(&data.store).as_ref(),
            Tracked::untracked(&half.closed),
            Tracked::untracked(&half.branches),
            Tracked::untracked(&data.new_worktree),
            (
                Tracked::id(&data.new_worktree),
                Tracked::version(&data.new_worktree),
            ),
        );
    }

    /// Order-independent untracked stamp of every parked server's navigation-visible inputs
    /// (`0` when no parked servers exist).
    pub(crate) fn parked_nav_stamp(&self, host: &dyn ServerRuntimeHost) -> u64 {
        if self.slot.parked.is_empty() {
            return 0;
        }
        use std::hash::{Hash, Hasher};
        let sessions_structural = super::server_env().sessions_structural;
        let mut xor = 0u64;
        for (key, _, half) in &self.slot.parked {
            let data = desktop(half.data.as_ref());
            let mut h = std::collections::hash_map::DefaultHasher::new();
            let cells = Tracked::untracked(&data.store)
                .parked_vault_cells()
                .map(|c| {
                    (
                        sessions_structural(c.sessions.0, c.sessions.1),
                        c.projects,
                        c.recent_page,
                        c.running,
                        c.requests,
                        c.pending,
                        c.inboxes,
                    )
                });
            (
                key,
                (Tracked::id(&data.source), Tracked::version(&data.source)),
                (Tracked::id(&half.closed), Tracked::version(&half.closed)),
                Tracked::untracked(&half.branches).version(),
                host.working_jobs_version(key),
                (
                    Tracked::id(&data.new_worktree),
                    Tracked::version(&data.new_worktree),
                ),
                cells,
            )
                .hash(&mut h);
            xor ^= h.finish();
        }
        xor
    }

    /// Whether parked server `key` has a connected live request queue (untracked).
    pub(crate) fn is_parked_live(&self, key: &ServerKey) -> bool {
        self.slot
            .parked
            .iter()
            .find(|(k, ..)| k == key)
            .is_some_and(|(_, _, half)| {
                matches!(
                    Tracked::untracked(&desktop(half.data.as_ref()).source),
                    Source::Live {
                        requests: Some(_),
                        ..
                    }
                )
            })
    }

    /// Inspects parked server `key`'s [`Source`] without tracking or swapping checkouts.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn with_parked_source<R>(
        &self,
        key: &ServerKey,
        f: impl FnOnce(&Source) -> R,
    ) -> Option<R> {
        self.slot
            .parked
            .iter()
            .find(|(k, ..)| k == key)
            .map(|(_, _, half)| f(Tracked::untracked(&desktop(half.data.as_ref()).source)))
    }

    /// Pushes `Tracked::id` of each parked server's `sessions` cell matching `keep_server`
    /// (untracked, without swapping).
    pub(crate) fn collect_parked_session_cell_ids(
        &self,
        keep_server: impl Fn(&ServerKey) -> bool,
        out: &mut Vec<u64>,
    ) {
        for (key, _, half) in &self.slot.parked {
            if keep_server(key)
                && let Some(cell_id) =
                    Tracked::untracked(&desktop(half.data.as_ref()).store).sessions_cell_id()
                && !out.contains(&cell_id)
            {
                out.push(cell_id);
            }
        }
    }

    /// Visits every parked server's `(store, pages, pickers, branches)` without swapping or subscribing.
    #[inline]
    pub(crate) fn for_each_parked(
        &self,
        mut f: impl FnMut(
            &peer::Link,
            &crate::session_pages::State,
            &PickerCatalog,
            &crate::inbox_model::Branches,
        ),
    ) {
        self.for_each_parked_dyn(&mut f);
    }

    #[inline(never)]
    fn for_each_parked_dyn(&self, f: &mut ParkedVisit<'_>) {
        for (_, _, half) in &self.slot.parked {
            let data = desktop(half.data.as_ref());
            f(
                Tracked::untracked(&data.store).as_ref(),
                Tracked::untracked(&data.pages),
                Tracked::untracked(&half.pickers),
                Tracked::untracked(&half.branches),
            );
        }
    }

    /// Visits every parked server half's `(media, used, closed, new_worktree)` without swapping or subscribing.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn for_each_parked_extras(
        &self,
        mut f: impl FnMut(
            &crate::attachments::MediaStore,
            (&[String], usize),
            (&[String], usize),
            &crate::new_worktree::NewWorktree,
        ),
    ) {
        for (_, _, half) in &self.slot.parked {
            let data = desktop(half.data.as_ref());
            let used = Tracked::untracked(&half.used);
            let closed = Tracked::untracked(&half.closed);
            f(
                Tracked::untracked(&data.media),
                (used.as_slice(), used.capacity()),
                (closed.as_slice(), closed.capacity()),
                Tracked::untracked(&data.new_worktree),
            );
        }
    }

    /// Untracked version stamp of the active checkout key and every parked server's Home-visible
    /// data (`used` project IDs and `projects`/`sessions`/`recent_page` `Tracked` versions).
    pub(crate) fn home_data_stamp(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.slot.active.hash(&mut h);
        self.state_untracked().synced.hash(&mut h);
        self.slot.parked.len().hash(&mut h);
        // `swap_to` rotates `self.slot.parked` on every `with_server`, so combine entries order-independently.
        let mut parked_xor = 0u64;
        for (key, meta, half) in &self.slot.parked {
            let data = desktop(half.data.as_ref());
            let mut eh = std::collections::hash_map::DefaultHasher::new();
            (
                key,
                &meta.base,
                Tracked::untracked(&half.used),
                Tracked::version(&data.new_worktree),
                Tracked::untracked(&data.store).home_data_stamp(),
            )
                .hash(&mut eh);
            parked_xor ^= eh.finish();
        }
        parked_xor.hash(&mut h);
        h.finish()
    }

    /// Order-independent untracked stamp of every parked server's hibernation inputs (`0` when no
    /// parked servers exist). Eliminates periodic 60 s busy-recheck wakeups for parked servers.
    pub(crate) fn parked_hibernate_stamp(&self) -> u64 {
        if self.slot.parked.is_empty() {
            return 0;
        }
        use std::hash::{Hash, Hasher};
        let mut xor = 0u64;
        for (key, _, half) in &self.slot.parked {
            let data = desktop(half.data.as_ref());
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (
                key,
                Tracked::untracked(&data.opening).is_some(),
                Tracked::untracked(&data.pages).has_pool(),
                Tracked::untracked(&data.store).hibernate_data_stamp(),
            )
                .hash(&mut h);
            xor ^= h.finish();
        }
        xor
    }

    /// Whether any parked server currently has running sessions, queued steering/compaction inbox
    /// work, or pending human permission/form prompts in `requests` (untracked, zero checkout
    /// swaps). Browser RPC dormancy keeps counting pending prompts for safety.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn has_parked_active_work(&self) -> bool {
        self.has_parked_work_where(|_, _| true, true)
    }

    /// Whether any parked server matching `include` currently has unblocked running sessions or
    /// queued steering/compaction inbox work for keep-awake (untracked, zero checkout swaps).
    /// Excludes pending human permission/form prompts in `requests` and sessions blocked on them.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn has_parked_keep_awake_work_where(
        &self,
        include: impl FnMut(&ServerKey, &Source) -> bool,
    ) -> bool {
        self.has_parked_work_where(include, false)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn has_parked_work_where(
        &self,
        mut include: impl FnMut(&ServerKey, &Source) -> bool,
        include_requests: bool,
    ) -> bool {
        self.slot.parked.iter().any(|(key, _, half)| {
            let data = desktop(half.data.as_ref());
            include(key, Tracked::untracked(&data.source))
                && Tracked::untracked(&data.store)
                    .with_browser_rpc_data(|_, running, inboxes, _, requests| {
                        if include_requests {
                            !running.is_empty()
                                || !requests.is_empty()
                                || inboxes
                                    .values()
                                    .any(|i| i.steering().next().is_some() || i.compaction.is_some())
                        } else {
                            crate::keep_awake::has_unblocked_session_work(
                                running, inboxes, requests,
                            )
                        }
                    })
                    .unwrap_or(false)
        })
    }

    /// Order-independent untracked stamp of every parked server's handle, listing, `sessions`, and
    /// `running` versions (`0` when no parked servers exist). O(1) cached on quiet frames, zero SipHash.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn parked_browser_rpc_stamp(&self) -> u64 {
        if self.slot.parked.is_empty() {
            return 0;
        }
        let pv = peer::browser_rpc_ver();
        let hv = half_rpc_ver();
        let cv = Tracked::version(&self.state);
        let (cpv, chv, ccv, cached) = self.parked_rpc_cache.get();
        if cpv == pv && chv == hv && ccv == cv {
            return cached;
        }
        let stamp = self.compute_parked_browser_rpc_stamp();
        self.parked_rpc_cache.set((pv, hv, cv, stamp));
        stamp
    }

    /// Untracked check whether any parked server half has in-flight or unmerged `session_pages` work.
    pub(crate) fn has_parked_page_work_in_flight(&self) -> bool {
        self.slot.parked.iter().any(|(_, _, half)| {
            Tracked::untracked(&desktop(half.data.as_ref()).pages).has_in_flight_work()
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn compute_parked_browser_rpc_stamp(&self) -> u64 {
        #[inline]
        fn mix64(mut x: u64) -> u64 {
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            x ^ (x >> 31)
        }
        #[inline]
        fn fold_bytes(mut h: u64, bytes: &[u8]) -> u64 {
            for &b in bytes {
                h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
            }
            h
        }
        let mut xor = 0u64;
        for (key, meta, half) in &self.slot.parked {
            let data = desktop(half.data.as_ref());
            let mut h = 0xcbf2_9ce4_8422_2325u64;
            h = fold_bytes(h, key.as_str().as_bytes());
            h = fold_bytes(h ^ 0xff, meta.base.as_bytes());
            h ^= u64::from(meta.auth.is_some());
            if let Some(auth) = &meta.auth {
                h = fold_bytes(h ^ 0xfe, auth.as_bytes());
            }
            h = mix64(h ^ Tracked::id(&data.source));
            h = mix64(h ^ Tracked::version(&data.source));
            h = mix64(h ^ Tracked::untracked(&data.store).browser_rpc_stamp());
            xor ^= h;
        }
        xor
    }
}
