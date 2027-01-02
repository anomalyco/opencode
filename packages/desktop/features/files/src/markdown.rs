//! Markdown files read as prose in the file viewer: drawn with the replies' renderer and look,
//! virtualized by verified document structure and rendering cost, with a
//! toolbar toggle to the source, ⌘F over the rendered text, and persisted wrap defaults.

mod actions;
mod blocks;
mod cache;
#[cfg(target_arch = "wasm32")]
mod core_ops;
mod index;
mod pictures;
mod quote;
mod render;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub mod split_bridge;
mod tables;
mod virtualize;

use std::cell::Cell;
use std::collections::HashSet;
use std::mem::size_of;
use std::num::NonZeroU64;
use std::ops::Range;
use std::rc::Rc;

use opencode_code_view::CodeDocState;
use opencode_ui::palette::Pal;
use opencode_ui::style::markdown_style;
use opencode_ui::widgets::zoomable;
use rune::{Direction, El, Icon, Tx, el};
use rune_kit::{Markdown, MarkdownStyle};
use serde_json::Value;

#[cfg(not(target_arch = "wasm32"))]
pub use actions::{
    file_find_step, scroll_to_heading, set_file_wrap, sync_rendered_find, toggle_read_width, toggle_rendered,
};
#[cfg(target_arch = "wasm32")]
pub use split_bridge::{
    file_find_step, scroll_to_heading, set_file_wrap, sync_rendered_find, toggle_read_width, toggle_rendered,
};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use cache::{has_pending_fence_syntax, install_prebuilt_plan, step_pending_fence_syntax};
#[cfg(target_arch = "wasm32")]
pub(crate) use split_bridge::{has_pending_fence_syntax, install_prebuilt_plan, step_pending_fence_syntax};
#[cfg(not(target_arch = "wasm32"))]
pub use cache::{evict_doc, evict_session, has_trimmable_cache, rest_trim_cache};
#[cfg(target_arch = "wasm32")]
pub use split_bridge::{evict_doc, evict_session, has_trimmable_cache, rest_trim_cache};
pub use index::MIN_VIRTUAL_BLOCKS;
pub use pictures::{Pictures, ReadPicture};
pub(crate) use pictures::FilePictures;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use index::{PrebuiltPlan, precompute_plan};
#[cfg(target_arch = "wasm32")]
pub(crate) use split_bridge::{PrebuiltPlan, precompute_plan};

use crate::frontmatter::Property;
#[cfg(not(target_arch = "wasm32"))]
use crate::mermaid;
use crate::{FilesHost, FilesPane, SessionFiles};

/// Internal host bound for rendered-Markdown builders: full [`FilesHost`] on native targets,
/// erased to `'static` on `wasm32` so `workspace_markdown` never emits a `FilesHost` vtable.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) trait MarkdownHost: FilesHost + 'static {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: FilesHost + 'static> MarkdownHost for T {}

#[cfg(target_arch = "wasm32")]
pub(crate) trait MarkdownHost: 'static {}
#[cfg(target_arch = "wasm32")]
impl<T: 'static> MarkdownHost for T {}

#[inline]
pub(in crate::markdown) fn as_host<H: MarkdownHost>(host: &H) -> Option<&dyn FilesHost> {
    #[cfg(not(target_arch = "wasm32"))]
    { Some(host) }
    #[cfg(target_arch = "wasm32")]
    { core_ops::as_host(host) }
}

#[inline]
pub(in crate::markdown) fn as_host_mut<H: MarkdownHost>(host: &mut H) -> Option<&mut dyn FilesHost> {
    #[cfg(not(target_arch = "wasm32"))]
    { Some(host) }
    #[cfg(target_arch = "wasm32")]
    { core_ops::as_host_mut(host) }
}

