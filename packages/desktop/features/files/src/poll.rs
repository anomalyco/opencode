//! Non-generic frame polling, background read landing, and keyboard dispatch for the Files panel.

use opencode_ui::keymap::Bind;
use rune::time::Instant;
use rune::{Key, KeyEvent, TextEdit, Tx};

use crate::{
    FilesHost, FilesKeyMatch, TreeLoad, TreeLoadEvent, TreeRefresh, TreeRefreshEffect,
    TreeRefreshEvent, cache_budget, code_paths, content, image, links, markdown, ops, path_index,
    trace, video, watch,
};

/// Landing a positive path check changes a visible reply's plain code to a link.
pub fn poll_reply_links(host: &dyn FilesHost, tx: &mut Tx) -> bool {
    if !host.files_untracked().replies.land(host.active_session_id()) {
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
    if host.files().any_paths_building() {
        changed |= host.files_mut().poll_paths();
    }
    while let Ok(batch) = host.files().dir_results.1.try_recv() {
        changed |= path_index::apply_dir_batch(host, batch, tx);
    }
    changed |= poll_tree_timers(host, tx);
    let mut should_trim_images = false;
    let mut should_trim_caches = false;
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
    if host.files().sessions.values().any(|ws| ws.images.values().any(image::FileImage::lands)) {
        for ws in host.files_mut().sessions.values_mut() {
            changed |= ws.images.values_mut().fold(false, |any, i| i.landed() | any);
        }
        should_trim_images = true;
    }
    changed |= video::poll(host, tx);
    let vis_stamp = host.visibility_stamp();
    let vis_quiet = vis_stamp.is_some()
        && vis_stamp == host.files().last_vis_stamp.get()
        && host.files().shown == host.files().shown_watched
        && !should_trim_images
        && !should_trim_caches
        && host.files().pending_mounted_images.borrow().is_empty();
    if !vis_quiet {
        // A session that comes on screen reads what changed while it was off.
        if host.active_session_id() != host.files().shown_session.as_deref() {
            let session = host.active_session_id().map(str::to_owned);
            let pane = host.files_mut();
            pane.shown_session = session.clone();
            pane.mounted_image_pins.clear();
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
        let tree_owned = if side_open {
            match &active_tab {
                Some((_, Some(_))) => host.files_tree_shown_session(),
                _ => None,
            }
        } else {
            host.files_tree_shown_session()
        };
        let tree_shown: Option<&str> = if side_open {
            match &active_tab {
                None => None,
                Some((sid, None)) => Some(sid.as_str()),
                Some((_, Some(_))) => tree_owned.as_deref(),
            }
        } else {
            tree_owned.as_deref()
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
            host.files_mut().shown = active_file.clone();
            if let Some((prev_sid, _)) = prev_shown {
                let keep = active_file.as_ref().filter(|(s, _)| *s == prev_sid).map(|(_, p)| p.as_str());
                ops::prune_closed_tabs(host, &prev_sid, keep);
            }
            if let Some((sid, path)) = active_file.as_ref() {
                if host.files().sessions.get(sid).is_some_and(|w| !w.tab_opened.contains(path))
                    && let Some(ws) = host.files_mut().sessions.get_mut(sid)
                {
                    ws.tab_opened.insert(path.clone());
                }
                changed |= cache_budget::touch_or_restore_doc(host, sid, path);
                changed |= touch_or_restore_image(host, sid, path);
            }
            should_trim_images = true;
            should_trim_caches = true;
        }
        if active_file != host.files().shown_watched {
            let settled = match active_file.as_ref() {
                None => true,
                Some((_, path)) if !host.is_live() || crate::data::is_outside(path) => true,
                Some((sid, path)) => {
                    host.session_directory(sid).is_some_and(|d| !d.is_empty())
                        && watch::watch(host, sid, path)
                }
            };
            if settled { host.files_mut().shown_watched = active_file.clone(); }
        }
        let track_visible = host.files().has_tracked_files();
        let visible_files = if track_visible { host.visible_file_tabs() } else { Vec::new() };
        if track_visible && visible_files != host.files().shown_visible {
            {
                let pane = host.files_mut();
                pane.shown_visible = visible_files.clone();
                pane.mounted_image_pins.retain(|(s, p)| {
                    side_open && pane.sessions.get(s).is_some_and(|ws| !ws.tab_opened.contains(p))
                });
            }
            for (sid, path) in &visible_files {
                if host.files().sessions.get(sid).is_some_and(|w| !w.tab_opened.contains(path))
                    && let Some(ws) = host.files_mut().sessions.get_mut(sid)
                {
                    ws.tab_opened.insert(path.clone());
                }
                changed |= cache_budget::touch_or_restore_doc(host, sid, path);
                changed |= touch_or_restore_image(host, sid, path);
            }
            should_trim_images = true;
            should_trim_caches = true;
        }
        if !host.files().pending_mounted_images.borrow().is_empty() {
            let reqs: Vec<(String, String)> = host.files().pending_mounted_images.borrow_mut().drain(..).collect();
            for (sid, path) in reqs {
                if host.session_directory(&sid).is_none_or(str::is_empty) { continue; }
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
    // Sync active file's live find query if open.
    let active_find = host
        .files()
        .shown
        .as_ref()
        .filter(|(sid, path)| {
            host.files().sessions.get(sid).and_then(|ws| ws.docs.get(path)).is_some_and(|doc| doc.find_open())
        })
        .cloned();
    if let Some((sid, path)) = active_find
    {
        let sync_doc = host
            .files()
            .sessions
            .get(&sid)
            .and_then(|ws| {
                let doc = ws.docs.get(&path)?;
                Some(
                    (!ws.html.contains_key(&path)
                        && !ws.tables.contains_key(&path)
                        && !ws.evicted_previews.contains_key(&path)
                        && ws.diagram.current(doc).is_none())
                        || ws.md.get(&path).is_some_and(|v| v.mode.is_forced_source()),
                )
            })
            .unwrap_or(false);
        if sync_doc
            && let Some(doc) = host
                .files_mut()
                .sessions
                .get_mut(&sid)
                .and_then(|ws| ws.docs.get_mut(&path))
        {
            changed |= doc.sync_find_query();
        }
        changed |= markdown::sync_rendered_find(host, &sid, &path, tx);
        let announcement = host.files().sessions.get(&sid).and_then(|ws| {
            let doc = ws.docs.get(&path)?;
            if tx.assistive_technology() && !doc.find_input.text.is_empty() {
                let (at, count) = ws.file_matches(&path, doc);
                Some((sid.clone(), path.clone(), at, count))
            } else {
                None
            }
        });
        if let Some(result) = announcement {
            if host.files().spoken_match.as_ref() != Some(&result) {
                let (at, count) = (result.2, result.3);
                let words = if count == 0 {
                    opencode_i18n::t!("session.search.noResults").to_owned()
                } else {
                    opencode_i18n::t!("rune.a11y.find.match", at = at + 1, count = count)
                };
                tx.announce(words, rune::LiveRegion::Polite);
                host.files_mut().spoken_match = Some(result);
            }
        } else if host.files().spoken_match.is_some() {
            host.files_mut().spoken_match = None;
        }
    } else if host.files().spoken_match.is_some() {
        host.files_mut().spoken_match = None;
    }
    changed
}

fn poll_syntax_highlights(host: &mut dyn FilesHost, tx: &mut Tx) -> bool {
    #[cfg(target_arch = "wasm32")]
    if opencode_code_view::step_wasm_slice() {
        tx.wake_after(std::time::Duration::from_millis(4));
    }
    let has_pending = host
        .files()
        .sessions
        .values()
        .any(|ws| ws.docs.values().any(opencode_code_view::CodeDocState::has_pending_highlights));
    if !has_pending {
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
        if let TreeRefresh::Scheduled { due } = ws.tree_refresh {
            if now < due {
                tx.wake_after(due - now);
            } else {
                due_refreshes.push(sid.clone());
            }
        }
        if let TreeLoad::RetryWait { retry_at, .. } = ws.tree_load {
            let shown = shown_tree.get_or_insert_with(|| host.files_tree_shown_session());
            if shown.as_deref() == Some(sid.as_str()) {
                if now < retry_at {
                    tx.wake_after(retry_at - now);
                } else {
                    due_retry = Some(sid.clone());
                }
            }
        }
    }
    let mut changed = false;
    for sid in due_refreshes {
        let Some(srv) = host.live_server().cloned() else { break };
        let Some(directory) = host
            .session_directory(&sid)
            .filter(|d| !d.is_empty())
            .map(str::to_owned)
        else {
            continue;
        };
        if host
            .files()
            .sessions
            .get(&sid)
            .is_some_and(|w| !w.matches_live_dir(&srv.base, &directory))
        {
            ops::ensure_workspace_files(host, &sid);
            tx.instant();
            changed = true;
            continue;
        }
        let (dirs, batch_gen) = {
            let Some(ws) = host.files_mut().sessions.get_mut(&sid) else { continue };
            if ws.tree_refresh.step(TreeRefreshEvent::Poll(now)) != TreeRefreshEffect::Run {
                continue;
            }
            ws.tree_refresh_gen = ws.tree_refresh_gen.wrapping_add(1).max(1);
            (ops::collect_refresh_dirs(&ws.expanded_dirs), ws.tree_refresh_gen)
        };
        ops::spawn_dir_batch(host, srv, sid, directory, dirs, true, batch_gen);
    }
    if let Some(sid) = due_retry
        && let Some(srv) = host.live_server().cloned()
        && let Some(directory) = host
            .session_directory(&sid)
            .filter(|d| !d.is_empty())
            .map(str::to_owned)
    {
        if let Some(batch_gen) = path_index::prepare_root_load(
            host.files_mut(),
            &sid,
            &srv.base,
            &directory,
            TreeLoadEvent::Poll(now),
        ) {
            ops::spawn_dir_batch(host, srv, sid, directory, vec![String::new()], false, batch_gen);
        } else if host.files().sessions.get(&sid).is_some_and(|w| w.tree_load.is_ready()) {
            tx.instant();
            changed = true;
        }
    }
    changed
}

/// A read that came back (`content`): shown in place of what showed, keeping where the view is,
/// unless a newer read superseded it. A refresh that fails keeps the text that shows, with no
/// error, and reads again on the next ask (Desktop's `stale`); a failure or a missing file that
/// a later change already outdated isn't shown at all: the next read is on its way.
fn land_read(host: &mut dyn FilesHost, landed: content::Landed, tx: &mut Tx) -> bool {
    let (sid, path) = (landed.sid.clone(), landed.path.clone());
    let again = match host.files_mut().reads.land(&landed) {
        content::ReadEffect::Show => None,
        content::ReadEffect::ShowThenStart { attempt } => Some(attempt),
        _ => {
            opencode_code_view::drop_off_ui(landed);
            return false;
        }
    };
    if let Some(attempt) = again {
        ops::start_read(host, &sid, &path, attempt);
    }
    let body = landed.body;
    // An evicted *raster* only keeps a `Binary` stub doc, so a failed reload must show the error
    // instead of hanging on the spinner; an evicted/deferred SVG keeps readable `doc.text()`.
    let shows_content = host.files().sessions.get(&sid).is_some_and(|w| {
        !w.evicted_images.get(&path).is_some_and(|ev| !ev.svg)
            && w.docs.get(&path).is_some_and(|d| d.content().has_content())
    });
    if !body.content() && (again.is_some() || (shows_content && matches!(body, content::Body::Failed(_)))) {
        if again.is_none() {
            host.files_mut().reads.outdate(&sid, &path);
        }
        trace::kept(
            &sid,
            &path,
            landed.attempt,
            if again.is_some() {
                "a newer read follows"
            } else {
                "the refresh failed; the text stays, stale"
            },
        );
        return false;
    }
    let swap = rune::time::Instant::now();
    let failed_msg = match &body {
        content::Body::Failed(wire) => {
            let what = opencode_i18n::t!("rune.file.readFailed", path = opencode_kit::path::basename(&path)).to_owned();
            let words = host.format_wire_error(&what, wire);
            Some((what, words))
        }
        _ => None,
    };
    let (link, pdf_sync) = {
        let pane = host.files_mut();
        let wrap = pane.wrap;
        let seq = pane.next_image_seq();
        let dseq = pane.next_doc_seq();
        let (picture, svg_deferred, body) = match body {
            content::Body::Image { len, image } => (
                image.map(|h| image::FileImage::from_handle(h, len as u64, false, seq)),
                None,
                content::Body::Binary(len),
            ),
            content::Body::Svg { text, len, image } => match image {
                Some(h) => (
                    Some(image::FileImage::from_handle(h, len as u64, true, seq)),
                    None,
                    content::Body::Text(text),
                ),
                None => (None, Some(len as u64), content::Body::Text(text)),
            },
            other => (None, None, other),
        };
        let ws = pane.sessions.entry(sid.clone()).or_default();
        match (picture, svg_deferred) {
            // A picture read again keeps its zoom and its decoded pixels while the new ones decode.
            (Some(p), _) => ws.install_image(path.clone(), p),
            (None, Some(len)) => ws.defer_svg_image(path.clone(), len),
            (None, None) => ws.remove_image(&path),
        }
        if matches!(body, content::Body::Missing) {
            ws.md.remove(&path);
        } else if let Some(view) = ws.md.get_mut(&path) {
            view.clear_find();
        }
        if let Some(previous) = ws.tables.remove(&path) {
            ws.table_find.forget(&previous);
            opencode_code_view::drop_off_ui(previous);
        }
        if let Some(previous) = ws.html.remove(&path) {
            ws.html_find.forget(&previous);
            opencode_code_view::drop_off_ui(previous);
        }
        ws.evicted_previews.remove(&path);
        ws.evicted_docs.remove(&path);
        ws.doc_last_used.insert(path.clone(), dseq);
        let doc = ws.docs.entry(path.clone()).or_insert_with(|| wrap.doc(&path, ""));
        let mut pdf_sync: Option<Option<std::sync::Arc<[u8]>>> = None;
        match body {
            content::Body::Text(text) | content::Body::Svg { text, .. } => {
                if ws.pdfs.remove(&path).is_some() { pdf_sync = Some(None); }
                doc.refresh(text);
            }
            content::Body::Html(text, document) => {
                if ws.pdfs.remove(&path).is_some() { pdf_sync = Some(None); }
                doc.refresh(text);
                ws.html.insert(path.clone(), document);
            }
            content::Body::Table(text, document) => {
                if ws.pdfs.remove(&path).is_some() { pdf_sync = Some(None); }
                doc.refresh(text);
                ws.tables.insert(path.clone(), document);
            }
            content::Body::Pdf { len, data } => {
                doc.set_binary(len);
                ws.pdfs.insert(path.clone(), crate::pdf::FilePdf { size: len, bytes: data.clone() });
                pdf_sync = Some(data);
            }
            content::Body::Binary(sz) | content::Body::Image { len: sz, .. } => {
                if ws.pdfs.remove(&path).is_some() { pdf_sync = Some(None); }
                doc.set_binary(sz);
            }
            content::Body::Missing => {
                if ws.pdfs.remove(&path).is_some() { pdf_sync = Some(None); }
                doc.set_missing();
            }
            content::Body::Failed(_) => {
                if ws.pdfs.remove(&path).is_some() { pdf_sync = Some(None); }
                if let Some((what, words)) = failed_msg {
                    doc.set_failed(what, words);
                }
            }
        }
        if let Some((start, end)) = ws.pending_jump.remove(&path) {
            let scroll_key = format!("file-code-{sid}-{path}-scroll");
            doc.scroll_to_lines(&scroll_key, start, end, tx);
        }
        let link = ws.link_opens.remove(&path);
        pane.maybe_drop_image_cache();
        (link, pdf_sync)
    };
    match pdf_sync {
        Some(Some(bytes)) => host.sync_pdf_preview(&sid, &path, bytes),
        Some(None) => host.close_pdf_preview(&sid, &path),
        None => {}
    }
    if let Some(link) = link {
        links::finish_file_link(host, &sid, &path, link, tx);
    }
    code_paths::check_code_paths(host, &sid, &path);
    trace::landed(
        &sid,
        &path,
        landed.attempt,
        landed.times,
        swap,
        host.files().sessions.get(&sid).and_then(|w| w.docs.get(&path)),
    );
    true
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
                        ws.highlighted_filter_path = Some(filtered[next_idx].clone());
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

/// Updates MRU order for a visible loaded image (skipping `files_mut()` when already newest), or
/// restores it if evicted.
fn touch_or_restore_image(host: &mut dyn FilesHost, sid: &str, path: &str) -> bool {
    let cur_seq = host.files().current_image_seq();
    if let Some(used) = host
        .files()
        .sessions
        .get(sid)
        .and_then(|w| w.images.get(path))
        .map(image::FileImage::last_used)
    {
        if used != cur_seq {
            let pane = host.files_mut();
            let seq = pane.next_image_seq();
            if let Some(img) = pane.sessions.get_mut(sid).and_then(|w| w.images.get_mut(path)) {
                img.touch(seq);
            }
        }
        false
    } else {
        restore_evicted_image(host, sid, path)
    }
}

/// Restores an evicted picture tab when it becomes visible again: SVGs re-rasterize directly from
/// their loaded `CodeDocState` text (zero HTTP request); rasters reload asynchronously via `reads`.
fn restore_evicted_image(host: &mut dyn FilesHost, sid: &str, path: &str) -> bool {
    let Some(svg_bytes) = host.files().sessions.get(sid).and_then(|ws| {
        let ev = ws.evicted_images.get(path)?;
        if ev.svg {
            if ws.md.get(path).is_some_and(|m| m.mode.is_forced_source()) {
                return None;
            }
            if let Some(doc) = ws.docs.get(path).filter(|d| d.content().is_text()) {
                if !markdown::shows_rendered(ws, path) {
                    return None;
                }
                Some(Some(std::sync::Arc::<[u8]>::from(doc.text().as_bytes())))
            } else if ws.evicted_docs.contains(path) {
                // Monster SVG whose source text was also evicted above `HIDDEN_DOC_BUDGET`:
                // reload asynchronously via `reads`.
                Some(None)
            } else {
                None
            }
        } else {
            Some(None)
        }
    }) else {
        return false;
    };
    if let Some(bytes) = svg_bytes {
        let len = bytes.len() as u64;
        let pane = host.files_mut();
        let cache = pane.image_cache();
        let seq = pane.next_image_seq();
        let img = image::FileImage::from_handle(cache.load(bytes), len, true, seq);
        if let Some(ws) = pane.sessions.get_mut(sid) {
            ws.install_image(path.to_owned(), img);
            return true;
        }
        return false;
    }
    if host.files().reads.running(sid, path)
        || host.session_directory(sid).is_none_or(str::is_empty)
    {
        return false;
    }
    ops::read_file(host, sid, path, true);
    false
}

/// Enforces `image::BG_IMAGE_PIXEL_BUDGET` across hidden open picture tabs: drops all decoded
/// pictures in non-active sessions and when the side panel is collapsed (protecting every visible
/// `Side`/`Split`/`Bottom`/narrow file tab plus active non-tab plugin mounts), cancels abandoned
/// hidden decodes, and evicts oldest landed hidden pictures in the active session above budget.
/// Never writes `files_mut()` when within budget.
fn evict_background_images(host: &mut dyn FilesHost, visible: &[(String, String)]) -> bool {
    let active_sid = host.active_session_id();
    let side_open = host.side_open();
    let mut victims: Vec<(String, String)> = Vec::new();
    {
        let pane = host.files();
        if pane.sessions.values().all(|ws| ws.images.is_empty()) {
            return false;
        }
        let is_pinned = |sid: &str, path: &str| {
            visible.iter().any(|(s, p)| s == sid && p == path)
                || (side_open && pane.mounted_image_pins.iter().any(|(s, p)| s == sid && p == path))
        };
        let mut active_bg: Vec<(String, u64, usize)> = Vec::new();
        let mut active_bg_bytes: usize = 0;
        for (sid, ws) in &pane.sessions {
            let in_active = active_sid == Some(sid.as_str());
            for (path, img) in &ws.images {
                if img.has_error() || is_pinned(sid, path) {
                    continue;
                }
                if !in_active || !side_open || img.is_pending() {
                    victims.push((sid.clone(), path.clone()));
                } else {
                    let bytes = img.decoded_bytes();
                    active_bg_bytes = active_bg_bytes.saturating_add(bytes);
                    active_bg.push((path.clone(), img.last_used(), bytes));
                }
            }
        }
        if active_bg_bytes > image::BG_IMAGE_PIXEL_BUDGET
            && let Some(sid) = active_sid
        {
            active_bg.sort_unstable_by_key(|(_, used, _)| *used);
            for (path, _, bytes) in active_bg {
                if active_bg_bytes <= image::BG_IMAGE_PIXEL_BUDGET {
                    break;
                }
                active_bg_bytes = active_bg_bytes.saturating_sub(bytes);
                victims.push((sid.to_owned(), path));
            }
        }
    }
    if victims.is_empty() {
        return false;
    }
    let pane = host.files_mut();
    let mut evicted = false;
    for (sid, path) in victims {
        if let Some(ws) = pane.sessions.get_mut(&sid) {
            evicted |= ws.evict_image(&path);
        }
    }
    pane.maybe_drop_image_cache();
    evicted
}
