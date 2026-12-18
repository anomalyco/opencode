//! Non-generic chrome, capability checks, and code-area dispatch outlined from [`super`].

use std::rc::Rc;
use std::sync::Arc;

use opencode_code_view::CodeDocState;
use opencode_code_view::find_bar::over;
use opencode_ui::palette::Pal;
use opencode_ui::panel_chrome::{BAR_H, TOGGLE_INSET};
use opencode_ui::style::{UI, UI_MED, UI_SMALL};
use rune::present::RetainedLayerId;
use rune::{Anim, El, Icon, TextEdit, TextStyle, col, el, icon, row, text};

use super::toolbar::{META_MIN_W, picture_meta};
use crate::markdown;
use crate::{
    FilesHost, SessionFiles, delimited, html, image, label_find, links, mermaid, pdf, video,
};

const INSTANT: Anim = Anim::INSTANT;
const MONO_TINY: TextStyle = TextStyle::new(11.0, 450.0)
    .mono()
    .lh(15.0)
    .features("'tnum' 1");

/// Desktop's `file-tree` icon: a folder with a pane inside.
static PLACEHOLDER_ICON: Icon = Icon {
    name: "files-placeholder-tree",
    view: 20.0,
    body: r#"<path d="M18 18V5H9.5L7.5 2H2L2 18H5M18 18H5M18 18V8.5H5V18" stroke="currentColor" stroke-linecap="square" fill="none"/>"#,
};

/// Where an open file's code area draws.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Route {
    /// A docked tab or a plugin's `ui.codeView`.
    Panel,
    /// The narrow window's Files view (`narrow.rs`), the `PoseOnly` scroll pilot's one route.
    NarrowFiles,
}

#[inline(never)]
pub(super) fn files_placeholder(p: &Pal) -> El {
    // `SessionFilePanelV2Empty` at the panel's top: the 20 px `file-tree` icon 8 px above a
    // 13/500 title and the 13/440 hint, 8 px apart, in `text-weak`.
    col()
        .key("files-placeholder")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .padding(24.0)
        .items_center()
        .child(icon(&PLACEHOLDER_ICON, 20.0).color(p.muted))
        .child(el().h(16.0))
        .child(
            text(opencode_i18n::t!("plugin.file.command.open"))
                .font(UI_MED)
                .color(p.text),
        )
        .child(el().h(8.0))
        .child(
            el().h(20.0).center().child(
                text(opencode_i18n::t!("plugin.file.selectToOpen"))
                    .font(UI)
                    .color(p.muted),
            ),
        )
}

#[inline(never)]
pub(super) fn files_crumb(
    p: &Pal,
    path: &str,
    proj_title: &str,
    sidebar_open: bool,
    doc: Option<&CodeDocState>,
    rendered: bool,
) -> El {
    let sel_range = doc
        .filter(|_| !rendered)
        .and_then(|d| d.selection())
        .map(|sel| sel.ordered());
    let (dir_part, base_name) = opencode_kit::path::split(path);
    let dir_part = (!dir_part.is_empty()).then_some(dir_part);
    let mut crumb = row()
        .key("files-crumb")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .center_y();
    if !sidebar_open && dir_part.is_none() {
        let mut proj_buf = [0u8; 128];
        let proj_len = proj_title.len();
        let proj_slash: std::borrow::Cow<'_, str> = if proj_len < proj_buf.len() {
            proj_buf[..proj_len].copy_from_slice(proj_title.as_bytes());
            proj_buf[proj_len] = b'/';
            match std::str::from_utf8(&proj_buf[..proj_len + 1]) {
                Ok(s) => std::borrow::Cow::Borrowed(s),
                Err(_) => std::borrow::Cow::Owned(format!("{proj_title}/")),
            }
        } else {
            std::borrow::Cow::Owned(format!("{proj_title}/"))
        };
        crumb = crumb.child(
            text(proj_slash)
                .font(UI_SMALL)
                .color(p.faint)
                .shrink()
                .min_w(0.0)
                .truncate_fade(),
        );
    }
    if let Some(d) = dir_part {
        crumb = crumb.child(
            text(d)
                .font(UI_SMALL)
                .color(p.muted)
                .shrink()
                .min_w(0.0)
                .truncate_fade(),
        );
    }
    crumb = crumb.child(
        text(base_name)
            .font(UI_MED)
            .color(p.text)
            .shrink()
            .min_w(0.0)
            .truncate_fade(),
    );
    if let Some((a, b)) = sel_range {
        let mut badge_buf = [0u8; 32];
        let lbl = format_sel_badge(a, b, &mut badge_buf);
        crumb = crumb.child(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(p.layer1)
                .child(text(lbl).font(MONO_TINY).color(p.muted)),
        );
    }
    crumb
}

