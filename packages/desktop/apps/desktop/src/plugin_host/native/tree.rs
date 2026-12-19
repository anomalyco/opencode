//! `FileTreeModel` and `ui.fileTree`: the panels' file tree (`file-tree-v2`, Desktop's Pierre
//! tree), drawn from the engine's tree model. A `diff` model is a session's changed files, every
//! folder open until the user shuts it; its `filter` shows the files that match as a flat list
//! (`FileTree.List`). Rows are 28 tall, a level 22 in; a file's row runs the plugin's `onSelect`,
//! a folder's opens or shuts, and a secondary click offers the apps that open the path.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use rustc_hash::FxHashMap;

use opencode_plugin_runtime::js::{HostCtx, JsError, JsResult, Val, arg_str, method};
use rune::{Color, El, GrowthSpec, Tx, col, el, icon, row, text};
use rune_kit::diff::FileStatus;
use rune_psychoscript::{Data, NodeArgs};
use rune_theme_opencode::tree_icons;

use super::super::cx::{self, Dep};
use super::super::services::with_app;
use super::diff::{session_review, with_review_mut};
use super::{handle_field, p, set_str_field, string_map, vmx_of};
use crate::App;
use crate::palette::Pal;
use crate::review::chrome;
use crate::view::UI_SMALL;

const ROW_H: f32 = chrome::ROW_H;
const LIST_ROW_H: f32 = 28.0;
const MONO_COUNT: rune::TextStyle = rune::TextStyle::new(11.0, 450.0).mono().lh(15.0).features("'tnum' 1");

static NEXT_TREE_HANDLE: AtomicU64 = AtomicU64::new(1);

/// Per-handle active filter state for `FileTreeModel.SetFilter`.
///
/// Populated lazily only when a handle carries a non-empty filter so ephemeral handles created on
/// each render (such as `DiffDocument.Tree()` or `Workspace.OpenTree()`) never allocate host state
/// or consume entries against the cap.
#[derive(Default)]
pub struct TreeHandleState {
    pub owner: String,
    pub vm: Option<u64>,
    pub filter: String,
}

/// Maximum concurrent non-empty `FileTreeModel.SetFilter` entries retained per live plugin VM.
///
/// Follows the non-evicting per-plugin cap convention in `plugin_host` (e.g. `services/ui.rs`):
/// once full, new distinct filter entries are ignored rather than silently dropping active filters.
const MAX_ACTIVE_TREE_FILTERS_PER_VM: usize = 1024;

/// Compact set of explicitly closed `FileTreeModel` handle IDs for a single plugin VM.
///
/// Adjacent IDs coalesce into inclusive `[start, end]` ranges so repeated open/close sequences
/// stay O(1) in memory while preserving exact membership (never reopening a closed handle and
/// never closing an older handle left open out of order) until [`reap_plugin`] tears down the VM.
#[derive(Default)]
struct ClosedHandles {
    ranges: BTreeMap<u64, u64>,
}

impl ClosedHandles {
    fn contains(&self, id: u64) -> bool {
        self.ranges.range(..=id).next_back().is_some_and(|(_, &end)| id <= end)
    }

    fn insert(&mut self, id: u64) {
        if self.contains(id) {
            return;
        }
        let prev_start = id.checked_sub(1).and_then(|prev| {
            self.ranges
                .range(..=prev)
                .next_back()
                .filter(|&(_, &end)| end == prev)
                .map(|(&start, _)| start)
        });
        let next_end = id.checked_add(1).and_then(|next| self.ranges.remove(&next));
        self.ranges.insert(prev_start.unwrap_or(id), next_end.unwrap_or(id));
    }

    fn estimated_bytes(&self) -> usize {
        self.ranges.len().saturating_mul(std::mem::size_of::<(u64, u64)>() * 2)
    }
}

fn caller_owner(ctx: &HostCtx<'_>) -> Option<(String, u64, u64)> {
    let vmx = vmx_of(ctx)?;
    let vm = vmx.vm.get();
    (vm != 0).then(|| (vmx.half.id.to_string(), vmx.half.instance_id, vm))
}

