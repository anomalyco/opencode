//! `FileTreeModel` and `ui.fileTree`: the panels' file tree (`file-tree-v2`, Desktop's Pierre
//! tree), drawn from the engine's tree model. A `diff` model is a session's changed files, every
//! folder open until the user shuts it; its `filter` shows the files that match as a flat list
//! (`FileTree.List`). Rows are 28 tall, a level 22 in; a file's row runs the plugin's `onSelect`,
//! a folder's opens or shuts, and a secondary click offers the apps that open the path.

use std::collections::HashMap;
use std::rc::Rc;

use opencode_plugin_runtime::js::{HostCtx, JsError, JsResult, Val, arg_str, method};
use rune::{Color, El, GrowthSpec, Tx, col, el, icon, row, text};
use rune_kit::diff::FileStatus;
use rune_psychoscript::{Data, NodeArgs, Press};
use rune_theme_opencode::tree_icons;

use super::super::cx::{self, Dep};
use super::super::services::with_app;
use super::{handle_field, p, set_str_field, string_map, vmx_of};
use crate::App;
use crate::palette::Pal;
use crate::review::chrome;
use crate::review::data::filter_review_files;
use crate::view::UI_SMALL;

const ROW_H: f32 = chrome::ROW_H;
const LIST_ROW_H: f32 = 28.0;
const MONO_COUNT: rune::TextStyle = rune::TextStyle::new(11.0, 450.0).mono().lh(15.0).features("'tnum' 1");

/// Backing target of a `FileTreeModel` handle.
#[derive(Clone)]
pub(super) enum TreeKind {
    Workspace { sid: String },
    Diff { sid: String },
    CustomDiff { id: u64 },
}

