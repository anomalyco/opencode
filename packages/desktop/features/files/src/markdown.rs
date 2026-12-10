//! Markdown files read as prose in the file viewer: drawn with the replies' renderer and look,
//! virtualized by verified top-level document structure above [`MIN_VIRTUAL_BLOCKS`], with a
//! toolbar toggle to the source, ⌘F over the rendered text, and persisted wrap defaults.

mod blocks;
mod cache;
mod index;
mod virtualize;

use std::cell::Cell;
use std::collections::HashSet;
use std::mem::size_of;
use std::num::NonZeroU64;
use std::ops::Range;
use std::rc::Rc;

use opencode_code_view::CodeDocState;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::{markdown_mark, markdown_style};
use rune::{Direction, El, Icon, Tx, col, memo};
use rune_kit::Markdown;
use rune_kit::markdown::Case;
use serde_json::Value;

pub use cache::{has_trimmable_cache, rest_trim_cache};
pub use index::MIN_VIRTUAL_BLOCKS;

use super::links::slug;
use crate::{FilesHost, FilesPane, SessionFiles};
use cache::PreparedDoc;

/// The rendered column's width: a comfortable line for reading.
pub const READ_W: f32 = 720.0;

/// Bigger Markdown files open as source by default (`PreviewMode::Auto`), while explicit
/// `Preview` renders documents of any size with block virtualization above [`MIN_VIRTUAL_BLOCKS`].
pub use opencode_code_view::data::RENDER_LIMIT;

/// Storage namespace for persisted per-kind line wrap preferences.
pub const WRAP_STORAGE_NS: &str = "plugin.file";
/// Storage key for persisted per-kind line wrap preferences.
pub const WRAP_STORAGE_KEY: &str = "rune.wrap";

pub static READ_ICON: Icon = Icon {
    name: "files-read-rendered",
    view: 16.0,
    body: r#"<path d="M3 3.5H13M3 6.5H10M3 9.5H13M3 12.5H9" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" fill="none"/>"#,
};

/// How a previewable file is displayed (`packages/gui-plugins/src/file/artifact-view-machine.ts`
/// `ArtifactMode`, plus `Auto` for Rune's [`RENDER_LIMIT`] size cap before the user picks a mode).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PreviewMode {
    /// Default before any user toggle: preview for SVGs and files up to [`RENDER_LIMIT`], source above it.
    #[default]
    Auto,
    /// User explicitly chose the rendered preview.
    Preview,
    /// User explicitly chose the source view (or followed a line link into it).
    Source,
}

/// Events driving [`PreviewMode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewModeEvent {
    /// Switch to the opposite of the currently resolved display (`currently_preview`).
    Toggle { currently_preview: bool },
    /// Force source view (for example when following a link to specific line numbers).
    ShowSource,
}

impl PreviewMode {
    pub fn shows_preview(self, default_preview: bool) -> bool {
        match self {
            Self::Auto => default_preview,
            Self::Preview => true,
            Self::Source => false,
        }
    }

    pub fn is_forced_source(self) -> bool {
        matches!(self, Self::Source)
    }

    /// Transitions to the next mode; returns whether the resolved mode is now preview.
    pub fn step(&mut self, event: PreviewModeEvent) -> bool {
        *self = match event {
            PreviewModeEvent::Toggle {
                currently_preview: true,
            }
            | PreviewModeEvent::ShowSource => Self::Source,
            PreviewModeEvent::Toggle {
                currently_preview: false,
            } => Self::Preview,
        };
        matches!(*self, Self::Preview)
    }
}

/// How much of a long frontmatter shows (`artifact-view.tsx` `ArtifactProperties`' `expanded`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PropertiesShown {
    /// The first six entries of a frontmatter of more than eight, with "Show all" under them.
    #[default]
    First,
    /// Every entry, once the reader asked for them.
    All,
}

/// A Markdown file's view: rendered or source, and its matches in the rendered text.
#[derive(Default)]
pub struct MdView {
    /// Kit's pick, rendered (`Preview`) or source (`Source`); `Auto` is rendered up to [`RENDER_LIMIT`].
    pub mode: PreviewMode,
    applied: String,
    /// Matches in the rendered body (`frontmatter::split`'s `body`), not the file's text.
    pub matches: Vec<Vec<Range<usize>>>,
    pub active: usize,
    pub properties: PropertiesShown,
    /// Bound UI-thread virtual cache slot ID, evicted automatically on reload, eviction, or drop.
    virtual_slot: Cell<Option<NonZeroU64>>,
}

