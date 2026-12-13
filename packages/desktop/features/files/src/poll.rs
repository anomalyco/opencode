//! Non-generic frame polling, background read landing, and keyboard dispatch for the Files panel.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use opencode_ui::keymap::Bind;
use rune::time::Instant;
use rune::{Key, KeyEvent, TextEdit, Tx};

use crate::{
    FilesHost, FilesKeyMatch, TreeLoad, TreeLoadEvent, TreeRefresh, TreeRefreshEvent, cache_budget,
    content, markdown, ops, path_index, video, watch,
};

mod images;
mod land;

use images::{evict_background_images, restore_evicted_image, touch_or_restore_image};
use land::land_read;

/// Landing a positive path check changes a visible reply's plain code to a link, and a media
/// check that changed shows or drops a clip's tile.
pub fn poll_reply_links(host: &dyn FilesHost, tx: &mut Tx) -> bool {
    let (files, shown) = (host.files_untracked(), host.active_session_id());
    let links = files.replies.land(shown);
    let media = files.media.land(shown);
    if !(links || media) {
        return false;
    }
    host.touch_files();
    tx.instant();
    true
}

/// Lands the folder listings, file loads and finds the panel asked for.
pub fn poll_files(host: &mut dyn FilesHost, tx: &mut Tx) -> bool {
    let mut changed = false;
    if opencode_code_view::any_pending_docs() {
        changed |= poll_syntax_highlights(host, tx);
    }
    if markdown::has_pending_fence_syntax() {
        let (settled, still_pending) = markdown::step_pending_fence_syntax();
        if still_pending {
            tx.wake_after(std::time::Duration::from_millis(4));
        }
        if settled {
            tx.instant();
            changed = true;
        }
    }
    if host.files().any_paths_building() {
        changed |= host.files_mut().poll_paths();
    }
    while let Ok(batch) = host.files().dir_results.1.try_recv() {
        let batches = &host.files().pending_dir_batches;
        batches.set(batches.get().saturating_sub(1));
        changed |= path_index::apply_dir_batch(host, batch, tx);
    }
    changed |= poll_tree_timers(host, tx);
    let mut should_trim_images = false;
    let mut should_trim_caches = false;
    if !host.files().pending_script_reads.borrow().is_empty() {
        let reqs: Vec<(String, String)> = host.files().pending_script_reads.borrow_mut().drain(..).collect();
        for (sid, path) in reqs {
            let prev_rev = host.files().docs_version(&sid);
            if host.is_live() {
                ops::read_script_file(host, &sid, &path, false);
            } else if host.fixture_root().is_some_and(|v| !v.is_null()) {
                {
                    let pane = host.files_mut();
                    let ws = pane.sessions.entry(sid.clone()).or_default();
                    if !ws.docs.contains_key(&path)
                        && !ws.tab_opened.contains(&path)
                        && !ws.evicted_docs.contains(&path)
                    {
                        ws.script_loaded.insert(path.clone());
                    }
                    pane.pin_script_doc(&sid, &path);
                }
                ops::ensure_file_loaded(host, &sid, &path);
            }
            if host.files().docs_version(&sid) != prev_rev {
                changed = true;
            }
        }
    }
    while let Some(landed) = host.files().reads.take() {
        let was_img = matches!(landed.body, content::Body::Image { .. } | content::Body::Svg { image: Some(_), .. });
        if land_read(host, landed, tx) {
            changed = true;
            should_trim_images |= was_img;
            should_trim_caches = true;
        }
    }
    if let Some((session_id, query, found)) = host.files().find_fetch.take()
        && let Some(ws) = host.files_mut().sessions.get_mut(&session_id)
        && ws.search.answered(&query, found)
    {
        changed = true;
    }
    // A picture's size is known once it decodes: its stage lays out again.
    let (images_changed, images_landed) = poll_decoded_images(host);
    changed |= images_changed;
    should_trim_images |= images_landed;
    changed |= video::poll(host, tx);
    let route_deferred = is_route_settle_deferred(host.files_untracked(), host.clock());
    if route_deferred {
        if should_trim_images || should_trim_caches {
            record_pending_trims(host.files_untracked(), should_trim_images, should_trim_caches);
            host.files().last_vis_stamp.set(None);
        }
    } else {
        let pending = take_pending_trims(host.files_untracked());
        should_trim_images |= pending.images;
        should_trim_caches |= pending.caches;
    }
    let vis_stamp = if route_deferred { None } else { host.visibility_stamp() };
    let vis_quiet = route_deferred
        || (vis_stamp.is_some()
            && vis_stamp == host.files().last_vis_stamp.get()
            && host.files().shown == host.files().shown_watched
            && !should_trim_images
            && !should_trim_caches
            && host.files().pending_mounted_images.borrow().is_empty());
    if !vis_quiet {
        // A session that comes on screen reads what changed while it was off.
        if host.active_session_id() != host.files().shown_session.as_deref() {
            let session = host.active_session_id().map(str::to_owned);
            let pane = host.files_mut();
            pane.shown_session.clone_from(&session);
            pane.mounted_image_pins.clear();
            pane.mounted_script_pins.borrow_mut().clear();
            for (sid, ws) in pane.sessions.iter_mut() {
                if session.as_deref() != Some(sid.as_str()) && ws.diagram.has_any() {
                    ws.diagram.clear_all();
                    ws.diagram_find = Default::default();
                }
            }
            if let Some(sid) = session {
                ops::prune_closed_tabs(host, &sid, None);
                watch::shown(host, &sid);
            }
            should_trim_images = true;
            should_trim_caches = true;
        }
        // When the Files tree becomes visible again, retry failed loads or run a throttled refresh.
        let side_open = host.side_open();
        let active_tab = host.active_file_tab();
        let tree_owned = (!side_open || matches!(&active_tab, Some((_, Some(_)))))
            .then(|| host.files_tree_shown_session())
            .flatten();
        let tree_shown: Option<&str> = match (side_open, &active_tab) {
            (true, None) => None,
            (true, Some((sid, None))) => Some(sid.as_str()),
            _ => tree_owned.as_deref(),
        };
        let tree_changed = match (tree_shown, host.files().shown_tree.as_ref()) {
            (None, None) => false,
            (Some(sid), Some((prev_sid, prev_key))) if sid == prev_sid.as_str() => {
                match (host.live_server(), prev_key) {
                    (Some(srv), Some(key)) => host
                        .session_directory(sid)
                        .filter(|d| !d.is_empty())
                        .is_some_and(|dir| !key.matches_live(&srv.base, dir)),
                    (None, None) => false,
                    _ => true,
                }
            }
            _ => true,
        };
        let mut tree_settled = true;
        if tree_changed {
            let next_shown = match tree_shown {
                None => Some(None),
                Some(sid) => {
                    if let Some(srv) = host.live_server() {
                        host.session_directory(sid)
                            .filter(|d| !d.is_empty())
                            .map(|dir| Some((sid.to_owned(), Some(path_index::DirKey::live(&srv.base, dir)))))
                    } else if host.fixture_root().is_some_and(|v| !v.is_null()) {
                        Some(Some((sid.to_owned(), None)))
                    } else {
                        None
                    }
                }
            };
            if let Some(next) = next_shown {
                let sid = next.as_ref().map(|(s, _)| s.clone());
                host.files_mut().shown_tree = next;
                if let Some(sid) = sid {
                    let before = host.files().sessions.get(&sid)
                        .map(|w| (w.tree_load.is_ready(), w.tree_load.is_failed(), w.tree_rev));
                    ops::on_tree_shown(host, &sid);
                    let after = host.files().sessions.get(&sid)
                        .map(|w| (w.tree_load.is_ready(), w.tree_load.is_failed(), w.tree_rev));
                    if before != after {
                        tx.instant();
                        changed = true;
                    }
                }
            } else {
                tree_settled = false;
            }
        }
        // Collapsing the side panel while a non-file tab is active still clears non-tab pins.
        if side_open != host.files().shown_side_open {
            let pane = host.files_mut();
            pane.shown_side_open = side_open;
            if !side_open { pane.mounted_image_pins.clear(); }
            should_trim_images = true;
            should_trim_caches = true;
        }
        let active_file = active_tab.and_then(|(sid, path)| Some((sid, path?)));
        if active_file != host.files().shown {
            let prev_shown = host.files().shown.clone();
            host.files_mut().shown.clone_from(&active_file);
            if let Some((prev_sid, _)) = prev_shown {
                let keep = active_file.as_ref().filter(|(s, _)| *s == prev_sid).map(|(_, p)| p.as_str());
                ops::prune_closed_tabs(host, &prev_sid, keep);
            }
            if let Some((sid, path)) = active_file.as_ref() {
                changed |= touch_visible_file(host, sid, path);
            }
            should_trim_images = true;
            should_trim_caches = true;
        }
        if active_file != host.files().shown_watched {
            let prev = host.files().shown_watched.clone();
            let settled = active_file
                .as_ref()
                .is_none_or(|(sid, path)| watch::watch_shown(host, prev.as_ref(), sid, path));
            if settled { host.files_mut().shown_watched.clone_from(&active_file); }
        }
        let track_visible = host.files().has_tracked_files();
        let visible_files = if track_visible { host.visible_file_tabs() } else { Vec::new() };
        if track_visible && visible_files != host.files().shown_visible {
            {
                let pane = host.files_mut();
                pane.shown_visible.clone_from(&visible_files);
                if pane.shown_visible.capacity() > 64 && pane.shown_visible.len() < 16 {
                    pane.shown_visible.shrink_to(16);
                }
                pane.mounted_image_pins.retain(|(s, p)| {
                    side_open && pane.sessions.get(s).is_some_and(|ws| !ws.tab_opened.contains(p))
                });
            }
            for (sid, path) in &visible_files {
                changed |= touch_visible_file(host, sid, path);
            }
            should_trim_images = true;
            should_trim_caches = true;
        }
        if !host.files().pending_mounted_images.borrow().is_empty() {
            let reqs: Vec<(String, String)> = host.files().pending_mounted_images.borrow_mut().drain(..).collect();
            for (sid, path) in reqs {
                if crate::data::read_directory(host, &sid, &path).is_none() { continue; }
                let is_vis = visible_files.iter().any(|(s, p)| s == &sid && p == &path);
                let is_tab = host.files().sessions.get(&sid).is_some_and(|w| w.tab_opened.contains(&path));
                if !is_vis && (!side_open || is_tab) { continue; }
                if !is_vis { host.files_mut().pin_mounted_image(&sid, &path); }
                changed |= restore_evicted_image(host, &sid, &path);
            }
        }
        if should_trim_images && host.is_live() {
            changed |= evict_background_images(host, &visible_files);
        }
        if should_trim_caches {
            changed |= cache_budget::trim_hidden_caches(host, &visible_files);
        }
        host.files().last_vis_stamp.set(if tree_settled { host.visibility_stamp() } else { None });
    }
    // Sync active file's live find query if open, borrowing `shown` without cloning when closed
    // or syncing a plain code document.
    let find_plan = {
        let pane = host.files();
        pane.shown.as_ref().and_then(|(sid, path)| {
            let ws = pane.sessions.get(sid)?;
            let doc = ws.docs.get(path).filter(|doc| doc.find_open())?;
            let sync_doc = ws.is_forced_source(path)
                || (!ws.html.contains_key(path)
                    && !ws.tables.contains_key(path)
                    && !ws.evicted_previews.contains_key(path)
                    && ws.diagram.current(doc).is_none());
            let sync_rendered = markdown::shows_rendered(ws, path);
            Some((sync_doc, sync_rendered))
        })
    };
    if let Some((sync_doc, sync_rendered)) = find_plan {
        if sync_doc {
            let crate::FilesPane { shown, sessions, .. } = host.files_mut();
            if let Some((sid, path)) = shown.as_ref()
                && let Some(doc) = sessions.get_mut(sid).and_then(|ws| ws.docs.get_mut(path))
            {
                changed |= doc.sync_find_query();
            }
        }
        if sync_rendered
            && let Some((sid, path)) = host.files().shown.clone()
        {
            changed |= markdown::sync_rendered_find(host, &sid, &path, tx);
        }
        let spoken_update = {
            let pane = host.files();
            pane.shown.as_ref().and_then(|(sid, path)| {
                let ws = pane.sessions.get(sid)?;
                let doc = ws.docs.get(path)?;
                if tx.assistive_technology() && !doc.find_input.text.is_empty() {
                    let (at, count) = ws.file_matches(path, doc);
                    let unchanged = pane.spoken_match.as_ref().is_some_and(|m| {
                        m.0 == *sid && m.1 == *path && m.2 == at && m.3 == count
                    });
                    Some((!unchanged).then(|| (sid.clone(), path.clone(), at, count)))
                } else {
                    None
                }
            })
        };
        match spoken_update {
            Some(Some(result)) => {
                let (at, count) = (result.2, result.3);
                let words = if count == 0 {
                    opencode_i18n::t!("session.search.noResults").to_owned()
                } else {
                    opencode_i18n::t!("rune.a11y.find.match", at = at + 1, count = count)
                };
                tx.announce(words, rune::LiveRegion::Polite);
                host.files_mut().spoken_match = Some(result);
            }
            Some(None) => {}
            None if host.files().spoken_match.is_some() => {
                host.files_mut().spoken_match = None;
            }
            None => {}
        }
    } else if host.files().spoken_match.is_some() {
        host.files_mut().spoken_match = None;
    }
    changed
}

