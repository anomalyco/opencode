//! File viewer toolbars, picture metadata badges, Open-in split button, and the artifact `...` menu.

use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::{Item, Menu, MenuButton as _, PopupHost};
use opencode_ui::style::{UI_MED, UI_SMALL};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Align, Color, El, Icon, Shadow, TextStyle, Tx, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use crate::{FilesHost, markdown, view};

/// `artifact-view.css`'s `@container (max-width: 600px)`.
pub(super) const META_MIN_W: f32 = 600.0;

pub(super) fn tool_shell(p: &Pal, key: &'static str, glyph: &'static Icon, on: bool, label: &'static str, help: &str) -> El {
    el().key(key)
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .focus_default(p)
        .fill(if on { p.row_active } else { Color::TRANSPARENT })
        .hover(if on { p.row_active } else { p.hover })
        .press(p.pressed)
        .role("button")
        .label(label)
        .help(help.to_owned())
        .child(icon(glyph, 16.0).color(if on { p.icon } else { p.icon_muted }))
}

/// A picture's details in the toolbar (`artifact-metadata`): 12 pt `text-faint` tabular figures,
/// 6 apart with a `·` between, legible at rest whenever the view is wider than `META_MIN_W`.
pub(super) fn picture_meta(p: &Pal, items: Vec<String>) -> El {
    const META: TextStyle = UI_SMALL.features("'tnum' 1");
    let mut out = row()
        .key("files-meta")
        .gap(6.0)
        .mr(6.0)
        .center_y()
        .shrink()
        .min_w(0.0);
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            out = out.child(text("·").font(META).color(p.faint));
        }
        out = out.child(text(item).font(META).color(p.faint).shrink().min_w(0.0).truncate());
    }
    out
}

fn open_in_toolbar_menu(host: &mut dyn FilesHost, rel: &str, anchor: &str, tx: &mut Tx) {
    if host.open_in_current().is_some_and(|c| c.busy) {
        return;
    }
    let menu = view::open_in_menu(host, true).align(Align::End);
    let rel = rel.to_owned();
    tx.instant();
    host.open_context_menu(
        menu,
        anchor.to_owned().into(),
        tx,
        Box::new(move |h: &mut dyn FilesHost, picked: Option<&str>, tx: &mut Tx| {
            tx.instant();
            if let Some(id) = picked {
                h.open_in_pick(&rel, id, false, tx);
            }
        }),
    );
}

/// Looks up a bundled desktop "Open in …" app mark; gated off `wasm32` (where `can_open_in()`
/// is always `false`) so `--gc-sections` drops `rune_theme_opencode::app_icons` (~75 KB).
#[cfg(not(target_arch = "wasm32"))]
fn named_app_icon(id: &str, dark: bool) -> Option<&'static Icon> {
    rune_theme_opencode::app_icons::named(id, dark)
}

#[cfg(target_arch = "wasm32")]
fn named_app_icon(_id: &str, _dark: bool) -> Option<&'static Icon> {
    None
}

mod open_in_ops {
    use opencode_ui::palette::Pal;
    use opencode_ui::popup::{MenuButton as _, PopupHost};
    use rune::{El, Tx};

    use super::open_in_toolbar_menu;
    use crate::FilesHost;

    pub(super) trait OpenInOps: 'static {
        fn host_app_icon(&self, p: &Pal, id: &str) -> Option<El>;
        fn menu_open(&self, anchor: &str) -> bool;
        fn wire_main(&self, btn: El, rel: String) -> El;
        fn wire_menu(&self, btn: El, rel: String, anchor: String) -> El;
    }

    const _: Option<&dyn OpenInOps> = None;

    impl<H: FilesHost + PopupHost + 'static> OpenInOps for H {
        fn host_app_icon(&self, p: &Pal, id: &str) -> Option<El> {
            <H as PopupHost>::app_icon(self, p, id)
        }

        fn menu_open(&self, anchor: &str) -> bool {
            <H as PopupHost>::popup(self).open_at(anchor)
        }

        fn wire_main(&self, btn: El, rel: String) -> El {
            btn.on_press(move |s: &mut H, tx: &mut Tx| {
                tx.instant();
                <H as FilesHost>::open_in_launch_current(s, &rel, false, false);
            })
        }

        fn wire_menu(&self, btn: El, rel: String, anchor: String) -> El {
            let menu_anchor = anchor.clone();
            btn.menu_button(menu_anchor, move |s: &mut H, tx: &mut Tx| {
                open_in_toolbar_menu(s, &rel, &anchor, tx);
            })
        }
    }
}

