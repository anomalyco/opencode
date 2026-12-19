//! What a reader does to a Markdown file's view: toggling rendered and source, line wrap per
//! kind of file, ⌘F over the rendered text, and scrolling to a heading.

use rune::Tx;
use rune_kit::markdown::Case;

use super::cache::{self, PreparedDoc};
use super::{PreviewModeEvent, flat_scope_key, heading_key, index, is_prose, shows_rendered, virtualize};
use crate::FilesHost;
use crate::links::slug;

/// Switches `path` between rendered and source.
pub fn toggle_rendered(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) {
    tx.instant();
    let Some(ws) = host.files_mut().sessions.get_mut(sid) else {
        return;
    };
    let currently_preview = shows_rendered(ws, path);
    if let Some(doc) = ws.docs.get_mut(path) {
        doc.set_find_open(false);
    }
    if let Some(table) = ws.tables.get(path) {
        ws.table_find.forget(table);
    }
    if let Some(page) = ws.html.get(path) {
        ws.html_find.forget(page);
    }
    if let Some(drawing) = ws.shown_diagram(path) {
        ws.diagram_find.forget(&drawing);
    }
    let next = ws
        .md
        .entry(path.to_owned())
        .or_default()
        .mode
        .step(PreviewModeEvent::Toggle { currently_preview });
    if next {
        ws.restore_evicted_preview(path);
        if let Some(d) = ws.docs.get_mut(path) {
            d.set_selection(None);
        }
    } else {
        cache::evict_doc(sid, path);
    }
    if crate::image::is_svg(path) {
        if next {
            let need_bytes = (!ws.images.contains_key(path))
                .then(|| ws.docs.get(path).filter(|d| d.content().is_text()))
                .flatten()
                .map(|d| std::sync::Arc::<[u8]>::from(d.text().as_bytes()));
            if let Some(bytes) = need_bytes {
                let len = bytes.len() as u64;
                let pane = host.files_mut();
                let cache = pane.image_cache();
                let seq = pane.next_image_seq();
                let img = crate::image::FileImage::from_handle(cache.load(bytes), len, true, seq);
                if let Some(ws) = pane.sessions.get_mut(sid) {
                    ws.install_image(path.to_owned(), img);
                }
            }
        } else if ws.images.get(path).is_some_and(|i| {
            !i.has_error()
                && (i.is_pending() || i.decoded_bytes() > crate::image::BG_IMAGE_PIXEL_BUDGET)
        }) {
            ws.evict_image(path);
            host.files_mut().maybe_drop_image_cache();
        }
    }
}

/// Turns wrap on or off for `path`, and for every file of its kind from now on.
pub fn set_file_wrap(host: &mut dyn FilesHost, sid: &str, path: &str, wrap: bool) {
    let prose = is_prose(path);
    let prefs = {
        let pane = host.files_mut();
        if prose {
            pane.wrap.prose = Some(wrap);
        } else {
            pane.wrap.code = Some(wrap);
        }
        for ws in pane.sessions.values_mut() {
            for (p, d) in ws.docs.iter_mut() {
                if is_prose(p) == prose {
                    d.set_wrap(wrap);
                }
            }
        }
        if let Some(d) = pane
            .sessions
            .get_mut(sid)
            .and_then(|w| w.docs.get_mut(path))
        {
            d.set_wrap(wrap);
        }
        pane.wrap
    };
    if host.persists() {
        prefs.save(host);
    }
}

/// Switches every rendered Markdown and HTML file between the reading column and the whole view,
/// remembered for next time.
pub fn toggle_read_width(host: &mut dyn FilesHost, tx: &mut Tx) {
    tx.instant();
    let pane = host.files_mut();
    pane.read_width = pane.read_width.toggled();
    let width = pane.read_width;
    if host.persists() {
        width.save(host);
    }
}

/// Finds the find bar's query in the rendered text of `path` when it changed; whether it did.
pub fn sync_rendered_find(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) -> bool {
    let eligible = host.files().sessions.get(sid).is_some_and(|ws| {
        shows_rendered(ws, path) && ws.docs.get(path).is_some_and(|d| d.find_open())
    });
    if !eligible {
        return false;
    }
    let Some(ws) = host.files_mut().sessions.get_mut(sid) else {
        return false;
    };
    let Some(doc) = ws.docs.get(path).filter(|d| d.find_open()) else {
        return false;
    };
    if let Some(page) = ws.html.get(path) {
        if !ws.html_find.sync(page, &doc.find_input.text) {
            return false;
        }
        ws.html_find.reveal(sid, path, tx);
        return true;
    }
    if let Some(drawing) = ws.shown_diagram(path) {
        if !ws.diagram_find.sync(&drawing, &doc.find_input.text) {
            return false;
        }
        ws.diagram_find.reveal(sid, path, tx);
        return true;
    }
    if let Some(table) = ws.tables.get(path) {
        if !ws.table_find.sync(table, &doc.find_input.text) {
            return false;
        }
        ws.table_find.reveal(sid, path, tx);
        return true;
    }
    if ws.evicted_previews.contains_key(path) {
        return false;
    }
    let q = doc.find_input.text.clone();
    let mermaid_gen = rune_kit::mermaid::web_ready_generation();
    let v = ws.md.entry(path.to_owned()).or_default();
    if v.applied == q && (q.is_empty() || v.applied_mermaid_gen == mermaid_gen) {
        v.applied_mermaid_gen = mermaid_gen;
        return false;
    }
    let fold = rune_kit::search::Fold::for_language(opencode_i18n::locale().tag());
    let split = crate::frontmatter::split(doc.text());
    // The rendered body's offsets, which the highlights in [`rendered`] are given in.
    v.matches = rune_kit::markdown::find_with(&split.body, &q, Case::Folded(fold), super::DIALECT);
    v.applied = q;
    v.applied_mermaid_gen = mermaid_gen;
    v.active = 0;
    // A new query lands its first match at once, however far down it is
    // (`gui-plugins/src/file/find.tsx`: `search(query, 0)`, `scrollIntoView({ block: "center" })`).
    if !v.matches.is_empty() {
        virtualize::reveal_rendered_match(
            sid,
            path,
            (doc.keys_rev, doc.rev),
            doc.text(),
            &v.matches,
            0,
            tx,
        );
    }
    true
}

