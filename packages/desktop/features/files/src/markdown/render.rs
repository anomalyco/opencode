//! Non-generic slice preparation and rendered-document orchestration outlined from [`super`].

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use opencode_code_view::CodeDocState;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::{markdown_mark, markdown_style};
use opencode_ui::widgets::diagram_frame;
use rune::{El, Image, col, el, memo};
use rune_kit::{Markdown, MarkdownStyle};
use rustc_hash::{FxHashMap, FxHashSet};

use super::cache::{self, PreparedDoc, VirtualSlot};
use super::{
    FilePictures, MdSliceOpts, MdView, PropertiesShown, READ_W, ReadFrame, ReadWidth,
    flat_scope_key, heading_key, math_key_version_tracked, scroll_key, shown_diagram,
};
use crate::code_paths::CodePaths;
use crate::frontmatter::Property;
use crate::{FilesHost, mermaid};

pub(super) type MdHighlight = (Vec<Range<usize>>, rune_kit::Highlight);
type BuildSlice<'a> =
    &'a dyn Fn(f32, &Rc<str>, &Rc<FxHashSet<String>>, &str, MdSliceOpts<MdHighlight>) -> El;

pub(super) struct ImageFrameState {
    pictures: FilePictures,
    base: Rc<str>,
    sid: String,
    path: String,
    scope: usize,
    seen: RefCell<FxHashMap<(String, String), usize>>,
}

pub(super) enum ImageFrameOut {
    Done(El),
    Zoom {
        card: El,
        id: String,
        name: String,
        dir: Option<String>,
        resolved_src: String,
        fallback: Image,
    },
}

pub(super) enum DiagramFrameOut {
    Done(El),
    Preview { card: El, id: u64 },
}

#[inline(never)]
pub(super) fn prepare_image_binding(
    md: Markdown,
    pictures: FilePictures,
    base: &Rc<str>,
    sid: &str,
    path: &str,
    scope: usize,
) -> (Markdown, ImageFrameState) {
    let pictures_read = pictures.clone();
    let base_read = Rc::clone(base);
    let md = md.images(move |src| pictures_read.read(&base_read, src));
    let state = ImageFrameState {
        pictures,
        base: Rc::clone(base),
        sid: sid.to_owned(),
        path: path.to_owned(),
        scope,
        seen: RefCell::new(FxHashMap::default()),
    };
    (md, state)
}

#[inline(never)]
pub(super) fn prepare_image_frame(
    state: &ImageFrameState,
    img: El,
    src: &str,
    alt: &str,
    image: &Image,
) -> ImageFrameOut {
    let nth = {
        let mut seen = state.seen.borrow_mut();
        let n = seen.entry((src.to_owned(), alt.to_owned())).or_insert(0);
        *n += 1;
        *n - 1
    };
    let id = format!(
        "file-md-image:{}:{}:{}:{}:{}:{nth}",
        state.sid, state.path, state.scope, src, alt
    );
    if state.pictures.is_viewing(&id) {
        return ImageFrameOut::Done(el().w_full().child(img.key("image-viewer-held").opacity(0.0)));
    }
    let Some((dir, resolved_src)) = state.pictures.resolve(&state.base, src) else {
        return ImageFrameOut::Done(img);
    };
    let name = if alt.is_empty() {
        opencode_i18n::t!("ui.imagePreview.alt").to_owned()
    } else {
        alt.to_owned()
    };
    let card = img.key("img").matched(id.clone()).token_motion(state.pictures.flight()).label(name.clone());
    ImageFrameOut::Zoom { card, id, name, dir, resolved_src, fallback: image.clone() }
}

#[inline(never)]
pub(super) fn diagram_style(p: &Pal, read_w: f32) -> Rc<MarkdownStyle> {
    Rc::new(markdown_style(p, p.text, read_w))
}

#[inline(never)]
pub(super) fn prepare_diagram_frame(
    card: El,
    open: bool,
    pane: u64,
    row: usize,
    index: usize,
    source: &str,
) -> DiagramFrameOut {
    let wrap = diagram_frame(card);
    if open {
        return DiagramFrameOut::Done(wrap);
    }
    let id = mermaid::Scope::Fence { pane, row, index }.id(source);
    DiagramFrameOut::Preview {
        card: wrap.label_static(opencode_i18n::t!("rune.diagram.openFullSize")),
        id,
    }
}

#[inline(never)]
pub(super) fn finish_markdown_slice(
    md: Markdown,
    p: &Pal,
    pane: u64,
    row: usize,
    diagram_shown: Option<u64>,
    src: &str,
    join_outer_selection: bool,
) -> El {
    let diagram_key = (
        p.theme,
        p.generation,
        p.dark,
        p.forced,
        p.readable,
        opencode_ui::readability::stamp(),
        opencode_i18n::locale().id(),
        pane,
        row,
        diagram_shown,
    );
    let built = md.diagram_frame_key(diagram_key).build_str(&kit(p), src);
    if join_outer_selection {
        built.selection_group(false)
    } else {
        built
    }
}

