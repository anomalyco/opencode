//! Settings › Worktrees (`settings/workspaces/workspaces.tsx`): every worktree the server keeps
//! for the projects, each with its folder, how many sessions it holds and in which project, when
//! its latest session was last active, its sessions, and Delete; the toolbar's ⋯ menu deletes
//! those without sessions, or all of them. Deleting runs through `delete`'s machine, its
//! confirmations in `dialog`.

pub mod delete;
mod dialog;
mod filter;
pub(crate) mod folder;
mod inspect;
mod list;
mod runtime;
#[cfg(target_arch = "wasm32")]
pub mod split_bridge;

use opencode_i18n::t;
use opencode_kit::model::SessionInfo;
use opencode_kit::path;
#[cfg(target_arch = "wasm32")]
use std::any::Any;
#[cfg(target_arch = "wasm32")]
use std::marker::PhantomData;

#[cfg(not(target_arch = "wasm32"))]
use opencode_ui::popup::MenuButton as _;
use opencode_ui::popup::{self, Item, Menu, PopupHost};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Align, El, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;

pub use self::delete::{Effect, Event, Inspection, Machine, Phase, Preflight, Run, Scope, Skip, Target};
#[cfg(not(target_arch = "wasm32"))]
pub use self::dialog::dialog;
#[cfg(not(target_arch = "wasm32"))]
pub use self::inspect::relative_time;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use self::inspect::inspect_on_server;
#[cfg(not(target_arch = "wasm32"))]
pub use self::runtime::{dispatch, poll};

/// The confirmation open now, if any (delegates through `split_bridge` on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub fn dialog<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &rune::Cx<H>) -> Vec<El> {
    split_bridge::dialog(s, p, cx)
}

/// `getRelativeTime` (delegates through `split_bridge` on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub fn relative_time(now: i64, then: i64) -> String {
    split_bridge::relative_time(now, then)
}

/// Server-side worktree inspection (delegates through `split_bridge` on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub(crate) async fn inspect_on_server(
    srv: &opencode_kit::client::Server,
    directory: &str,
    project_worktree: &str,
    active: Option<&str>,
    linked: bool,
) -> Option<Inspection> {
    split_bridge::inspect_on_server(srv, directory, project_worktree, active, linked).await
}

/// Tells the deletes' machine `event` and runs what it asks for (delegates through `split_bridge` on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub fn dispatch(s: &mut dyn SettingsHost, event: Event) {
    split_bridge::dispatch(s, event);
}

/// Fires the machine's due timers; true when one fired (delegates through `split_bridge` on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub fn poll(s: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    split_bridge::poll(s, tx)
}

#[cfg(not(target_arch = "wasm32"))]
use self::filter::project_menu;
use self::inspect::messages;
#[cfg(not(target_arch = "wasm32"))]
use self::list::{selection, worktrees};
use self::list::{Worktree, sessions_in};
use self::runtime::Due;
#[cfg(not(target_arch = "wasm32"))]
use super::{header_with, page};
use crate::host::SettingsHost;

const BODY: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
const NAME: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);
/// `.settings-workspaces-empty` (`settings.css:2122-2137`): 13 on 16 at 440/530 with normal tracking (0).
const EMPTY_TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0);
const EMPTY_BODY: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);
/// `.settings-workspaces-active`: 11 on 11 at 440.
const ACTIVE: TextStyle = TextStyle::new(11.0, 440.0).lh(11.0);

#[derive(Default)]
pub struct State {
    pub(crate) folder: folder::State,
    /// The deletes' machine.
    pub delete: Machine,
    /// Its timers on the app clock (ms).
    timers: Vec<(i64, Due)>,
    /// Currently armed keyed wake `(target_ms, due_clock)` (`Cell` avoids dirtying the slot).
    armed_wake: std::cell::Cell<Option<(i64, f64)>>,
    /// The toolbar's project menu (`projectFilter`), back to All projects each time the page opens.
    pub filter: Filter,
}