impl MdView {
    /// Clears stale rendered-find hits and cached virtual index on file reload while preserving
    /// `mode` and `properties`.
    pub(crate) fn clear_find(&mut self) {
        self.applied.clear();
        self.matches.clear();
        self.active = 0;
        if let Some(id) = self.virtual_slot.take() {
            cache::evict_slot_id(id);
        }
    }

    fn bind_slot(&self, id: NonZeroU64) {
        if let Some(prev) = self.virtual_slot.replace(Some(id))
            && prev != id
        {
            cache::evict_slot_id(prev);
        }
    }

    fn heap_bytes(&self) -> usize {
        let matches_inner = self.matches.iter().fold(0usize, |acc, m| {
            acc.saturating_add(m.capacity().saturating_mul(size_of::<Range<usize>>()))
        });
        self.applied
            .capacity()
            .saturating_add(
                self.matches
                    .capacity()
                    .saturating_mul(size_of::<Vec<Range<usize>>>()),
            )
            .saturating_add(matches_inner)
    }
}

impl Drop for MdView {
    fn drop(&mut self) {
        if let Some(id) = self.virtual_slot.take() {
            cache::evict_slot_id(id);
        }
    }
}

/// Approximate heap bytes retained by Markdown preview state (`SessionFiles::md`) across `pane`
/// plus the UI-thread virtualized Markdown block-index, height, and scroll-recall cache.
pub fn estimated_bytes(pane: &FilesPane) -> usize {
    let mut md_bytes = 0usize;
    for ws in pane.sessions.values() {
        if ws.md.capacity() > 0 {
            md_bytes = md_bytes.saturating_add(
                ws.md
                    .capacity()
                    .saturating_mul(size_of::<(String, MdView)>() + 1),
            );
        }
        for (k, v) in &ws.md {
            md_bytes = md_bytes
                .saturating_add(k.capacity())
                .saturating_add(v.heap_bytes());
        }
    }
    md_bytes.saturating_add(cache::tls_estimated_bytes())
}

fn ext(path: &str) -> Option<String> {
    let name = opencode_kit::path::basename(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => Some(ext.to_ascii_lowercase()),
        _ => None,
    }
}

pub fn is_markdown(path: &str) -> bool {
    ext(path).is_some_and(|e| matches!(e.as_str(), "md" | "markdown" | "mdx"))
}

/// Prose rather than code: Markdown, text, reStructuredText, AsciiDoc, and the extensionless
/// files a project keeps beside its code (`LICENSE`, `README`).
pub fn is_prose(path: &str) -> bool {
    const NAMES: &[&str] = &[
        "LICENSE",
        "LICENCE",
        "README",
        "COPYING",
        "NOTICE",
        "AUTHORS",
        "CHANGELOG",
        "CONTRIBUTORS",
        "PATENTS",
    ];
    let name = opencode_kit::path::basename(path);
    match ext(path) {
        Some(e) => matches!(
            e.as_str(),
            "md" | "markdown" | "mdx" | "txt" | "rst" | "adoc"
        ),
        None => {
            let upper = name.to_ascii_uppercase();
            NAMES.iter().any(|n| {
                upper
                    .strip_prefix(n)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '_']))
            })
        }
    }
}

/// Wrap per kind of file: every file wraps, as Desktop's file tab does (Pierre's `overflow:
/// "wrap"`, session-ui `pierre/index.ts:307`), until flipped (kept across launches).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WrapPrefs {
    pub prose: Option<bool>,
    pub code: Option<bool>,
}

impl WrapPrefs {
    pub fn wraps(&self, path: &str) -> bool {
        if is_prose(path) {
            self.prose.unwrap_or(true)
        } else {
            self.code.unwrap_or(true)
        }
    }

    /// A document for `path`, wrapped as its kind is.
    pub fn doc(&self, path: &str, text: &str) -> CodeDocState {
        let mut d = CodeDocState::new(path, text);
        d.set_wrap(self.wraps(path));
        d
    }

    /// Parses wrap choices from a stored JSON object.
    pub fn from_value(value: Option<Value>) -> Self {
        let v = value.unwrap_or_default();
        Self {
            prose: v["prose"].as_bool(),
            code: v["code"].as_bool(),
        }
    }