#[inline]
fn open_link<H: MarkdownHost>(host: &mut H, sid: &str, path: &str, url: &str, tx: &mut Tx) {
    #[cfg(not(target_arch = "wasm32"))]
    { crate::links::open_link(host, sid, Some(path), url, tx); }
    #[cfg(target_arch = "wasm32")]
    { core_ops::open_link(host, sid, path, url, tx); }
}

#[inline]
pub(in crate::markdown) fn link_tip_version() -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    { crate::link_tip::version() }
    #[cfg(target_arch = "wasm32")]
    { core_ops::link_tip_version() }
}

#[inline]
fn link_tip(url: &str, base: &str) -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    { crate::link_tip::tip(url, base) }
    #[cfg(target_arch = "wasm32")]
    { core_ops::link_tip(url, base) }
}

#[inline]
pub(in crate::markdown) fn frontmatter_view<H: MarkdownHost>(
    p: &Pal,
    sid: &str,
    path: &str,
    list: &[Property],
    shown: PropertiesShown,
) -> El {
    #[cfg(not(target_arch = "wasm32"))]
    { crate::frontmatter::view::<H>(p, sid, path, list, shown) }
    #[cfg(target_arch = "wasm32")]
    { core_ops::frontmatter_view(p, sid, path, list, shown) }
}

#[inline]
fn mermaid_preview<H: MarkdownHost>(
    p: &Pal,
    card: El,
    id: u64,
    shown: Option<u64>,
    source: Rc<str>,
    style: Rc<MarkdownStyle>,
) -> El {
    #[cfg(not(target_arch = "wasm32"))]
    { mermaid::preview::<H>(p, card, id, shown, source, style) }
    #[cfg(target_arch = "wasm32")]
    { core_ops::mermaid_preview(p, card, id, shown, source, style) }
}

#[inline]
pub(in crate::markdown) fn file_pictures(host: &dyn FilesHost, sid: &str) -> Option<FilePictures> {
    #[cfg(not(target_arch = "wasm32"))]
    { FilePictures::new(host, sid) }
    #[cfg(target_arch = "wasm32")]
    { core_ops::file_pictures(host, sid) }
}

/// Parse dialect for rendered Markdown files: enables clickable HTTP(S) URLs inside inline code
/// spans while keeping parse caches unified across rendering, block indexing, and ⌘F search.
pub(crate) const DIALECT: rune_kit::markdown::Dialect =
    rune_kit::markdown::Dialect::new().autolink_code(true);

/// The rendered column's width, for Markdown and HTML alike: a comfortable line for reading
/// (`artifact-view.css`'s 768 px sheet cap).
pub const READ_W: f32 = 768.0;

/// Storage key (under [`WRAP_STORAGE_NS`]) for the persisted [`ReadWidth`].
pub const READ_WIDTH_STORAGE_KEY: &str = "rune.readWidth";

/// How wide rendered Markdown and HTML run, for every file: the reading column, or the whole view
/// (the toolbar's Full width).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ReadWidth {
    #[default]
    Column,
    Full,
}

impl ReadWidth {
    pub fn toggled(self) -> Self {
        match self {
            Self::Column => Self::Full,
            Self::Full => Self::Column,
        }
    }

    /// The reader's last choice, under Rune's own key of the File plugin's store.
    pub fn load(host: &dyn FilesHost) -> Self {
        match host.read_json(WRAP_STORAGE_NS, READ_WIDTH_STORAGE_KEY) {
            Some(Value::String(s)) if s == "full" => Self::Full,
            _ => Self::Column,
        }
    }

    fn save(self, host: &dyn FilesHost) {
        let v = match self {
            Self::Column => "column",
            Self::Full => "full",
        };
        host.write_json(WRAP_STORAGE_NS, READ_WIDTH_STORAGE_KEY, &Value::String(v.to_owned()));
    }

    /// The text's widest line, or `None` to fill the view.
    pub fn max(self) -> Option<f32> {
        match self {
            Self::Column => Some(READ_W),
            Self::Full => None,
        }
    }