impl State {
    /// True while a worktree inspect/delete/collapse timer or pending removal is in flight.
    pub fn has_pending_work(&self) -> bool {
        !self.timers.is_empty() || !self.delete.removed.is_empty()
    }
}

/// Which project's worktrees the page lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Project(String),
}

/// `.settings-workspaces-row-motion`: a deleted row closes to nothing over 150 ms and fades
/// over 120 ms, both ease-out.
pub(crate) const COLLAPSE: rune::Anim = rune::Anim::new(rune::Curve::tween(delete::COLLAPSE_MS as f32 / 1000.0, rune::Easing::EASE_OUT));
const FADE: rune::Anim = rune::Anim::new(rune::Curve::tween(0.12, rune::Easing::EASE_OUT));

/// Asks for each Git project's worktrees.
pub fn load(s: &mut dyn SettingsHost) {
    folder::load(s);
    let ids: Vec<String> = s.projects().iter().map(|p| p.id.clone()).collect();
    for id in ids {
        s.list_worktrees(&id);
    }
}

pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    view_for(s, p, None)
}

trait WorktreesOps {
    fn folder(&self, _p: &Pal) -> Option<El> { None }
    fn wire_delete(&self, btn: El, active_dir: Option<String>, target: Target) -> El;
    fn switcher(&self, p: &Pal) -> Option<El>;
    fn subtabs(&self, _p: &Pal) -> Option<El> { None }
    fn menu_open(&self, anchor: &str) -> bool;
    fn wire_bulk_menu(&self, dots: El, unused: Vec<Target>, all: Vec<Target>, active: Option<String>) -> El;
    fn project_menu(&self, p: &Pal, selected: Option<&str>) -> Option<El>;
}

const _: Option<&dyn WorktreesOps> = None;

#[cfg(not(target_arch = "wasm32"))]
fn selection_resolved(s: &dyn SettingsHost, only: Option<&str>) -> Option<String> { selection(s, only) }
#[cfg(target_arch = "wasm32")]
fn selection_resolved(s: &dyn SettingsHost, only: Option<&str>) -> Option<String> { split_bridge::selection(s, only) }

#[cfg(not(target_arch = "wasm32"))]
fn worktrees_resolved(s: &dyn SettingsHost, only: Option<&str>) -> Vec<Worktree> { worktrees(s, only) }
#[cfg(target_arch = "wasm32")]
fn worktrees_resolved(s: &dyn SettingsHost, only: Option<&str>) -> Vec<Worktree> { split_bridge::worktrees(s, only) }

#[cfg(not(target_arch = "wasm32"))]
fn is_rows_wrap() -> bool { crate::rows_wrap() }
#[cfg(target_arch = "wasm32")]
fn is_rows_wrap() -> bool { split_bridge::rows_wrap() }

#[cfg(not(target_arch = "wasm32"))]
fn header_with_actions(p: &Pal, title: &str, description: &str, actions: Option<El>) -> El { header_with(p, title, description, actions) }
#[cfg(target_arch = "wasm32")]
fn header_with_actions(p: &Pal, title: &str, description: &str, actions: Option<El>) -> El { split_bridge::header_with_ops(p, title, description, actions) }

#[cfg(not(target_arch = "wasm32"))]
fn page_shell(p: &Pal, key: &str, head: El, body: El) -> El { page(p, key, head, body) }
#[cfg(target_arch = "wasm32")]
fn page_shell(p: &Pal, key: &str, head: El, body: El) -> El { split_bridge::page_ops(p, key, head, body) }

