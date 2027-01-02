//! Post-connect launch completion and RAM eviction of consumed `rune.launch.*` boot rows.

#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::model::Transcript;
use opencode_kit::servers::ServerKey;
use opencode_search::case_fold::LowerQuery;
use rune::Tx;

use super::deferred;
#[cfg(not(target_arch = "wasm32"))]
use super::newest_page;
#[cfg(not(target_arch = "wasm32"))]
use crate::headless;
use crate::{App, Route, Source, arg, session_pages};

fn sidecar_listed() -> bool {
    if cfg!(target_arch = "wasm32") {
        crate::servers::has_explicit_server()
    } else {
        !crate::servers::local_server_disabled()
    }
}

/// Clears `doc.last_active_url` for an explicit `--session` launch unless it already names that
/// session on a valid server (enabled `"sidecar"`, or present in `doc.tabs` or `servers::list()`),
/// returning that validated server so `apply_explicit_session_route` retains it even if
/// `restore_ui` drops a child/subagent route hosted inside its root tab.
pub(crate) fn prepare_explicit_session_doc(
    doc: &mut opencode_servers::tabs::WindowDoc,
    explicit_session: Option<&str>,
) -> Option<ServerKey> {
    let raw = explicit_session?;
    let saved = crate::switcher::parse_session_id(raw).and_then(|id| {
        let opencode_kit::servers::key::Route::Session { server, session_id } =
            doc.last_active_url.as_deref().and_then(opencode_kit::servers::key::Route::parse)?
        else {
            return None;
        };
        let valid = session_id == id
            && if server.is_sidecar() {
                sidecar_listed()
            } else {
                doc.tabs.iter().flatten().any(|t| *t.server() == server)
                    || crate::servers::list().iter().any(|x| x.url == server.as_str())
            };
        valid.then_some(server)
    });
    if saved.is_none() {
        doc.last_active_url = None;
    }
    saved
}

/// Applies `--session` after `restore_ui`, keeping a restored route for that session, else a
/// validated `saved_server` from `doc.last_active_url`, else an unambiguous non-draft tab's listed
/// server before falling back to `"sidecar"`.
pub(crate) fn apply_explicit_session_route(
    s: &mut App,
    explicit_session: Option<&str>,
    saved_server: Option<ServerKey>,
) {
    let Some(id) = explicit_session.and_then(crate::switcher::parse_session_id) else { return };
    if matches!(&*s.route, Route::Session { id: cur, .. } if cur == id) {
        return;
    }
    let listed = crate::servers::list();
    let sidecar_ok = sidecar_listed();
    let is_listed = |srv: &ServerKey| {
        if srv.is_sidecar() {
            sidecar_ok
        } else {
            listed.iter().any(|x| x.url == srv.as_str())
        }
    };
    if let Some(server) = saved_server && is_listed(&server) {
        *s.route = Route::Session { id: id.to_owned(), server };
        return;
    }
    let mut found = None::<ServerKey>;
    let mut ambiguous = false;
    for tab in s.tabs.iter() {
        if tab.is_draft() || tab.id != id || !is_listed(&tab.server) {
            continue;
        }
        match &found {
            None => found = Some(tab.server.clone()),
            Some(prev) if *prev == tab.server => {}
            Some(_) => {
                ambiguous = true;
                break;
            }
        }
    }
    let server = found.filter(|_| !ambiguous).unwrap_or_else(ServerKey::sidecar);
    *s.route = Route::Session { id: id.to_owned(), server };
}

/// Evicts consumed `rune.launch.{list,catalog,gutters}` boot rows from storage RAM once post-boot
/// server reads complete, leaving their persisted SQLite/`localStorage` copies intact for the next
/// launch.
pub(super) fn evict_consumed_launch_rows(s: &App) {
    if !s.persists() {
        return;
    }
    let Source::Live { server, .. } = &*s.source else { return };
    let key = crate::servers::runtime::active(s);
    super::super::saved_list::evict(key, &server.base);
    if !key.is_sidecar() {
        return;
    }
    super::super::saved_catalog::evict(&server.base);
    super::super::saved_gutters::evict();
}