/// Route-settle deferral window mirrored from `PendingRouteSideEffects` so `poll_files` skips
/// off-screen session housekeeping while a tab switch settles and resumes immediately once disarmed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RouteSettleDefer {
    Immediate,
    Until { settle_at: f64 },
}

#[derive(Clone, Copy, Default)]
struct PendingTrims {
    images: bool,
    caches: bool,
}

thread_local! {
    /// Per-`FilesPane` (`Weak<Cell<[f32; 2]>>` of `pane.stage_size`) `image_seq` at which every
    /// live `FileImage` was confirmed `Decode::Landed` (zero decodes in flight). Keyed on
    /// `stage_size` rather than `pane.images` so clearing the optional `ImageCache` while a
    /// `Body::prepare` image read is queued can never skip a pending decode; holding a `Weak`
    /// prevents pointer-reuse ABA across windows.
    static SETTLED_IMAGE_DECODES: RefCell<Vec<(Weak<Cell<[f32; 2]>>, u64)>> =
        const { RefCell::new(Vec::new()) };
    /// Per-`FilesPane` (`Weak` of `pane.stage_size`) route-settle deferral window; `Weak` prevents
    /// pointer-reuse ABA and automatically prunes closed windows.
    static ROUTE_SETTLE_DEFER: RefCell<Vec<(Weak<Cell<[f32; 2]>>, RouteSettleDefer)>> =
        const { RefCell::new(Vec::new()) };
    /// Per-`FilesPane` pending image/cache trims latched while route side effects were deferred
    /// so an `A -> B -> A` cycle never drops background image or hidden cache trimming.
    static PENDING_DEFERRED_TRIMS: RefCell<Vec<(Weak<Cell<[f32; 2]>>, PendingTrims)>> =
        const { RefCell::new(Vec::new()) };
}

