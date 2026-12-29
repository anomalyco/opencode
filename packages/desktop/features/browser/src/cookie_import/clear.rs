//! Clear browsing data's engine half (`profile/index.ts:523-540` `clear`): every cookie, HTTP
//! sign-in, site's stored data and the HTTP cache, through `ClearProfileData`, followed by a
//! worker check that the shared profile's LevelDB local-storage store is empty.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use browser_pane::{BrowserHost, EngineStatus};
use browser_pane::cookies::ProfileEvent;
use browser_pane::cookies::database::SnapshotScratch;
use browser_pane::protocol::WireCookie;
use rune::time::Instant;
use rune_psychoscript::{Completer, Data};

use super::{ANSWER_TIMEOUT, engine_up};
use crate::cookie_migration::preempt_electron_cookie_migration;
use crate::host::BrowserSurfaceHost;

/// Clear browsing data's engine half (`profile/index.ts:523-540` `clear`): every cookie, HTTP sign-in,
/// site's stored data and the HTTP cache, through `ClearProfileData`.
/// First the profile's cookies are listed (`listed`), so the engine can check afterwards that none of
/// those sites keeps stored data (`sites`); then the clear is asked (`asked`).
pub(crate) struct ClearJob {
    done: Completer,
    listed: Option<u64>,
    sites: Option<Vec<String>>,
    asked: Option<u64>,
    /// The engine's clear went; the local-storage check (`local_storage`) runs on a worker.
    checking: Option<Arc<Mutex<Option<bool>>>>,
    woke_after_install: bool,
    pub(super) deadline: Instant,
}