fn is_owner_vm_live(app: &App, plugin: &str, half_instance: u64, vm: u64) -> bool {
    rune::Tracked::untracked(&app.plugins).list.iter().any(|pl| {
        pl.half.id.as_ref() == plugin
            && pl.half.instance_id == half_instance
            && pl.running()
            && pl.adopted_script().is_some_and(|sc| sc.vm_id() == Some(vm))
    })
}

fn active_count_for_vm(map: &FxHashMap<u64, TreeHandleState>, owner: &str, vm: u64) -> usize {
    map.values().filter(|st| st.vm == Some(vm) && st.owner == owner).count()
}

fn is_reaped_vm(owner: &str, vm: Option<u64>, plugin: &str, keep_vm: Option<u64>) -> bool {
    owner == plugin && keep_vm.is_none_or(|k| vm != Some(k))
}

pub fn reap_plugin(app: &mut App, plugin: &str, keep_vm: Option<u64>) {
    let has_match = app.kernel.slots.try_untracked(&PLUGIN_TREE_HANDLES).is_some_and(|slot| {
        slot.handles.borrow().values().any(|v| is_reaped_vm(&v.owner, v.vm, plugin, keep_vm))
            || slot.closed.keys().any(|(owner, vm)| is_reaped_vm(owner, Some(*vm), plugin, keep_vm))
    });
    if !has_match {
        return;
    }
    let Some(slot) = app.kernel.slots.try_get_mut(&PLUGIN_TREE_HANDLES) else { return };
    let handles = slot.handles.get_mut();
    handles.retain(|_, v| !is_reaped_vm(&v.owner, v.vm, plugin, keep_vm));
    if handles.is_empty() {
        handles.shrink_to_fit();
    }
    slot.closed.retain(|(owner, vm), _| !is_reaped_vm(owner, Some(*vm), plugin, keep_vm));
    if slot.closed.is_empty() {
        slot.closed.shrink_to_fit();
    }
}

pub fn estimated_bytes(app: &App) -> usize {
    let Some(slot) = app.kernel.slots.try_untracked(&PLUGIN_TREE_HANDLES) else { return 0 };
    let map = slot.handles.borrow();
    let mut total = map.capacity().saturating_mul(std::mem::size_of::<u64>() + std::mem::size_of::<TreeHandleState>() + 1);
    for st in map.values() {
        total = total.saturating_add(st.owner.capacity()).saturating_add(st.filter.capacity());
    }
    total = total.saturating_add(slot.closed.capacity().saturating_mul(
        std::mem::size_of::<(String, u64)>() + std::mem::size_of::<ClosedHandles>() + 1,
    ));
    for ((owner, _), set) in &slot.closed {
        total = total.saturating_add(owner.capacity()).saturating_add(set.estimated_bytes());
    }
    total
}

/// Per-window slot holding `FileTreeModel` active filter and closed state (zero `struct App` fields).
#[derive(Default)]
pub struct PluginTreeHandles {
    pub handles: RefCell<FxHashMap<u64, TreeHandleState>>,
    closed: FxHashMap<(String, u64), ClosedHandles>,
}

impl PluginTreeHandles {
    fn is_closed(&self, id: u64) -> bool {
        self.closed.values().any(|set| set.contains(id))
    }
}

/// Kernel slot storing per-handle `FileTreeModel` filter and closed state.
pub static PLUGIN_TREE_HANDLES: opencode_kernel::Slot<PluginTreeHandles> = opencode_kernel::Slot::new();

/// Backing target of a `FileTreeModel` handle.
#[derive(Clone)]
pub(super) enum TreeKind {
    Workspace { sid: String },
    Diff { sid: String },
    CustomDiff { id: u64 },
}

