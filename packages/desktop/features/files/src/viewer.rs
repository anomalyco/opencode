//! The open file: its toolbar, find bar, and either the shared [`CodeViewer`] or, for Markdown,
//! HTML, CSV/TSV tables, Mermaid diagrams, images, and videos, its rendered preview.

mod inner;
mod toolbar;

use std::rc::Rc;

use opencode_code_view::find_bar::{FindBar, find_bar};
use opencode_code_view::notes::LineNotes;
use opencode_code_view::{CodeDocState, CodeViewer};
use opencode_ui::keymap::Bind;
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use rune::{El, Icon, TextEdit, Tx};
use rune_theme_opencode::icons as ic;

use crate::markdown::{self, READ_ICON};
use crate::{FilesHost, FilesPane, SessionFiles, html, image, pdf, table_view, trace, video};
use inner::{
    CodeAreaHooks, Route, code_area_inner, files_crumb, files_main_frame, files_placeholder,
    media_meta,
};
use toolbar::{artifact_toolbar, open_in_button, tool_shell};

static WRAP_ICON: Icon = Icon {
    name: "files-wrap-lines",
    view: 16.0,
    body: r#"<path d="M2.5 4.5H13.5M2.5 8.5H11C12.38 8.5 13.5 9.62 13.5 11C13.5 12.38 12.38 13.5 11 13.5H8.5M10 11.75L8.25 13.5L10 15.25M2.5 12.5H6" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

fn session_matches(host: &dyn FilesHost, ws: &SessionFiles, sid: &str) -> bool {
    crate::ops::script_binding_matches(ws, host.live_server().map(|s| s.base.as_str()), host.session_directory(sid))
}

fn host_session_matches(host: &dyn FilesHost, sid: &str) -> bool {
    host.files_untracked().sessions.get(sid).is_some_and(|w| session_matches(host, w, sid))
}

fn toggle_file_find(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) {
    if !host_session_matches(host, sid) {
        return;
    }
    tx.instant();
    if let Some(d) = host
        .files_mut()
        .sessions
        .get_mut(sid)
        .and_then(|w| w.docs.get_mut(path))
    {
        let open = !d.find_open();
        d.set_find_open(open);
    }
}

/// Whether `path` shows as rendered Markdown or HTML, the previews capped at [`markdown::READ_W`].
fn widenable(ws: &SessionFiles, path: &str, rendered: bool) -> bool {
    rendered && (markdown::is_markdown(path) || ws.html.contains_key(path))
}

fn toggle_file_wrap(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) {
    if !host_session_matches(host, sid) {
        return;
    }
    tx.instant();
    let wrap = host
        .files()
        .sessions
        .get(sid)
        .and_then(|w| w.docs.get(path))
        .is_some_and(|d| d.wrap());
    markdown::set_file_wrap(host, sid, path, !wrap);
}

enum MainAction<'a> {
    At(&'a str, fn(&mut dyn FilesHost, &str, &str, &mut Tx)),
    ToggleWidth,
    CopyPath(&'a str),
}

fn open_browser_preview(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) {
    tx.instant();
    host.open_workspace_preview(sid, path, tx);
}

struct FilesMainArgs<'a> {
    session_id: &'a str,
    proj_title: &'a str,
    ws: &'a SessionFiles,
    active_path: Option<&'a str>,
    placeholder: bool,
    sidebar_open: bool,
}

struct FilesMainHooks<'a> {
    tool: &'a dyn Fn(El, MainAction<'_>) -> El,
    open_in: &'a dyn Fn(&str) -> Option<El>,
    content: &'a dyn Fn(&SessionFiles, &str) -> El,
}