fn record_pending_trims(pane: &crate::FilesPane, images: bool, caches: bool) {
    let ptr = Rc::as_ptr(&pane.stage_size);
    PENDING_DEFERRED_TRIMS.with_borrow_mut(|entries| {
        entries.retain(|(w, _)| w.strong_count() > 0);
        if let Some((_, p)) = entries.iter_mut().find(|(w, _)| std::ptr::eq(w.as_ptr(), ptr)) {
            p.images |= images;
            p.caches |= caches;
        } else {
            entries.push((Rc::downgrade(&pane.stage_size), PendingTrims { images, caches }));
        }
        if entries.capacity() > 16 && entries.len() <= 4 {
            entries.shrink_to(4);
        }
    });
}

fn take_pending_trims(pane: &crate::FilesPane) -> PendingTrims {
    let ptr = Rc::as_ptr(&pane.stage_size);
    PENDING_DEFERRED_TRIMS.with_borrow_mut(|entries| {
        let mut out = PendingTrims::default();
        entries.retain(|(w, p)| {
            if w.strong_count() == 0 {
                return false;
            }
            if std::ptr::eq(w.as_ptr(), ptr) {
                out.images |= p.images;
                out.caches |= p.caches;
                return false;
            }
            true
        });
        out
    })
}

/// Mirrors the host window's `PendingRouteSideEffects` armed state for `pane`.
pub fn set_route_settle_defer(pane: &crate::FilesPane, state: Option<RouteSettleDefer>) {
    let ptr = Rc::as_ptr(&pane.stage_size);
    ROUTE_SETTLE_DEFER.with_borrow_mut(|entries| {
        entries.retain(|(w, _)| w.strong_count() > 0 && !std::ptr::eq(w.as_ptr(), ptr));
        if let Some(defer) = state {
            entries.push((Rc::downgrade(&pane.stage_size), defer));
        }
        if entries.capacity() > 16 && entries.len() <= 4 {
            entries.shrink_to(4);
        }
    });
}