#[inline(never)]
fn open_in_button_inner(
    s: &dyn FilesHost,
    p: &Pal,
    key: &'static str,
    rel: &str,
    ops: &dyn open_in_ops::OpenInOps,
) -> Option<El> {
    // No app opens a file outside the session's folder; its menu still shows it in the file
    // manager. A skill's virtual file is on no disk (official `gui-plugins/src/file/open-in-app.tsx:101-107`).
    if !s.can_open_in() || crate::data::is_outside(rel) {
        return None;
    }
    let cur = s.open_in_current()?;
    let (rel_main, rel_menu) = (rel.to_owned(), rel.to_owned());
    let chevron_key = format!("{key}-menu");
    let anchor = chevron_key.clone();
    let mark = match named_app_icon(cur.icon, p.dark) {
        _ if cur.busy => opencode_ui::widgets::loader().size(14.0).build(&kit(p)),
        Some(glyph) => icon(glyph, 16.0),
        None => ops.host_app_icon(p, cur.icon).unwrap_or_else(|| el().size(16.0, 16.0)),
    };
    let main = ops
        .wire_main(
            with_prefixed_key(key, "-run", |k| el().key(k))
                .size(28.0, 28.0)
                .center()
                .hover(p.hover)
                .press(p.pressed)
                .role("button")
                .label(opencode_i18n::t!("plugin.file.open.ariaLabel", app = cur.label))
                .help(opencode_i18n::t!("plugin.file.open.ariaLabel", app = cur.label))
                .layer_opacity(if cur.busy { 0.5 } else { 1.0 }),
            rel_main,
        )
        .child(mark);
    let main = opencode_ui::focus::split_half(main, p, 6.0, false);
    let open = ops.menu_open(&chevron_key);
    let chev = ops
        .wire_menu(
            el().key(chevron_key)
                .size(20.0, 28.0)
                .center()
                .fill(if open { p.hover } else { Color::TRANSPARENT })
                .hover(p.hover)
                .press(p.pressed)
                .role("button")
                .label_static(opencode_i18n::t!("plugin.file.open.menu"))
                .help(opencode_i18n::t!("plugin.file.open.menu"))
                .layer_opacity(if cur.busy { 0.5 } else { 1.0 }),
            rel_menu,
            anchor,
        )
        .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon));
    let chev = opencode_ui::focus::split_half(chev, p, 6.0, true);
    // Outer corners are rounded directly on `main` ([6, 0, 0, 6]) and `chev` ([0, 6, 6, 0]) via
    // `split_half` (mirrored automatically by Rune in RTL), avoiding a container `clip_rounded` layer.
    Some(
        row()
            .key(key)
            .h(28.0)
            .radius(6.0)
            .box_shadow(Shadow { spread: 1.0, color: p.border_muted, inset: true, ..Shadow::default() })
            .center_y()
            .child(main)
            .child(chev),
    )
}

/// The toolbar's split button for `rel` (`split-button-v2`): 28 pt tall with 6 pt corners and a
/// 1 pt `border-muted` ring; the remembered app's 16 pt mark opens it, the chevron lists the rest.
#[inline]
pub(super) fn open_in_button<H: FilesHost + PopupHost + 'static>(
    s: &H,
    p: &Pal,
    key: &'static str,
    rel: &str,
) -> Option<El> {
    open_in_button_inner(s, p, key, rel, s)
}

