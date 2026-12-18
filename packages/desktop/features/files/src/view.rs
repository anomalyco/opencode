//! The Files panel's tree (`SessionFileBrowserTab`'s sidebar): the workspace's folders, or the
//! files a filter finds. The file plugin places it (`ui.fileTree`); the narrow Files view
//! draws it under its own filter.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use opencode_ui::keymap::Bind;
use opencode_ui::panel_chrome as chrome;
use opencode_ui::popup::{Item, Menu};
use rune::{El, GrowthSpec, KeyEvent, PointerPress, TextEdit, Tx, col, el, text};
use rune_kit::diff::FileStatus;
use rune_theme_opencode::icons as ic;
use rune_theme_opencode::tree_icons;
use opencode_ui::palette::Pal;
use opencode_ui::style::{UI_MED, UI_SMALL};

use crate::{FilesHost, SessionFiles, ops};

mod filtered;
mod scroll;

pub use filtered::{filtered_files_view, filtered_files_view_with_pick};
pub use scroll::{attach_tree_width, page_tree, tree_scroll, tree_scroll_tls_bytes, tree_width_bits, tree_width_generation};
pub(crate) use scroll::{retain_tree_state, sync_tree_reveal};

const TREE_ROW_H: f32 = chrome::ROW_H;

/// A hash of `tree`'s visible row ids in order (only `rows` of them, when given), as a virtual
/// list's version (`El::virtual_rows_version`): it changes whenever a row's key can, as folders
/// open and close or files come and go, and reads ids in place where the list would format
/// every row's key again.
pub fn visible_ids_version<T>(tree: &rune_kit::TreeModel<T>, rows: Option<&[usize]>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    match rows {
        Some(rows) => rows.iter().for_each(|&i| tree.visible_id(i).hash(&mut h)),
        None => (0..tree.visible_len()).for_each(|i| tree.visible_id(i).hash(&mut h)),
    }
    h.finish()
}

fn on_filter_edit(host: &mut dyn FilesHost) -> &mut TextEdit {
    ops::request_sidebar_file_search(host);
    &mut host.files_mut().filter
}

fn filter_edit<H: FilesHost>(s: &mut H) -> &mut TextEdit {
    on_filter_edit(s)
}

fn on_filter_clear(host: &mut dyn FilesHost, tx: &mut Tx) {
    tx.instant();
    let pane = host.files_mut();
    let f = pane.filter.focused;
    pane.filter = TextEdit::new("");
    pane.filter.focused = f;
}

fn on_filter_key(host: &mut dyn FilesHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    host.side_quiet_clear();
    ([Bind::TabPrev, Bind::TabNext, Bind::PaneTabPrev, Bind::PaneTabNext]
        .iter()
        .any(|b| b.matches_tx(ev, tx))
        && host.handle_panels_key(ev, tx))
        || (opencode_ui::popover::nav_step_tx(ev, false, tx).is_some() && crate::key_files(host, ev, tx))
}

fn on_tree_row_press(host: &mut dyn FilesHost, sid: &str, id: &str, is_dir: bool, tx: &mut Tx) {
    tx.instant();
    if is_dir {
        ops::toggle_workspace_dir_in(host, sid, id);
    } else {
        ops::open_workspace_file_or_page_in(host, sid, id, true, tx);
    }
}

/// Desktop's `OpenInAppMenuItemsV2`: "Open in" over each app with its mark (the current one
/// checked, from the toolbar), then Copy path. When local opening is unavailable (remote servers
/// or `wasm32`), only Copy path is shown so no local app scan or empty group appears.
pub(crate) fn open_in_menu(host: &dyn FilesHost, with_current: bool) -> Menu {
    let copy = Item::new("copy", opencode_i18n::t!("plugin.file.open.copyPath")).weak_icon(&ic::COPY);
    // menu-v2 content is at least 160 pt wide (`menu.css`).
    if !host.can_open_in() {
        return Menu::new(opencode_i18n::t!("plugin.file.view.actions"))
            .min_width(160.0)
            .item(copy);
    }
    let apps = host
        .open_in_menu_options(with_current)
        .into_iter()
        .map(|opt| Item::new(opt.item_id, opt.label).app_icon(opt.icon).checked(opt.checked));
    Menu::new(opencode_i18n::t!("plugin.file.open.in"))
        .min_width(160.0)
        .group(opencode_i18n::t!("plugin.file.open.in"))
        .items(apps)
        .separator()
        .item(copy)
}

