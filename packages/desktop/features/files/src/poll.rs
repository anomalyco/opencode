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
    if host.files_untracked().any_paths_ready_or_dead() {
        changed |= host.files_mut().poll_paths();
    }
    let mut tree_changed = false;
    while let Ok(batch) = host.files_untracked().dir_results.1.try_recv() {
        let batches = &host.files().pending_dir_batches;
        batches.set(batches.get().saturating_sub(1));
        tree_changed |= path_index::apply_dir_batch(host, batch, tx);
    }
    changed |= tree_changed;
    let mut should_trim_images = false;
    let mut should_trim_caches = false;
    if !host.files_untracked().pending_script_reads.borrow().is_empty() {
        let reqs: Vec<_> = host.files().pending_script_reads.borrow_mut().drain(..).collect();
        for (sid, path, origin) in reqs {
            let prev_rev = host.files().docs_version(&sid);
            if let Some(base) = host.live_server().map(|s| s.base.clone()) {
                if host.checked_out_active_session_id().is_some()
                    && let Some(directory) = crate::data::read_directory(host, &sid, &path)
                    && origin.matches_live(&base, &directory)
                {
                    ops::read_script_file(host, &sid, &path, false);
                }
            } else if host.fixture_root().is_some_and(|v| !v.is_null())
                && origin == path_index::DirKey::fixture(host.session_directory(&sid).unwrap_or(""))
            {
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
    while let Some(landed) = host.files_untracked().reads.take() {
        let was_img = matches!(landed.body, content::Body::Image { .. } | content::Body::Svg { image: Some(_), .. });
        if land_read(host, landed, tx) {
            changed = true;
            should_trim_images |= was_img;
            should_trim_caches = true;
        }
    }
    if !host.files_untracked().find_fetches.is_empty() {
        changed |= crate::data::poll_file_searches(host);
    }
    // A picture's size is known once it decodes: its stage lays out again.
    let (images_changed, images_landed) = poll_decoded_images(host);
    changed |= images_changed;
    should_trim_images |= images_landed;
    changed |= video::poll(host, tx);
    changed |= crate::download::poll(host, tx);
    let route_deferred = host.is_route_side_effects_armed();
    let deferred_stale = {
        let f = host.files_untracked();
        f.deferred_search.as_ref().map(|(s, q)| {
            host.checked_out_active_session_id() != Some(s.as_str())
                || f.sessions.get(s).is_some_and(|ws| ws.search.asked() == Some(q.as_str()))
        })
    };
    if deferred_stale.is_some_and(|stale| !route_deferred || stale)
        && let Some((sid, q)) = host.files_mut().deferred_search.take()
        && deferred_stale == Some(false)
    {
        ops::request_tree_file_search(host, &sid, &q);
        changed = true;
    }
    let mut deferred = host.files_untracked().deferred_trims.get();
    if route_deferred {
        if should_trim_images || should_trim_caches {
            let _ = step_trim_deferred(
                &mut deferred,
                TrimEvent::Defer { images: should_trim_images, caches: should_trim_caches },
            );
            host.files_untracked().deferred_trims.set(deferred);
            host.files().last_vis_stamp.set(None);
        }
    } else if let TrimEffect::Run { images, caches } =
        step_trim_deferred(&mut deferred, TrimEvent::Take)
    {
        host.files_untracked().deferred_trims.set(deferred);
        should_trim_images |= images;
        should_trim_caches |= caches;
    }
    let vis_stamp = if route_deferred { None } else { host.visibility_stamp() };
    let vis_quiet = route_deferred
        || (vis_stamp.is_some()
            && vis_stamp == host.files_untracked().last_vis_stamp.get()
            && host.files_untracked().shown == host.files_untracked().shown_watched
            && !should_trim_images
            && !should_trim_caches
            && host.files_untracked().pending_mounted_images.borrow().is_empty());
    if !vis_quiet {
        // A session that comes on screen reads what changed while it was off.
        let active_session = host.checked_out_active_session_id();
        if active_session != host.files().shown_session.as_deref() {
            let session = active_session.map(str::to_owned);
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
        // When any Files tree becomes visible (or its live binding changes), retry failed loads or
        // run a throttled refresh without disturbing already-visible trees' retry backoff.
        let side_open = host.side_open();
        let active_tab = host.active_file_tab();
        let mut shown_sids = Vec::new();
        host.files_tree_shown_sessions(&mut shown_sids);
        // `shown_trees` holds `(sid, Some(DirKey))` when bound to a live `(server, directory)` or
        // fixture root, and `(sid, None)` when visible without a reachable binding so `vis_quiet`
        // settles until `visibility_stamp` observes a change.
        let live_base = host.live_server().map(|s| s.base.as_str()).filter(|b| !b.trim_end_matches('/').is_empty());
        let has_fixture = live_base.is_none() && host.fixture_root().is_some_and(|v| !v.is_null());
        let (changed_trees, next_trees, load_sids) = {
            let prev = &host.files().shown_trees;
            let mut next = Vec::with_capacity(shown_sids.len());
            let mut loads = Vec::new();
            let mut diff = prev.len() != shown_sids.len();
            for sid in shown_sids {
                let prev_entry = prev.iter().find(|(s, _)| s == &sid);
                let prev_key = prev_entry.and_then(|(_, k)| k.as_ref());
                let (key, entry_changed) = if let Some(base) = live_base {
                    match host.session_directory(&sid).filter(|d| !d.is_empty()) {
                        Some(dir) if prev_entry.is_some() && prev_key.is_some_and(|k| k.matches_live(base, dir)) => {
                            (prev_key.cloned(), false)
                        }
                        Some(dir) => (Some(path_index::DirKey::live(base, dir)), true),
                        None => (None, prev_entry.is_none() || prev_key.is_some()),
                    }
                } else if has_fixture {
                    let fk = fixture_tree_key();
                    let same = prev_entry.is_some() && prev_key == Some(fk);
                    (Some(fk.clone()), !same)
                } else {
                    (None, prev_entry.is_none() || prev_key.is_some())
                };
                if entry_changed {
                    diff = true;
                    if key.is_some() {
                        loads.push(sid.clone());
                    }
                }
                next.push((sid, key));
            }
            (diff, next, loads)
        };
        if changed_trees {
            let pane = host.files_mut();
            pane.shown_trees = next_trees;
            if pane.shown_trees.capacity() > 8 && pane.shown_trees.len() <= 2 {
                pane.shown_trees.shrink_to(2);
            }
            for sid in load_sids {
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
        // `shown_trees` settles even when unreachable; `visibility_stamp` hashes `source`,
        // `sessions`, and `fixture`, so `vis_quiet` wakes once a reachable binding arrives.
        host.files().last_vis_stamp.set(host.visibility_stamp());
    }
    if !route_deferred && (!vis_quiet || tree_changed) {
        reveal_link(host, tx);
    }
    // Run after visibility updates so `Cooldown -> Scheduled` transitions from `watch::shown`
    // or `ops::on_tree_shown` arm `tx.wake_after` in the same tick.
    changed |= poll_tree_timers(host, tx);
    // Sync active file's live find query if open, borrowing `shown` without cloning when closed
    // or syncing a plain code document.
    let find_plan = {
        let pane = host.files_untracked();
        pane.shown.as_ref().and_then(|(sid, path)| {
            let ws = pane.sessions.get(sid)?;
            let doc = ws.docs.get(path).filter(|doc| doc.find_open())?;
            let sync_doc = doc.needs_find_sync()
                && (ws.is_forced_source(path)
                    || (!ws.html.contains_key(path)
                        && !ws.tables.contains_key(path)
                        && !ws.evicted_previews.contains_key(path)
                        && ws.diagram.current(doc).is_none()));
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
            && let Some((sid, path)) = host.files_untracked().shown.clone()
        {
            changed |= markdown::sync_rendered_find(host, &sid, &path, tx);
        }
        let spoken_update = {
            let pane = host.files_untracked();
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
            None if host.files_untracked().spoken_match.is_some() => {
                host.files_mut().spoken_match = None;
            }
            None => {}
        }
    } else if host.files_untracked().spoken_match.is_some() {
        host.files_mut().spoken_match = None;
    }
    changed
}

/// Pending image/cache trims latched on `FilesPane` while route side effects are armed so an
/// `A -> B -> A` cycle never drops background image or hidden cache trimming.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TrimDeferred {
    #[default]
    None,
    Images,
    Caches,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrimEvent {
    Defer { images: bool, caches: bool },
    Take,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrimEffect {
    None,
    Run { images: bool, caches: bool },
}

fn step_trim_deferred(state: &mut TrimDeferred, event: TrimEvent) -> TrimEffect {
    match event {
        TrimEvent::Defer { images, caches } => {
            *state = match (*state, images, caches) {
                (TrimDeferred::Both, _, _)
                | (TrimDeferred::Images, _, true)
                | (TrimDeferred::Caches, true, _)
                | (TrimDeferred::None, true, true) => TrimDeferred::Both,
                (TrimDeferred::Images, _, false) | (TrimDeferred::None, true, false) => {
                    TrimDeferred::Images
                }
                (TrimDeferred::Caches, false, _) | (TrimDeferred::None, false, true) => {
                    TrimDeferred::Caches
                }
                (TrimDeferred::None, false, false) => TrimDeferred::None,
            };
            TrimEffect::None
        }
        TrimEvent::Take => match std::mem::take(state) {
            TrimDeferred::None => TrimEffect::None,
            TrimDeferred::Images => TrimEffect::Run { images: true, caches: false },
            TrimDeferred::Caches => TrimEffect::Run { images: false, caches: true },
            TrimDeferred::Both => TrimEffect::Run { images: true, caches: true },
        },
    }
}

thread_local! {
    /// Per-`FilesPane` (`Weak<Cell<[f32; 2]>>` of `pane.stage_size`) `image_seq` at which every
    /// live `FileImage` was confirmed `Decode::Landed` (zero decodes in flight). Keyed on
    /// `stage_size` rather than `pane.images` so clearing the optional `ImageCache` while a
    /// `Body::prepare` image read is queued can never skip a pending decode; holding a `Weak`
    /// prevents pointer-reuse ABA across windows.
    static SETTLED_IMAGE_DECODES: RefCell<Vec<(Weak<Cell<[f32; 2]>>, u64)>> =
        const { RefCell::new(Vec::new()) };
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
        let pane = host.files_untracked();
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
        .files_untracked()
        .sessions
        .values()
        .any(|ws| ws.docs.values().any(opencode_code_view::CodeDocState::has_pending_highlights));
    if !any_pending {
        return false;
    }
    let visible = host.visible_file_tabs();
    let side_open = host.side_open();
    let is_visible = |sid: &str, ws: &crate::SessionFiles, path: &str| {
        visible.iter().any(|(s, p)| s.as_str() == sid && p.as_str() == path)
            || (side_open && !ws.tab_opened.contains(path))
    };
    let has_visible_pending = host.files_untracked().sessions.iter().any(|(sid, ws)| {
        ws.docs.iter().any(|(path, doc)| doc.has_pending_highlights() && is_visible(sid, ws, path))
    });
    if !has_visible_pending {
        return false;
    }
    #[cfg(target_arch = "wasm32")]
    if opencode_code_view::step_wasm_slice() {
        tx.wake_after(std::time::Duration::from_millis(4));
    }
    let has_visible_ready = host.files_untracked().sessions.iter().any(|(sid, ws)| {
        ws.docs.iter().any(|(path, doc)| {
            doc.has_pending_highlights() && is_visible(sid, ws, path) && doc.needs_highlight_poll()
        })
    });
    if !has_visible_ready {
        return false;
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

fn reveal_link(host: &mut dyn FilesHost, tx: &mut Tx) {
    use crate::tree_machine::{RevealEvent, TreeReveal};

    let pane = host.files_untracked();
    let Some(sid) = pane.shown_session.as_deref() else { return };
    let Some(ws) = pane.sessions.get(sid) else { return };
    if !ws.tree_load.is_ready() || !pane.shown_trees.iter().any(|(s, _)| s == sid) { return; }
    let file = pane.shown.as_ref().filter(|(s, _)| s == sid).map(|(_, p)| p.as_str());
    let event = match &ws.reveal {
        TreeReveal::Idle => return,
        TreeReveal::File(path) if file != Some(path) => RevealEvent::Cancel,
        TreeReveal::Directory(_) if file.is_some() => RevealEvent::Cancel,
        TreeReveal::File(path) | TreeReveal::Directory(path) => {
            if ws.tree.visible_row(path).is_none() { return; }
            RevealEvent::Shown
        }
    };
    let sid = sid.to_owned();
    if let Some(ws) = host.files_mut().sessions.get_mut(&sid)
        && let Some(path) = ws.reveal.step(event)
    {
        // Match the virtual row key in `view::emit_tree_row_key`, including its prefix.
        tx.scroll_into_view_in("files-tree", format!("ft:{path}"));
    }
}

fn fixture_tree_key() -> &'static path_index::DirKey {
    static KEY: std::sync::OnceLock<path_index::DirKey> = std::sync::OnceLock::new();
    KEY.get_or_init(|| path_index::DirKey::fixture(""))
}

fn clear_shown_tree_key(pane: &mut crate::FilesPane, sid: &str) {
    if let Some((_, key)) = pane.shown_trees.iter_mut().find(|(s, _)| s.as_str() == sid) {
        *key = None;
    }
}

/// Fires due visible scheduled trailing refreshes and automatic root-load retries, parking
/// off-screen or disconnected timers back to `Stale`/`Idle` without mutating tracked state
/// or requesting wakes while idle.
fn poll_tree_timers(host: &mut dyn FilesHost, tx: &mut Tx) -> bool {
    let has_timer = host.files_untracked().sessions.values().any(|ws| {
        matches!(ws.tree_refresh, TreeRefresh::Scheduled { .. })
            || matches!(ws.tree_load, TreeLoad::RetryWait { .. })
    });
    if !has_timer {
        return false;
    }
    let now = Instant::now();
    let (mut due_refreshes, mut due_retries, mut park) = (Vec::new(), Vec::new(), Vec::new());
    for (sid, ws) in host.files_untracked().sessions.iter() {
        let has_sched = matches!(ws.tree_refresh, TreeRefresh::Scheduled { .. });
        let has_retry = matches!(ws.tree_load, TreeLoad::RetryWait { .. });
        if !has_sched && !has_retry {
            continue;
        }
        if !host.files_tree_shown_for(sid) {
            park.push((sid.clone(), has_sched, has_retry));
            continue;
        }
        if let TreeRefresh::Scheduled { due } = ws.tree_refresh
            && wake_or_due(now, due, tx)
        {
            due_refreshes.push(sid.clone());
        }
        if let TreeLoad::RetryWait { retry_at, .. } = ws.tree_load
            && wake_or_due(now, retry_at, tx)
        {
            due_retries.push(sid.clone());
        }
    }
    if !park.is_empty() {
        let pane = host.files_mut();
        for (sid, park_refresh, park_retry) in park {
            if let Some(ws) = pane.sessions.get_mut(&sid) {
                if park_refresh {
                    ws.tree_refresh.step(TreeRefreshEvent::MarkStale);
                }
                if park_retry {
                    ws.tree_load.step(TreeLoadEvent::ResetFailed);
                }
            }
        }
    }
    let mut changed = false;
    for sid in due_refreshes {
        if let Some((srv, directory)) = ops::live_server_and_dir(host, &sid) {
            if host.files().sessions.get(&sid).is_some_and(|w| !w.matches_live_dir(&srv.base, &directory)) {
                ops::ensure_workspace_files(host, &sid);
                tx.instant();
                changed = true;
            } else {
                ops::step_and_spawn_refresh(host, srv, &sid, directory, TreeRefreshEvent::Poll(now));
            }
        } else {
            let pane = host.files_mut();
            if let Some(ws) = pane.sessions.get_mut(&sid) {
                ws.tree_refresh.step(TreeRefreshEvent::MarkStale);
            }
            // Clear the cached binding key so `on_tree_shown` runs once the server and directory
            // return, while keeping `Some((sid, None))` so `vis_quiet` settles while unavailable.
            clear_shown_tree_key(pane, &sid);
        }
    }
    for sid in due_retries {
        if let Some((srv, directory)) = ops::live_server_and_dir(host, &sid) {
            if !ops::spawn_root_load(host, srv, &sid, directory, TreeLoadEvent::Poll(now))
                && host.files().sessions.get(&sid).is_some_and(|w| w.tree_load.is_ready())
            {
                tx.instant();
                changed = true;
            }
        } else {
            let pane = host.files_mut();
            if let Some(ws) = pane.sessions.get_mut(&sid) {
                ws.tree_load.step(TreeLoadEvent::ResetFailed);
            }
            clear_shown_tree_key(pane, &sid);
        }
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
        if host.files().filter.is_composing() {
            return false;
        }
        if ev.key == Key::Escape {
            tx.instant();
            let pane = host.files_mut();
            if !pane.filter.text.is_empty() {
                pane.filter = TextEdit::new("");
                pane.filter.focused = true;
            } else {
                pane.filter.focused = false;
            }
            return true;
        }
        let nav_step = opencode_ui::popover::nav_step_tx(ev, false, tx);
        if (nav_step.is_none() && ev.key != Key::Enter)
            || host.files().filter.text.trim().is_empty()
        {
            return false;
        }
        let Some(filtered) =
            ops::filtered_sidebar_files_cached(host, &sid).filter(|list| !list.is_empty())
        else {
            return false;
        };
        let Some(step) = nav_step else {
            drop(filtered);
            ops::submit_files_filter(host, tx);
            return true;
        };
        tx.instant();
        let cur = host
            .files()
            .sessions
            .get(&sid)
            .and_then(|w| w.highlighted_filter_path.as_deref())
            .and_then(|p| filtered.iter().position(|x| x.as_str() == p));
        let delta: isize = if step > 0 { 1 } else { -1 };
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
