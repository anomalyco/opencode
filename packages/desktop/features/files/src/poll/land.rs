//! Landing a background file read (`content`) into the session's documents and previews.

use std::sync::Arc;

use rune::Tx;

use crate::{FilesHost, code_paths, content, data, image, links, ops, stl, trace};

/// A read that came back (`content`): shown in place of what showed, keeping where the view is,
/// unless a newer read superseded it. A refresh that fails keeps the text that shows, with no
/// error, and reads again on the next ask (Desktop's `stale`); a failure or a missing file that
/// a later change already outdated isn't shown at all: the next read is on its way.
pub(super) fn land_read(host: &mut dyn FilesHost, landed: content::Landed, tx: &mut Tx) -> bool {
    let (sid, path) = (landed.sid.clone(), landed.path.clone());
    let (server_base, again) = {
        let pane = host.files_mut();
        let server_base = pane.read_servers.remove(&landed.attempt);
        crate::shrink_if_empty(&mut pane.read_servers);
        let again = match pane.reads.land(&landed) {
            content::ReadEffect::Show => None,
            content::ReadEffect::ShowThenStart { attempt } => Some(attempt),
            _ => {
                opencode_code_view::drop_off_ui(landed);
                return false;
            }
        };
        (server_base, again)
    };
    let same_server = server_base
        .as_deref()
        .map_or(!host.is_live(), |base| crate::watch::matches_live_server(host, base));
    if let Some(attempt) = again {
        if host.is_live() && host.checked_out_active_session_id() == Some(sid.as_str()) && same_server {
            ops::start_read(host, &sid, &path, attempt);
        } else {
            // `ShowThenStart` already transitioned `reads` to `Reading`; clear first so `outdate`
            // records `Stale` instead of leaving an unspawned attempt wedged in `Reading`.
            let reads = &mut host.files_mut().reads;
            reads.clear(&sid, &path);
            reads.outdate(&sid, &path);
        }
    }
    if !same_server {
        opencode_code_view::drop_off_ui(landed.body);
        let clear_link = host
            .files_untracked()
            .sessions
            .get(&sid)
            .filter(|ws| ws.link_opens.contains_key(&path))
            .is_some_and(|ws| match &ws.dir_binding {
                crate::path_index::DirBinding::Unbound(_) => true,
                crate::path_index::DirBinding::Shared(dir) => server_base
                    .as_deref()
                    .is_some_and(|base| dir.borrow().key.matches_server(base)),
            });
        if again.is_none() || clear_link {
            let pane = host.files_mut();
            if again.is_none() {
                pane.reads.outdate(&sid, &path);
            }
            if clear_link && let Some(ws) = pane.sessions.get_mut(&sid) {
                ws.link_opens.remove(&path);
            }
        }
        return false;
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
    let body = if matches!(body, content::Body::Directory) {
        let routed = {
            let pane = host.files_mut();
            let Some(ws) = pane.sessions.get_mut(&sid) else {
                return false;
            };
            if ws.link_opens.remove(&path).is_some() {
                let close_pdf = ws.invalidate_document(&path);
                ws.remove_image(&path);
                ws.pending_jump.remove(&path);
                pane.maybe_drop_image_cache();
                Some(close_pdf)
            } else {
                None
            }
        };
        if let Some(close_pdf) = routed {
            if close_pdf {
                host.close_pdf_preview(&sid, &path);
            }
            if host.checked_out_active_session_id() == Some(sid.as_str()) {
                if data::is_outside(&path) {
                    links::reveal_outside_file(host, &path);
                } else {
                    links::open_workspace_directory(host, &sid, &path, tx);
                }
            }
            return true;
        }
        // No pending link open: keep a terminal `Missing` doc in `ws.docs` so an open document
        // tab or request targeting a directory does not infinitely re-fetch via `ensure_file_loaded`.
        content::Body::Missing
    } else {
        body
    };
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
        let mut stl_capture: Option<(Arc<stl::Mesh>, usize, rune::Pixels)> = None;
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
            // An STL previews through the image stage (its opening-angle frame) with the binary
            // stub doc behind it; the mesh and its angles join the session's `stl_views`.
            content::Body::Stl { len, mesh, image, pixels } => {
                stl_capture = Some((mesh, len, pixels));
                (
                    image.map(|h| image::FileImage::from_handle(h, len as u64, false, seq)),
                    None,
                    content::Body::Binary(len),
                )
            }
            other => (None, None, other),
        };
        let ws = pane.sessions.entry(sid.clone()).or_default();
        match (picture, svg_deferred) {
            // A picture read again keeps its zoom and its decoded pixels while the new ones decode.
            (Some(p), _) => ws.install_image(path.clone(), p),
            (None, Some(len)) => ws.defer_svg_image(path.clone(), len),
            (None, None) => ws.remove_image(&path),
        }
        if let Some((mesh, len, pixels)) = stl_capture {
            ws.stl_views.insert(path.clone(), stl::StlView::new(mesh, len, pixels));
        }
        if matches!(body, content::Body::Missing) {
            ws.md.remove(&path);
            ws.code_paths.remove(&path);
        } else if let Some(view) = ws.md.get_mut(&path) {
            view.clear_find();
        }
        ws.clear_derived_previews(&path);
        ws.evicted_previews.remove(&path);
        ws.evicted_docs.remove(&path);
        ws.docs_rev = ws.docs_rev.wrapping_add(1);
        ws.doc_last_used.insert(path.clone(), dseq);
        let doc = ws.docs.entry(path.clone()).or_insert_with(|| wrap.doc(&path, ""));
        let pdf_sync = if let content::Body::Pdf { len, data } = body {
            doc.set_binary(len);
            ws.pdfs.insert(path.clone(), crate::pdf::FilePdf { size: len, bytes: data.clone() });
            Some(data)
        } else {
            let cleared = ws.pdfs.remove(&path).is_some().then_some(None);
            match body {
                content::Body::Text(text) | content::Body::Svg { text, .. } => doc.refresh(text),
                content::Body::Markdown(text, plan) => {
                    doc.refresh(text);
                    let forced_source = ws.md.get(&path).is_some_and(|m| m.mode.is_forced_source());
                    if !forced_source && doc.content().is_text() {
                        crate::markdown::install_prebuilt_plan(&sid, &path, doc.keys_rev, doc.rev, *plan);
                    }
                }
                content::Body::Html(text, document) => {
                    doc.refresh(text);
                    ws.html.insert(path.clone(), document);
                }
                content::Body::Table(text, document) => {
                    doc.refresh(text);
                    ws.tables.insert(path.clone(), document);
                }
                content::Body::Binary(sz) | content::Body::Image { len: sz, .. } => doc.set_binary(sz),
                content::Body::Missing => doc.set_missing(),
                content::Body::Failed(_) => {
                    if let Some((what, words)) = failed_msg {
                        doc.set_failed(what, words);
                    }
                }
                content::Body::Pdf { .. } | content::Body::Directory | content::Body::Stl { .. } => unreachable!(),
            }
            cleared
        };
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
    if let Some(link) = link
        && host.checked_out_active_session_id() == Some(sid.as_str())
    {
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