/// Runs post-subscribe live-connection setup once the event stream and peer inbox are attached:
/// hydrates synchronous fallback catalogs, fires onboarding/drive hooks, opens the restored
/// session, and fetches metadata for missing background tabs and running subagent ancestors.
pub(super) fn on_live_connected(
    s: &mut App,
    active_srv: &ServerKey,
    missing_tabs: Vec<String>,
    missing: Vec<String>,
    tx: &mut Tx,
) {
    // Home's provider tip waits for the default location's integrations (`home::tip`), which
    // are otherwise read only when Connect or Settings opens: with only the free models, read
    // them now on synchronous launches (deferred launches hydrate Tier-1 catalogs below).
    if !deferred() && !s.composer_ext.pickers.catalog.models.iter().any(|m| m.provider() != "opencode") {
        s.sync_catalogs(None);
    }
    super::super::onboarding::first_launch(s, tx);
    #[cfg(not(target_arch = "wasm32"))]
    super::super::drive::connected(s, tx);
    // The session open at last quit (see `restore`) subscribes first so its inbox, children,
    // pending requests, and worktree land ahead of background tab metadata lookups.
    if let Route::Session { id, server } = (*s.route).clone() && server == *active_srv {
        rune::marks::mark("session.server.answered");
        crate::telemetry::open_restored(&id, s.transcripts.get(&id).map_or(0, |t| t.messages.len()));
        s.open(&id, tx);
    }
    s.reconcile_archived_closed_projects();
    crate::shell::navigation::subagents::resume(s, active_srv);
    if crate::plugin_host::retry_failed_resources(s, active_srv) {
        tx.instant();
    }
    if matches!(&*s.source, Source::Live { requests: Some(_), .. }) {
        note_verify_archived(s, active_srv, &missing_tabs);
    }
    if let Source::Live { requests: Some(r), .. } = &*s.source {
        for id in missing_tabs {
            r.send(opencode_kit::client::Request::Lookup(id)).ok();
        }
        for id in missing {
            r.send(opencode_kit::client::Request::Info(id)).ok();
        }
    }
}

/// Records restored session tabs on `server` that were not archived when saved and are absent from
/// the initial active-root index, so their `Request::Lookup` reply closes them if archived away.
fn note_verify_archived(s: &mut App, server: &ServerKey, missing_tabs: &[String]) {
    if missing_tabs.is_empty() {
        return;
    }
    let tabs = rune::Tracked::untracked(&s.tabs);
    let ids: Vec<String> = missing_tabs
        .iter()
        .filter(|id| tabs.iter().any(|t| !t.is_draft() && t.server == *server && t.id == **id && !t.archived))
        .cloned()
        .collect();
    if !ids.is_empty() {
        s.launch.verify_archived.entry(server.as_str().to_owned()).or_default().extend(ids);
    }
}

/// Consumes a pending boot-time archive check for `id` on the active server without bumping
/// `Tracked<Launch>` when no check is pending.
pub(crate) fn take_verify_archived(s: &mut App, id: &str) -> bool {
    let server = crate::servers::runtime::active(s);
    let pending = rune::Tracked::untracked(&s.launch)
        .verify_archived
        .get(server.as_str())
        .is_some_and(|ids| ids.contains(id));
    if !pending {
        return false;
    }
    let key = server.as_str().to_owned();
    let empty = s.launch.verify_archived.get_mut(&key).is_some_and(|ids| {
        ids.remove(id);
        ids.is_empty()
    });
    if empty {
        s.launch.verify_archived.remove(&key);
    }
    true
}

