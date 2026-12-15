//! Markdown files read as prose in the file viewer: drawn with the replies' renderer and look,
//! virtualized by verified document structure and rendering cost, with a
//! toolbar toggle to the source, ⌘F over the rendered text, and persisted wrap defaults.

mod actions;
mod blocks;
mod cache;
mod index;
mod pictures;
mod tables;
mod virtualize;

use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::num::NonZeroU64;
use std::ops::Range;
use std::rc::Rc;

use opencode_code_view::CodeDocState;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::{markdown_mark, markdown_style};
use rune::{Direction, El, Icon, Tx, col, el, memo};
use rune_kit::Markdown;
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;

pub use actions::{file_find_step, scroll_to_heading, set_file_wrap, sync_rendered_find, toggle_rendered};
pub(crate) use cache::{has_pending_fence_syntax, install_prebuilt_plan, step_pending_fence_syntax};
pub use cache::{evict_doc, evict_session, has_trimmable_cache, rest_trim_cache};
pub use index::MIN_VIRTUAL_BLOCKS;
pub use pictures::{Pictures, ReadPicture};
pub(crate) use pictures::FilePictures;
pub(crate) use index::{PrebuiltPlan, precompute_plan};

use crate::{FilesHost, FilesPane, SessionFiles};
use cache::PreparedDoc;

/// Parse dialect for rendered Markdown files: enables clickable HTTP(S) URLs inside inline code
/// spans while keeping parse caches unified across rendering, block indexing, and ⌘F search.
pub(crate) const DIALECT: rune_kit::markdown::Dialect =
    rune_kit::markdown::Dialect::new().autolink_code(true);

/// The rendered column's width: a comfortable line for reading.
pub const READ_W: f32 = 720.0;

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
    /// Where its images get their pictures; without it, each shows its alt text.
    pub pictures: Option<FilePictures>,
    /// Distinguishes identical images across virtualized rows in the same document.
    pub image_scope: usize,
    /// Source of the Mermaid diagram currently open in the diagram lightbox, if any.
    pub diagram_shown: Option<Rc<str>>,
}

