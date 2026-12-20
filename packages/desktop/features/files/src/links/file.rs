//! Opening a file link in the viewer once the file is known to exist, at its lines or heading.

use opencode_kit::path;
use rune::Tx;

use super::is_bare_word;
use crate::tree_machine::{RevealEvent, TreeReveal, ancestors};
use crate::{FilesHost, LinkOpen, data, markdown, ops, pdf, video};

/// Opens `path` (relative to `sid` or absolute) in the viewer once it's known to exist, at
/// `lines` or `heading`; says so when it doesn't.
pub(super) fn open_file_link(
    host: &mut dyn FilesHost,
    sid: &str,
    path: &str,
    lines: Option<(u32, u32)>,
    heading: Option<String>,
    tx: &mut Tx,
) {
    // No `tx.instant()` here: the side region this opens flies on `SIDE_SPRING`, and a tab
    // switch in an open one lands at once (`show_pane_tab`).
    host.ensure_session_review(sid);
    let close_pdf = {
        let ws = host.files_mut().sessions.entry(sid.to_owned()).or_default();
        // Ask again for a file that wasn't there, or whose answer was lost.
        ws.docs.get(path).is_some_and(|d| !d.content().has_content())
            && ws.invalidate_document(path)
    };
    if close_pdf {
        host.close_pdf_preview(sid, path);
    }
    ops::ensure_file_loaded(host, sid, path);
    let pending = {
        let Some(ws) = host.files_mut().sessions.get_mut(sid) else { return };
        let link = LinkOpen { lines, heading };
        match ws.docs.get(path) {
            Some(d) if d.content().is_loading() => {
                ws.link_opens.insert(path.to_owned(), link);
                None
            }
            _ => Some(link),
        }
    };
    if let Some(link) = pending {
        finish_file_link(host, sid, path, link, tx);
    }
}

/// The file a link asked for has loaded: opens its tab, or says it isn't there.
pub(crate) fn finish_file_link(host: &mut dyn FilesHost, sid: &str, path: &str, link: LinkOpen, tx: &mut Tx) {
    let (missing, close_pdf) = {
        let pane = host.files_mut();
        if !pane.sessions.contains_key(sid) {
            return;
        }
        let is_missing = pane
            .sessions
            .get(sid)
            .is_none_or(|ws| ws.docs.get(path).is_none_or(|d| d.content().is_missing()));
        if is_missing {
            let close_pdf = pane
                .sessions
                .get_mut(sid)
                .is_some_and(|ws| ws.invalidate_document(path));
            pane.remove_known_file(sid, path);
            if let Some(ws) = pane.sessions.get_mut(sid) {
                ws.rebuild_tree();
            }
            (true, close_pdf)
        } else {
            // A line is in the source: a rendered file shows it there.
            if let Some(ws) = pane.sessions.get_mut(sid)
                && link.lines.is_some()
                && (markdown::is_markdown(path)
                    || ws.html.contains_key(path)
                    || ws.tables.contains_key(path)
                    || ws.evicted_previews.contains_key(path))
            {
                ws.close_preview(path);
                ws.md.entry(path.to_owned()).or_default().mode.step(markdown::PreviewModeEvent::ShowSource);
            }
            (false, false)
        }
    };
    if close_pdf {
        host.close_pdf_preview(sid, path);
    }
    if missing {
        if let Some(target) = outside_symlink_target(host, sid, path) {
            return open_file_link(host, sid, &target, link.lines, link.heading, tx);
        }
        tx.instant();
        let title = if is_bare_word(path) {
            opencode_i18n::t!("rune.files.link.nowhere")
        } else {
            opencode_i18n::t!("rune.files.link.notFound")
        };
        host.toast_say(title.to_owned(), path.to_owned());
        return;
    }
    // Before the tab opens: a scroll to a source line asks for `tx.instant()`, which would land
    // the side region's flight. The scroll applies to the view this commit mounts either way.
    if let Some(h) = link.heading {
        markdown::scroll_to_heading(host, sid, path, &h, tx);
    }
    ops::open_workspace_file_for_session(host, sid, path, false, link.lines, false, tx);
    if data::is_outside(path) { return; }
    let Some(ws) = host.files_mut().sessions.get_mut(sid) else { return };
    ws.reveal.step(RevealEvent::File(path));
}