/// Builds a `FileTreeModel` JS handle for `kind`.
pub(super) fn make_model(ctx: &mut HostCtx<'_>, kind: TreeKind, root: Option<&str>) -> Val {
    let obj = ctx.new_object(12);
    match &kind {
        TreeKind::Workspace { sid } => {
            set_str_field(ctx, obj, "kind", "workspace");
            set_str_field(ctx, obj, "sessionId", sid);
            set_str_field(ctx, obj, "Root", root.unwrap_or_default());
        }
        TreeKind::Diff { sid } => {
            set_str_field(ctx, obj, "kind", "diff");
            set_str_field(ctx, obj, "sessionId", sid);
        }
        TreeKind::CustomDiff { id } => {
            set_str_field(ctx, obj, "kind", "custom-diff");
            set_str_field(ctx, obj, "sessionId", "");
            let k = ctx.key("customDiffId");
            ctx.obj_set(obj, k, Val::from(*id as i64));
        }
    }

    for (name, open) in [("Expand", true), ("Collapse", false)] {
        let k_kind = kind.clone();
        method(ctx, obj, name, move |ctx, args| {
            let path = arg_str(ctx, args, 0)?;
            let (sid, workspace) = match &k_kind {
                TreeKind::Workspace { sid } => (sid.clone(), true),
                TreeKind::Diff { sid } => (sid.clone(), false),
                TreeKind::CustomDiff { .. } => return Ok(Val::UNDEFINED),
            };
            with_app("FileTreeModel", |app| {
                app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                    tx.instant();
                    if workspace {
                        if s.kernel
                            .slots
                            .get(&crate::files::FILES)
                            .sessions
                            .get(&sid)
                            .is_some_and(|w| w.expanded_dirs.contains(&path))
                            != open
                        {
                            s.toggle_workspace_dir(&path);
                        }
                    } else {
                        s.expand_review_dir(&sid, &path, open);
                    }
                }));
                Ok(())
            })?;
            Ok(Val::UNDEFINED)
        });
    }

    let k_rev = kind.clone();
    method(ctx, obj, "Reveal", move |ctx, args| {
        let path = arg_str(ctx, args, 0)?;
        let (sid, workspace) = match &k_rev {
            TreeKind::Workspace { sid } => (sid.clone(), true),
            TreeKind::Diff { sid } => (sid.clone(), false),
            TreeKind::CustomDiff { .. } => return Ok(Val::UNDEFINED),
        };
        with_app("FileTreeModel.Reveal", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if workspace {
                    if let Some(w) = s.kernel.slots.get_mut(&crate::files::FILES).sessions.get_mut(&sid) {
                        let parts: Vec<&str> = path.split('/').collect();
                        (1..parts.len()).for_each(|i| {
                            w.expanded_dirs.insert(parts[..i].join("/"));
                        });
                        w.rebuild_tree();
                        w.tree.select(&path);
                    }
                } else if let Some(sr) = s.kernel.slots.get_mut(&crate::review::REVIEW).sessions.get_mut(&sid) {
                    sr.reveal_in_tree(&path, tx);
                    sr.stamp += 1;
                }
            }));
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });

    let k_ver = kind.clone();
    method(ctx, obj, "Version", move |ctx, _| {
        let ver = match &k_ver {
            TreeKind::CustomDiff { id } => {
                let owner = caller_plugin(ctx)?;
                let cid = *id;
                with_app("FileTreeModel.Version", |app| {
                    Ok((super::custom_diff::version_owned(app, &owner, cid) >> 11) as f64)
                })?
            }
            TreeKind::Workspace { sid } => with_app("FileTreeModel.Version", |app| {
                cx::read(Dep::FilesTree(sid.clone()));
                Ok((super::files::tree_version(app, sid) >> 11) as f64)
            })?,
            TreeKind::Diff { sid } => with_app("FileTreeModel.Version", |app| {
                cx::read(Dep::DiffTree(sid.clone()));
                Ok((super::diff::tree_version(app, sid) >> 11) as f64)
            })?,
        };
        Ok(Val::num(ver))
    });

    let k_find = kind.clone();
    method(ctx, obj, "Find", move |ctx, args| {
        let query = arg_str(ctx, args, 0)?;
        let found = match &k_find {
            TreeKind::CustomDiff { id } => {
                let owner = caller_plugin(ctx)?;
                let cid = *id;
                with_app("FileTreeModel.Find", |app| {
                    let Some(all) = super::custom_diff::file_paths_owned(app, &owner, cid) else {
                        return Ok(Vec::new());
                    };
                    cx::read(Dep::CustomDiff(cid));
                    Ok(filter_review_files(&all, &query))
                })?
            }
            TreeKind::Workspace { sid } => with_app("FileTreeModel.Find", |app| {
                cx::read(Dep::FilesTree(sid.clone()));
                Ok(app.filtered_files(sid, &query))
            })?,
            TreeKind::Diff { sid } => with_app("FileTreeModel.Find", |app| {
                cx::read(Dep::DiffTree(sid.clone()));
                Ok(app
                    .kernel
                    .slots
                    .get(&crate::review::REVIEW)
                    .sessions
                    .get(sid)
                    .map(|r| r.filtered_paths_cached(&query).0.to_vec())
                    .unwrap_or_default())
            })?,
        };
        let items: Vec<Val> = found.iter().map(|path| ctx.new_str(path)).collect();
        Ok(ctx.new_array_from(&items))
    });

    let k_refresh = kind.clone();
    method(ctx, obj, "Refresh", move |_, _| {
        if let TreeKind::Workspace { sid } = &k_refresh {
            let sid = sid.clone();
            with_app("FileTreeModel.Refresh", |app| {
                app.later(Box::new(move |s: &mut App, _: &mut Tx| {
                    s.refresh_workspace_tree(&sid, true);
                }));
                Ok(())
            })?;
        }
        Ok(Val::UNDEFINED)
    });

    for name in ["SetFilter", "Close"] {
        method(ctx, obj, name, |_, _| Ok(Val::UNDEFINED));
    }
    obj
}

fn caller_plugin(ctx: &HostCtx<'_>) -> JsResult<Rc<str>> {
    vmx_of(ctx)
        .map(|vmx| vmx.half.id.clone())
        .ok_or_else(|| JsError::runtime("the plugin host isn't set up"))
}