/// Builds a `FileTreeModel` JS handle for `kind`.
pub(super) fn make_model(ctx: &mut HostCtx<'_>, kind: TreeKind, root: Option<&str>) -> Val {
    let handle_id = NEXT_TREE_HANDLE.fetch_add(1, Ordering::Relaxed);
    let obj = ctx.new_object(14);
    let hk = ctx.key("handleId");
    ctx.obj_set(obj, hk, Val::from(handle_id as i64));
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
                        crate::files::split::tree_expand_workspace(s, &sid, &path, open);
                    } else {
                        s.expand_review_dir(&sid, &path, open);
                    }
                }));
                Ok(())
            })?;
            Ok(Val::UNDEFINED)
        });
    }

    // The review tree's root ordering (`"main-first"` | `"name"`), set from the panel's sort menu.
    let k_sort = kind.clone();
    method(ctx, obj, "SetRootSort", move |ctx, args| {
        let sort = arg_str(ctx, args, 0)?.to_owned();
        let TreeKind::Diff { sid } = &k_sort else { return Ok(Val::UNDEFINED) };
        let sid = sid.clone();
        with_app("FileTreeModel", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                crate::review::set_root_sort(s, &sid, &sort);
            }));
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });

    // Whether the review tree's root folders are all expanded ("expand") or not ("collapse"),
    // so the panel's expand/collapse-all control reflects the panel state on open.
    let k_mode = kind.clone();
    method(ctx, obj, "RootsMode", move |ctx, _| {
        let mode = match &k_mode {
            TreeKind::Diff { sid } => with_app("FileTreeModel.RootsMode", |app| {
                cx::read(Dep::DiffTree(sid.clone()));
                let expanded = session_review(app, sid).is_some_and(|sr| {
                    let roots: Vec<&str> = sr.tree.children(None).filter(|id| id.starts_with('@')).collect();
                    roots.is_empty() || roots.iter().all(|id| sr.tree.is_expanded(id))
                });
                Ok(if expanded { "expand" } else { "collapse" }.to_owned())
            })?,
            TreeKind::Workspace { .. } | TreeKind::CustomDiff { .. } => "expand".to_owned(),
        };
        Ok(ctx.new_str(&mode))
    });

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
                crate::files::split::tree_reveal(s, &sid, &path, workspace, tx);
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
                    Ok(crate::files::split::ready_module(app)
                        .map_or_else(Vec::new, |m| (m.tree_filter_paths)(&all, &query)))
                })?
            }
            TreeKind::Workspace { sid } => with_app("FileTreeModel.Find", |app| {
                cx::read(Dep::FilesTree(sid.clone()));
                Ok(app.filtered_files(sid, &query))
            })?,
            TreeKind::Diff { sid } => with_app("FileTreeModel.Find", |app| {
                cx::read(Dep::DiffTree(sid.clone()));
                Ok(crate::files::split::ready_module(app)
                    .map_or_else(Vec::new, |m| (m.diff_filtered_paths)(app, sid, &query)))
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

    method(ctx, obj, "SetFilter", move |ctx, args| {
        let query = arg_str(ctx, args, 0).unwrap_or_default();
        let Some((owner, half_instance, vm)) = caller_owner(ctx) else {
            return Ok(Val::UNDEFINED);
        };
        let _ok = with_app("FileTreeModel.SetFilter", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if !is_owner_vm_live(s, &owner, half_instance, vm) {
                    return;
                }
                let no_op = s.kernel.slots.try_untracked(&PLUGIN_TREE_HANDLES).is_none_or(|slot| {
                    if slot.is_closed(handle_id) {
                        return true;
                    }
                    let map = slot.handles.borrow();
                    match map.get(&handle_id) {
                        Some(entry) => entry.filter == query,
                        None => {
                            query.is_empty()
                                || (map.len() >= MAX_ACTIVE_TREE_FILTERS_PER_VM
                                    && active_count_for_vm(&map, &owner, vm)
                                        >= MAX_ACTIVE_TREE_FILTERS_PER_VM)
                        }
                    }
                });
                if no_op {
                    return;
                }
                let Some(slot) = s.kernel.slots.try_get_mut(&PLUGIN_TREE_HANDLES) else { return };
                let map = slot.handles.get_mut();
                if query.is_empty() {
                    map.remove(&handle_id);
                    if map.is_empty() {
                        map.shrink_to_fit();
                    }
                } else if let Some(entry) = map.get_mut(&handle_id) {
                    entry.filter = query;
                } else {
                    map.insert(handle_id, TreeHandleState { owner, vm: Some(vm), filter: query });
                }
                tx.instant();
                crate::plugin_host::bump();
            }));
            Ok(())
        });
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Close", move |ctx, _| {
        let Some((owner, half_instance, vm)) = caller_owner(ctx) else {
            return Ok(Val::UNDEFINED);
        };
        let _ok = with_app("FileTreeModel.Close", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if !is_owner_vm_live(s, &owner, half_instance, vm) {
                    return;
                }
                let already_closed = s
                    .kernel
                    .slots
                    .try_untracked(&PLUGIN_TREE_HANDLES)
                    .is_none_or(|slot| slot.is_closed(handle_id));
                if already_closed {
                    return;
                }
                let Some(slot) = s.kernel.slots.try_get_mut(&PLUGIN_TREE_HANDLES) else { return };
                let handles = slot.handles.get_mut();
                handles.remove(&handle_id);
                if handles.is_empty() {
                    handles.shrink_to_fit();
                }
                slot.closed.entry((owner, vm)).or_default().insert(handle_id);
                tx.instant();
                crate::plugin_host::bump();
            }));
            Ok(())
        });
        Ok(Val::UNDEFINED)
    });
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
        let handle_id = a
            .data("tree")
            .and_then(|d| d.get("handleId").as_i64())
            .and_then(|n| u64::try_from(n).ok());
        let handle_filter = if let Some(id) = handle_id
            && let Some(slot) = app.kernel.slots.try_get(&PLUGIN_TREE_HANDLES)
        {
            if slot.is_closed(id) {
                return Ok(el());
            }
            slot.handles.borrow().get(&id).map(|st| st.filter.clone())
        } else {
            None
        };
        let filter = match a.string("filter") {
            Some(f) => f.trim().to_owned(),
            None => handle_filter.map_or_else(String::new, |f| f.trim().to_owned()),
        };
        if handle_field(a, "tree", "kind").as_deref() == Some("custom-diff") {
            let owner = cx::rendering().unwrap_or_default();
            let cid = a
                .data("tree")
                .and_then(|d| d.get("customDiffId").as_i64().or_else(|| d.get("customDiffId").as_f64().map(|f| f as i64)))
                .and_then(|n| (n >= 1).then_some(n as u64))
                .unwrap_or(0);
            cx::read(Dep::CustomDiff(cid));
            let paths = super::custom_diff::file_paths(app, &owner, cid);
            let shown = if filter.is_empty() {
                paths
            } else {
                crate::files::split::ready_module(app).map_or_else(Vec::new, |m| (m.tree_filter_paths)(&paths, &filter))
            };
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
        let is_workspace = handle_field(a, "tree", "kind").as_deref() == Some("workspace");
        let narrow = a.flag("narrow");
        let width = a.number("width").unwrap_or(0.0) as f32;
        if is_workspace {
            if narrow { cx::read(Dep::Files(sid.clone())); }
            cx::read(Dep::FilesTreeView(sid.clone()));
        }
        let pick = a.press_later("onSelect").map(|press| {
            Rc::new(move |r: El, path: String| press.attach(r, vec![("path", Data::String(path))]))
                as crate::files::split::TreePickAttach
        });
        let args = crate::files::split::FileTreeArgs {
            sid: sid.clone(),
            workspace: is_workspace,
            narrow,
            width,
            kinds,
            selected,
            highlighted,
            filter,
            pick,
        };
        crate::files::split::request_load_from_render(app, false);
        let key = if is_workspace { format!("files-tree-split-{sid}") } else { format!("review-tree-split-{sid}") };
        Ok(crate::files::split::render_lazy(app, &pal, &key, "Files", true, |m| (m.tree_view)(app, &pal, args)))
    })
    .ok_or_else(|| "ui.fileTree draws only in a render".to_owned())?
}