fn format_sel_badge(a: u32, b: u32, buf: &mut [u8; 32]) -> &str {
    let mut pos = buf.len();
    let push_num = |mut n: u32, buf: &mut [u8; 32], pos: &mut usize| loop {
        *pos -= 1;
        buf[*pos] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    };
    if a != b {
        push_num(b, buf, &mut pos);
        pos -= 3;
        buf[pos..pos + 3].copy_from_slice("–".as_bytes());
    }
    push_num(a, buf, &mut pos);
    pos -= 1;
    buf[pos] = b'L';
    std::str::from_utf8(&buf[pos..]).unwrap_or("L0")
}

#[inline(never)]
pub(super) fn media_meta(s: &dyn FilesHost, ws: &SessionFiles, path: &str) -> Option<Vec<String>> {
    if s.files().stage_size.get()[0] <= META_MIN_W {
        return None;
    }
    let picture = image::showing(ws, path);
    let evicted_picture = picture
        .is_none()
        .then(|| image::evicted(ws, path))
        .flatten();
    picture
        .map(image::FileImage::meta)
        .or_else(|| evicted_picture.map(image::EvictedImage::meta))
        .or_else(|| ws.pdfs.get(path).map(pdf::FilePdf::meta))
}

#[inline(never)]
pub(super) fn files_main_frame(
    p: &Pal,
    sidebar_open: bool,
    crumb: El,
    meta: Option<Vec<String>>,
    actions: Vec<El>,
    content: El,
) -> El {
    let toolbar = row()
        .key("files-toolbar")
        .w_full()
        .h(BAR_H)
        // The tree toggle floats over the panel's corner; a closed tree's toolbar starts past it.
        .pl(if sidebar_open { 12.0 } else { TOGGLE_INSET })
        .pr(12.0)
        .gap(6.0)
        .center_y()
        .fill(p.bg_base)
        .hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
        .child(crumb)
        .children(meta.map(|items| picture_meta(p, items)))
        .children(actions);
    col()
        .key("files-main")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(toolbar)
        .child(el().w_full().h(0.5).fill(p.border_muted))
        .child(content)
}