#[inline(never)]
fn files_main_inner(
    s: &dyn FilesHost,
    p: &Pal,
    args: FilesMainArgs<'_>,
    hooks: &FilesMainHooks<'_>,
) -> El {
    let Some(path) = args.active_path.filter(|_| !args.placeholder) else {
        return files_placeholder(p);
    };
    let session_id = args.session_id;
    let ws = if session_matches(s, args.ws, session_id) {
        args.ws
    } else {
        s.files_untracked().empty_session()
    };
    let doc = ws.docs.get(path);
    if let Some(d) = doc
        && !ws.is_forced_source(path)
    {
        ws.diagram.prepare(session_id, path, d, p);
    }
    let rendered = markdown::shows_rendered(ws, path);
    let previewable = ws.previewable(path);
    let picture = image::showing(ws, path);
    let evicted_picture = picture
        .is_none()
        .then(|| image::evicted(ws, path))
        .flatten();
    // A picture, video, or inline PDF shows on its own stage, with no code lines to find or wrap.
    let lines = picture.is_none()
        && evicted_picture.is_none()
        && !ws.videos.contains_key(path)
        && !ws.pdfs.contains_key(path);
    let wrap_on = doc.is_some_and(|d| d.wrap());
    let find_on = doc.is_some_and(|d| d.find_open());
    let crumb = files_crumb(p, path, args.proj_title, args.sidebar_open, doc, rendered);
    let meta = media_meta(s, ws, path);

    let mut actions = Vec::with_capacity(6);
    if s.opens_as_page(path) {
        let label = opencode_i18n::t!("plugin.file.view.openInBrowser");
        actions.push((hooks.tool)(
            tool_shell(p, "files-open-browser-btn", &ic::GLOBE, false, label, label),
            MainAction::At(path, open_browser_preview),
        ));
    }
    if previewable {
        let (glyph, label) = if rendered {
            (&ic::CODE_LINES, opencode_i18n::t!("plugin.file.view.viewSource"))
        } else {
            (&READ_ICON, opencode_i18n::t!("plugin.file.view.viewPreview"))
        };
        actions.push((hooks.tool)(
            tool_shell(p, "files-render-btn", glyph, false, label, label),
            MainAction::At(path, markdown::toggle_rendered),
        ));
    }
    if widenable(ws, path, rendered) {
        let lbl = opencode_i18n::t!("rune.files.fullWidth");
        actions.push((hooks.tool)(
            tool_shell(
                p,
                "files-width-btn",
                &markdown::FULL_WIDTH_ICON,
                s.files().read_width == markdown::ReadWidth::Full,
                lbl,
                lbl,
            ),
            MainAction::ToggleWidth,
        ));
    }
    if lines {
        let lbl = opencode_i18n::t!("rune.files.find");
        actions.push(
            (hooks.tool)(
                tool_shell(p, "files-find-btn", &ic::MAGNIFYING_GLASS, find_on, lbl, lbl),
                MainAction::At(path, toggle_file_find),
            )
            .help_keys(Bind::Find.keycaps()),
        );
    }
    if !rendered && lines {
        let lbl = opencode_i18n::t!("plugin.review.settings.wrapLines.title");
        actions.push((hooks.tool)(
            tool_shell(p, "files-wrap-btn", &WRAP_ICON, wrap_on, lbl, lbl),
            MainAction::At(path, toggle_file_wrap),
        ));
    }
    let copy_lbl = opencode_i18n::t!("plugin.file.open.copyPath");
    actions.push((hooks.tool)(
        tool_shell(p, "files-copy-path", &ic::COPY, false, copy_lbl, copy_lbl),
        MainAction::CopyPath(path),
    ));
    if let Some(open_in) = (hooks.open_in)(path) {
        actions.push(open_in);
    }
    let content = (hooks.content)(ws, path);
    files_main_frame(p, args.sidebar_open, crumb, meta, actions, content)
}

#[allow(clippy::too_many_arguments)]
pub fn files_main<H: FilesHost + PopupHost + 'static>(
    s: &H,
    p: &Pal,
    session_id: &str,
    proj_title: &str,
    ws: &SessionFiles,
    active_path: Option<&str>,
    placeholder: bool,
    sidebar_open: bool,
    notes: Option<Rc<dyn LineNotes<H>>>,
) -> El {
    files_main_inner(
        s,
        p,
        FilesMainArgs { session_id, proj_title, ws, active_path, placeholder, sidebar_open },
        &FilesMainHooks {
            tool: &|btn, action| match action {
                MainAction::At(path, f) => {
                    let (sid, at) = (session_id.to_owned(), path.to_owned());
                    btn.on_press(move |s: &mut H, tx: &mut Tx| f(s, &sid, &at, tx))
                }
                MainAction::ToggleWidth => btn.on_press(|s: &mut H, tx: &mut Tx| markdown::toggle_read_width(s, tx)),
                MainAction::CopyPath(path) => {
                    let at = path.to_owned();
                    btn.on_press(move |_s: &mut H, tx: &mut Tx| tx.copy(at.clone()))
                }
            },
            open_in: &|path| open_in_button(s, p, "files-open-in", path),
            content: &|ws, path| {
                code_area_on(s, p, session_id, ws, path, false, notes.clone(), Route::NarrowFiles)
            },
        },
    )
}