pub(crate) fn expand_workspace_impl(s: &mut App, sid: &str, path: &str, open: bool) {
    if s.kernel.slots.get(&crate::files::FILES).sessions.get(sid).is_some_and(|w| w.expanded_dirs.contains(path)) != open {
        crate::files::ops::toggle_workspace_dir_in(s, sid, path);
    }
}

pub(crate) fn reveal_impl(s: &mut App, sid: &str, path: &str, workspace: bool, tx: &mut Tx) {
    if workspace {
        if let Some(w) = s.kernel.slots.get_mut(&crate::files::FILES).sessions.get_mut(sid) {
            let parts: Vec<&str> = path.split('/').collect();
            (1..parts.len()).for_each(|i| { w.expanded_dirs.insert(parts[..i].join("/")); });
            w.rebuild_tree();
            w.tree.select(path);
        }
    } else {
        with_review_mut(s, sid, |sr| { sr.reveal_in_tree(path, tx); sr.stamp += 1; });
    }
}

pub(crate) fn view_impl(app: &App, p: &Pal, args: crate::files::split::FileTreeArgs) -> El {
    if args.workspace {
        return workspace(app, p, &args.sid, args.narrow, args.width, args.kinds, args.selected, &args.filter, args.pick);
    }
    if args.filter.is_empty() {
        change_tree(app, p, &args.sid, args.kinds, args.selected, args.pick)
    } else {
        filtered(app, p, &args.sid, &args.filter, args.kinds, args.selected, args.highlighted, args.pick)
    }
}