fn is_route_settle_deferred(pane: &crate::FilesPane, now: f64) -> bool {
    let ptr = Rc::as_ptr(&pane.stage_size);
    ROUTE_SETTLE_DEFER.with_borrow(|entries| {
        entries.iter().any(|(w, defer)| {
            std::ptr::eq(w.as_ptr(), ptr)
                && match *defer {
                    RouteSettleDefer::Immediate => true,
                    RouteSettleDefer::Until { settle_at } => {
                        now.is_finite() && now + 1e-4 < settle_at
                    }
                }
        })
    })
}

fn image_decodes_settled(pane_key: &Rc<Cell<[f32; 2]>>, seq: u64) -> bool {
    let ptr = Rc::as_ptr(pane_key);
    SETTLED_IMAGE_DECODES.with_borrow(|entries| {
        entries.iter().any(|(w, s)| *s == seq && std::ptr::eq(w.as_ptr(), ptr))
    })
}

fn mark_image_decodes_settled(pane_key: &Rc<Cell<[f32; 2]>>, seq: u64) {
    let ptr = Rc::as_ptr(pane_key);
    SETTLED_IMAGE_DECODES.with_borrow_mut(|entries| {
        entries.retain(|(w, _)| w.strong_count() > 0);
        if let Some((_, s)) = entries.iter_mut().find(|(w, _)| std::ptr::eq(w.as_ptr(), ptr)) {
            *s = seq;
        } else {
            entries.push((Rc::downgrade(pane_key), seq));
        }
        if entries.capacity() > 16 && entries.len() <= 4 {
            entries.shrink_to(4);
        }
    });
}