/// Alias for [`code_area`]: renders the open file view with optional line comments `notes`.
pub fn view<H: FilesHost + PopupHost + 'static>(
    s: &H,
    p: &Pal,
    session_id: &str,
    ws: &SessionFiles,
    path: &str,
    artifact: bool,
    notes: Option<Rc<dyn LineNotes<H>>>,
) -> El {
    code_area(s, p, session_id, ws, path, artifact, notes)
}

/// The open file under the panel's own header (`ui.codeView`): its find bar while open, then a
/// plugin's viewer, the rendered Markdown or the code. `artifact` puts a Markdown file's
/// source / preview toggle above it, as Desktop's artifact toolbar does.
pub fn code_area<H: FilesHost + PopupHost + 'static>(
    s: &H,
    p: &Pal,
    session_id: &str,
    ws: &SessionFiles,
    path: &str,
    artifact: bool,
    notes: Option<Rc<dyn LineNotes<H>>>,
) -> El {
    code_area_on(s, p, session_id, ws, path, artifact, notes, Route::Panel)
}

#[allow(clippy::too_many_arguments)]
fn code_area_on<H: FilesHost + PopupHost + 'static>(
    s: &H,
    p: &Pal,
    session_id: &str,
    ws: &SessionFiles,
    path: &str,
    artifact: bool,
    notes: Option<Rc<dyn LineNotes<H>>>,
    route: Route,
) -> El {
    let ws = if session_matches(s, ws, session_id) {
        ws
    } else {
        s.files_untracked().empty_session()
    };
    code_area_inner(
        s,
        p,
        session_id,
        ws,
        path,
        artifact,
        route,
        &CodeAreaHooks {
            menu_open: &|| s.popup().open_at("files-artifact-menu"),
            artifact_toolbar: &|root, rendered, previewable, source, open, meta| {
                artifact_toolbar::<H>(
                    p,
                    session_id,
                    root,
                    path,
                    rendered,
                    previewable,
                    source,
                    open,
                    meta,
                    widenable(ws, path, rendered).then_some(s.files().read_width),
                )
            },
            find_bar: &|edit, total, active, spellcheck| {
                let bar = FindBar {
                    key: "files-find-bar",
                    top: -4.0,
                    edit: file_find_input::<H>,
                    changed: find_changed::<H>,
                    step: find_step::<H>,
                    close: find_close::<H>,
                    target: format!("{session_id}\n{path}"),
                };
                find_bar(p, edit, total, active, spellcheck, bar)
            },
            html: &|page, pose_layer, find| {
                html::view::<H>(session_id, path, p, page, s.files().read_width, pose_layer, find.painter(p))
            },
            table: &|table, doc_rev, find_stamp, painter| {
                table_view::view::<H>(
                    session_id,
                    path,
                    p,
                    table.clone(),
                    doc_rev,
                    find_stamp,
                    painter.painter(p),
                )
            },
            diagram: &|drawing, find| {
                let marks = find.painter(p);
                drawing.view::<H>(s, session_id, path, p, |id| marks(drawing, id))
            },
            image_stage: &|img| image::stage(s, p, img),
            video_stage: &|v| video::stage(s, p, session_id, path, v),
            pdf_fallback: &|size| pdf::fallback_stage(s, p, path, size),
            markdown: &|d| {
                markdown::rendered::<H>(
                    s,
                    p,
                    session_id,
                    path,
                    d,
                    ws.md.get(path),
                    ws.code_paths.get(path),
                    artifact,
                )
            },
            code_viewer: &|code_pal, pose_layer| {
                let (sid_get, path_get) = (session_id.to_owned(), path.to_owned());
                let (sid_mut, path_mut) = (session_id.to_owned(), path.to_owned());
                let mut viewer = CodeViewer::new(
                    format!("file-code-{session_id}-{path}"),
                    move |s: &H| doc_ref(s, &sid_get, &path_get),
                    move |s: &mut H| doc_mut(s, &sid_mut, &path_mut),
                )
                .trace(trace::hooks());
                if let Some(notes) = notes.clone() {
                    viewer = viewer.notes(notes);
                }
                if let Some(layer) = pose_layer {
                    viewer = viewer.pose_scroll(layer);
                }
                viewer.build(s, code_pal)
            },
        },
    )
}