fn open_tree_context_menu(host: &mut dyn FilesHost, rel: &str, press: PointerPress, tx: &mut Tx) {
    let menu = open_in_menu(host, false);
    let rel = rel.to_owned();
    tx.instant();
    host.open_context_menu(
        menu,
        press.into(),
        tx,
        Box::new(move |h: &mut dyn FilesHost, picked: Option<&str>, tx: &mut Tx| {
            tx.instant();
            if let Some(id) = picked {
                h.open_in_pick(&rel, id, true, tx);
            }
        }),
    );
}

fn attach_open_in_context<H: FilesHost + 'static>(row: El, rel: Rc<str>) -> El {
    let dragged = Rc::clone(&rel);
    row.drag_out(move |s: &H| s.open_in_drag_item(&dragged))
        .on_secondary_press(move |s: &mut H, press: PointerPress, tx: &mut Tx| {
            open_tree_context_menu(s, &rel, press, tx);
        })
}

pub fn files_sidebar<H: FilesHost + 'static>(
    s: &H,
    p: &Pal,
    session_id: &str,
    proj_title: &str,
    ws: &SessionFiles,
    active_path: Option<&str>,
    width: f32,
) -> El {
    // `SessionReviewV2Sidebar`'s header: the project's name past the tree toggle. Desktop has no
    // quick-open button here; Ctrl+P (Cmd+P) opens the palette.
    let header = chrome::sidebar_header(
        "files-sidebar-header",
        text(proj_title.to_owned()).font(UI_MED).color(p.text).truncate_fade(),
        None,
    );
    let filter_box = chrome::filter_field(
        p,
        "files-filter",
        &s.files().filter,
        "files-filter-inner",
        opencode_i18n::t!("ui.sessionReviewV2.filterFiles"),
        filter_edit::<H>,
        |s: &mut H, tx: &mut Tx| ops::submit_files_filter(s, tx),
        |s: &mut H, tx: &mut Tx| on_filter_clear(s, tx),
        // Desktop's filter (`session-review-v2.tsx`, a `type="search"` input) marks no spelling.
        false,
        // The panel's tab keys from its filter (`file.tab.prev`/`next` act while the side region
        // has focus), not the field's Tab traversal.
        |s: &mut H, ev: &KeyEvent, tx: &mut Tx| on_filter_key(s, ev, tx),
    );

    let list_area = if !ws.tree_load.is_ready() {
        tree_status_view::<H>(p, session_id, ws.tree_load)
    } else if s.files().filter.text.trim().is_empty() {
        workspace_tree_view::<H>(p, session_id, ws, active_path, None)
    } else {
        filtered_files_view(s, p, session_id, active_path, &s.files().filter.text, None)
    };

    col()
        .key("files-sidebar")
        .w(width)
        .h_full()
        .fill(p.bg_base)
        .child(header)
        .child(filter_box)
        .child(list_area.pt(4.0))
}