#[cfg(not(target_arch = "wasm32"))]
impl<H: SettingsHost + PopupHost + 'static> WorktreesOps for H {
    fn folder(&self, p: &Pal) -> Option<El> { folder::view(self, p) }
    fn wire_delete(&self, btn: El, active_dir: Option<String>, target: Target) -> El {
        btn.on_press(move |s: &mut H, tx: &mut Tx| open_delete_one(s, active_dir.clone(), target.clone(), tx))
    }
    fn switcher(&self, p: &Pal) -> Option<El> { super::servers::switcher(self, p) }
    fn subtabs(&self, p: &Pal) -> Option<El> { Some(super::subtabs::projects::<H>(p, &super::Page::Worktrees)) }
    fn menu_open(&self, anchor: &str) -> bool { self.popup().open_at(anchor) }
    fn wire_bulk_menu(&self, dots: El, unused: Vec<Target>, all: Vec<Target>, active: Option<String>) -> El {
        dots.menu_button("settings-workspaces-more", move |s: &mut H, tx: &mut Tx| {
            let menu = bulk_delete_menu(!unused.is_empty());
            let (all, unused, active) = (all.clone(), unused.clone(), active.clone());
            popup::open(s, menu, "settings-workspaces-more", tx, move |s: &mut H, picked, tx| pick_bulk_delete(s, picked, &unused, &all, &active, tx));
        })
    }
    fn project_menu(&self, p: &Pal, selected: Option<&str>) -> Option<El> { project_menu(self, p, selected) }
}

#[cfg(target_arch = "wasm32")]
struct WasmWorktreesOps<'a, H> {
    host: &'a dyn Any,
    _marker: PhantomData<fn() -> H>,
}

#[cfg(target_arch = "wasm32")]
impl<H: 'static> WorktreesOps for WasmWorktreesOps<'_, H> {
    fn wire_delete(&self, btn: El, active_dir: Option<String>, target: Target) -> El {
        btn.on_press(move |s: &mut H, tx: &mut Tx| {
            let (active_dir, target) = (active_dir.clone(), target.clone());
            split_bridge::with_settings_host_mut(s, |h| open_delete_one(h, active_dir, target, tx));
        })
    }
    fn switcher(&self, p: &Pal) -> Option<El> { split_bridge::servers_switcher(self.host, p) }
    fn subtabs(&self, p: &Pal) -> Option<El> { split_bridge::subtabs(p) }
    fn menu_open(&self, anchor: &str) -> bool { split_bridge::menu_open(self.host, anchor) }
    fn wire_bulk_menu(&self, dots: El, unused: Vec<Target>, all: Vec<Target>, active: Option<String>) -> El {
        split_bridge::wire_menu_button(dots, "settings-workspaces-more".to_owned(), Box::new(move |s: &mut dyn Any, tx: &mut Tx| {
            let menu = bulk_delete_menu(!unused.is_empty());
            let (all, unused, active) = (all.clone(), unused.clone(), active.clone());
            split_bridge::popup_open(s, menu, "settings-workspaces-more".to_owned(), tx, Box::new(move |s: &mut dyn Any, picked: Option<&str>, tx: &mut Tx| {
                split_bridge::with_settings_host_mut(s, |h| pick_bulk_delete(h, picked, &unused, &all, &active, tx));
            }));
        }))
    }
    fn project_menu(&self, p: &Pal, selected: Option<&str>) -> Option<El> { split_bridge::project_menu(self.host, p, selected) }
}

/// Worktrees, of project `only` alone on its own pages (`SettingsWorkspaces projectID`).
#[inline]
pub fn view_for<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, only: Option<&str>) -> El {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::view_for(s, p, only)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        view_for_impl(s, p, only)
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn view_for_impl<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, only: Option<&str>) -> El {
    view_for_inner(s, s, p, only)
}

#[cfg(target_arch = "wasm32")]
#[inline]
fn view_for_any<H: 'static>(host: &dyn Any, p: &Pal, only: Option<&str>) -> El {
    let Some(s) = split_bridge::as_settings_host(host) else { return el() };
    view_for_inner(s, &WasmWorktreesOps::<H> { host, _marker: PhantomData }, p, only)
}