/// Lands any finished image decodes in `host`, skipping the `sessions` scan completely when
/// `sessions` is empty or every live image at the current `image_seq` has already landed.
fn poll_decoded_images(host: &mut dyn FilesHost) -> (bool, bool) {
    let (pane_key, seq) = {
        let pane = host.files();
        if pane.sessions.is_empty() {
            return (false, false);
        }
        let seq = pane.image_seq;
        if image_decodes_settled(&pane.stage_size, seq) {
            return (false, false);
        }
        let mut any_lands = false;
        let mut any_pending = false;
        for ws in pane.sessions.values() {
            for img in ws.images.values() {
                // Check `is_pending()` before `lands()` so a concurrent `false -> true`
                // decode completion on the worker thread can never look neither pending nor ready.
                if img.is_pending() {
                    any_pending = true;
                } else if img.lands() {
                    any_lands = true;
                    break;
                }
            }
            if any_lands {
                break;
            }
        }
        if !any_lands {
            if !any_pending {
                mark_image_decodes_settled(&pane.stage_size, seq);
            }
            return (false, false);
        }
        (Rc::clone(&pane.stage_size), seq)
    };
    let mut changed = false;
    let mut still_decoding = false;
    for ws in host.files_mut().sessions.values_mut() {
        for img in ws.images.values_mut() {
            changed |= img.landed();
            still_decoding |= img.is_pending() || img.lands();
        }
    }
    if !still_decoding {
        mark_image_decodes_settled(&pane_key, seq);
    }
    (changed, true)
}