fn queue_clear_deferred(app: &App, sid: &str, expected: &str) {
    let (id, q) = (sid.to_owned(), expected.to_owned());
    app.later(Box::new(move |s: &mut App, _: &mut Tx| {
        if s.kernel.slots.try_untracked(&crate::files::FILES).is_some_and(|f| f.has_deferred_search(&id, &q)) {
            s.kernel.slots.get_mut(&crate::files::FILES).clear_deferred_search_if(&id, &q);
        }
    }));
}

#[allow(clippy::too_many_arguments)]
fn workspace(app: &App, p: &Pal, sid: &str, narrow: bool, width: f32, kinds: Rc<HashMap<String, String>>, selected: Option<String>, filter: &str, pick: Option<crate::files::split::TreePickAttach>) -> El {
    if narrow {
        let project = app.session(sid).map(|s| s.project.clone()).unwrap_or_default();
        let server = app.comment_server_for_session(sid);
        let notes: Rc<dyn crate::code_view::notes::LineNotes<App>> =
            crate::line_comments::host::Notes::new(server, sid, crate::line_comments::Surface::Files);
        return crate::files::narrow::view(app, p, sid, &project, width, Some(notes));
    }
    let ws = app.kernel.slots.get(&crate::files::FILES).session_or_empty(sid);
    super::files::queue_tree_load_if_needed(app, sid);
    if !ws.tree_load.is_ready() {
        return crate::files::view::tree_status_view::<App>(p, sid, ws.tree_load);
    }
    let deferred_q = app.kernel.slots.untracked(&crate::files::FILES).deferred_search_query(sid);
    if filter.is_empty() {
        if let Some(expected) = deferred_q {
            queue_clear_deferred(app, sid, expected);
        }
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
            (p.theme, p.generation, p.dark, opencode_i18n::locale().id(), session_view::scroller::device_scale().to_bits(), sid, selected.as_deref(), tree_hash, width_bits, pick.is_some()),
            || crate::files::view::workspace_tree_view_with_pick::<App>(p, sid, ws, selected.as_deref(), Some(kinds), pick),
        );
    }
    let trimmed = filter.trim();
    if trimmed.is_empty() || ws.search.asked() == Some(trimmed) {
        if let Some(expected) = deferred_q {
            queue_clear_deferred(app, sid, expected);
        }
    } else if deferred_q != Some(trimmed) {
        let (id, q) = (sid.to_owned(), trimmed.to_owned());
        let route_driven = app.active_session_id() == Some(sid);
        app.later(Box::new(move |s: &mut App, _: &mut Tx| {
            if route_driven {
                crate::files::ops::request_tree_file_search(s, &id, &q);
            } else {
                s.request_file_search(&id, &q);
            }
        }));
    }
    crate::files::view::filtered_files_view_with_pick(app, p, sid, selected.as_deref(), filter, Some(kinds), pick)
}

fn kind_status(kind: &str) -> Option<FileStatus> {
    match kind {
        "add" => Some(FileStatus::Added),
        "del" => Some(FileStatus::Deleted),
        "mix" => Some(FileStatus::Modified),
        _ => None,
    }
}

fn picked(row: El, pick: &Option<crate::files::split::TreePickAttach>, path: &str) -> El {
    match pick {
        Some(attach) => attach(row, path.to_owned()),
        None => row,
    }
}