pub(super) struct RenderedArgs<'a> {
    pub sid: &'a str,
    pub path: &'a str,
    pub doc: &'a CodeDocState,
    pub view: Option<&'a MdView>,
    pub paths: Option<&'a CodePaths>,
    pub page: bool,
}

pub(super) struct RenderedHooks<'a> {
    pub build_virtual: &'a dyn Fn(PropertiesShown, &VirtualSlot, ReadFrame) -> El,
    pub build_slice: BuildSlice<'a>,
    pub frontmatter: &'a dyn Fn(&[Property], PropertiesShown) -> El,
    pub wrap_scroller: &'a dyn Fn(El, Option<&VirtualSlot>, ReadFrame) -> El,
}

#[inline(never)]
pub(super) fn rendered_inner(
    s: &dyn FilesHost,
    p: &Pal,
    args: RenderedArgs<'_>,
    hooks: &RenderedHooks<'_>,
) -> El {
    let (sid, path, doc, view, paths) = (args.sid, args.path, args.doc, args.view, args.paths);
    let shown = view.map_or_else(PropertiesShown::default, |v| v.properties);
    let frame = ReadFrame { page: args.page, width: s.files().read_width };
    let prepared = cache::prepare_doc(sid, path, doc.keys_rev, doc.rev, doc.text());

    let (body, virtual_slot) = match prepared {
        PreparedDoc::Virtual(slot) => {
            if let Some(v) = view {
                v.bind_slot(slot.slot_id);
            }
            if slot.doc.math && let Some(m) = s.math_client() {
                m.hold();
            }
            let body = (hooks.build_virtual)(shown, &slot, frame);
            (body, Some(slot))
        }
        PreparedDoc::Eager(eager) => {
            if let Some(v) = view {
                v.bind_slot(eager.slot_id);
            }
            if eager.math && let Some(m) = s.math_client() {
                m.hold();
            }
            let memo_key = &eager.memo_key;
            let math_ver = eager.math.then(|| math_key_version_tracked(memo_key));
            let find = view.filter(|_| doc.find_open());
            let active = find.map(|v| v.active);
            let find_ver = find.map(|v| (v.applied.clone(), v.matches.len(), v.active));
            let pal_ver = (p.theme, p.generation, p.dark, p.forced, p.readable);
            let pictures = if eager.images { FilePictures::new(s, sid) } else { None };
            let pictures_ver = pictures
                .as_ref()
                .map(|p| (p.version(), p.viewing_for(sid, path).map(str::to_owned)));
            let diagram_shown = shown_diagram(s, doc.text());
            let a11y_active = opencode_ui::style::a11y_active();
            let read_w = match frame.width {
                ReadWidth::Column => READ_W,
                // No settled-width tracking here as virtualized files have: the scroller's last
                // laid-out width is close enough to size tables and diagrams.
                ReadWidth::Full => cache::compute_read_width(
                    rune::memo::layout_with(&scroll_key(sid, path), |r| r[2]).unwrap_or(0.0),
                    frame,
                ),
            };
            let body = memo(
                memo_key,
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
                    (diagram_shown, math_ver, a11y_active, (read_w.to_bits(), frame.width)),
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
                    let marks: Vec<MdHighlight> = find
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
                    let build = || {
                        (hooks.build_slice)(
                            read_w,
                            &base,
                            &found,
                            src,
                            MdSliceOpts {
                                highlights: marks,
                                block_keys: hkeys,
                                inherited_dir: None,
                                join_outer_selection: false,
                                pictures,
                                row: 0,
                                diagram_shown,
                                full_width: frame.width == ReadWidth::Full,
                            },
                        )
                    };
                    let text = if eager.math {
                        rune_kit::math::collect(memo_key, build)
                    } else {
                        build()
                    }
                    .key(flat_scope_key(sid, path))
                    .role("document")
                    .label(path.to_owned());
                    let text = if a11y_active {
                        text.selection_group(true).caret_browsing(true).tab_index(-1).no_focus_ring()
                    } else {
                        text
                    };
                    // Always wrap `text` so `memo`'s root key never overwrites `flat_scope_key`.
                    match eager.properties.as_deref() {
                        Some(list) => col()
                            .w_full()
                            .child((hooks.frontmatter)(list, shown))
                            .child(text),
                        None => col().w_full().child(text),
                    }
                },
            );
            (body, None)
        }
    };

    (hooks.wrap_scroller)(body, virtual_slot.as_ref(), frame)
}