/// `ui.fileTree`.
pub fn view(a: &mut NodeArgs) -> Result<El, String> {
    cx::with_app(|app| {
        let pal = p(a);
        let sid = handle_field(a, "tree", "sessionId").ok_or("ui.fileTree needs a tree from DiffDocument:Tree or Workspace:OpenTree")?;
        let kinds = Rc::new(string_map(a.data("kinds")));
        let selected = a.string("selectedPath").map(str::to_owned);
        let highlighted = a.string("highlightedPath").map(str::to_owned);
        let filter = a.string("filter").unwrap_or_default().trim().to_owned();
        if handle_field(a, "tree", "kind").as_deref() == Some("custom-diff") {
            let owner = cx::rendering().unwrap_or_default();
            let cid = a
                .data("tree")
                .and_then(|d| d.get("customDiffId").as_i64().or_else(|| d.get("customDiffId").as_f64().map(|f| f as i64)))
                .and_then(|n| (n >= 1).then_some(n as u64))
                .unwrap_or(0);
            cx::read(Dep::CustomDiff(cid));
            let paths = super::custom_diff::file_paths(app, &owner, cid);
            let shown = if filter.is_empty() { paths } else { filter_review_files(&paths, &filter) };
            let pick = a.press_later("onSelect");
            let mut list = col().key(format!("custom-tree-{cid}")).w_full();
            for path in shown {
                let is_sel = selected.as_deref() == Some(path.as_str());
                let name = opencode_kit::path::basename(&path).to_owned();
                let mut r = row()
                    .key(format!("ct:{path}"))
                    .w_full()
                    .h(LIST_ROW_H)
                    .px(8.0)
                    .gap(6.0)
                    .center_y()
                    .radius(4.0)
                    .fill(if is_sel { pal.row_active } else { Color::TRANSPARENT })
                    .hover(pal.hover)
                    .child(icon(rune_theme_opencode::file_icons::file(&path), 14.0).color(pal.icon_muted))
                    .child(text(name).font(UI_SMALL).color(pal.text).truncate().grow(1.0).shrink().min_w(0.0));
                if let Some(cb) = &pick {
                    let cb = cb.clone();
                    let p_sel = path.clone();
                    r = r.on_press(move |s: &mut App, tx: &mut Tx| {
                        cb.run(s, tx, vec![("path", Data::String(p_sel.clone()))]);
                    });
                }
                list = list.child(r);
            }
            return Ok(list);
        }
        if handle_field(a, "tree", "kind").as_deref() == Some("workspace") {
            return Ok(workspace(app, &pal, a, &sid, kinds, selected, &filter));
        }
        let pick = a.press_later("onSelect");
        Ok(if filter.is_empty() { change_tree(app, &pal, &sid, kinds, selected, pick) } else { filtered(app, &pal, &sid, &filter, kinds, selected, highlighted, pick) })
    })
    .ok_or_else(|| "ui.fileTree draws only in a render".to_owned())?
}

