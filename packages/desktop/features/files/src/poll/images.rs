//! Picture residency for the Files panel: MRU touches, restoring evicted pictures, and the
//! hidden-picture pixel budget.

use crate::{FilesHost, image, markdown, ops};

/// Updates MRU order for a visible loaded image (skipping `files_mut()` when already newest), or
/// restores it if evicted.
pub(super) fn touch_or_restore_image(host: &mut dyn FilesHost, sid: &str, path: &str) -> bool {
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
pub(super) fn restore_evicted_image(host: &mut dyn FilesHost, sid: &str, path: &str) -> bool {
    let Some(svg_bytes) = host.files().sessions.get(sid).and_then(|ws| {
        let ev = ws.evicted_images.get(path)?;
        if ev.svg {
            if ws.is_forced_source(path) {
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
        || crate::data::read_directory(host, sid, path).is_none()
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
pub(super) fn evict_background_images(host: &mut dyn FilesHost, visible: &[(String, String)]) -> bool {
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

/// Swaps in the rotation frames the `stl-render` worker landed: a frame rendered from the mesh
/// the file still shows replaces its image (keeping zoom); a re-read that replaced the mesh drops
/// the stale frame. Always frees the file's render slot, so its queued angle goes next.
pub(super) fn poll_stl_renders(host: &mut dyn FilesHost) -> bool {
    let mut changed = false;
    while let Some(rendered) = host.files().stl_renders.take() {
        let current = host.files().sessions.get(&rendered.sid).is_some_and(|w| {
            w.stl_views
                .get(&rendered.path)
                .is_some_and(|view| std::sync::Arc::ptr_eq(&view.mesh, &rendered.mesh))
        });
        match rendered.image {
            Some(image) if current => {
                let pane = host.files_mut();
                let seq = pane.next_image_seq();
                let bytes = pane
                    .sessions
                    .get(&rendered.sid)
                    .and_then(|w| w.stl_views.get(&rendered.path))
                    .map_or(0, |view| view.bytes as u64);
                if let Some(ws) = pane.sessions.get_mut(&rendered.sid) {
                    ws.swap_shown_image(&rendered.path, image, bytes, seq);
                }
                changed = true;
            }
            image => opencode_code_view::drop_off_ui(image),
        }
        // The frame's mesh is usually the last reference once a tab closed or a re-read replaced
        // it; a million-triangle mesh must not free on the UI thread.
        opencode_code_view::drop_off_ui(rendered.mesh);
        host.files_mut().stl_renders.finish(&rendered.sid, &rendered.path);
    }
    changed
}
