//! Non-generic frame polling, background read landing, and keyboard dispatch for the Files panel.

use std::collections::BTreeSet;

use opencode_ui::keymap::Bind;
use rune::time::Instant;
use rune::{Key, KeyEvent, TextEdit, Tx};

use crate::{
    DirBatch, FilesHost, FilesKeyMatch, SessionFiles, TreeLoad, TreeLoadEffect, TreeLoadEvent,
    TreeRefresh, TreeRefreshEffect, TreeRefreshEvent, code_paths, content, image, links, markdown,
    ops, trace, video, watch,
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
    if host.files().sessions.values().any(|ws| ws.paths.is_building()) {
        for ws in host.files_mut().sessions.values_mut() {
            changed |= ws.paths.poll();
        }
    }
    while let Ok(batch) = host.files().dir_results.1.try_recv() {
        changed |= apply_dir_batch(host, batch, tx);
    }
    poll_tree_timers(host, tx);
    while let Some(landed) = host.files().reads.take() {
        changed |= land_read(host, landed, tx);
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
    }
    changed |= video::poll(host, tx);
    // A session that comes on screen reads what changed while it was off.
    if host.active_session_id() != host.files().shown_session.as_deref() {
        let session = host.active_session_id().map(str::to_owned);
        host.files_mut().shown_session = session.clone();
        if let Some(sid) = session {
            watch::shown(host, &sid);
        }
    }
    // When the Files tree becomes visible again (panel opened, switched back, sidebar opened,
    // narrow tree opened, or session changed), retry failed loads or run a throttled refresh.
    // While `side_open()` is true the window is wide (`!narrow`), so `files_tree_shown_session`
    // depends solely on `active_file_tab` (plus `panel_sidebar.is_opened` for concrete files).
    // `ops::on_tree_shown` only spawns dir listings and never changes the active tab.
    let (tree_shown, active_tab) = if host.side_open() {
        let active_tab = host.active_file_tab();
        let tree_shown = match &active_tab {
            None => None,
            Some((sid, None)) => Some(sid.clone()),
            Some((_, Some(_))) => host.files_tree_shown_session(),
        };
        (tree_shown, active_tab)
    } else {
        (host.files_tree_shown_session(), host.active_file_tab())
    };
    if tree_shown != host.files().shown_tree {
        let armed = tree_shown.as_ref().is_none_or(|sid| {
            if host.live_server().is_some() {
                host.session_directory(sid).is_some_and(|d| !d.is_empty())
            } else {
                host.fixture_root().is_some_and(|v| !v.is_null())
            }
        });
        if armed {
            host.files_mut().shown_tree = tree_shown.clone();
            if let Some(sid) = tree_shown {
                ops::on_tree_shown(host, &sid);
            }
        }
    }
    // A file tab that comes to show arms its watch again (Desktop's tab `focus` syncs it).
    let active_file = active_tab.and_then(|(sid, path)| Some((sid, path?)));
    // It counts as shown once its watch could be asked (its session's folder may come later).
    if active_file != host.files().shown {
        let armed = active_file
            .as_ref()
            .is_none_or(|(sid, path)| watch::watch(host, sid, path) || !host.is_live());
        if armed {
            host.files_mut().shown = active_file.clone();
        }
    }
    // Sync active file's live find query if open.
    if let Some((sid, path)) = active_file
        && host
            .files()
            .sessions
            .get(&sid)
            .and_then(|ws| ws.docs.get(&path))
            .is_some_and(|doc| doc.find_open())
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

/// Merges one successfully listed directory's direct children into `ws`, pruning removed files
/// and removed subdirectories (along with their cached descendants). Returns `(tree_changed, files_changed)`.
fn merge_dir_entries(ws: &mut SessionFiles, rel_dir: &str, entries: Vec<(String, bool)>) -> (bool, bool) {
    fn parent_of(p: &str) -> &str {
        p.rsplit_once('/').map_or("", |(dir, _)| dir)
    }
    let mut listed_files: BTreeSet<&str> = BTreeSet::new();
    let mut listed_dirs: BTreeSet<&str> = BTreeSet::new();
    for (path, is_dir) in &entries {
        if *is_dir {
            listed_dirs.insert(path.as_str());
        } else {
            listed_files.insert(path.as_str());
        }
    }
    let removed_dirs: Vec<String> = ws
        .known_dirs
        .iter()
        .filter(|d| parent_of(d) == rel_dir && !listed_dirs.contains(d.as_str()))
        .cloned()
        .collect();
    let before_files = ws.known_files.len();
    let before_dirs = ws.known_dirs.len();
    let before_expanded = ws.expanded_dirs.len();
    ws.known_files.retain(|f| parent_of(f) != rel_dir || listed_files.contains(f.as_str()));
    ws.known_dirs.retain(|d| parent_of(d) != rel_dir || listed_dirs.contains(d.as_str()));
    for dead in &removed_dirs {
        let prefix = format!("{dead}/");
        ws.known_files.retain(|f| !f.starts_with(&prefix));
        ws.known_dirs.retain(|d| d != dead && !d.starts_with(&prefix));
        ws.listed_dirs.retain(|d| d != dead && !d.starts_with(&prefix));
        ws.expanded_dirs.retain(|d| d != dead && !d.starts_with(&prefix));
    }
    let mut files_changed = ws.known_files.len() != before_files;
    let mut dirs_changed = ws.known_dirs.len() != before_dirs || ws.expanded_dirs.len() != before_expanded;
    for (path, is_dir) in entries {
        if is_dir {
            dirs_changed |= ws.known_dirs.insert(path);
        } else {
            files_changed |= ws.known_files.insert(path);
        }
    }
    (files_changed || dirs_changed, files_changed)
}

/// Applies a completed [`DirBatch`] from a background worker onto its session.
fn apply_dir_batch(host: &mut dyn FilesHost, batch: DirBatch, tx: &mut Tx) -> bool {
    let now = Instant::now();
    let has_failed_root = batch.results.iter().any(|(rel, entries)| rel.is_empty() && entries.is_none());
    let tree_visible = has_failed_root
        && host.files_tree_shown_session().as_deref() == Some(batch.session_id.as_str());
    let pane = host.files_mut();
    let waker = pane.waker.clone();
    let Some(ws) = pane.sessions.get_mut(&batch.session_id) else {
        return false;
    };
    let mut tree_changed = false;
    let mut files_changed = false;
    let mut root_succeeded = false;
    let mut wake_delay = None;

    for (rel_dir, maybe_entries) in batch.results {
        match maybe_entries {
            None => {
                // Failed listing: preserve existing entries and never mark `rel_dir` as listed.
                if rel_dir.is_empty()
                    && !ws.tree_load.is_ready()
                    && let TreeLoadEffect::WakeAfter(d) = ws.tree_load.step(TreeLoadEvent::Failed(now))
                    && tree_visible
                {
                    wake_delay = Some(d);
                }
            }
            Some(entries) => {
                if rel_dir.is_empty() {
                    root_succeeded = true;
                }
                let newly_listed = ws.listed_dirs.insert(rel_dir.clone());
                let (d_changed, f_changed) = merge_dir_entries(ws, &rel_dir, entries);
                tree_changed |= d_changed || newly_listed;
                files_changed |= f_changed;
                if rel_dir.is_empty() && !ws.tree_load.is_ready() {
                    ws.tree_load.step(TreeLoadEvent::Loaded);
                    tree_changed = true;
                }
            }
        }
    }

    // After a full tree refresh where root succeeded, drop collapsed folders from `listed_dirs`
    // so re-expanding them later fetches their current children fresh from disk.
    if batch.is_refresh && root_succeeded {
        ws.listed_dirs.retain(|d| d.is_empty() || ws.expanded_dirs.contains(d));
    }

    if files_changed {
        ws.reindex(waker.as_ref());
    }
    if batch.is_refresh
        && let TreeRefreshEffect::WakeAfter(d) = ws.tree_refresh.step(TreeRefreshEvent::Finished(now))
    {
        wake_delay = Some(wake_delay.map_or(d, |cur| cur.min(d)));
    }
    if let Some(d) = wake_delay {
        tx.wake_after(d);
    }
    if tree_changed {
        tx.instant();
        ws.rebuild_tree();
        return true;
    }
    false
}

/// Fires due scheduled trailing refreshes and automatic root-load retries without mutating
/// tracked state or requesting wakes while idle.
fn poll_tree_timers(host: &mut dyn FilesHost, tx: &mut Tx) {
    let has_timer = host.files().sessions.values().any(|ws| {
        matches!(ws.tree_refresh, TreeRefresh::Scheduled { .. })
            || matches!(ws.tree_load, TreeLoad::RetryWait { .. })
    });
    if !has_timer {
        return;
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
    for sid in due_refreshes {
        let Some(srv) = host.live_server().cloned() else { break };
        let Some(directory) = host
            .session_directory(&sid)
            .filter(|d| !d.is_empty())
            .map(str::to_owned)
        else {
            continue;
        };
        let dirs = {
            let Some(ws) = host.files_mut().sessions.get_mut(&sid) else { continue };
            if ws.tree_refresh.step(TreeRefreshEvent::Poll(now)) != TreeRefreshEffect::Run {
                continue;
            }
            ops::collect_refresh_dirs(&ws.expanded_dirs)
        };
        ops::spawn_dir_batch(host, srv, sid, directory, dirs, true);
    }
    if let Some(sid) = due_retry
        && let Some(srv) = host.live_server().cloned()
        && let Some(directory) = host
            .session_directory(&sid)
            .filter(|d| !d.is_empty())
            .map(str::to_owned)
    {
        let effect = {
            let Some(ws) = host.files_mut().sessions.get_mut(&sid) else { return };
            ws.tree_load.step(TreeLoadEvent::Poll(now))
        };
        if effect == TreeLoadEffect::FetchRoot {
            ops::spawn_dir_batch(host, srv, sid, directory, vec![String::new()], false);
        }
    }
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
        _ => return false,
    };
    if let Some(attempt) = again {
        ops::start_read(host, &sid, &path, attempt);
    }
    let body = landed.body;
    let shows_content = host
        .files()
        .sessions
        .get(&sid)
        .and_then(|w| w.docs.get(&path))
        .is_some_and(|d| d.content().has_content());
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
    let link = {
        let pane = host.files_mut();
        let wrap = pane.wrap;
        let (picture, body) = match body {
            content::Body::Image(bytes) => {
                let len = bytes.len();
                (Some(pane.picture(bytes, false)), content::Body::Binary(len))
            }
            content::Body::Svg(text, bytes) => (Some(pane.picture(bytes, true)), content::Body::Text(text)),
            other => (None, other),
        };
        let ws = pane.sessions.entry(sid.clone()).or_default();
        match picture {
            // A picture read again keeps its zoom and its decoded pixels while the new ones decode.
            Some(mut p) => {
                if let Some(old) = ws.images.remove(&path) {
                    p.carry_from(old);
                }
                ws.images.insert(path.clone(), p);
            }
            None => {
                ws.images.remove(&path);
            }
        }
        ws.md.remove(&path);
        if let Some(previous) = ws.tables.remove(&path) {
            ws.table_find.forget(&previous);
        }
        if let Some(previous) = ws.html.remove(&path) {
            ws.html_find.forget(&previous);
        }
        let doc = ws.docs.entry(path.clone()).or_insert_with(|| wrap.doc(&path, ""));
        match body {
            content::Body::Text(text) | content::Body::Svg(text, _) => doc.refresh(text),
            content::Body::Html(text, document) => {
                doc.refresh(text);
                ws.html.insert(path.clone(), document);
            }
            content::Body::Table(text, document) => {
                doc.refresh(text);
                ws.tables.insert(path.clone(), document);
            }
            content::Body::Binary(sz) => doc.set_binary(sz),
            content::Body::Image(bytes) => doc.set_binary(bytes.len()),
            content::Body::Missing => doc.set_missing(),
            content::Body::Failed(_) => {
                if let Some((what, words)) = failed_msg {
                    doc.set_failed(what, words);
                }
            }
        }
        if let Some((start, end)) = ws.pending_jump.remove(&path) {
            let scroll_key = format!("file-code-{sid}-{path}-scroll");
            doc.scroll_to_lines(&scroll_key, start, end, tx);
        }
        ws.link_opens.remove(&path)
    };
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
            && let Some(doc) = ws.docs.get_mut(&path)
        {
            return doc.handle_key(&scroll_key, ev, tx, &FilesKeyMatch);
        }
    }
    false
}