    /// The File plugin's wrap choices, under Rune's own key of its store (`plugin.file` `rune.wrap`).
    pub fn load(host: &dyn FilesHost) -> Self {
        Self::from_value(host.read_json(WRAP_STORAGE_NS, WRAP_STORAGE_KEY))
    }

    fn save(&self, host: &dyn FilesHost) {
        host.write_json(
            WRAP_STORAGE_NS,
            WRAP_STORAGE_KEY,
            &serde_json::json!({ "prose": self.prose, "code": self.code }),
        );
    }
}

/// Whether `path` shows rendered now: Markdown as a page, an SVG as its picture (Desktop's
/// preview, which an SVG opens in).
pub fn shows_rendered(ws: &SessionFiles, path: &str) -> bool {
    let Some(d) = ws.docs.get(path) else {
        return false;
    };
    let opencode_code_view::Content::Text { size } = *d.content() else {
        return false;
    };
    let svg = super::image::is_svg(path);
    if !(is_markdown(path)
        || svg
        || ws.html.contains_key(path)
        || ws.tables.contains_key(path)
        || ws.evicted_previews.contains_key(path)
        || ws.diagram.current(d).is_some())
    {
        return false;
    }
    let default_preview = svg || size <= RENDER_LIMIT;
    ws.md
        .get(path)
        .map_or(default_preview, |m| m.mode.shows_preview(default_preview))
}

pub fn scroll_key(sid: &str, path: &str) -> String {
    format!("file-md-{sid}-{path}-scroll")
}

pub(super) fn heading_key(slug: &str) -> String {
    format!("mdh-{slug}")
}

fn flat_scope_key(sid: &str, path: &str) -> String {
    format!("mdf-{:016x}", index::pane_tag(sid, path))
}

pub(super) struct MdSliceOpts<M> {
    pub highlights: Vec<M>,
    pub block_keys: Vec<(usize, String)>,
    pub inherited_dir: Option<Direction>,
    pub join_outer_selection: bool,
}

/// Shared `rune_kit::Markdown` builder used by both the flat path (`< MIN_VIRTUAL_BLOCKS`) and
/// each mounted virtual row (`>= MIN_VIRTUAL_BLOCKS`), ensuring 100% identical link, tooltip,
/// verified inline-code path, selection, and wrapping semantics.
pub(super) fn build_markdown_slice<H: FilesHost + 'static>(
    p: &Pal,
    sid: &str,
    path: &str,
    base: &Rc<String>,
    found: &Rc<HashSet<String>>,
    src: &str,
    opts: MdSliceOpts<(Vec<Range<usize>>, rune_kit::Highlight)>,
) -> El {
    let (sid_link, path_link) = (sid.to_owned(), path.to_owned());
    let mut md = Markdown::borrowed()
        // Outside the timeline, so not its selection colour (`quote-highlight.css`).
        .style(markdown_style(p, p.text, READ_W).selection(p.selection))
        .highlights(opts.highlights)
        .block_keys(opts.block_keys)
        .selectable(true)
        // Official Markdown sets `overflow-wrap: break-word` (`packages/session-ui/src/components/markdown.css:54`).
        .wrap_anywhere(true)
        .on_link_key((sid, path))
        .on_link_tx(move |s: &mut H, url: &str, tx: &mut Tx| {
            crate::links::open_link(s, &sid_link, Some(&path_link), url, tx);
        })
        .link_help_key((
            base.as_str(),
            crate::link_tip::version(),
            opencode_i18n::locale().id(),
        ))
        .link_help({
            let base = Rc::clone(base);
            move |url| crate::link_tip::tip(url, base.as_str())
        })
        .code_link(p.v2.text_code_path, {
            let found = Rc::clone(found);
            move |code| found.contains(code).then(|| code.to_owned())
        });
    if let Some(dir) = opts.inherited_dir {
        md = md.dir_tentative(dir);
    }
    let built = md.build_str(&kit(p), src);
    if opts.join_outer_selection {
        built.selection_group(false)
    } else {
        built
    }
}