/// Finishes `boot::connect` once the event stream and restored session have subscribed: opens
/// `--session`, starts deferred Tier-1 catalog reads, schedules `saved_write`, evicts consumed
/// `rune.launch.*` boot rows from RAM, warms newest session pages, and runs deterministic inline
/// headless reads when needed.
pub(super) fn finish_connect(s: &mut App, active_srv: &ServerKey, tx: &mut Tx) {
    // `--session <id or title words>` opens a session of the app's own server at start; in a
    // browser, of the page's server (its route `/server/<base64>/session/<id>`, or `?session=`).
    if let Some(raw) = arg("--session").filter(|_| cfg!(target_arch = "wasm32") || active_srv.is_sidecar()) {
        let already = |id: &str| matches!(&*s.route, Route::Session { id: cur, .. } if cur == id);
        let found = s.sessions.iter().find(|x| x.id == raw)
            .or_else(|| {
                let q = LowerQuery::new(&raw);
                s.sessions.iter().find(|x| q.matches(&x.title))
            })
            .map(|x| x.id.clone());
        if let Some(id) = found {
            if !already(&id) { s.open(&id, tx); }
        } else if let Some(id) = crate::switcher::parse_session_id(&raw).map(str::to_owned) && !already(&id) {
            if let Source::Live { requests: Some(r), .. } = &*s.source { r.send(opencode_kit::client::Request::Lookup(id.clone())).ok(); }
            s.open(&id, tx);
        }
    }
    // Deferred launches connect on Tier-0 reads alone; kick off Tier-1 composer catalogs
    // (`/api/provider`, `/api/config`, `/api/model`, `/api/agent`) non-blocking off-UI now.
    if deferred() && matches!(*s.source, Source::Live { .. }) {
        crate::connect::picker_reads::refresh_lists(s, &crate::connect::PickerList::ALL);
    }
    // What the server lists now is kept for the next launch's first frame, after this frame
    // and the next ones have drawn it (`launch::saved_write`).
    s.launch.saved_write = super::super::SavedWrite::Owed { at: *s.clock + super::super::SAVED_WRITE_AFTER.as_secs_f64() };
    tx.wake_after(super::super::SAVED_WRITE_AFTER);
    // Consumed `rune.launch.{list,catalog,gutters}` boot rows are no longer needed in RAM now that
    // live first reads landed; evict them back to `StateVal::Stored` while keeping disk intact.
    evict_consumed_launch_rows(s);
    // Small newest pages, on the speculative lane after foreground startup work is queued
    // (strictly for the window's foreground/desired server so parked servers do not prefetch).
    let warm = session_pages::WARM;
    if warm > 0 && crate::servers::runtime::desired(s) == *active_srv {
        let sessions = &*s.sessions;
        let mut roots: Vec<usize> = sessions
            .iter()
            .enumerate()
            .filter_map(|(i, session)| session.parent.is_none().then_some(i))
            .collect();
        // Partition to the newest `warm` roots in O(n); the original index preserves `sort_by_key`'s tie order.
        let cmp = |&a: &usize, &b: &usize| {
            sessions[b].updated.cmp(&sessions[a].updated).then_with(|| a.cmp(&b))
        };
        if roots.len() > warm {
            roots.select_nth_unstable_by(warm, cmp);
            roots.truncate(warm);
        }
        roots.sort_by(cmp);
        for idx in roots {
            s.prefetch_page(&sessions[idx].id);
        }
    }
    // Deterministic headless snapshots have no wall-clock event loop to await the worker, so
    // they read the open session inline. A `--realtime` probe stands in for a window and has
    // one: `open` above already asked for both on the fetch thread, and a read here held its
    // frame for a whole round trip, twice (5 and 10 s behind a server that answers in 5 s),
    // which no window does.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let inline = headless() && !crate::realtime();
        if inline
            && let (Route::Session { id, server: on }, Source::Live { server, .. }) = (&*s.route, &*s.source)
            && *on == *active_srv
        {
            let (id, server) = (id.clone(), server.clone());
            if !s.transcripts.contains_key(&id)
                && let Ok((page, _)) = opencode_kit::async_task::block_on_fast(server.read_message_page(&newest_page(&id), true, false))
            {
                s.transcripts.insert(id.clone(), Transcript::new(id.clone(), page.messages));
            }
            // And what waits in its inbox: steers, and shells and subagents that came back.
            let since = match rune::Tracked::untracked(&s.inboxes).get(&id) {
                Some(ib) => ib.list_since(),
                None => s.inboxes.entry(id.clone()).or_default().list_since(),
            };
            if let Ok(v) = opencode_kit::async_task::block_on_fast(server.read(&format!("/api/session/{id}/inbox"))) {
                let items = v["data"].as_array().or_else(|| v.as_array()).cloned().unwrap_or_default();
                s.inbox_listed(&id, &items, since);
                if let Some(dir) = s.session(&id).map(|i| i.directory.clone()) { crate::subagents::shells::list(s, &dir); }
                crate::subagents::jobs::list(s, &id);
            }
        }
    }
}