fn doc_ref<'a>(host: &'a dyn FilesHost, sid: &str, path: &str) -> &'a CodeDocState {
    let files = host.files();
    files
        .sessions
        .get(sid)
        .filter(|w| session_matches(host, w, sid))
        .and_then(|w| w.docs.get(path))
        .unwrap_or(&files.empty_doc)
}

fn doc_mut<'a>(host: &'a mut dyn FilesHost, sid: &str, path: &str) -> &'a mut CodeDocState {
    let matched = host_session_matches(host, sid);
    let FilesPane {
        sessions,
        empty_doc,
        ..
    } = host.files_mut();
    if matched {
        sessions
            .get_mut(sid)
            .and_then(|w| w.docs.get_mut(path))
            .unwrap_or(empty_doc)
    } else {
        empty_doc
    }
}

/// The find field of file `at` (`<session>\n<path>`).
fn file_find_input_dyn<'a>(host: &'a mut dyn FilesHost, at: &str) -> &'a mut TextEdit {
    let (sid, path) = at.split_once('\n').unwrap_or_default();
    let matched = host_session_matches(host, sid);
    let FilesPane {
        sessions,
        empty_doc,
        ..
    } = host.files_mut();
    if matched && let Some(doc) = sessions.get_mut(sid).and_then(|w| w.docs.get_mut(path)) {
        &mut doc.find_input
    } else {
        &mut empty_doc.find_input
    }
}

fn file_find_input<'a, H: FilesHost>(s: &'a mut H, at: &str) -> &'a mut TextEdit {
    file_find_input_dyn(s, at)
}

fn on_find_changed(host: &mut dyn FilesHost, at: &str, tx: &mut Tx) {
    let (sid, path) = at.split_once('\n').unwrap_or_default();
    if !host_session_matches(host, sid) {
        return;
    }
    tx.instant();
    if let Some(w) = host.files_mut().sessions.get_mut(sid)
        && w.shown_html(path).is_none()
        && w.shown_table(path).is_none()
        && w.shown_diagram(path).is_none()
        && let Some(d) = w.docs.get_mut(path)
    {
        d.sync_find_query();
    }
    markdown::sync_rendered_find(host, sid, path, tx);
}

fn find_changed<H: FilesHost>(s: &mut H, at: &str, tx: &mut Tx) {
    on_find_changed(s, at, tx);
}

fn on_find_step(host: &mut dyn FilesHost, at: &str, forward: bool, tx: &mut Tx) {
    let (sid, path) = at.split_once('\n').unwrap_or_default();
    if !host_session_matches(host, sid) {
        return;
    }
    markdown::file_find_step(host, sid, path, forward, tx);
}

fn find_step<H: FilesHost>(s: &mut H, at: &str, forward: bool, tx: &mut Tx) {
    on_find_step(s, at, forward, tx);
}

fn on_find_close(host: &mut dyn FilesHost, at: &str, tx: &mut Tx) {
    let (sid, path) = at.split_once('\n').unwrap_or_default();
    if !host_session_matches(host, sid) {
        return;
    }
    tx.instant();
    if let Some(d) = host
        .files_mut()
        .sessions
        .get_mut(sid)
        .and_then(|w| w.docs.get_mut(path))
    {
        d.set_find_open(false);
    }
}

fn find_close<H: FilesHost>(s: &mut H, at: &str, tx: &mut Tx) {
    on_find_close(s, at, tx);
}