#[inline(never)]
fn view_for_inner(s: &dyn SettingsHost, ops: &dyn WorktreesOps, p: &Pal, only: Option<&str>) -> El {
    let selected = selection_resolved(s, only);
    let list = worktrees_resolved(s, selected.as_deref());
    let empty = list.is_empty();
    let active = s.active_session_directory();
    let server = s.active_server_key();
    let n = list.len();
    let closing = |w: &Worktree| s.settings_pages().worktrees.delete.row(&server, path::trim(&w.dir)).1;
    let rows: Vec<El> = list
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let divided = i + 1 < n && !(i + 2 == n && closing(&list[i + 1]));
            worktree_row_inner(s, ops, p, w, active.as_deref(), WorktreeRowFlags { followed: i + 1 < n, divided, filtered: selected.is_some() })
        })
        .collect();
    // Keep the empty-state wrapper mounted so deleting the last worktree smoothly animates it
    // open over 150 ms ease-out while fading opacity over 120 ms (`settings.css:1967-1999`).
    let empty_content = col()
        .key("settings-workspaces-empty")
        .w_full()
        .gap(4.0)
        // `.settings-workspaces-empty` (`settings.css:2122-2137`): 13/16 with normal tracking (0).
        .child(text(t!("settings.workspaces.empty")).font(EMPTY_TITLE).color(p.text).wrap())
        .child(text(t!("settings.workspaces.empty.description")).font(EMPTY_BODY).color(p.muted).wrap());
    let empty_motion = col()
        .key("settings-workspaces-empty-motion")
        .w_full()
        .clip_soft(0.0)
        .opacity(if empty { 1.0 } else { 0.0 })
        .opacity_motion(FADE)
        .child(empty_content);
    let empty_motion = if empty { empty_motion } else { empty_motion.h(0.0) };
    let pad = if is_rows_wrap() { 14.0 } else { 16.0 };
    let inventory = col().key("settings-workspaces-inventory").w_full().child(empty_motion).children(rows);
    let inventory = if empty {
        inventory
    } else {
        inventory.padding(pad).radius(8.0).fill(p.layer1).box_shadow(Pal::ring_in(p.border))
    };
    let body = col()
        .w_full()
        .children(only.is_none().then(|| ops.folder(p)).flatten())
        .children((!empty).then(|| toolbar(s, ops, p, &list, active, only.is_none().then_some(selected.as_deref()))))
        .child(inventory);
    let body = if s.narrow_sm() || !s.narrow() { body } else { col().w_full().px(12.0).child(body) };
    let switcher = if only.is_none() { ops.switcher(p) } else { None };
    let title = if only.is_none() { t!("settings.projects.title") } else { t!("settings.tab.workspaces") };
    let head = col().w_full().gap(20.0).child(header_with_actions(p, title, t!("settings.workspaces.description"), switcher)).children(only.is_none().then(|| ops.subtabs(p)).flatten());
    page_shell(p, "settings-workspaces-page", head, body)
}

fn bulk_delete_menu(has_unused: bool) -> Menu {
    let mut menu = Menu::new(t!("common.moreOptions")).align(Align::End).gap(4.0);
    if has_unused {
        menu = menu.item(Item::new("unused", t!("settings.workspaces.deleteWithoutSessions"))).separator();
    }
    menu.item(Item::new("all", t!("settings.workspaces.deleteAll")).danger(true)).hug()
}

fn pick_bulk_delete(s: &mut dyn SettingsHost, picked: Option<&str>, unused: &[Target], all: &[Target], active: &Option<String>, tx: &mut Tx) {
    let (scope, targets) = match picked {
        Some("unused") => (Scope::Unused, unused.to_vec()),
        Some("all") => (Scope::All, all.to_vec()),
        _ => return,
    };
    tx.instant();
    runtime::dispatch(s, Event::ConfirmOpened { scope, active: active.clone(), targets });
}