/// A workspace's tree, or with `filter` the files the server and the tree find; with `narrow`,
/// the narrow Files view (its open files over the tree, or the open file).
fn workspace(app: &App, p: &Pal, a: &NodeArgs, sid: &str, kinds: Rc<HashMap<String, String>>, selected: Option<String>, filter: &str) -> El {
    if a.flag("narrow") {
        cx::read(Dep::Files(sid.to_owned()));
        let project = app.session(sid).map(|s| s.project.clone()).unwrap_or_default();
        let server = app.comment_server_for_session(sid);
        let notes: Rc<dyn crate::code_view::notes::LineNotes<App>> =
            crate::line_comments::host::Notes::new(server, sid, crate::line_comments::Surface::Files);
        return crate::files::narrow::view(app, p, sid, &project, a.number("width").unwrap_or(0.0) as f32, Some(notes));
    }
    cx::read(Dep::FilesTree(sid.to_owned()));
    let empty = crate::files::SessionFiles::default();
    let ws = app.kernel.slots.get(&crate::files::FILES).sessions.get(sid).unwrap_or(&empty);
    if !ws.tree_load.is_ready() {
        return crate::files::view::tree_status_view::<App>(p, sid, ws.tree_load);
    }
    if filter.is_empty() {
        // Probe installed external apps off-thread as soon as the tree mounts, matching
        // Desktop's `PierreFileTree` (`pierre-tree.tsx:162` -> `open-in-app.tsx:86-89`), so
        // the first right-click already lists VS Code, PowerShell, etc.
        #[cfg(not(target_arch = "wasm32"))]
        if app.can_open_in() {
            let _ = app.kernel.slots.get(&crate::open_in::OPEN_IN).options();
        }
        // The visible ids in order, not their count alone: a rename in place, or a file added
        // as another goes, gives the tree's virtual rows a new version too.
        let (_, ids_ver) = ws.visible_tree_rows();
        let tree_hash = {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let mut expanded_xor = 0u64;
            for dir in &ws.expanded_dirs {
                let mut h = DefaultHasher::new();
                dir.hash(&mut h);
                expanded_xor ^= h.finish();
            }
            let mut kinds_xor = 0u64;
            for (k, v) in kinds.iter() {
                let mut h = DefaultHasher::new();
                (k, v).hash(&mut h);
                kinds_xor ^= h.finish();
            }
            (
                ids_ver,
                ws.tree.visible_len(),
                ws.known_files.len(),
                ws.known_dirs.len(),
                ws.expanded_dirs.len(),
                expanded_xor,
                kinds.len(),
                kinds_xor,
            )
        };
        let width_bits = crate::files::view::tree_width_bits("files-tree", sid);
        return rune::memo(
            "files-workspace-tree",
            (p.theme, p.generation, p.dark, opencode_i18n::locale().id(), session_view::scroller::device_scale().to_bits(), sid, selected.as_deref(), tree_hash, width_bits),
            || crate::files::view::workspace_tree_view::<App>(p, sid, ws, selected.as_deref(), Some(kinds)),
        );
    }
    if ws.search.asked() != Some(filter) {
        let (id, q) = (sid.to_owned(), filter.to_owned());
        app.later(Box::new(move |s: &mut App, _: &mut Tx| s.request_file_search(&id, &q)));
    }
    crate::files::view::filtered_files_view(app, p, sid, selected.as_deref(), filter, Some(kinds))
}

/// The change letter of `kind` (`add`, `del`, `mix`) at a row's end.
fn letter(p: &Pal, kind: &str) -> Option<El> {
    let status = match kind {
        "add" => FileStatus::Added,
        "del" => FileStatus::Deleted,
        "mix" => FileStatus::Modified,
        _ => return None,
    };
    Some(chrome::change_letter(p, status))
}

fn picked(row: El, pick: &Option<Press>, path: &str) -> El {
    match pick {
        Some(press) => press.attach(row, vec![("path", Data::String(path.to_owned()))]),
        None => row,
    }
}