    /// Caps `body` at [`Self::max`].
    pub(crate) fn cap(self, body: El) -> El {
        match self.max() {
            Some(w) => body.max_w(w),
            None => body,
        }
    }
}

/// Where a rendered Markdown file sits (the artifact `page` sheet or the panel) and how wide it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReadFrame {
    pub page: bool,
    pub width: ReadWidth,
}

/// Bigger Markdown files open as source by default (`PreviewMode::Auto`), while explicit
/// `Preview` renders documents of any size with cost-based block virtualization.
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

/// The toolbar's Full width: text pushed out to both edges.
pub static FULL_WIDTH_ICON: Icon = Icon {
    name: "files-full-width",
    view: 16.0,
    body: r#"<path d="M1.5 3V13M14.5 3V13M4.5 8H11.5M6.5 6L4.5 8L6.5 10M9.5 6L11.5 8L9.5 10" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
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
    applied_mermaid_gen: u64,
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
        self.applied_mermaid_gen = 0;
        self.matches.clear();
        self.active = 0;
        if let Some(id) = self.virtual_slot.take() {
            evict_slot_id(id);
        }
    }

    fn bind_slot(&self, id: NonZeroU64) {
        if let Some(prev) = self.virtual_slot.replace(Some(id))
            && prev != id
        {
            evict_slot_id(prev);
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
            evict_slot_id(id);
        }
    }
}

fn evict_slot_id(id: NonZeroU64) {
    #[cfg(not(target_arch = "wasm32"))]
    cache::evict_slot_id(id);
    #[cfg(target_arch = "wasm32")]
    split_bridge::evict_slot_id(id);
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
    #[cfg(not(target_arch = "wasm32"))]
    let tls = cache::tls_estimated_bytes();
    #[cfg(target_arch = "wasm32")]
    let tls = split_bridge::tls_estimated_bytes();
    md_bytes.saturating_add(tls)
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
    let live_html = super::html::is_live_preview_path(path);
    if !(is_markdown(path)
        || svg
        || live_html
        || ws.html.contains_key(path)
        || ws.tables.contains_key(path)
        || ws.evicted_previews.contains_key(path)
        || ws.diagram.current(d).is_some())
    {
        return false;
    }
    let default_preview = svg || live_html || size <= RENDER_LIMIT;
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
    /// Where its images get their pictures; without it, each shows its alt text.
    pub pictures: Option<FilePictures>,
    /// Distinguishes identical images and diagrams across rows in the same document.
    pub row: usize,
    pub diagram_shown: Option<u64>,
    /// Full width: the text runs the whole column, past Readability's prose cap too.
    pub full_width: bool,
}

thread_local! {
    /// UI-thread `Tracked` cell touched when `session_view::poll_math` reports a finished
    /// background LaTeX render, so Files Markdown previews containing math invalidate cleanly.
    static MATH_GEN: rune::Tracked<()> = rune::Tracked::new(());
}

/// Records that at least one background LaTeX render finished on this thread.
pub fn note_math_changed() {
    MATH_GEN.with(rune::Tracked::touch);
}

/// Subscribes the active memo/region to `MATH_GEN` and returns its current generation.
#[inline]
pub(super) fn math_gen_tracked() -> u64 {
    MATH_GEN.with(|m| {
        rune::Tracked::token(m).record();
        rune::Tracked::version(m)
    })
}

/// Subscribes the active memo/region to `MATH_GEN` and returns `key`'s per-slice math version.
#[inline]
pub(super) fn math_key_version_tracked(key: &str) -> u64 {
    MATH_GEN.with(|m| rune::Tracked::token(m).record());
    rune_kit::math::version(key)
}