/// The origins a site's cookies belong to: `http://` and `https://` of each host (an IPv6 host
/// in brackets), once each; a host that makes no origin is left out.
fn cookie_sites(cookies: &[WireCookie]) -> Vec<String> {
    let mut sites: Vec<String> = cookies
        .iter()
        .map(|c| c.host.trim_start_matches('.').to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .map(|h| if h.contains(':') && !h.starts_with('[') { format!("[{h}]") } else { h })
        .flat_map(|h| [format!("https://{h}"), format!("http://{h}")])
        .filter(|s| browser_policy::destination_origin(s).as_deref() == Some(s.as_str()))
        .collect();
    sites.sort();
    sites.dedup();
    sites
}

/// Clears every site's cookies, sign-ins, stored data and cache, starting the engine if it is
/// idle; `done` gets whether the engine did and found nothing left. One clear runs at a time.
/// When the engine is neither running nor connecting and the profile was never made on disk
/// (`Default/` absent), it answers `true` at once without downloading or starting the engine.
/// Otherwise it wakes or recovers the engine first; if no engine can run it (unsupported, not
/// installed, or an unrecovered failure), it answers `false` at once.
pub fn start_profile_clear(app: &mut dyn BrowserSurfaceHost, done: Completer) {
    if app.browser().cookies.clear.is_some() {
        return done.complete(Data::Bool(false));
    }
    if app.use_mock_browser() || app.browser_unsupported() {
        return done.complete(Data::Bool(false));
    }
    preempt_electron_cookie_migration(app);
    let host = &mut app.browser_mut().host;
    if !engine_up(host) {
        if !matches!(host.status(), EngineStatus::Connecting | EngineStatus::Ready) && profile_absent(host) {
            return done.complete(Data::Bool(true));
        }
        host.prepare_for_maintenance(ANSWER_TIMEOUT);
        if let Some(cleared) = clear_without_engine(host) {
            return done.complete(Data::Bool(cleared));
        }
    }
    app.browser_mut().cookies.clear = Some(ClearJob {
        done,
        listed: None,
        sites: None,
        asked: None,
        checking: None,
        woke_after_install: false,
        deadline: Instant::now() + ANSWER_TIMEOUT,
    });
}

fn profile_absent(host: &BrowserHost) -> bool {
    host.engine_profile_dir().is_none_or(|p| !p.join("Default").exists())
}

/// When no engine can run the clear: `Some(true)` if the profile was never made on disk,
/// `Some(false)` if it was, `None` when the engine can be started for it.
fn clear_without_engine(host: &BrowserHost) -> Option<bool> {
    if !matches!(host.status(), EngineStatus::NotInstalled | EngineStatus::Failed(_) | EngineStatus::Unsupported) {
        return None;
    }
    Some(profile_absent(host))
}

pub(super) fn pump_clear(app: &mut dyn BrowserSurfaceHost) -> bool {
    if app.browser_untracked().cookies.clear.is_none() {
        return false;
    }
    let Some(mut job) = app.browser_mut().cookies.clear.take() else { return false };
    let done = {
        let host = &mut app.browser_mut().host;
        if job.listed.is_none() && job.asked.is_none() && job.checking.is_none() && !engine_up(host) {
            let status = host.status();
            if matches!(status, EngineStatus::Downloading { .. } | EngineStatus::Verifying) {
                job.deadline = Instant::now() + ANSWER_TIMEOUT;
            } else if !job.woke_after_install && status == EngineStatus::Installed {
                job.woke_after_install = true;
                host.prepare_for_maintenance(ANSWER_TIMEOUT);
                job.deadline = Instant::now() + ANSWER_TIMEOUT;
            }
        }
        // The sites the profile has cookies for, so the engine can check none keeps stored data.
        if job.sites.is_none() && job.listed.is_none() && engine_up(host) {
            job.listed = host.request_profile_cookies(None);
        }
        if let Some(listed) = job.listed {
            let answer = host.take_profile_events_matching(|ev| {
                matches!(ev, ProfileEvent::CookiesListed { request_id, .. } if *request_id == listed)
            });
            if let Some(ProfileEvent::CookiesListed { cookies, .. }) = answer.into_iter().next() {
                job.sites = Some(cookie_sites(&cookies));
                job.listed = None;
            }
        }
        if job.asked.is_none()
            && engine_up(host)
            && let Some(sites) = job.sites.clone()
        {
            job.asked = host.clear_profile_data(sites);
        }
        job.asked.and_then(|asked| {
            host.take_profile_events_matching(|ev| {
                matches!(ev, ProfileEvent::ActionDone { request_id, .. } if *request_id == asked)
            })
            .into_iter()
            .find_map(|ev| if let ProfileEvent::ActionDone { ok, .. } = ev { Some(ok) } else { None })
        })
    };
    // DevTools reports no size for local storage: the engine's check cannot see a site that
    // kept only that, so the profile's own local-storage store is read before "Cleared".
    if done == Some(true) {
        let slot = Arc::new(Mutex::new(None));
        let profile = app.browser_untracked().host.engine_profile_dir();
        match profile {
            Some(profile) => {
                let filled = slot.clone();
                let waker = app.raw_waker();
                let spawned = std::thread::Builder::new().name("browser-clear-check".into()).spawn(move || {
                    let clean = local_storage_cleared(&profile);
                    let guard = filled.lock();
                    if let Ok(mut s) = guard {
                        *s = Some(clean);
                    }
                    if let Some(w) = &waker {
                        w();
                    }
                });
                if spawned.is_err() {
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(false);
                }
            }
            None => *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(false),
        }
        job.checking = Some(slot);
        job.deadline = Instant::now() + ANSWER_TIMEOUT;
    }
    let pane = app.browser_mut();
    let host = &pane.host;
    let checked = job.checking.as_ref().and_then(|slot| slot.lock().ok().and_then(|s| *s));
    let result = match done {
        Some(false) => false,
        // No profile folder to read, or no worker to read it: not cleared, at once.
        Some(true) => match checked {
            Some(clean) => clean,
            None => {
                pane.cookies.clear = Some(job);
                return false;
            }
        },
        None if job.checking.is_some() => match checked {
            Some(clean) => clean,
            None if Instant::now() >= job.deadline => false,
            None => {
                pane.cookies.clear = Some(job);
                return false;
            }
        },
        None if job.asked.is_none() && host.engine_caps_known() && !host.engine_cookies() => false,
        // No engine after all: done when the profile was never made on disk, as on a first click.
        None if matches!(host.status(), EngineStatus::NotInstalled | EngineStatus::Failed(_) | EngineStatus::Unsupported) => {
            profile_absent(host)
        }
        None if ((job.asked.is_some() || job.listed.is_some()) && !host.has_live_sidecar()) || Instant::now() >= job.deadline => false,
        None => {
            pane.cookies.clear = Some(job);
            return false;
        }
    };
    job.done.complete(Data::Bool(result));
    true
}

/// Whether no site keeps local storage in the shared profile after a clear: read up to three
/// times, 1.5 s apart, as the storage service may still be writing its deletions or compacting
/// (a torn copy); a store still unread after the third counts as not cleared.
fn local_storage_cleared(profile: &std::path::Path) -> bool {
    let scratch = SnapshotScratch::new(SnapshotScratch::default_dir());
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(1500));
        }
        // The reader may meet a file torn by the copy (Chromium compacting mid-read): a panic there is
        // one failed attempt, never a worker that dies without an answer.
        let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            browser_pane::cookies::local_storage::sites_with_local_storage(profile, &scratch)
        }));
        match read.unwrap_or(Err(browser_pane::cookies::ImportFailure::Read)) {
            Ok(sites) if sites.is_empty() => return true,
            Ok(_) | Err(_) => {}
        }
    }
    false
}