fn change_tree(app: &App, p: &Pal, sid: &str, kinds: Rc<HashMap<String, String>>, selected: Option<String>, pick: Option<Press>) -> El {
    #[cfg(not(target_arch = "wasm32"))]
    if app.can_open_in() {
        let _ = app.kernel.slots.get(&crate::open_in::OPEN_IN).options();
    }
    let review = app.kernel.slots.get(&crate::review::REVIEW).sessions.get(sid);
    let count = review.map_or(0, |r| r.tree.visible_len());
    let version = review.map_or(0, crate::review::SessionReview::tree_visible_ids_version);
    let (sid_keys, sid_rows) = (sid.to_owned(), sid.to_owned());
    let pal = *p;
    let selected = Rc::new(selected);
    let list = col()
        .key("review-tree-rows")
        .w_full()
        .px(8.0)
        .pb(8.0)
        .growth(GrowthSpec::default())
        .role("tree")
        .label_static(opencode_i18n::t!("settings.timeline.row.turnDiffs.title"))
        // One Tab stop; Up and Down move through the rows, Right and Left open, close, step in and out.
        .focus_group()
        .on_key({
            let sid = sid.to_owned();
            move |s: &mut App, ev: &rune::KeyEvent, tx: &mut Tx| change_tree_key(s, &sid, ev, tx)
        })
        .virtual_rows_key_with(
            count,
            ROW_H,
            move |s: &App, i, emit| {
                match s.kernel.slots.get(&crate::review::REVIEW).sessions.get(&sid_keys).and_then(|r| r.tree.row(i)) {
                    Some((_, tr)) => opencode_ui::virtual_key::emit_prefixed_key("rt:", tr.id, emit),
                    None => emit("rt:empty"),
                }
            },
            move |s: &App, i| {
                let Some((node, tr)) = s.kernel.slots.get(&crate::review::REVIEW).sessions.get(&sid_rows).and_then(|r| r.tree.row(i)) else { return el().h(ROW_H) };
                let (id, dir) = (tr.id.to_owned(), node.dir);
                let glyph = (!dir).then(|| tree_icons::file(node.name.as_str()));
                let on = selected.as_deref() == Some(tr.id);
                let sr = &s.kernel.slots.get(&crate::review::REVIEW).sessions[&sid_rows];
                // Review uses the same `@pierre/trees` component (`12px`, weight `500`) as Files
                // (`packages/gui-plugins/src/review/panel.tsx:473`, `file/pierre-tree.tsx:37, 79`).
                let row = chrome::tree_row_in(&pal, node.name.as_str(), tr.depth, dir.then(|| sr.tree.is_expanded(tr.id)), glyph, on, chrome::PIERRE)
                    .position_in_set(i + 1, count)
                    .children((!dir).then(|| kinds.get(tr.id).and_then(|k| letter(&pal, k).map(|l| l.ml(6.0)))).flatten())
                    .children(sr.folder_label(tr.id).map(|label| text(label).font(MONO_COUNT).color(pal.faint).ml(6.0)));
                let row = if dir {
                    let sid = sid_rows.clone();
                    row.on_press(move |s: &mut App, tx: &mut Tx| {
                        tx.instant();
                        if let Some(open) = s.kernel.slots.get(&crate::review::REVIEW).sessions.get(&sid).map(|sr| sr.tree.is_expanded(&id)) {
                            s.expand_review_dir(&sid, &id, !open);
                        }
                    })
                } else {
                    picked(row, &pick, tr.id)
                };
                crate::open_in::context(row, tr.id.to_owned())
            },
        )
        .virtual_rows_version(version);
    let list = crate::files::view::attach_tree_width::<App>("review-tree", sid, version, list);
    // Desktop's Pierre tree scrolls itself on both axes, with its own bar (`session-review-v2.css:213-220`;
    // `--trees-fg` muted on `bg-base`, `gui-plugins/src/file/pierre-tree.tsx:36-50`).
    crate::files::view::tree_scroll::<App>(p, "review-tree", sid, list)
}