fn on_copy_content(host: &mut dyn FilesHost, sid: &str, path: &str, tx: &mut Tx) {
    let Some(text) = host
        .files()
        .sessions
        .get(sid)
        .and_then(|w| w.docs.get(path))
        .map(|d| d.text().to_owned())
    else {
        return;
    };
    tx.copy(text);
    host.toast_succeed(opencode_i18n::t!("common.copied").to_owned(), String::new());
}

/// Resolves `path` to the full path on `sid`'s server for copying to the clipboard, without
/// requiring a local server or touching disk (`open_in_path` remains local-only for OS actions).
fn copy_file_path(host: &dyn FilesHost, sid: &str, path: &str) -> Option<String> {
    if crate::data::is_outside(path) {
        return (!path.is_empty()).then(|| path.to_owned());
    }
    let full = match host.session_directory(sid).filter(|d| !d.is_empty()) {
        Some(dir) => opencode_kit::path::join(dir, path),
        None => host
            .session_live_dir_key(sid)
            .map_or_else(|| path.to_owned(), |(_, dir)| opencode_kit::path::join(&dir, path)),
    };
    (!full.is_empty()).then_some(full)
}

#[allow(clippy::too_many_arguments)]
fn open_artifact_menu(
    host: &mut dyn FilesHost,
    sid: &str,
    path: &str,
    name: &str,
    source: bool,
    previewable: bool,
    rendered: bool,
    tx: &mut Tx,
) {
    tx.instant();
    let downloadable = source || crate::download::can_download(host, sid, path);
    let can_copy_image = host
        .files()
        .sessions
        .get(sid)
        .is_some_and(|ws| crate::image::showing(ws, path).is_some());
    let menu = artifact_menu(host, path, downloadable, previewable, rendered, can_copy_image);
    let (sid, at, name) = (sid.to_owned(), path.to_owned(), name.to_owned());
    host.open_context_menu(
        menu,
        "files-artifact-menu".to_owned().into(),
        tx,
        Box::new(move |h: &mut dyn FilesHost, picked: Option<&str>, tx: &mut Tx| {
            tx.instant();
            match picked {
                Some("copy-image") => crate::image::copy_to_clipboard(h, &sid, &at, tx),
                Some("download") => crate::download::start(h, &sid, &at, &name, source, tx),
                Some("mode") => markdown::toggle_rendered(h, &sid, &at, tx),
                Some("open-browser") => crate::ops::open_html_in_browser(h, &sid, &at, tx),
                // A file outside the session's folder: shown in the file manager, never opened
                // in an app (`links::reveal_outside_file`).
                Some("reveal") if opencode_kit::path::is_absolute(&at) => crate::links::reveal_outside_file(h, &at),
                Some("reveal") => h.open_in_reveal(&at),
                Some("copy") => {
                    if let Some(full) = copy_file_path(h, &sid, &at) {
                        tx.copy(full);
                        h.toast_succeed(opencode_i18n::t!("common.copied").to_owned(), String::new());
                    }
                }
                Some(id) if id.starts_with("app:") && !crate::data::is_outside(&at) => h.open_in_pick(&at, id, false, tx),
                _ => {}
            }
        }),
    );
}

/// Desktop's `ArtifactToolbar`: 44 tall on `layer-01`, 20 in and 12 from the end, with no rule
/// under it. The file's name (13 / 16 at 530); then, 12 apart, a picture's size line and the
/// actions 8 apart: for a previewable file (`text`) its source / preview toggle, Full width
/// while rendered Markdown or HTML shows (`width`, the same for every file), and Copy
/// content, then the `...` menu (Download, the toggle, Reveal in the file manager, Copy path and
/// Open in).
/// Folder prefix of `path` relative to `root` (without trailing separator), matching
/// `packages/gui-plugins/src/file/artifact-toolbar.tsx:31-36` (`opencode#67800`).
fn artifact_directory<'a>(root: &str, path: &'a str) -> Option<&'a str> {
    let trimmed_root = root.trim_end_matches(['/', '\\']);
    let relative = if !trimmed_root.is_empty() {
        path.strip_prefix(trimmed_root)
            .and_then(|rest| rest.strip_prefix('/').or_else(|| rest.strip_prefix('\\')))
            .unwrap_or(path)
    } else {
        path
    };
    let idx = relative.rfind(['/', '\\'])?;
    let dir = &relative[..idx];
    (!dir.is_empty()).then_some(dir)
}