#[inline(never)]
fn toolbar(s: &dyn SettingsHost, ops: &dyn WorktreesOps, p: &Pal, list: &[Worktree], active: Option<String>, filter: Option<Option<&str>>) -> El {
    let busy = s.settings_pages().worktrees.delete.busy();
    let all: Vec<Target> = list.iter().map(|w| w.target(s)).collect();
    let unused: Vec<Target> = list.iter().filter(|w| sessions_in(s, &w.dir).is_empty()).map(|w| w.target(s)).collect();
    let open = ops.menu_open("settings-workspaces-more");
    let dots = popup::dots_menu_button_face(p, "settings-workspaces-more", t!("common.moreOptions"), 20.0, !busy && open);
    let dots = if busy {
        dots.disabled(true).opacity(0.5).hit().cursor(rune::Cursor::NotAllowed)
    } else {
        ops.wire_bulk_menu(dots, unused, all, active)
    };
    let count = text(opencode_i18n::plural!("settings.workspaces.count", list.len())).font(NAME).color(p.text);
    let filter_el = filter.and_then(|f| ops.project_menu(p, f));
    if is_rows_wrap() {
        let mut actions = row().key("settings-workspaces-toolbar-actions").w_full().gap(4.0).center_y();
        if let Some(f) = filter_el {
            actions = actions.justify_between().child(f).child(dots);
        } else {
            actions = actions.child(dots);
        }
        return col()
            .key("settings-workspaces-toolbar")
            .w_full()
            .pb(8.0)
            .gap(8.0)
            .items_start()
            .child(count)
            .child(actions);
    }
    row()
        .key("settings-workspaces-toolbar")
        .w_full()
        .pb(8.0)
        .gap(16.0)
        .center_y()
        .child(count.grow(1.0).shrink().min_w(0.0))
        .child(row().key("settings-workspaces-toolbar-actions").gap(4.0).center_y().children(filter_el).child(dots))
}

fn open_delete_one(s: &mut dyn SettingsHost, active: Option<String>, target: Target, tx: &mut Tx) {
    tx.instant();
    runtime::dispatch(s, Event::ConfirmOpened { scope: Scope::One, active, targets: vec![target] });
}

struct WorktreeRowFlags {
    followed: bool,
    divided: bool,
    filtered: bool,
}