/// The change tree's Right, Left, PageUp and PageDown, as the Files tree's (`files::view::tree_key`).
fn change_tree_key(s: &mut App, sid: &str, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
    if ev.mods != rune::Mods::default() { return false; }
    if matches!(ev.key, rune::Key::PageUp | rune::Key::PageDown)
        && tx.focused().is_some_and(|k| k.starts_with("rt:"))
    {
        crate::files::view::page_tree(tx, "review-tree", sid, if ev.key == rune::Key::PageDown { 1 } else { -1 });
        return true;
    }
    let right = matches!(ev.key, rune::Key::Right);
    if !(right || matches!(ev.key, rune::Key::Left)) { return false; }
    let Some(id) = tx.focused().and_then(|k| k.strip_prefix("rt:")).map(str::to_owned) else { return false };
    let Some(sr) = s.kernel.slots.get(&crate::review::REVIEW).sessions.get(sid) else { return false };
    let dir = sr.tree.get(&id).is_some_and(|n| n.dir);
    let open = sr.tree.is_expanded(&id);
    match (right, dir, open) {
        (true, true, false) | (false, true, true) => {
            s.expand_review_dir(sid, &id, !open);
        }
        (true, true, true) => match sr.tree.children(Some(&id)).next().map(str::to_owned) {
            Some(child) => tx.focus(format!("rt:{child}"), true),
            None => return false,
        },
        (false, _, _) => match sr.tree.parent(&id).map(str::to_owned) {
            Some(parent) => tx.focus(format!("rt:{parent}"), true),
            None => return false,
        },
        (true, false, _) => return false,
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn filtered(app: &App, p: &Pal, sid: &str, query: &str, _kinds: Rc<HashMap<String, String>>, selected: Option<String>, highlighted: Option<String>, pick: Option<Press>) -> El {
    let Some((found, version)) = app
        .kernel
        .slots
        .get(&crate::review::REVIEW)
        .sessions
        .get(sid)
        .map(|r| r.filtered_paths_cached(query))
        .filter(|(list, _)| !list.is_empty())
    else {
        return col().key("review-filter-empty").w_full().grow(1.0).px(10.0).pt(8.0).child(text(opencode_i18n::t!("rune.files.noMatches")).font(UI_SMALL).color(p.muted));
    };
    let effective_highlight = highlighted
        .or_else(|| {
            app.kernel
                .slots
                .get(&crate::review::REVIEW)
                .sessions
                .get(sid)
                .and_then(|sr| sr.highlighted_filter_path.clone())
        })
        .filter(|h| found.iter().any(|p| p == h));
    let keys = Rc::clone(&found);
    let sid_rows = sid.to_owned();
    let pal = *p;
    let list = col().key("review-filter-rows").w_full().px(4.0).pb(8.0).growth(GrowthSpec::default()).role("listbox").label_static(opencode_i18n::t!("settings.timeline.row.turnDiffs.title")).virtual_rows_key_with(
        found.len(),
        LIST_ROW_H,
        move |_s: &App, i, emit| opencode_ui::virtual_key::emit_prefixed_key("rf:", &keys[i], emit),
        move |s: &App, i| {
            let path = &found[i];
            let meta = s.kernel.slots.get(&crate::review::REVIEW).sessions.get(&sid_rows).and_then(|sr| sr.meta.iter().find(|m| &m.path == path));
            let is_highlighted = effective_highlight.as_deref().map_or(i == 0, |h| h == path);
            let on = selected.as_deref() == Some(path.as_str()) || is_highlighted;
            let (dir, name) = (Some(opencode_kit::path::parent(path)).filter(|d| !d.is_empty()), opencode_kit::path::basename(path));
            let t = tree_icons::file(name);
            let mut r = row()
                .w_full()
                .h(LIST_ROW_H)
                .px(6.0)
                .gap(5.0)
                .center_y()
                .radius(5.0)
                .fill(if on { pal.row_active } else { Color::TRANSPARENT })
                .hover(pal.hover)
                .hover_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
                .role("option")
                .checked(is_highlighted)
                .child(icon(t.icon(), 16.0).color(if on { t.color(pal.dark) } else { pal.icon_muted }))
                .child(text(opencode_ui::one_line::one_line(name).into_owned()).font(UI_SMALL).color(pal.text).shrink().min_w(0.0).truncate_fade());
            r = match dir {
                Some(d) => r.child(text(opencode_ui::one_line::one_line(d).into_owned()).font(UI_SMALL).color(pal.faint).grow(1.0).shrink().min_w(0.0).truncate_fade()),
                None => r.child(el().grow(1.0)),
            };
            if let Some(m) = meta {
                r = r.child(counts(&pal, m.additions, m.deletions));
            }
            crate::open_in::context(picked(r, &pick, path), path.clone())
        },
    ).virtual_rows_version(version);
    // The filter's rows in the same Pierre tree as the folders, with its bar.
    crate::files::view::tree_scroll::<App>(p, "review-filter-scroll", sid, list)
}

fn counts(p: &Pal, adds: u32, dels: u32) -> El {
    let mut r = row().key("stats").gap(4.0).center_y();
    if adds > 0 {
        r = r.child(rune::el::text_fmt(format_args!("+{adds}")).dir(rune::Direction::Ltr).font(MONO_COUNT).color(p.success));
    }
    if dels > 0 {
        r = r.child(rune::el::text_fmt(format_args!("\u{2212}{dels}")).font(MONO_COUNT).color(p.danger));
    }
    r
}