struct ArtifactToolbarSpec<'a> {
    root: &'a str,
    path: &'a str,
    rendered: bool,
    previewable: bool,
    source: bool,
    menu_open: bool,
    meta: Option<Vec<String>>,
    width: Option<markdown::ReadWidth>,
}

struct ArtifactToolbarHooks<'a> {
    render: &'a dyn Fn(El) -> El,
    width: &'a dyn Fn(El) -> El,
    copy: &'a dyn Fn(El) -> El,
    menu: &'a dyn Fn(El, &str) -> El,
}

#[inline(never)]
fn artifact_toolbar_inner(p: &Pal, spec: ArtifactToolbarSpec<'_>, hooks: &ArtifactToolbarHooks<'_>) -> El {
    const NAME: TextStyle = UI_MED;
    let name = opencode_kit::path::basename(spec.path).to_owned();
    let dir = artifact_directory(spec.root, spec.path).map(str::to_owned);
    let mode_label = if spec.rendered {
        opencode_i18n::t!("plugin.file.view.viewSource")
    } else {
        opencode_i18n::t!("plugin.file.view.viewPreview")
    };
    let mut actions = row().key("files-artifact-actions").gap(8.0).center_y();
    if spec.previewable {
        let glyph = if spec.rendered { &ic::OUTLINE_CODE_BRACKETS } else { &ic::OUTLINE_EYE };
        actions = actions.child((hooks.render)(tool_shell(p, "files-render-btn", glyph, false, mode_label, mode_label)));
    }
    if let Some(width) = spec.width {
        let label = opencode_i18n::t!("rune.files.fullWidth");
        actions = actions.child((hooks.width)(tool_shell(
            p,
            "files-width-btn",
            &markdown::FULL_WIDTH_ICON,
            width == markdown::ReadWidth::Full,
            label,
            label,
        )));
    }
    if spec.source {
        let label = opencode_i18n::t!("plugin.file.view.copyContent");
        actions = actions.child((hooks.copy)(tool_shell(p, "files-copy-content", &ic::OUTLINE_COPY, false, label, label)));
    }
    let menu_label = opencode_i18n::t!("plugin.file.view.actions");
    actions = actions.child(
        (hooks.menu)(tool_shell(p, "files-artifact-menu", &ic::OUTLINE_DOTS, false, menu_label, menu_label), &name)
            .fill(if spec.menu_open { p.pressed } else { Color::TRANSPARENT }),
    );
    let trailing = row()
        .key("files-artifact-trailing")
        .gap(12.0)
        .center_y()
        .min_w(0.0)
        .children(spec.meta.map(|m| picture_meta(p, m)))
        .child(actions);
    row()
        .w_full()
        .h(44.0)
        .pl(20.0)
        .pr(12.0)
        .gap(12.0)
        .center_y()
        // Plain text and code sit on the code view's ground, not the artifact surface
        // (`artifact-view.css`'s `[data-source-only]`, opencode#65976).
        .fill(if spec.source && !spec.previewable { p.code_bg } else { p.layer1 })
        .hover_group_focus()
        .child(
            row()
                .key("files-artifact-filename")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .center_y()
                .help(spec.path.to_owned())
                .children(dir.map(|d| {
                    // Folder prefix truncates with faint ink while keeping its trailing slash
                    // (`artifact-view.css:41-55`, `opencode#67800`).
                    row()
                        .key("files-artifact-dir")
                        .shrink()
                        .min_w(0.0)
                        .center_y()
                        .child(text(d).font(NAME).color(p.faint).shrink().min_w(0.0).truncate())
                        .child(text("/").font(NAME).color(p.faint))
                }))
                .child(text(name).key("files-artifact-name").font(NAME).color(p.text).shrink().min_w(0.0).truncate()),
        )
        .child(trailing)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn artifact_toolbar<H: FilesHost + PopupHost + 'static>(
    p: &Pal,
    session_id: &str,
    root: &str,
    path: &str,
    rendered: bool,
    previewable: bool,
    source: bool,
    menu_open: bool,
    meta: Option<Vec<String>>,
    width: Option<markdown::ReadWidth>,
) -> El {
    artifact_toolbar_inner(
        p,
        ArtifactToolbarSpec { root, path, rendered, previewable, source, menu_open, meta, width },
        &ArtifactToolbarHooks {
            render: &|el| {
                let (sid, at) = (session_id.to_owned(), path.to_owned());
                el.on_press(move |s: &mut H, tx: &mut Tx| markdown::toggle_rendered(s, &sid, &at, tx))
            },
            width: &|el| el.on_press(|s: &mut H, tx: &mut Tx| markdown::toggle_read_width(s, tx)),
            copy: &|el| {
                let (sid, at) = (session_id.to_owned(), path.to_owned());
                el.on_press(move |s: &mut H, tx: &mut Tx| on_copy_content(s, &sid, &at, tx))
            },
            menu: &|el, menu_name| {
                let (sid, at, menu_name) = (session_id.to_owned(), path.to_owned(), menu_name.to_owned());
                el.menu_button("files-artifact-menu", move |s: &mut H, tx: &mut Tx| {
                    open_artifact_menu(s, &sid, &at, &menu_name, source, previewable, rendered, tx);
                })
            },
        },
    )
}