/// Math invalidation stamp for `(sid, path)`'s rendered Markdown preview (`0` for non-Markdown
/// files, source mode, or previews without math). Subscribes the active memo/region to
/// `MATH_GEN` only when the rendered preview may contain math.
pub fn doc_math_version(ws: &SessionFiles, sid: &str, path: &str, doc: &CodeDocState) -> u64 {
    if !is_markdown(path) || !shows_rendered(ws, path) {
        return 0;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let has_math = cache::peek_math(sid, path, doc.keys_rev, doc.rev, doc.text().len())
        .unwrap_or_else(|| rune_kit::math::may_have_math(doc.text()));
    #[cfg(target_arch = "wasm32")]
    let has_math = split_bridge::doc_has_math(sid, path, doc.keys_rev, doc.rev, doc.text());
    if has_math { math_gen_tracked() } else { 0 }
}

// Rune accepts case-insensitive Mermaid tags. Subscribe only slices that can contain fences.
fn shown_diagram(host: &dyn FilesHost, src: &str) -> Option<u64> {
    if src.contains("```") || src.contains("~~~") {
        return host.open_diagram_id();
    }
    None
}

/// Shared `Markdown` configuration used by both [`build_markdown_slice`] and
/// [`tables::build_table_plan`] so selection, links, tooltips, and wrapping stay identical with a
/// single `.selectable(true)` site.
#[allow(clippy::too_many_arguments)]
pub(super) fn configure_markdown_slice<H: MarkdownHost>(
    md: Markdown,
    p: &Pal,
    read_w: f32,
    sid: &str,
    path: &str,
    base: &Rc<str>,
    found: &Rc<HashSet<String>>,
    highlights: Vec<(Vec<Range<usize>>, rune_kit::Highlight)>,
    block_keys: Vec<(usize, String)>,
    inherited_dir: Option<Direction>,
    full_width: bool,
) -> Markdown {
    let (sid_link, path_link) = (sid.to_owned(), path.to_owned());
    let style = markdown_style(p, p.text, read_w).selection(p.selection);
    // A non-positive width clears the prose cap.
    let style = if full_width { style.prose_width(0.0) } else { style };
    let mut md = md
        .dialect(DIALECT)
        // Broken or still-loading Markdown images stay plain alt text without a zoom-in cursor.
        .missing_image(rune_kit::markdown::MissingImage::AltText)
        // Outside the timeline, so not its selection colour (`quote-highlight.css`).
        .style(style)
        .highlights(highlights)
        .block_keys(block_keys)
        .selectable(true)
        // Official Markdown sets `overflow-wrap: break-word` (`packages/session-ui/src/components/markdown.css:54`).
        .wrap_anywhere(true)
        .on_link_key((sid, path))
        .on_link_tx(move |s: &mut H, url: &str, tx: &mut Tx| {
            open_link(s, &sid_link, &path_link, url, tx);
        })
        .on_link_secondary(|s: &mut H, url: &str, press, tx: &mut Tx| {
            if let Some(h) = as_host_mut(s) {
                let _ = h.web_link_menu(url, press, tx);
            }
        })
        .link_help_key((
            &**base,
            link_tip_version(),
            opencode_i18n::locale().id(),
        ))
        .link_help({
            let base = Rc::clone(base);
            move |url| link_tip(url, &base)
        })
        .code_link(p.v2.text_code_path, {
            let found = Rc::clone(found);
            move |code| found.contains(code).then(|| code.to_owned())
        });
    if let Some(dir) = inherited_dir {
        md = md.dir_tentative(dir);
    }
    md
}

/// Both eager documents and virtual rows use the same links, tooltips, selection and wrapping.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_markdown_slice<H: MarkdownHost>(
    p: &Pal,
    read_w: f32,
    sid: &str,
    path: &str,
    base: &Rc<str>,
    found: &Rc<HashSet<String>>,
    src: &str,
    opts: MdSliceOpts<(Vec<Range<usize>>, rune_kit::Highlight)>,
) -> El {
    let md = configure_markdown_slice::<H>(
        Markdown::borrowed(), p, read_w, sid, path, base, found,
        opts.highlights, opts.block_keys, opts.inherited_dir, opts.full_width,
    )
    // Keep `scroll_wide` on rendered slices only; split tall tables in `tables.rs` stay on
    // `scroll_wide == false` across the single vertical `virtual_rows` stack.
    .scroll_wide(true);
    let (pal, row, diagram_shown, pane) = (*p, opts.row, opts.diagram_shown, index::pane_tag(sid, path));
    let md = match opts.pictures {
        Some(pictures) => {
            let (md, state) = render::prepare_image_binding(md, pictures, base, sid, path, row);
            md.image_frame(move |img, f| match render::prepare_image_frame(&state, img, f.src, f.alt, f.image) {
                render::ImageFrameOut::Done(out) => out,
                render::ImageFrameOut::Zoom { card, id, name, dir, resolved_src, fallback } => {
                    el().w_full().child(zoomable(&pal, card, move |s: &mut H, tx| {
                        if let Some(h) = as_host_mut(s) {
                            h.open_markdown_image(&id, &name, dir.as_deref(), &resolved_src, fallback.clone(), tx);
                        }
                    }))
                }
            })
        }
        None => md,
    };
    let diagram_style = render::diagram_style(p, read_w);
    let md = md.diagram_frame(move |card, d| match render::prepare_diagram_frame(card, d.open, pane, row, d.index, d.source) {
        render::DiagramFrameOut::Done(out) => out,
        render::DiagramFrameOut::Preview { card, id } => {
            mermaid_preview::<H>(&pal, card, id, diagram_shown, Rc::from(d.source), Rc::clone(&diagram_style))
        }
    });
    render::finish_markdown_slice(md, p, pane, row, diagram_shown, src, opts.join_outer_selection)
}