pub(super) struct CodeAreaHooks<'a> {
    pub(super) menu_open: &'a dyn Fn() -> bool,
    pub(super) artifact_toolbar:
        &'a dyn Fn(&str, bool, bool, bool, bool, Option<Vec<String>>) -> El,
    pub(super) find_bar: &'a dyn Fn(&TextEdit, usize, usize, bool) -> El,
    pub(super) html: &'a dyn Fn(
        &Arc<html::Page>,
        Option<RetainedLayerId>,
        &label_find::LabelFind<Arc<html::Page>>,
    ) -> El,
    pub(super) table: &'a dyn Fn(&Arc<delimited::Table>, u64, u64, &label_find::TableFind) -> El,
    pub(super) diagram: &'a dyn Fn(&Rc<mermaid::Diagram>, &label_find::DiagramFind) -> El,
    pub(super) image_stage: &'a dyn Fn(&image::FileImage) -> El,
    pub(super) video_stage: &'a dyn Fn(&video::FileVideo) -> El,
    pub(super) pdf_fallback: &'a dyn Fn(usize) -> El,
    pub(super) markdown: &'a dyn Fn(&CodeDocState) -> El,
    pub(super) code_viewer: &'a dyn Fn(&Pal, Option<Option<RetainedLayerId>>) -> El,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn code_area_inner(
    s: &dyn FilesHost,
    p: &Pal,
    session_id: &str,
    ws: &SessionFiles,
    path: &str,
    artifact: bool,
    route: Route,
    hooks: &CodeAreaHooks<'_>,
) -> El {
    let doc = ws.docs.get(path);
    if let Some(d) = doc
        && !ws.is_forced_source(path)
    {
        ws.diagram.prepare(session_id, path, d, p);
    }
    let rendered = markdown::shows_rendered(ws, path);
    let previewable = ws.previewable(path);
    // A picture shows on its stage, which has no lines to find or wrap.
    let picture = image::showing(ws, path);
    let evicted_picture = picture
        .is_none()
        .then(|| image::evicted(ws, path))
        .flatten();
    let clip = ws.videos.get(path);
    let pdf_doc = ws.pdfs.get(path);
    let mut out = col()
        .key("files-code-area")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .w_full();
    // A plugin's file viewer (`FileViewer`) shows the kinds of file it takes.
    let plugin_view =
        s.plugin_file_viewer(p, session_id, &links::link_directory(s, session_id), path);
    // `artifact-view-machine.ts` at 9ca3daec38: ordinary text has fixed source mode.
    // It shares the artifact toolbar's content actions with switchable previews.
    let loaded = doc.is_some_and(|d| d.content().has_content());
    let toolbar = artifact
        && (loaded
            || picture.is_some()
            || evicted_picture.is_some()
            || clip.is_some()
            || pdf_doc.is_some()
            || plugin_view.is_some());
    if toolbar {
        let source = previewable
            || (picture.is_none()
                && evicted_picture.is_none()
                && clip.is_none()
                && pdf_doc.is_none()
                && plugin_view.is_none()
                && doc.is_some_and(|d| d.content().is_text()));
        let meta = media_meta(s, ws, path);
        let menu_open = (hooks.menu_open)();
        let root = s.session_directory(session_id).unwrap_or("");
        let tb_hash = artifact_toolbar_hash(
            p,
            (session_id, root, path),
            [rendered, previewable, source, menu_open],
            &meta,
        );
        out = out.child(rune::memo("files-artifact-toolbar", tb_hash, || {
            (hooks.artifact_toolbar)(root, rendered, previewable, source, menu_open, meta)
        }));
    }
    // Pierre's bar floats over the view it searches, rendered or source.
    let bar = doc.filter(|d| d.find_open()).map(|d| {
        let (active, total) = ws.file_matches(path, d);
        (hooks.find_bar)(&d.find_input, total, active, s.spellcheck())
    });

    if let Some(view) = plugin_view {
        return out.child(view);
    }
    if let Some(page) = ws.shown_html(path) {
        // A host may lend a real embedded browser for HTML files; otherwise the inert static
        // preview below renders.
        if let Some(browser) = s.browser_file_viewer(p, session_id, path) {
            return out.child(browser);
        }
        let find_open = doc.is_some_and(CodeDocState::find_open);
        let find = if find_open {
            &ws.html_find
        } else {
            &label_find::LabelFind::Closed
        };
        let pose_layer = if !find_open && bar.is_none() && page.is_pose_scroll_certified() {
            s.html_pose_layer_id(p, session_id, path)
        } else {
            None
        };
        return out.child(over((hooks.html)(page, pose_layer, find), bar));
    }
    if let Some(table) = ws.shown_table(path) {
        let find_open = doc.is_some_and(|d| d.find_open());
        let painter = if find_open {
            &ws.table_find
        } else {
            &label_find::TableFind::Closed
        };
        let doc_rev = doc.map_or(0, |d| d.rev);
        let find_stamp = if find_open {
            use std::hash::{Hash, Hasher};
            let mut h = std::hash::DefaultHasher::new();
            (
                true,
                doc.map(|d| d.find_input.text.as_str()),
                ws.table_find.count(table),
            )
                .hash(&mut h);
            h.finish()
        } else {
            0
        };
        return out.child(over(
            (hooks.table)(table, doc_rev, find_stamp, painter),
            bar,
        ));
    }
    if let Some(drawing) = ws.shown_diagram(path) {
        let find = if doc.is_some_and(|d| d.find_open()) {
            &ws.diagram_find
        } else {
            &label_find::DiagramFind::Closed
        };
        return out.child(over((hooks.diagram)(&drawing, find), bar));
    }
    if let Some(img) = picture {
        return out.child((hooks.image_stage)(img));
    }
    if evicted_picture.is_some() {
        maybe_request_evicted_image(s, ws, session_id, path);
        return out.child(image::evicted_stage(p));
    }
    // A failed decode renders a dedicated unsupported-format stage inside `video::stage` with
    // open-in-browser / reveal actions rather than downloading the full file as binary.
    if let Some(v) = clip {
        return out.child((hooks.video_stage)(v));
    }
    if let Some(pdf_doc) = pdf_doc {
        if let Some(view) =
            s.pdf_file_viewer(p, session_id, path, pdf_doc.bytes.as_ref(), pdf_doc.size)
        {
            return out.child(view);
        }
        return out.child((hooks.pdf_fallback)(pdf_doc.size));
    }
    if rendered
        && markdown::is_markdown(path)
        && let Some(d) = doc
    {
        return out.child(over((hooks.markdown)(d), bar));
    }

    // `C9-2` Phase 1: only the narrow Files view's plain source (every rendered, media, table,
    // diagram, HTML and plugin viewer returned above) joins the `PoseOnly` scroll pilot, and
    // only while Find's bar is closed; the host certifies ownership and the document.
    let pose_layer = (route == Route::NarrowFiles && !artifact).then(|| {
        doc.filter(|d| bar.is_none() && !d.find_open())
            .and_then(|_| s.code_pose_layer_id(p, session_id, path))
    });
    // An artifact view draws its code on `bg-layer-01`, under the rows and past the last
    // (`--opencode-diffs-bg`, `gui-plugins/src/file/artifact-view.css:3-7`). Plain text and code,
    // which have no preview to switch to, stay on the code view's own ground with their toolbar
    // (`[data-source-only]`, opencode#65976).
    let code_pal = code_view_palette(p, artifact, previewable);
    out.child(over((hooks.code_viewer)(&code_pal, pose_layer), bar))
}