fn change_tree(app: &App, p: &Pal, sid: &str, kinds: Rc<HashMap<String, String>>, selected: Option<String>, pick: Option<crate::files::split::TreePickAttach>) -> El {
    #[cfg(not(target_arch = "wasm32"))]
    if app.can_open_in() {
        let _ = app.kernel.slots.get(&crate::open_in::OPEN_IN).options();
    }
    let review = session_review(app, sid);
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
                match session_review(s, &sid_keys).and_then(|r| r.tree.row(i)) {
                    Some((_, tr)) => opencode_ui::virtual_key::emit_prefixed_key("rt:", tr.id, emit),
                    None => emit("rt:empty"),
                }
            },
            move |s: &App, i| {
                let Some(sr) = session_review(s, &sid_rows) else { return el().h(ROW_H) };
                let Some((node, tr)) = sr.tree.row(i) else { return el().h(ROW_H) };
                let (id, dir) = (tr.id.to_owned(), node.dir);
                let glyph = (!dir).then(|| tree_icons::file(node.name.as_str()));
                let on = selected.as_deref() == Some(tr.id);
                // Root folder rows (`@<root>` ids, bare names shown) draw in the base text colour
                // so a multi-root tree's roots read apart from the rows inside them.
                let strong = dir && tr.depth == 0 && id.starts_with('@');
                // Review uses the same `@pierre/trees` component (`12px`, weight `500`) as Files
                // (`packages/gui-plugins/src/review/panel.tsx:473`, `file/pierre-tree.tsx:37, 79`).
                let status = (!dir).then(|| kinds.get(tr.id).and_then(|k| kind_status(k))).flatten();
                let mut row = chrome::tree_row_in(&pal, node.name.as_str(), tr.depth, dir.then(|| sr.tree.is_expanded(tr.id)), glyph, on, chrome::PIERRE, strong)
                    .position_in_set(i + 1, count)
                    .children(status.map(|st| chrome::change_letter(&pal, st).ml(6.0)))
                    .children(sr.folder_label(tr.id).map(|label| text(label).font(MONO_COUNT).color(pal.faint).ml(6.0)));
                if let Some(st) = status {
                    row = row.label(format!("{}, {}", node.name, chrome::status_label(st)));
                }
                let row = if dir {
                    let sid = sid_rows.clone();
                    row.on_press(move |s: &mut App, tx: &mut Tx| {
                        tx.instant();
                        if let Some(open) = session_review(s, &sid).map(|sr| sr.tree.is_expanded(&id)) {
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
    let Some(sr) = session_review(s, sid) else { return false };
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
fn filtered(app: &App, p: &Pal, sid: &str, query: &str, _kinds: Rc<HashMap<String, String>>, selected: Option<String>, highlighted: Option<String>, pick: Option<crate::files::split::TreePickAttach>) -> El {
    let Some((found, version)) = session_review(app, sid)
        .map(|r| r.filtered_paths_cached(query))
        .filter(|(list, _)| !list.is_empty())
    else {
        return col().key("review-filter-empty").w_full().grow(1.0).px(10.0).pt(8.0).child(text(opencode_i18n::t!("rune.files.noMatches")).font(UI_SMALL).color(p.muted));
    };
    let effective_highlight = highlighted
        .or_else(|| session_review(app, sid).and_then(|sr| sr.highlighted_filter_path.clone()))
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
            let meta = session_review(s, &sid_rows).and_then(|sr| sr.meta.iter().find(|m| &m.path == path));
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
                .role("option")
                .checked(is_highlighted)
                .focus_selected(is_highlighted)
                .position_in_set(i + 1, found.len())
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
        let s = format!("+{adds}");
        let len = s.len();
        let spoken = format!("{adds} {}", opencode_i18n::t!("ui.sessionReview.change.added"));
        r = r.child(text(s).dir(rune::Direction::Ltr).font(MONO_COUNT).color(p.success).a11y_replace(0..len, spoken));
    }
    if dels > 0 {
        let s = format!("\u{2212}{dels}");
        let len = s.len();
        let spoken = format!("{dels} {}", opencode_i18n::t!("ui.sessionReview.change.removed"));
        r = r.child(text(s).font(MONO_COUNT).color(p.danger).a11y_replace(0..len, spoken));
    }
    r
}