fn poll_syntax_highlights(host: &mut dyn FilesHost, tx: &mut Tx) -> bool {
    let any_pending = host
        .files()
        .sessions
        .values()
        .any(|ws| ws.docs.values().any(opencode_code_view::CodeDocState::has_pending_highlights));
    if !any_pending {
        return false;
    }
    let visible = host.visible_file_tabs();
    let side_open = host.side_open();
    let has_visible_pending = host.files().sessions.iter().any(|(sid, ws)| {
        ws.docs.iter().any(|(path, doc)| {
            doc.has_pending_highlights()
                && (visible.iter().any(|(s, p)| s == sid && p == path)
                    || (side_open && !ws.tab_opened.contains(path)))
        })
    });
    if !has_visible_pending {
        return false;
    }
    #[cfg(target_arch = "wasm32")]
    if opencode_code_view::step_wasm_slice() {
        tx.wake_after(std::time::Duration::from_millis(4));
    }
    let mut updated = false;
    for ws in host.files_mut().sessions.values_mut() {
        for doc in ws.docs.values_mut() {
            updated |= doc.poll_highlights();
        }
    }
    if updated {
        tx.instant();
    }
    updated
}

fn wake_or_due(now: Instant, at: Instant, tx: &mut Tx) -> bool {
    if now < at {
        tx.wake_after(at - now);
        false
    } else {
        true
    }
}

/// Fires due scheduled trailing refreshes and automatic root-load retries without mutating
/// tracked state or requesting wakes while idle.
fn poll_tree_timers(host: &mut dyn FilesHost, tx: &mut Tx) -> bool {
    let has_timer = host.files().sessions.values().any(|ws| {
        matches!(ws.tree_refresh, TreeRefresh::Scheduled { .. })
            || matches!(ws.tree_load, TreeLoad::RetryWait { .. })
    });
    if !has_timer {
        return false;
    }
    let now = Instant::now();
    let mut due_refreshes = Vec::new();
    let mut due_retry = None;
    let mut shown_tree: Option<Option<String>> = None;
    for (sid, ws) in host.files().sessions.iter() {
        if let TreeRefresh::Scheduled { due } = ws.tree_refresh
            && wake_or_due(now, due, tx)
        {
            due_refreshes.push(sid.clone());
        }
        if let TreeLoad::RetryWait { retry_at, .. } = ws.tree_load
            && shown_tree.get_or_insert_with(|| host.files_tree_shown_session()).as_deref() == Some(sid.as_str())
            && wake_or_due(now, retry_at, tx)
        {
            due_retry = Some(sid.clone());
        }
    }
    let mut changed = false;
    for sid in due_refreshes {
        if host.live_server().is_none() {
            break;
        }
        let Some((srv, directory)) = ops::live_server_and_dir(host, &sid) else { continue };
        if host.files().sessions.get(&sid).is_some_and(|w| !w.matches_live_dir(&srv.base, &directory)) {
            ops::ensure_workspace_files(host, &sid);
            tx.instant();
            changed = true;
            continue;
        }
        ops::step_and_spawn_refresh(host, srv, &sid, directory, TreeRefreshEvent::Poll(now));
    }
    if let Some(sid) = due_retry
        && let Some((srv, directory)) = ops::live_server_and_dir(host, &sid)
        && !ops::spawn_root_load(host, srv, &sid, directory, TreeLoadEvent::Poll(now))
        && host.files().sessions.get(&sid).is_some_and(|w| w.tree_load.is_ready())
    {
        tx.instant();
        changed = true;
    }
    changed
}