/// Loading placeholder or retryable error shown while a workspace tree root has not landed.
pub fn tree_status_view<H: FilesHost + 'static>(p: &Pal, session_id: &str, load: crate::TreeLoad) -> El {
    if load.is_failed() {
        let sid = session_id.to_owned();
        #[allow(deprecated)]
        let retry = opencode_ui::widgets::button(opencode_i18n::t!("common.retry"), rune_kit::ButtonVariant::Neutral)
            .size(rune_kit::ButtonSize::Small)
            .on_press(move |s: &mut H, tx: &mut Tx| {
                tx.instant();
                ops::retry_workspace_files(s, &sid);
            })
            .build(&opencode_ui::palette::kit(p))
            .key("files-tree-retry")
            .self_start();
        return col()
            .key("files-tree-failed")
            .role("status")
            .w_full()
            .grow(1.0)
            .gap(8.0)
            .px(10.0)
            .pt(8.0)
            .child(text(opencode_i18n::t!("dialog.directory.readError")).font(UI_SMALL).color(p.muted).wrap())
            .child(retry);
    }
    col()
        .key("files-tree-loading")
        .w_full()
        .grow(1.0)
        .px(10.0)
        .pt(8.0)
        .child(text(opencode_i18n::t!("ui.sessionReview.image.loading")).font(UI_SMALL).color(p.muted))
}

/// The workspace's folders and files, its folders opening as they're pressed. A file's row opens
/// it in a preview tab, a double press keeps it. `kinds` are the change letters (`add`, `del`,
/// `mix`) to end rows with; without them, the session's review says.
pub fn workspace_tree_view<H: FilesHost + 'static>(
    p: &Pal,
    session_id: &str,
    ws: &SessionFiles,
    active_path: Option<&str>,
    kinds: Option<Rc<HashMap<String, String>>>,
) -> El {
    workspace_tree_view_with_pick::<H>(p, session_id, ws, active_path, kinds, None)
}

struct PreparedTree {
    visible_indices: Rc<[usize]>,
    version: u64,
    sibling_pos: Rc<Vec<(usize, usize)>>,
}

struct TreeRowCtx<'a> {
    sid: &'a str,
    active_path: Option<&'a str>,
    kinds: Option<&'a HashMap<String, String>>,
    pal: &'a Pal,
    sibling_pos: &'a [(usize, usize)],
}

#[inline(never)]
fn prepare_tree_view(ws: &SessionFiles) -> PreparedTree {
    // Reuse cached non-placeholder visible row indices & version across redraws.
    let (visible_indices, version) = ws.visible_tree_rows();
    let sibling_pos = cached_sibling_positions(&visible_indices, version, |idx| {
        ws.tree.row(idx).map(|(_, row)| row.depth)
    });
    PreparedTree { visible_indices, version, sibling_pos }
}

#[inline(never)]
fn tree_list_shell() -> El {
    col()
        .key("files-tree-rows")
        .w_full()
        .px(8.0)
        .pb(8.0)
        .growth(GrowthSpec::default())
        .role("tree")
        .label_static(opencode_i18n::t!("rune.files.tree"))
        // One Tab stop; Up and Down move through the rows, Right and Left open and close a folder
        // or step into and out of it, as a native tree does.
        .focus_group()
        .landmark_entry()
}

#[inline(never)]
fn emit_tree_row_key(s: &dyn FilesHost, sid: &str, raw: usize, emit: &mut dyn FnMut(&str)) {
    match s.files().sessions.get(sid).and_then(|w| w.tree.row(raw)) {
        Some((_, tr)) => opencode_ui::virtual_key::emit_prefixed_key("ft:", tr.id, emit),
        None => emit("ft:empty"),
    }
}