/// The rendered file: the replies' Markdown in a reading column that scrolls, its links
/// resolving against the file's folder. `page` lays it out as Desktop's artifact view does: on
/// `layer-01`, a raised `document-surface` sheet 20 in (12 in a view 600 wide or narrower) with its 0.5 pt
/// `border-base` ring and 8 pt corners, the text 64 from its top and 12.5% in, between 24 and
/// 134 (32 and 24 in a narrow view), at most [`READ_W`] wide. With the view's [`ReadWidth::Full`]
/// the text runs the whole view (24 in on a page). The sheet stays put and its text scrolls
/// inside it, so the text fades under the sheet's top edge while the edge itself stays sharp.
/// Its images show pictures from `s`'s Markdown picture store, as a reply's do.
#[allow(clippy::too_many_arguments)]
pub fn rendered<H: FilesHost + 'static>(
    s: &H,
    p: &Pal,
    sid: &str,
    path: &str,
    doc: &CodeDocState,
    view: Option<&MdView>,
    paths: Option<&super::code_paths::CodePaths>,
    page: bool,
) -> El {
    #[cfg(not(target_arch = "wasm32"))]
    {
        rendered_impl::<H>(s, p, render::RenderedArgs { sid, path, doc, view, paths, page })
    }
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::rendered(
            s,
            p,
            split_bridge::RenderedCall { sid, path, doc, view, paths, page },
        )
    }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn rendered_impl<H: MarkdownHost>(
    s: &dyn FilesHost,
    p: &Pal,
    args: render::RenderedArgs<'_>,
) -> El {
    let (sid, path, paths) = (args.sid, args.path, args.paths);
    render::rendered_inner(
        s,
        p,
        args,
        &render::RenderedHooks {
            build_virtual: &|shown, slot, frame| virtualize::build_body::<H>(p, sid, path, shown, paths, slot, frame),
            build_slice: &|read_w, base, found, src, opts| {
                build_markdown_slice::<H>(p, read_w, sid, path, base, found, src, opts)
            },
            frontmatter: &|list, shown| frontmatter_view::<H>(p, sid, path, list, shown),
            wrap_scroller: &|body, slot, frame| virtualize::wrap_scroller::<H>(p, sid, path, body, slot, frame),
        },
    )
}