/// Keys for the open file while a Files tab shows: its find, selection and copy.
pub fn key_files(host: &mut dyn FilesHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if host.is_composer_focused() || !host.is_side_focused() {
        if host.files().filter.focused {
            host.files_mut().filter.focused = false;
        }
        return false;
    }
    let Some((sid, active_path)) = host.active_file_tab() else {
        return false;
    };

    if host.files().filter.focused {
        let q = host.files().filter.text.clone();
        if ev.key == Key::Escape {
            tx.instant();
            let pane = host.files_mut();
            if !q.is_empty() {
                pane.filter = TextEdit::new("");
                pane.filter.focused = true;
            } else {
                pane.filter.focused = false;
            }
            return true;
        }
        let filtered = ops::filtered_sidebar_files(host, &sid);
        if !q.trim().is_empty() && !filtered.is_empty() {
            match &ev.key {
                Key::Down | Key::Up => {
                    tx.instant();
                    let cur = host
                        .files()
                        .sessions
                        .get(&sid)
                        .and_then(|w| w.highlighted_filter_path.as_deref())
                        .and_then(|p| filtered.iter().position(|x| x == p));
                    let delta: isize = if ev.key == Key::Down { 1 } else { -1 };
                    let next_idx = match cur {
                        Some(i) => (i as isize + delta).clamp(0, filtered.len() as isize - 1) as usize,
                        None => 0,
                    };
                    if let Some(ws) = host.files_mut().sessions.get_mut(&sid) {
                        if let Some(buf) = &mut ws.highlighted_filter_path {
                            buf.clone_from(&filtered[next_idx]);
                        } else {
                            ws.highlighted_filter_path = Some(filtered[next_idx].clone());
                        }
                    }
                    return true;
                }
                Key::Enter => {
                    ops::submit_files_filter(host, tx);
                    return true;
                }
                _ => {}
            }
        }
        return false;
    }

    if let Some(path) = active_path {
        let scroll_key = format!("file-code-{sid}-{path}-scroll");
        let rendered_find_enter = host
            .files()
            .sessions
            .get(&sid)
            .filter(|ws| markdown::shows_rendered(ws, &path))
            .and_then(|ws| ws.docs.get(&path))
            .map(|doc| {
                doc.find_open()
                    && doc.find_input.focused
                    && !doc.find_input.is_composing()
                    && ev.key == Key::Enter
            });
        if let Some(find_enter) = rendered_find_enter {
            // The rendered text keeps its own selection and matches.
            if find_enter {
                markdown::file_find_step(host, &sid, &path, !ev.mods.shift, tx);
                return true;
            }
            if Bind::CopySelection.matches_tx(ev, tx) {
                return false;
            }
        }
        if let Some(ws) = host.files_mut().sessions.get_mut(&sid)
            && !ws.pdfs.contains_key(&path)
            && let Some(doc) = ws.docs.get_mut(&path)
        {
            return doc.handle_key(&scroll_key, ev, tx, &FilesKeyMatch);
        }
    }
    false
}

fn touch_visible_file(host: &mut dyn FilesHost, sid: &str, path: &str) -> bool {
    if host.files().sessions.get(sid).is_some_and(|w| !w.tab_opened.contains(path))
        && let Some(ws) = host.files_mut().sessions.get_mut(sid)
    {
        ws.tab_opened.insert(path.to_owned());
        ws.script_loaded.remove(path);
    }
    cache_budget::touch_or_restore_doc(host, sid, path) | touch_or_restore_image(host, sid, path)
}