#[inline(never)]
fn render_tree_row(
    s: &dyn FilesHost,
    ctx: &TreeRowCtx<'_>,
    i: usize,
    raw: usize,
    attach_pick: &dyn Fn(El, Rc<str>, bool) -> El,
    attach_ctx: fn(El, Rc<str>) -> El,
) -> El {
    let Some(w) = s.files().sessions.get(ctx.sid) else {
        return el().h(TREE_ROW_H);
    };
    let Some((node, tr)) = w.tree.row(raw) else {
        return el().h(TREE_ROW_H);
    };
    let status = match ctx.kinds {
        // A folder holding changes shows no letter (Pierre hides its git lane).
        Some(k) => k.get(tr.id).filter(|_| !node.dir).and_then(|k| kind_status(k)),
        None if !node.dir => s.review_file_status(ctx.sid, tr.id),
        None => None,
    };
    let active = ctx.active_path == Some(tr.id);
    let is_dir = node.dir;
    let id: Rc<str> = Rc::from(tr.id);
    let glyph = (!is_dir).then(|| tree_icons::file(&node.name));
    let expanded = if is_dir { Some(tr.expanded.unwrap_or(false)) } else { None };
    let (pos, size) = ctx.sibling_pos.get(i).copied().unwrap_or((1, 1));
    let r = chrome::tree_row_in(
        ctx.pal,
        &node.name,
        tr.depth,
        expanded,
        glyph,
        active,
        chrome::PIERRE,
        false,
    )
    .position_in_set(pos, size);
    let r = match status {
        Some(st) => r.label(format!("{}, {}", node.name, chrome::status_label(st))),
        None => r,
    };
    let r = attach_pick(r, Rc::clone(&id), is_dir);
    let r = r.children(status.map(|st| chrome::change_letter(ctx.pal, st).ml(6.0)));
    attach_ctx(r, id)
}

struct TreeViewArgs<'a> {
    ws: &'a SessionFiles,
    active_path: Option<&'a str>,
    kinds: Option<Rc<HashMap<String, String>>>,
    pick: Option<Rc<dyn Fn(El, String) -> El>>,
}

struct TreeRowState {
    visible_indices: Rc<[usize]>,
    sibling_pos: Rc<Vec<(usize, usize)>>,
    sid: String,
    active_path: Option<String>,
    kinds: Option<Rc<HashMap<String, String>>>,
    pick: Option<Rc<dyn Fn(El, String) -> El>>,
    pal: Pal,
}

fn attach_default_tree_pick<H: FilesHost + 'static>(r: El, sid: &str, id: Rc<str>, is_dir: bool) -> El {
    let sid_press = sid.to_owned();
    let id_dbl = Rc::clone(&id);
    let r = r.on_press(move |s: &mut H, tx: &mut Tx| on_tree_row_press(s, &sid_press, &id, is_dir, tx));
    if is_dir {
        return r;
    }
    let sid_dbl = sid.to_owned();
    r.on_double_press(move |s: &mut H, tx: &mut Tx| {
        ops::open_workspace_file_or_page_in(s, &sid_dbl, &id_dbl, false, tx);
    })
}

#[inline(never)]
fn build_tree_row_at(
    s: &dyn FilesHost,
    st: &TreeRowState,
    i: usize,
    attach_default_pick: fn(El, &str, Rc<str>, bool) -> El,
    attach_ctx: fn(El, Rc<str>) -> El,
) -> El {
    let ctx = TreeRowCtx {
        sid: &st.sid,
        active_path: st.active_path.as_deref(),
        kinds: st.kinds.as_deref(),
        pal: &st.pal,
        sibling_pos: &st.sibling_pos,
    };
    render_tree_row(
        s,
        &ctx,
        i,
        st.visible_indices[i],
        &|r, id, is_dir| {
            if !is_dir && let Some(attach) = &st.pick {
                return attach(r, id.to_string());
            }
            attach_default_pick(r, &st.sid, id, is_dir)
        },
        attach_ctx,
    )
}

mod tree_ops {
    use std::marker::PhantomData;
    use std::rc::Rc;

    use opencode_ui::palette::Pal;
    use rune::{El, KeyEvent, Tx};

    use super::{
        TREE_ROW_H, TreeRowState, attach_default_tree_pick, attach_open_in_context,
        attach_tree_width, build_tree_row_at, emit_tree_row_key, tree_key, tree_scroll,
    };
    use crate::FilesHost;

    pub(super) struct Wire<H>(PhantomData<fn(&mut H)>);