/// The rendered file: the replies' Markdown in a reading column that scrolls, its links
/// resolving against the file's folder. `page` lays it out as Desktop's artifact view does: on
/// `layer-01`, a raised `document-surface` sheet 20 in (12 in a view 600 wide or narrower) with its 0.5 pt
/// `border-base` ring and 8 pt corners, the text 64 from its top and 12.5% in, between 24 and
/// 134 (32 and 24 in a narrow view), at most 768 wide. The sheet stays put and its text scrolls
/// inside it, so the text fades under the sheet's top edge while the edge itself stays sharp.
pub fn rendered<H: FilesHost + 'static>(
    p: &Pal,
    sid: &str,
    path: &str,
    doc: &CodeDocState,
    view: Option<&MdView>,
    paths: Option<&super::code_paths::CodePaths>,
    page: bool,
) -> El {
    let shown = view.map_or_else(PropertiesShown::default, |v| v.properties);
    let prepared = cache::prepare_doc(sid, path, doc.keys_rev, doc.rev, doc.text());

    let (body, virtual_slot) = match prepared {
        PreparedDoc::Virtual(slot) => {
            if let Some(v) = view {
                v.bind_slot(slot.slot_id);
            }
            let body = virtualize::build_body::<H>(p, sid, path, shown, paths, &slot);
            (body, Some(slot))
        }
        PreparedDoc::Eager(eager) => {
            if let Some(v) = view {
                v.bind_slot(eager.slot_id);
            }
            let find = view.filter(|_| doc.find_open());
            let active = find.map(|v| v.active);
            let find_ver = find.map(|v| (v.applied.clone(), v.matches.len(), v.active));
            let pal_ver = (p.theme, p.generation, p.dark, p.forced, p.readable);
            let body = memo(
                format!("md-body-{sid}-{path}"),
                (
                    doc.keys_rev,
                    doc.rev,
                    pal_ver,
                    opencode_ui::readability::stamp(),
                    opencode_i18n::locale().id(),
                    crate::link_tip::version(),
                    find_ver,
                    paths.map(|c| c.rev),
                    shown,
                ),
                || {
                    let split = crate::frontmatter::split(doc.text());
                    let base = Rc::new(opencode_kit::path::parent(path).to_owned());
                    let found: Rc<HashSet<String>> = Rc::new(
                        paths
                            .map(|c| c.found().map(str::to_owned).collect())
                            .unwrap_or_default(),
                    );
                    let src: &str = &split.body;
                    let marks: Vec<(Vec<Range<usize>>, rune_kit::Highlight)> = find
                        .map(|v| {
                            v.matches
                                .iter()
                                .enumerate()
                                .map(|(i, r)| (r.clone(), markdown_mark(p, i, Some(i) == active)))
                                .collect()
                        })
                        .unwrap_or_default();
                    let hkeys = eager
                        .headings
                        .iter()
                        .map(|h| (h.body_offset as usize, heading_key(&h.slug)))
                        .collect();
                    let text = build_markdown_slice::<H>(
                        p,
                        sid,
                        path,
                        &base,
                        &found,
                        src,
                        MdSliceOpts {
                            highlights: marks,
                            block_keys: hkeys,
                            inherited_dir: None,
                            join_outer_selection: false,
                        },
                    )
                    .key(flat_scope_key(sid, path));
                    match eager.properties.as_deref() {
                        Some(list) => col()
                            .w_full()
                            .child(crate::frontmatter::view::<H>(p, sid, path, list, shown))
                            .child(text),
                        None => text,
                    }
                },
            );
            (body, None)
        }
    };

    virtualize::wrap_scroller::<H>(p, sid, path, body, virtual_slot.as_ref(), page)
}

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
    if super::image::is_svg(path) {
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
                let img = super::image::FileImage::from_handle(cache.load(bytes), len, true, seq);
                if let Some(ws) = pane.sessions.get_mut(sid) {
                    ws.install_image(path.to_owned(), img);
                }
            }
        } else if ws.images.get(path).is_some_and(|i| {
            !i.has_error()
                && (i.is_pending() || i.decoded_bytes() > super::image::BG_IMAGE_PIXEL_BUDGET)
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
    let v = ws.md.entry(path.to_owned()).or_default();
    if v.applied == q {
        return false;
    }
    let fold = rune_kit::search::Fold::for_language(opencode_i18n::locale().tag());
    let split = crate::frontmatter::split(doc.text());
    // The rendered body's offsets, which the highlights in [`rendered`] are given in.
    v.matches = rune_kit::markdown::find(&split.body, &q, Case::Folded(fold));
    v.applied = q;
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
                    let scoped = format!("{}/{}", flat_scope_key(sid, path), heading_key(&h.slug));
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