#[inline(never)]
fn worktree_row_inner(
    s: &dyn SettingsHost,
    ops: &dyn WorktreesOps,
    p: &Pal,
    w: &Worktree,
    active: Option<&str>,
    flags: WorktreeRowFlags,
) -> El {
    let WorktreeRowFlags { followed, divided, filtered } = flags;
    let linked = sessions_in(s, &w.dir);
    let server = s.active_server_key();
    let machine = &s.settings_pages().worktrees.delete;
    let wt_key = path::trim(&w.dir);
    let (deleting, collapsing) = machine.row(&server, wt_key);
    let busy = machine.busy();
    let base = path::basename(&w.dir).to_owned();
    let parent = w.dir.strip_suffix(&base).unwrap_or_default().to_owned();
    let confirm = t!("workspace.delete.confirm", name = base);
    let delete = with_prefixed_key("settings-worktree-delete-", wt_key, |k| row().key(k))
        .role("button")
        .label(confirm)
        .size(20.0, 20.0)
        .center()
        .radius(4.0)
        .focus_default(p)
        .child(icon(&ic::OUTLINE_TRASH, 16.0).color(p.icon_muted));
    let target = w.target(s);
    let active_dir = active.map(str::to_owned);
    let delete = if busy {
        delete.disabled(true).opacity(0.5).hit().cursor(rune::Cursor::NotAllowed)
    } else {
        ops.wire_delete(delete.hover(p.hover).press(p.pressed), active_dir, target)
    };
    let meta = if filtered {
        row().child(text(opencode_i18n::plural!("settings.workspaces.sessions.filtered", linked.len())).font(BODY).color(p.faint))
    } else {
        let label = opencode_i18n::plural!("settings.workspaces.sessions", linked.len(), project = w.name);
        let (before, after) = label.rfind(&w.name).map_or((label.as_str(), ""), |at| (&label[..at], &label[at + w.name.len()..]));
        row()
            .gap(0.0)
            .children((!before.is_empty()).then(|| text(before.to_owned()).font(BODY).color(p.faint)))
            .children(label.rfind(&w.name).map(|_| text(w.name.clone()).font(BODY).color(p.muted)))
            .children((!after.is_empty()).then(|| text(after.to_owned()).font(BODY).color(p.faint)))
    };
    let compact = is_rows_wrap();
    let folder = text(w.dir.clone())
        .font(BODY)
        .color(p.text)
        .spans(vec![rune::Span::new(parent.len(), w.dir.len()).weight(530.0)])
        .shrink()
        .min_w(0.0);
    let folder = if compact { folder.wrap_anywhere() } else { folder.truncate().help_when_truncated(w.dir.clone()).help_above() };
    let faint = |words: String| text(words).font(ACTIVE).color(p.faint);
    let now_ms = s.now_minute_ms();
    let status = if compact {
        None
    } else if deleting {
        Some(faint(t!("workspace.lifecycle.deleting").to_owned()).key("settings-worktree-deleting"))
    } else {
        linked.first().filter(|x| x.updated > 0).map(|x| {
            faint(inspect::relative_time(now_ms, x.updated))
                .key("settings-worktree-active")
                .focusable(true)
                .focus_default(p)
                .help(t!("settings.workspaces.lastActiveSession").to_owned())
                .help_above()
        })
    };
    let mut r = with_prefixed_key("settings-worktree-", wt_key, |k| col().key(k))
        .w_full()
        .gap(12.0)
        .pb(if divided { 20.0 } else { 0.0 })
        .mb(if divided { 20.0 } else { 0.0 })
        .child(
            row()
                .w_full()
                .gap(20.0)
                .items_start()
                .child(col().grow(1.0).shrink().min_w(0.0).gap(8.0).child(row().w_full().min_w(0.0).child(folder)).child(meta))
                .child(row().gap(12.0).center_y().children(status).children((!deleting).then_some(delete))),
        );
    if !linked.is_empty() {
        r = r.child(sessions(now_ms, p, &linked));
    }
    let r = r.children(followed.then(|| {
        el().pin(Some(0.0), None, Some(0.0), Some(0.0))
            .h(0.5)
            .fill(p.border)
            .opacity(if divided { 1.0 } else { 0.0 })
            .opacity_motion(FADE)
    }));
    let motion = with_prefixed_key("settings-worktree-motion-", wt_key, |k| col().key(k))
        .w_full()
        .clip_soft(0.0)
        .opacity(if collapsing { 0.0 } else { 1.0 })
        .opacity_motion(FADE)
        .child(r);
    if collapsing { motion.h(0.0) } else { motion }
}

fn sessions(now_ms: i64, p: &Pal, linked: &[&SessionInfo]) -> El {
    let n = linked.len();
    let rows = linked.iter().enumerate().map(|(i, x)| {
        let time = (n > 1 && x.updated > 0).then(|| text(inspect::relative_time(now_ms, x.updated)).font(BODY).color(p.faint));
        let title = if x.title.is_empty() { t!("rune.session.untitled").to_owned() } else { x.title.to_string() };
        with_prefixed_key("settings-worktree-session-", x.id.as_str(), |k| row().key(k))
            .w_full()
            .py(10.0)
            .pl(12.0)
            .pr(16.0)
            .gap(12.0)
            .center_y()
            .border_sides([0.0, 0.0, if i + 1 < n { 0.5 } else { 0.0 }, 0.0], p.border)
            .border_layout()
            .child(text(title).font(BODY).color(p.text).truncate().grow(1.0).shrink().min_w(0.0))
            .children(time)
    });
    col()
        .key("settings-worktree-sessions")
        .w_full()
        .radius(6.0)
        .fill(p.bg_base)
        .border(0.5, p.border)
        .border_layout()
        .clip_soft(0.0)
        .children(rows)
}