/// Expands `rel_dir` (and its ancestor folders; `""` opens the workspace root) in the side-panel
/// file tree without stealing focus, resetting any active filter and fetching unlisted folders on
/// live servers.
pub(crate) fn open_workspace_directory(host: &mut dyn FilesHost, sid: &str, rel_dir: &str, tx: &mut Tx) {
    ops::ensure_workspace_files(host, sid);
    let norm = data::normalize_path(rel_dir);
    {
        let pane = host.files_mut();
        pane.filter = rune::TextEdit::new("");
        let ws = pane.sessions.entry(sid.to_owned()).or_default();
        ws.highlighted_filter_path = None;
        ws.reveal.step(RevealEvent::Directory(&norm));
        ws.narrow = ws.narrow.step(crate::narrow::NarrowFilesEvent::AllFiles);
        ws.expanded_dirs.extend(ancestors(&norm).map(str::to_owned));
        ws.rebuild_tree();
    }
    list_ancestors(host, sid, &norm);
    host.open_side_tab(sid, data::OPEN_TAB_KEY, true, false, false, tx);
    host.set_file_filter("", false);
}

fn list_ancestors(host: &dyn FilesHost, sid: &str, dir: &str) -> bool {
    if !host.is_live() { return false; }
    let Some(ws) = host.files().sessions.get(sid) else { return false };
    let dirs: Vec<_> = ancestors(dir)
        .filter(|p| !ws.listed_dirs.contains(*p))
        .map(str::to_owned)
        .collect();
    if !dirs.is_empty() && let Some((srv, directory)) = ops::live_server_and_dir(host, sid) {
        ops::spawn_dir_batch(host, srv, sid.to_owned(), directory, dirs, false, 0);
        return true;
    }
    false
}

impl crate::SessionFiles {
    /// Only the unfiltered workspace tree renders `ft:` rows. A cold root listing
    /// may finish before a nested file's parent folders have been requested.
    pub fn pending_tree_link(&self) -> Option<&str> {
        if !self.tree_load.is_ready() { return None; }
        let path = self.reveal.path()?;
        (matches!(self.reveal, TreeReveal::File(_)) || self.tree.visible_row(path).is_some()).then_some(path)
    }
}

pub fn reveal_tree_link(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) {
    let Some(ws) = host.files_untracked().sessions.get(sid) else { return };
    if ws.pending_tree_link() != Some(path) || !host.files_tree_shown_for(sid) { return; }
    let Some((active, file)) = host.active_file_tab() else { return };
    if active != sid { return; }
    let directory = matches!(ws.reveal, TreeReveal::Directory(_));
    let expected = if directory { None } else { Some(path) };
    let event = if file.as_deref() != expected {
        RevealEvent::Cancel
    } else if ws.tree.visible_row(path).is_some() {
        RevealEvent::Shown
    } else if let Some((parent, _)) = path.rsplit_once('/') && list_ancestors(host, sid, parent) {
        RevealEvent::Listing
    } else {
        RevealEvent::Cancel
    };
    if let Some(ws) = host.files_mut().sessions.get_mut(sid)
        && let Some(target) = ws.reveal.step(event)
    {
        if !directory { ws.tree.select(&target); }
        tx.scroll_into_view_in("files-tree", format!("ft:{target}"));
    }
}

/// A workspace read returns 404 when a directory symlink leads outside the physical root.
/// Only retry a clicked link, as an outside file, never a background or plugin document read.
fn outside_symlink_target(host: &dyn FilesHost, sid: &str, path: &str) -> Option<String> {
    // Local PDF and video refusals also show as missing. Keep their stricter confinement.
    if data::is_outside(path) || pdf::is_pdf(path) || video::is_video(path) || !host.live_server()?.is_local() {
        return None;
    }
    let (parent, name) = path.rsplit_once('/')?;
    let root = host.session_physical_directory(sid)?;
    let folder = browser_policy::resolve_local_root(&path::absolute(&root, parent)).ok()?;
    if path::contains(&root, &folder.path) {
        return None;
    }
    browser_policy::verify_within_root(&path::absolute(&folder.path, name), &folder.path, true)
}
