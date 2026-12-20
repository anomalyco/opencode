//! Guarded batch cookie import (`ProfileCookiesSet`) for `CookieController`.
//!
//! Handles `only_if_empty` / `preserve_existing` pre-write checks, normalized `(host, path, name)`
//! deduplication, `CefCookieManager::set_cookie` fan-out, and post-batch store flush.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use cef::{CefString, CookieManager, ImplCookieManager};

use crate::cookies::{
    completion_cb, is_probe_cookie, now_unix_secs, set_cookie_cb, to_cef_cookie, visit_all,
};
use crate::output::Output;
use crate::wire::{EngineMsg, WireCookie};

const MAX_IMPORT_COOKIES: usize = 50_000;

fn normalized_cookie_identity(c: &WireCookie) -> (String, String, String) {
    let host = c.host.trim_start_matches('.').to_ascii_lowercase();
    let path = if c.path.starts_with('/') {
        c.path.clone()
    } else {
        "/".to_owned()
    };
    (host, path, c.name.clone())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn set_batch(
    mgr: Option<CookieManager>,
    cookies: Vec<WireCookie>,
    only_if_empty: bool,
    preserve_existing: bool,
    request_id: u64,
    mark_mirror: bool,
    dirty_flag: Arc<AtomicBool>,
    pump: Sender<crate::Event>,
    out_tx: Output,
) {
    let Some(mgr) = mgr else {
        let _ = out_tx.send(EngineMsg::ProfileCookiesImported {
            request_id,
            imported: 0,
            failed: cookies.len() as u32,
            skipped_existing: 0,
            aborted_nonempty: false,
            error: Some("cookie_manager_unavailable".to_owned()),
        });
        return;
    };

    if !only_if_empty && !preserve_existing {
        write_cookie_batch(mgr, cookies, 0, request_id, mark_mirror, dirty_flag, pump, out_tx);
        return;
    }

    let mgr_write = mgr.clone();
    visit_all(&mgr, false, move |existing_res| {
        let existing = match existing_res {
            Ok(list) => list,
            Err(err) => {
                let _ = out_tx.send(EngineMsg::ProfileCookiesImported {
                    request_id,
                    imported: 0,
                    failed: cookies.len() as u32,
                    skipped_existing: 0,
                    aborted_nonempty: false,
                    error: Some(err.to_owned()),
                });
                return;
            }
        };
        if only_if_empty && !existing.is_empty() {
            let _ = out_tx.send(EngineMsg::ProfileCookiesImported {
                request_id,
                imported: 0,
                failed: 0,
                skipped_existing: 0,
                aborted_nonempty: true,
                error: None,
            });
            return;
        }
        let (to_write, skipped_existing) = if preserve_existing && !existing.is_empty() {
            let existing_keys: HashSet<(String, String, String)> = existing
                .iter()
                .map(normalized_cookie_identity)
                .collect();
            let mut kept = Vec::with_capacity(cookies.len());
            let mut skipped = 0u32;
            for c in cookies {
                if existing_keys.contains(&normalized_cookie_identity(&c)) {
                    skipped = skipped.saturating_add(1);
                } else {
                    kept.push(c);
                }
            }
            (kept, skipped)
        } else {
            (cookies, 0)
        };
        write_cookie_batch(
            mgr_write,
            to_write,
            skipped_existing,
            request_id,
            mark_mirror,
            dirty_flag,
            pump,
            out_tx,
        );
    });
}

#[allow(clippy::too_many_arguments)]
fn write_cookie_batch(
    mgr: CookieManager,
    cookies: Vec<WireCookie>,
    skipped_existing: u32,
    request_id: u64,
    mark_mirror: bool,
    dirty_flag: Arc<AtomicBool>,
    pump: Sender<crate::Event>,
    out_tx: Output,
) {
    let now = now_unix_secs();
    let overflow = cookies.len().saturating_sub(MAX_IMPORT_COOKIES) as u32;
    let mut prepared = Vec::with_capacity(cookies.len().min(MAX_IMPORT_COOKIES));
    let mut pre_failed = overflow;
    for c in cookies.iter().take(MAX_IMPORT_COOKIES) {
        if is_probe_cookie(c) {
            continue;
        }
        if let Some(pair) = to_cef_cookie(c, now) {
            prepared.push(pair);
        } else {
            pre_failed = pre_failed.saturating_add(1);
        }
    }
    if prepared.is_empty() {
        let _ = out_tx.send(EngineMsg::ProfileCookiesImported {
            request_id,
            imported: 0,
            failed: pre_failed,
            skipped_existing,
            aborted_nonempty: false,
            error: None,
        });
        return;
    }
    let remaining = Arc::new(AtomicUsize::new(prepared.len()));
    let imported = Arc::new(AtomicU32::new(0));
    let failed = Arc::new(AtomicU32::new(pre_failed));

    for (url, cef_cookie) in prepared {
        let rem = remaining.clone();
        let imp = imported.clone();
        let fail = failed.clone();
        let mgr_done = mgr.clone();
        let out_done = out_tx.clone();
        let dirty_done = dirty_flag.clone();
        let pump_done = pump.clone();
        let mut cb = set_cookie_cb(move |ok| {
            if ok {
                imp.fetch_add(1, Ordering::Relaxed);
            } else {
                fail.fetch_add(1, Ordering::Relaxed);
            }
            if rem.fetch_sub(1, Ordering::AcqRel) == 1 {
                let imp_total = imp.load(Ordering::Relaxed);
                let fail_total = fail.load(Ordering::Relaxed);
                let mut flush = completion_cb(move || {
                    if mark_mirror {
                        dirty_done.store(true, Ordering::Release);
                        let _ = pump_done.send(crate::Event::Pump(0));
                    }
                    let _ = out_done.send(EngineMsg::ProfileCookiesImported {
                        request_id,
                        imported: imp_total,
                        failed: fail_total,
                        skipped_existing,
                        aborted_nonempty: false,
                        error: None,
                    });
                });
                if mgr_done.flush_store(Some(&mut flush)) == 0 {
                    // Drop of `flush` fires `CompletionOnce::drop`.
                }
            }
        });
        let url_cef = CefString::from(url.as_str());
        if mgr.set_cookie(Some(&url_cef), Some(&cef_cookie), Some(&mut cb)) == 0 {
            // Drop of `cb` triggers `SetOnce::drop` (`ok = false`).
        }
    }
}