/// Shared `Markdown` configuration used by both [`build_markdown_slice`] and
/// [`tables::build_table_plan`] so selection, links, tooltips, and wrapping stay identical with a
/// single `.selectable(true)` site.
#[allow(clippy::too_many_arguments)]
pub(super) fn configure_markdown_slice<H: FilesHost + 'static>(
    md: Markdown,
    p: &Pal,
    read_w: f32,
    sid: &str,
    path: &str,
    base: &Rc<str>,
    found: &Rc<FxHashSet<String>>,
    highlights: Vec<(Vec<Range<usize>>, rune_kit::Highlight)>,
    block_keys: Vec<(usize, String)>,
    inherited_dir: Option<Direction>,
) -> Markdown {
    let (sid_link, path_link) = (sid.to_owned(), path.to_owned());
    let mut md = md
        .dialect(DIALECT)
        // Broken or still-loading Markdown images stay plain alt text without a zoom-in cursor.
        .missing_image(rune_kit::markdown::MissingImage::AltText)
        // Outside the timeline, so not its selection colour (`quote-highlight.css`); Files
        // Markdown renders with `scroll_wide == false`, so disable unused horizontal table fade.
        .style(markdown_style(p, p.text, read_w).selection(p.selection).table_fade(0.0))
        .highlights(highlights)
        .block_keys(block_keys)
        .selectable(true)
        // Official Markdown sets `overflow-wrap: break-word` (`packages/session-ui/src/components/markdown.css:54`).
        .wrap_anywhere(true)
        .on_link_key((sid, path))
        .on_link_tx(move |s: &mut H, url: &str, tx: &mut Tx| {
            crate::links::open_link(s, &sid_link, Some(&path_link), url, tx);
        })
        .link_help_key((
            &**base,
            crate::link_tip::version(),
            opencode_i18n::locale().id(),
        ))
        .link_help({
            let base = Rc::clone(base);
            move |url| crate::link_tip::tip(url, &base)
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
pub(super) fn build_markdown_slice<H: FilesHost + 'static>(
    p: &Pal,
    read_w: f32,
    sid: &str,
    path: &str,
    base: &Rc<str>,
    found: &Rc<FxHashSet<String>>,
    src: &str,
    opts: MdSliceOpts<(Vec<Range<usize>>, rune_kit::Highlight)>,
) -> El {
    let md = configure_markdown_slice::<H>(
        Markdown::borrowed(),
        p,
        read_w,
        sid,
        path,
        base,
        found,
        opts.highlights,
        opts.block_keys,
        opts.inherited_dir,
    );
    let md = match opts.pictures {
        Some(pictures) => {
            let pal = *p;
            let pictures_read = pictures.clone();
            let base_read = Rc::clone(base);
            let base_frame = Rc::clone(base);
            let sid_frame = sid.to_owned();
            let path_frame = path.to_owned();
            let scope = opts.image_scope;
            let seen = RefCell::new(FxHashMap::<(String, String), usize>::default());
            md.images(move |src| pictures_read.read(&base_read, src))
                .image_frame(move |img, f| {
                    let nth = {
                        let mut seen = seen.borrow_mut();
                        let n = seen.entry((f.src.to_owned(), f.alt.to_owned())).or_insert(0);
                        *n += 1;
                        *n - 1
                    };
                    let id = format!("file-md-image:{sid_frame}:{path_frame}:{scope}:{}:{}:{nth}", f.src, f.alt);
                    if pictures.is_viewing(&id) {
                        return el().w_full().child(img.key("image-viewer-held").opacity(0.0));
                    }
                    let Some((dir, resolved_src)) = pictures.resolve(&base_frame, f.src) else {
                        return img;
                    };
                    let name = if f.alt.is_empty() {
                        opencode_i18n::t!("ui.imagePreview.alt").to_owned()
                    } else {
                        f.alt.to_owned()
                    };
                    let fallback = f.image.clone();
                    let (id_tap, name_tap, dir_tap, src_tap, img_tap) = (
                        id.clone(),
                        name.clone(),
                        dir.clone(),
                        resolved_src.clone(),
                        fallback.clone(),
                    );
                    el().w_full().child(
                        img.key("img")
                            .matched(id.clone())
                            .token_motion(pictures.flight())
                            .role("button")
                            .label(name.clone())
                            .focusable(true)
                            .focus_default(&pal)
                            .cursor(rune::Cursor::ZoomIn)
                            .on_gesture_arena(
                                |arena| {
                                    arena.add(rune::TapRecognizer::new());
                                },
                                move |s: &mut H, out, tx| {
                                    if matches!(out.output, rune::RecognizerOutput::Tap { .. }) {
                                        s.open_markdown_image(
                                            &id_tap,
                                            &name_tap,
                                            dir_tap.as_deref(),
                                            &src_tap,
                                            img_tap.clone(),
                                            tx,
                                        );
                                    }
                                },
                            )
                            .on_press(move |s: &mut H, tx: &mut Tx| {
                                if tx.press_point().is_none() {
                                    s.open_markdown_image(&id, &name, dir.as_deref(), &resolved_src, fallback.clone(), tx);
                                }
                            }),
                    )
                })
        }
        None => md,
    };
    let pal = *p;
    let diagram_style = Rc::new(markdown_style(p, p.text, read_w));
    let diagram_shown = opts.diagram_shown;
    let diagram_key = (
        pal.theme,
        pal.generation,
        pal.dark,
        pal.forced,
        pal.readable,
        opencode_ui::readability::stamp(),
        opencode_i18n::locale().id(),
        diagram_shown.clone(),
    );
    let md = md
        .diagram_frame(move |card, d| {
            let card = el()
                .key("diagram-scroll")
                .w_full()
                .scroll_x()
                .scroll_edge_fade(16.0)
                .child(card);
            let wrap = el().w_full().child(card);
            if d.open {
                return wrap;
            }
            let hidden = diagram_shown.as_deref() == Some(d.source);
            let bounds = Rc::new(Cell::new([0.0f32; 4]));
            let bounds_layout = Rc::clone(&bounds);
            let bounds_tap = Rc::clone(&bounds);
            let source = Rc::<str>::from(d.source);
            let source_tap = Rc::clone(&source);
            let style = Rc::clone(&diagram_style);
            let style_tap = Rc::clone(&style);
            wrap.opacity(if hidden { 0.0 } else { 1.0 })
                .radius(6.0)
                .role("button")
                .label_static(opencode_i18n::t!("rune.diagram.openFullSize"))
                .focusable(true)
                .focus_default(&pal)
                .cursor(rune::Cursor::ZoomIn)
                .on_layout_any(move |rect, tx| {
                    bounds_layout.set(rect);
                    tx.live_only();
                })
                .on_gesture_arena(
                    |arena| {
                        arena.add(rune::TapRecognizer::new());
                    },
                    move |s: &mut H, out, tx| {
                        if matches!(out.output, rune::RecognizerOutput::Tap { .. }) {
                            s.open_diagram(Rc::clone(&source_tap), bounds_tap.get(), Rc::clone(&style_tap), tx);
                        }
                    },
                )
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    if tx.press_point().is_none() {
                        s.open_diagram(Rc::clone(&source), bounds.get(), Rc::clone(&style), tx);
                    }
                })
        })
        .diagram_frame_key(diagram_key);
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
    let shown = view.map_or_else(PropertiesShown::default, |v| v.properties);
    let prepared = cache::prepare_doc(sid, path, doc.keys_rev, doc.rev, doc.text());

    let (body, virtual_slot) = match prepared {
        PreparedDoc::Virtual(slot) => {
            if let Some(v) = view {
                v.bind_slot(slot.slot_id);
            }
            let body = virtualize::build_body::<H>(p, sid, path, shown, paths, &slot, page);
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
            let pictures = if eager.images { FilePictures::new(s, sid) } else { None };
            let pictures_ver = pictures
                .as_ref()
                .map(|p| (p.version(), p.viewing_for(sid, path).map(str::to_owned)));
            let diagram_shown = doc
                .text()
                .contains("mermaid")
                .then(|| s.open_diagram_source())
                .flatten();
            let body = memo(
                format!("md-body-{sid}-{path}"),
                (
                    doc.keys_rev,
                    doc.rev,
                    pal_ver,
                    opencode_ui::readability::stamp(),
                    opencode_i18n::locale().id(),
                    crate::link_tip::version(),
                    (rune_kit::syntax::web_ready_generation(), rune_kit::mermaid::web_ready_generation()),
                    find_ver,
                    paths.map(|c| c.rev),
                    shown,
                    pictures_ver,
                    diagram_shown.clone(),
                ),
                || {
                    let split = crate::frontmatter::split(doc.text());
                    let base: Rc<str> = Rc::from(opencode_kit::path::parent(path));
                    let found: Rc<FxHashSet<String>> = Rc::new(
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
                        if page { 768.0 } else { READ_W },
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
                            pictures,
                            image_scope: 0,
                            diagram_shown,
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