    pub(super) const fn wire<H: FilesHost + 'static>() -> Wire<H> {
        Wire(PhantomData)
    }

    pub(super) trait TreeViewOps: 'static {
        fn wire_list(
            &self,
            list: El,
            sid_key: String,
            sid_keys: String,
            idx_keys: Rc<[usize]>,
            state: TreeRowState,
        ) -> El;
        fn wrap_scroll(&self, p: &Pal, session_id: &str, version: u64, list: El) -> El;
    }

    const _: Option<&dyn TreeViewOps> = None;

    impl<H: FilesHost + 'static> TreeViewOps for Wire<H> {
        fn wire_list(
            &self,
            list: El,
            sid_key: String,
            sid_keys: String,
            idx_keys: Rc<[usize]>,
            state: TreeRowState,
        ) -> El {
            let count = idx_keys.len();
            list.on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| tree_key(s, &sid_key, ev, tx))
                .virtual_rows_key_with(
                    count,
                    TREE_ROW_H,
                    move |s: &H, i, emit| emit_tree_row_key(s, &sid_keys, idx_keys[i], emit),
                    move |s: &H, i| {
                        build_tree_row_at(
                            s,
                            &state,
                            i,
                            attach_default_tree_pick::<H>,
                            attach_open_in_context::<H>,
                        )
                    },
                )
        }

        fn wrap_scroll(&self, p: &Pal, session_id: &str, version: u64, list: El) -> El {
            let list = attach_tree_width::<H>("files-tree", session_id, version, list);
            tree_scroll::<H>(p, "files-tree", session_id, list)
        }
    }
}

#[inline(never)]
fn workspace_tree_view_inner(
    ops: &dyn tree_ops::TreeViewOps,
    p: &Pal,
    session_id: &str,
    args: TreeViewArgs<'_>,
) -> El {
    scroll::mark_tree_reveal_ready("files-tree", session_id, |path| args.ws.tree.contains(path));
    let PreparedTree { visible_indices, version, sibling_pos } = prepare_tree_view(args.ws);
    let idx_keys = Rc::clone(&visible_indices);
    let state = TreeRowState {
        visible_indices,
        sibling_pos,
        sid: session_id.to_owned(),
        active_path: args.active_path.map(str::to_owned),
        kinds: args.kinds,
        pick: args.pick,
        pal: *p,
    };
    let list = ops
        .wire_list(tree_list_shell(), session_id.to_owned(), session_id.to_owned(), idx_keys, state)
        .virtual_rows_version(version);
    // Desktop's Pierre tree scrolls itself on both axes, with its own bar (`--trees-fg` muted
    // on `bg-base`, `gui-plugins/src/file/pierre-tree.tsx:36-50`).
    ops.wrap_scroll(p, session_id, version, list)
}

/// Like [`workspace_tree_view`], replacing file-row press handlers with `pick` when provided.
#[inline]
pub fn workspace_tree_view_with_pick<H: FilesHost + 'static>(
    p: &Pal,
    session_id: &str,
    ws: &SessionFiles,
    active_path: Option<&str>,
    kinds: Option<Rc<HashMap<String, String>>>,
    pick: Option<Rc<dyn Fn(El, String) -> El>>,
) -> El {
    workspace_tree_view_inner(
        &tree_ops::wire::<H>(),
        p,
        session_id,
        TreeViewArgs { ws, active_path, kinds, pick },
    )
}

type SiblingPosCache = (Weak<[usize]>, u64, Rc<Vec<(usize, usize)>>);

thread_local! {
    static SIBLING_POS_CACHE: RefCell<Option<SiblingPosCache>> = const { RefCell::new(None) };
}