/// The find bar's next (or previous) match in `path`, in whichever view shows.
pub fn file_find_step(host: &mut dyn FilesHost, sid: &str, path: &str, forward: bool, tx: &mut Tx) {
    let Some(ws) = host.files_mut().sessions.get_mut(sid) else {
        return;
    };
    if !shows_rendered(ws, path) {
        if let Some(d) = ws.docs.get_mut(path) {
            d.sync_find_query();
            d.step_match(&format!("file-code-{sid}-{path}-scroll"), forward, tx);
        }
        return;
    }
    sync_rendered_find(host, sid, path, tx);
    let Some(ws) = host.files_mut().sessions.get_mut(sid) else {
        return;
    };
    if ws.shown_html(path).is_some() {
        ws.html_find.step(forward);
        ws.html_find.reveal(sid, path, tx);
        return;
    }
    if ws.shown_diagram(path).is_some() {
        ws.diagram_find.step(forward);
        ws.diagram_find.reveal(sid, path, tx);
        return;
    }
    if ws.shown_table(path).is_some() {
        ws.table_find.step(forward);
        ws.table_find.reveal(sid, path, tx);
        return;
    }
    let Some(v) = ws.md.get_mut(path) else { return };
    let n = v.matches.len();
    if n == 0 {
        return;
    }
    v.active = if forward {
        (v.active + 1) % n
    } else {
        (v.active + n - 1) % n
    };
    let active = v.active;
    let Some(doc) = ws.docs.get(path) else { return };
    let Some(v) = ws.md.get(path) else { return };
    virtualize::reveal_rendered_match(
        sid,
        path,
        (doc.keys_rev, doc.rev),
        doc.text(),
        &v.matches,
        active,
        tx,
    );
}

/// Scrolls `path` to its heading `anchor`: in the rendered view, or to its line in the source.
pub fn scroll_to_heading(
    host: &mut dyn FilesHost,
    sid: &str,
    path: &str,
    anchor: &str,
    tx: &mut Tx,
) {
    let want = slug(anchor);
    let is_rendered = host
        .files()
        .sessions
        .get(sid)
        .is_some_and(|ws| shows_rendered(ws, path));
    if is_rendered {
        let target = host.files().sessions.get(sid).and_then(|ws| {
            let doc = ws.docs.get(path)?;
            match cache::resolve_plan_for_nav(sid, path, doc.keys_rev, doc.rev, doc.text()) {
                PreparedDoc::Virtual(slot) => {
                    let h = slot.doc.headings.iter().find(|h| h.slug.as_ref() == want)?;
                    let row_key = slot.doc.row_key(h.row_idx as usize);
                    let h_key = heading_key(&h.slug);
                    Some((Some(slot.recall), format!("{row_key}/{h_key}")))
                }
                PreparedDoc::Eager(eager) => {
                    let h = eager.headings.iter().find(|h| h.slug.as_ref() == want)?;
                    let scoped = [flat_scope_key(sid, path).as_str(), "/", heading_key(&h.slug).as_str()].concat();
                    Some((None, scoped))
                }
            }
        });
        if let Some((recall, key)) = target {
            if let Some(r) = recall {
                r.note_explicit_seek();
            }
            // Below the 20 pt top fade, so the heading lands fully drawn.
            tx.scroll_key_to(key, 24.0);
        }
        return;
    }

    let source_line = host.files().sessions.get(sid).and_then(|ws| {
        let doc = ws.docs.get(path)?;
        let raw = doc.text();
        // Past the frontmatter, whose `#` comments aren't headings; resolved directly against
        // `&raw[rest..]` so synthesized YAML fences in `frontmatter::split` never shift byte offsets.
        let rest = raw.floor_char_boundary(crate::frontmatter::split(raw).rest.min(raw.len()));
        let rel = index::source_heading_offset(&raw[rest..], &want)?;
        let at = raw.floor_char_boundary(rest.saturating_add(rel).min(raw.len()));
        Some(raw[..at].matches('\n').count() as u32 + 1)
    });
    if let Some(line) = source_line
        && let Some(d) = host
            .files_mut()
            .sessions
            .get_mut(sid)
            .and_then(|ws| ws.docs.get_mut(path))
    {
        d.scroll_to_line(&format!("file-code-{sid}-{path}-scroll"), line, false, tx);
    }
}