#[inline(never)]
fn artifact_toolbar_hash(
    p: &Pal,
    ids: (&str, &str, &str),
    flags: [bool; 4],
    meta: &Option<Vec<String>>,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    (
        (p.theme, p.generation, p.dark),
        opencode_i18n::locale().id(),
        ids,
        flags,
        meta,
    )
        .hash(&mut h);
    h.finish()
}

#[inline(never)]
fn maybe_request_evicted_image(s: &dyn FilesHost, ws: &SessionFiles, session_id: &str, path: &str) {
    if s.is_live() && crate::data::read_directory(s, session_id, path).is_some() {
        let is_vis = s
            .visible_file_tabs()
            .iter()
            .any(|(sid, p)| sid == session_id && p == path);
        if is_vis || (s.side_open() && !ws.tab_opened.contains(path)) {
            s.files_untracked().request_mounted_image(session_id, path);
        }
    }
}

#[inline(never)]
fn code_view_palette(p: &Pal, artifact: bool, previewable: bool) -> Pal {
    match (artifact, previewable) {
        (true, true) => Pal {
            code_bg: p.layer1,
            bg_base: p.layer1,
            ..*p
        },
        // Under the rows and past the last too, not the panel's base.
        (true, false) => Pal {
            bg_base: p.code_bg,
            ..*p
        },
        (false, _) => *p,
    }
}