/// The apps alone (`OpenInAppMenuItemsV2` with `copyPath={false}`), the current one checked:
/// an artifact toolbar's Open in submenu, its rows `app:<id>`.
fn open_in_apps_menu(host: &dyn FilesHost) -> Menu {
    let apps = host
        .open_in_menu_options(true)
        .into_iter()
        .map(|opt| Item::new(opt.item_id, opt.label).app_icon(opt.icon).checked(opt.checked));
    Menu::new(opencode_i18n::t!("plugin.file.open.in"))
        .min_width(160.0)
        .items(apps)
}

/// The `...` menu's rows.
fn artifact_menu(
    host: &dyn FilesHost,
    path: &str,
    downloadable: bool,
    previewable: bool,
    rendered: bool,
    copy_image: bool,
) -> Menu {
    let mut menu = Menu::new(opencode_i18n::t!("plugin.file.view.actions"))
        .min_width(160.0)
        .align(Align::End);
    if downloadable {
        menu = menu.item(Item::new("download", opencode_i18n::t!("plugin.file.view.download")));
    }
    if previewable {
        let label = if rendered {
            opencode_i18n::t!("plugin.file.view.viewSource")
        } else {
            opencode_i18n::t!("plugin.file.view.viewPreview")
        };
        menu = menu.item(Item::new("mode", label));
    }
    // Workspace previews take relative paths only.
    let outside = crate::data::is_outside(path);
    if !outside && host.opens_as_page(path) {
        menu = menu.item(Item::new("open-browser", opencode_i18n::t!("plugin.file.view.openInBrowser")));
    }
    // A skill's or a machine's file is in no folder to show.
    let reveals = !crate::data::is_virtual(path) && if outside { host.can_reveal_outside() } else { host.can_open_in() };
    if reveals {
        menu = menu.item(Item::new(
            "reveal",
            opencode_i18n::t!("plugin.file.view.reveal", app = host.open_in_finder_label()),
        ));
    }
    menu = menu.item(Item::new("copy", opencode_i18n::t!("plugin.file.open.copyPath")));
    if copy_image {
        menu = menu.item(Item::new("copy-image", opencode_i18n::t!("rune.files.copyImage")));
    }
    if !outside && host.can_open_in() {
        menu = menu.submenu("open-in", opencode_i18n::t!("plugin.file.open.in"), open_in_apps_menu(host));
    }
    menu
}