/// Computes and caches 1-based `(position, size)` within each visible row's immediate parent in a
/// single O(N) pass, using intrusive previous-sibling links inside the output `Vec` so nested
/// levels allocate no per-group vectors.
fn cached_sibling_positions<D: Copy + Ord>(
    visible: &Rc<[usize]>,
    version: u64,
    mut depth_at: impl FnMut(usize) -> Option<D>,
) -> Rc<Vec<(usize, usize)>> {
    if let Some(cached) = SIBLING_POS_CACHE.with_borrow(|slot| {
        slot.as_ref()
            .filter(|(weak, ver, _)| {
                *ver == version
                    && weak.strong_count() > 0
                    && std::ptr::eq(weak.as_ptr(), Rc::as_ptr(visible))
            })
            .map(|(_, _, positions)| Rc::clone(positions))
    }) {
        return cached;
    }
    let mut out = vec![(1usize, 1usize); visible.len()];
    let mut stack: Vec<(D, usize, usize)> = Vec::new();
    let finalize = |head: usize, size: usize, out: &mut [(usize, usize)]| {
        let mut cur = head;
        loop {
            let prev = out[cur].1;
            out[cur].1 = size;
            if prev == usize::MAX {
                break;
            }
            cur = prev;
        }
    };
    for (i, &raw) in visible.iter().enumerate() {
        let Some(d) = depth_at(raw) else { continue };
        while let Some(&(top, _, _)) = stack.last()
            && top > d
        {
            if let Some((_, size, head)) = stack.pop() {
                finalize(head, size, &mut out);
            }
        }
        if let Some((top, count, head)) = stack.last_mut()
            && *top == d
        {
            *count += 1;
            out[i] = (*count, *head);
            *head = i;
        } else {
            out[i] = (1, usize::MAX);
            stack.push((d, 1, i));
        }
    }
    while let Some((_, size, head)) = stack.pop() {
        finalize(head, size, &mut out);
    }
    let positions = Rc::new(out);
    SIBLING_POS_CACHE.with_borrow_mut(|slot| {
        *slot = Some((Rc::downgrade(visible), version, Rc::clone(&positions)));
    });
    positions
}

enum TreeAction {
    Toggle,
    Focus(String),
}

/// Right on a closed folder opens it and on an open one steps into its first child; Left on an
/// open folder closes it and elsewhere steps out to the parent folder; PageUp and PageDown scroll
/// the tree viewport without leaking to the session timeline (`pierre-tree.tsx` overflow scroll).
fn tree_key(host: &mut dyn FilesHost, sid: &str, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.mods != rune::Mods::default() {
        return false;
    }
    if matches!(ev.key, rune::Key::PageUp | rune::Key::PageDown)
        && tx.focused().is_some_and(|k| k.starts_with("ft:"))
    {
        page_tree(tx, "files-tree", sid, if ev.key == rune::Key::PageDown { 1 } else { -1 });
        return true;
    }
    let right = matches!(ev.key, rune::Key::Right);
    if !(right || matches!(ev.key, rune::Key::Left)) {
        return false;
    }
    let Some(id) = tx.focused().and_then(|k| k.strip_prefix("ft:")).map(str::to_owned) else {
        return false;
    };
    let action = {
        let Some(ws) = host.files().sessions.get(sid) else { return false };
        let dir = ws.tree.get(&id).is_some_and(|n| n.dir);
        let open = ws.expanded_dirs.contains(&id);
        match (right, dir, open) {
            (true, true, false) | (false, true, true) => TreeAction::Toggle,
            (true, true, true) => match ws.tree.children(Some(&id)).next() {
                Some(child) => TreeAction::Focus(format!("ft:{child}")),
                None => return false,
            },
            (false, _, _) => match ws.tree.parent(&id) {
                Some(parent) => TreeAction::Focus(format!("ft:{parent}")),
                None => return false,
            },
            (true, false, _) => return false,
        }
    };
    match action {
        TreeAction::Toggle => ops::toggle_workspace_dir_in(host, sid, &id),
        TreeAction::Focus(key) => tx.focus(key, true),
    }
    true
}

/// The change letter a `review.changes` kind (`add`, `del`, `mix`) ends a row with.
fn kind_status(kind: &str) -> Option<FileStatus> {
    match kind {
        "add" => Some(FileStatus::Added),
        "del" => Some(FileStatus::Deleted),
        "mix" => Some(FileStatus::Modified),
        _ => None,
    }
}
