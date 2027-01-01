//! Settings › Projects (`settings/workspaces/projects.tsx`, `project-row.tsx`): the server's
//! projects, the ones in use first, the rest under a fold (Other projects, with their count);
//! Add project; a search once there are more than seven or any others; each row with its avatar,
//! name and ⋯ menu (Add project, Reveal in the file manager).

#[cfg(target_arch = "wasm32")]
use std::any::Any;
use std::borrow::Cow;
#[cfg(target_arch = "wasm32")]
use std::marker::PhantomData;

use opencode_i18n::t;
use opencode_kit::model::Project;
use opencode_kit::path;
use opencode_search::case_fold::{contains_fold, lower_query};
use opencode_ui::focus::FocusExt;
use opencode_ui::popup::PopupHost;
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets;
use rune::{Align, Color, El, Key, KeyEvent, TextEdit, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant};
use rune_theme_opencode::icons as ic;
use opencode_ui::palette::{Pal, kit};

#[cfg(target_arch = "wasm32")]
use super::project::split_bridge;
#[cfg(not(target_arch = "wasm32"))]
use super::{filter_field, ghost_button, header_with, page, tab_no_results};
use crate::host::SettingsHost;

#[cfg(not(target_arch = "wasm32"))] fn open_page_op(s: &mut dyn SettingsHost, pg: super::Page, tx: &mut Tx) { super::open_page(s, pg, tx); }
#[cfg(target_arch = "wasm32")] fn open_page_op(s: &mut dyn SettingsHost, pg: super::Page, tx: &mut Tx) { split_bridge::open_page(s, pg, tx); }
#[cfg(not(target_arch = "wasm32"))] fn header_with_op(p: &Pal, title: &str, description: &str, actions: Option<El>) -> El { header_with(p, title, description, actions) }
#[cfg(target_arch = "wasm32")] fn header_with_op(p: &Pal, title: &str, description: &str, actions: Option<El>) -> El { split_bridge::header_with_ops(p, title, description, actions) }
#[cfg(not(target_arch = "wasm32"))] fn page_op(p: &Pal, key: &str, head: El, body: El) -> El { page(p, key, head, body) }
#[cfg(target_arch = "wasm32")] fn page_op(p: &Pal, key: &str, head: El, body: El) -> El { split_bridge::page_with_ops(p, key, head, body, false) }
#[cfg(not(target_arch = "wasm32"))] fn tab_no_results_op(p: &Pal, key: &str, query: &str) -> El { tab_no_results(p, key, query) }
#[cfg(target_arch = "wasm32")] fn tab_no_results_op(p: &Pal, key: &str, query: &str) -> El { split_bridge::tab_no_results(p, key, query) }
#[cfg(not(target_arch = "wasm32"))] fn revealable_op(s: &dyn SettingsHost, p: &Pal, target: &str, inset: f32, row_el: El) -> El { super::revealable(s, p, target, inset, row_el) }
#[cfg(target_arch = "wasm32")] fn revealable_op(s: &dyn SettingsHost, p: &Pal, target: &str, inset: f32, row_el: El) -> El { split_bridge::revealable(s, p, target, inset, row_el) }
#[cfg(not(target_arch = "wasm32"))] fn project_name_op(x: &Project) -> String { name(x) }
#[cfg(target_arch = "wasm32")] fn project_name_op(x: &Project) -> String { split_bridge::project_name(x) }
#[cfg(not(target_arch = "wasm32"))] fn cold_name_str(p: &Project) -> &str { name_str(p) }
#[cfg(target_arch = "wasm32")]
#[inline]
fn cold_name_str(p: &Project) -> &str {
    if !p.name.is_empty() { return &p.name; }
    let base = path::basename(&p.directory);
    if base.is_empty() { &p.directory } else { base }
}

/// A project's name: 13 on 20 at 530.
const NAME: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);
/// The fold's title and count (`.settings-models-group-title` `settings.css:1555-1559`, `.project-settings-shared-count` `project.css:178-191`).
const FOLD: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0);

#[derive(Default)]
pub struct State {
    pub filter: TextEdit,
    /// Other projects unfolded.
    pub others: bool,
}

fn folder_name_str(dir: &str) -> &str {
    let base = path::basename(dir);
    if base.is_empty() { dir } else { base }
}

/// The final path segment of `dir`, or `dir` itself when empty.
pub fn folder_name(dir: &str) -> String {
    folder_name_str(dir).to_owned()
}

/// Borrowed counterpart to [`name`]: the project's name, else its folder's (`displayName`).
fn name_str(p: &Project) -> &str {
    if p.name.is_empty() { folder_name_str(&p.directory) } else { &p.name }
}

/// What a project goes by: its name, else its folder's (`displayName`).
pub fn name(p: &Project) -> String {
    name_str(p).to_owned()
}

/// Opens the project folder chooser while keeping Settings open, then opens `Page::Project`
/// (`Tab::General`) for the chosen folder.
fn open_add_project(s: &mut dyn SettingsHost, tx: &mut Tx) {
    s.open_project_dialog(tx);
}

fn toggle_others(s: &mut dyn SettingsHost, tx: &mut Tx) {
    tx.instant();
    s.settings_pages_mut().projects.others = !s.settings_pages().projects.others;
}

fn open_project_general(s: &mut dyn SettingsHost, dir: &str, tx: &mut Tx) {
    open_page_op(s, super::Page::Project(dir.to_owned(), super::project::Tab::General), tx);
}

fn rename_key(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != Key::Escape {
        return false;
    }
    tx.instant();
    s.settings_pages_mut().project.renaming = None;
    true
}

/// Whether the Projects filter search bar is visible (more than 7 projects or any "other" projects).
pub(crate) fn searchable(s: &dyn SettingsHost) -> bool {
    let used = s.used_projects();
    let others = s.other_projects();
    used.len() + others.len() > 7 || !others.is_empty()
}

trait ProjectsOps {
    fn header_add_button(&self, p: &Pal) -> El;
    fn switcher(&self, p: &Pal) -> Option<El>;
    fn subtabs(&self, _p: &Pal) -> Option<El> { None }
    fn search_field(&self, p: &Pal, edit: &TextEdit) -> El;
    fn others_trigger(&self, p: &Pal, count: usize, open: bool) -> El;
    fn wire_empty_add(&self, btn: Button) -> Button;
    fn menu_open(&self, key: &str) -> bool;
    fn wire_rename(&self, field: El) -> El;
    fn wire_open(&self, open: El, dir: String) -> El;
    fn row_menu(&self, p: &Pal, x: &Project, key: &str) -> El;
}

const _: Option<&dyn ProjectsOps> = None;

#[cfg(not(target_arch = "wasm32"))]
impl<H: SettingsHost + PopupHost + 'static> ProjectsOps for H {
    fn header_add_button(&self, p: &Pal) -> El {
        ghost_button::<H>(p, "settings-add-project", t!("home.project.add"), Some(&ic::PLUS), true, true, open_add_project)
    }
    fn switcher(&self, p: &Pal) -> Option<El> { super::servers::switcher(self, p) }
    fn subtabs(&self, p: &Pal) -> Option<El> { Some(super::subtabs::projects::<H>(p, &super::Page::Projects)) }
    fn search_field(&self, p: &Pal, edit: &TextEdit) -> El {
        filter_field::<H>(p, "settings-projects-search", t!("settings.projects.search.placeholder"), edit, |st| &mut st.projects.filter)
    }
    fn others_trigger(&self, p: &Pal, count: usize, open: bool) -> El {
        crate::count_fold_trigger::<H>(p, "settings-projects-others", t!("settings.projects.other"), count, open, toggle_others)
    }
    fn wire_empty_add(&self, btn: Button) -> Button {
        btn.on_press(|s: &mut H, tx: &mut Tx| open_add_project(s, tx))
    }
    fn menu_open(&self, key: &str) -> bool {
        self.popup().open_at(key)
    }
    fn wire_rename(&self, field: El) -> El {
        field
            .on_edit(|s: &mut H| &mut s.settings_pages_mut().project.rename)
            .on_submit(|s: &mut H, tx: &mut Tx| super::project::commit_project_rename(s, tx))
            .on_key(|s: &mut H, ev: &KeyEvent, tx: &mut Tx| rename_key(s, ev, tx))
    }
    fn wire_open(&self, open: El, dir: String) -> El {
        open.on_press(move |s: &mut H, tx: &mut Tx| open_project_general(s, &dir, tx))
    }
    fn row_menu(&self, p: &Pal, x: &Project, key: &str) -> El {
        super::project::options_with(self, p, x, key, 20.0, true)
    }
}

#[cfg(target_arch = "wasm32")]
struct WasmProjectsOps<'a, H> {
    host: &'a dyn Any,
    _marker: PhantomData<fn() -> H>,
}

#[cfg(target_arch = "wasm32")]
impl<H: 'static> ProjectsOps for WasmProjectsOps<'_, H> {
    fn header_add_button(&self, p: &Pal) -> El {
        split_bridge::ghost_button(p, "settings-add-project", t!("home.project.add"), Some(&ic::PLUS), true, true, open_add_project)
    }
    fn switcher(&self, p: &Pal) -> Option<El> { split_bridge::servers_switcher(self.host, p) }
    fn subtabs(&self, p: &Pal) -> Option<El> { split_bridge::projects_subtabs(p) }
    fn search_field(&self, p: &Pal, edit: &TextEdit) -> El {
        split_bridge::filter_field(p, "settings-projects-search", t!("settings.projects.search.placeholder"), edit, |st| &mut st.projects.filter)
    }
    fn others_trigger(&self, p: &Pal, count: usize, open: bool) -> El {
        split_bridge::count_fold_trigger(p, "settings-projects-others", t!("settings.projects.other"), count, open, toggle_others)
    }
    fn wire_empty_add(&self, btn: Button) -> Button {
        btn.on_press(|s: &mut H, tx: &mut Tx| split_bridge::with_settings_host_mut(s, |h| open_add_project(h, tx)))
    }
    fn menu_open(&self, key: &str) -> bool { split_bridge::menu_open(self.host, key) }
    fn wire_rename(&self, field: El) -> El {
        field
            .on_edit_opt(|s: &mut H| split_bridge::project_rename_field_mut(s))
            .on_submit(|s: &mut H, tx: &mut Tx| split_bridge::with_settings_host_mut(s, |h| super::project::commit_project_rename_impl(h, tx)))
            .on_key(|s: &mut H, ev: &KeyEvent, tx: &mut Tx| split_bridge::with_settings_host_mut_or(s, false, |h| rename_key(h, ev, tx)))
    }
    fn wire_open(&self, open: El, dir: String) -> El {
        open.on_press(move |s: &mut H, tx: &mut Tx| split_bridge::with_settings_host_mut(s, |h| open_project_general(h, &dir, tx)))
    }
    fn row_menu(&self, p: &Pal, x: &Project, key: &str) -> El {
        super::project::options_with_any(self.host, p, x, key, 20.0, true)
    }
}

#[inline]
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    #[cfg(target_arch = "wasm32")]
    { split_bridge::projects_view(s, p) }
    #[cfg(not(target_arch = "wasm32"))]
    { view_inner(s, s, p) }
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn view_any<H: 'static>(host: &dyn Any, p: &Pal) -> El {
    let Some(s) = split_bridge::as_settings_host(host) else { return el() };
    view_inner(s, &WasmProjectsOps::<H> { host, _marker: PhantomData }, p)
}

#[inline(never)]
fn view_inner(s: &dyn SettingsHost, ops: &dyn ProjectsOps, p: &Pal) -> El {
    let used = s.used_projects();
    let others = s.other_projects();
    let searchable = used.len() + others.len() > 7 || !others.is_empty();
    let query = if searchable { lower_query(s.settings_pages().projects.filter.text.trim()) } else { Cow::Borrowed("") };
    let hit = |x: &&Project| query.is_empty() || contains_fold(cold_name_str(x), &query) || contains_fold(&x.directory, &query);
    let added: Vec<&Project> = used.iter().copied().filter(hit).collect();
    let rest: Vec<&Project> = others.iter().copied().filter(hit).collect();
    let add = (!(used.is_empty() && others.is_empty())).then(|| ops.header_add_button(p));
    let actions = match (add, ops.switcher(p)) {
        (Some(a), Some(sw)) => Some(row().gap(8.0).center_y().child(a).child(sw)),
        (a, sw) => a.or(sw),
    };
    let mut head = col().w_full().gap(20.0).child(header_with_op(p, t!("settings.projects.title"), t!("settings.projects.description"), actions)).children(ops.subtabs(p));
    if searchable {
        head = head.child(ops.search_field(p, &s.settings_pages().projects.filter));
    }
    let body = if used.is_empty() && others.is_empty() {
        empty(p, ops)
    } else if added.is_empty() && rest.is_empty() {
        tab_no_results_op(p, "settings-projects-empty", &query)
    } else {
        let mut list = col().key("settings-projects").w_full().gap(12.0);
        if !added.is_empty() {
            list = list.child(project_list(s, ops, p, "settings-project-list", &added, false));
        }
        if !rest.is_empty() {
            if query.is_empty() {
                list = list.child(ops.others_trigger(p, others.len(), s.settings_pages().projects.others));
            } else {
                list = list.child(text(t!("settings.projects.other")).font(FOLD).color(p.muted));
            }
            if s.settings_pages().projects.others || !query.is_empty() {
                list = list.child(project_list(s, ops, p, "settings-other-project-list", &rest, true));
            }
        }
        list
    };
    page_op(p, "settings-projects-page", head, body)
}

/// `settings-project-empty-card`: the folder, No projects yet, and Add project.
#[inline(never)]
fn empty(p: &Pal, ops: &dyn ProjectsOps) -> El {
    let add = ops.wire_empty_add(widgets::button(t!("home.project.add"), ButtonVariant::Neutral).icon(&ic::PLUS)).build(&kit(p));
    col()
        .key("settings-project-empty-card")
        .w_full()
        .px(24.0)
        .py(96.0)
        .gap(8.0)
        .items_center()
        .radius(8.0)
        .fill(p.layer1)
        .box_shadow(Pal::ring_in(p.border_muted))
        .child(icon(&ic::FOLDER, 24.0).color(p.icon_muted).mb(8.0))
        .child(text(t!("settings.projects.empty.title")).font(FOLD).color(p.text).wrap().align(Align::Center))
        .child(text(t!("settings.projects.empty.description")).font(super::NAME_REGULAR).color(p.muted).wrap().align(Align::Center))
        .child(el().mt(24.0).child(add))
}

/// `.settings-project-list`: a card of 40 pt rows 4 in, split by inset rules; one row alone is
/// 48 pt, 16 in.
#[inline(never)]
fn project_list(s: &dyn SettingsHost, ops: &dyn ProjectsOps, p: &Pal, key: &str, projects: &[&Project], others: bool) -> El {
    let alone = projects.len() == 1;
    let n = projects.len();
    let mut list = col()
        .key(key)
        .role("list")
        .w_full()
        .radius(8.0)
        .fill(p.layer1)
        .box_shadow(Pal::ring_in(p.border_muted))
        .clip_rounded(8.0);
    for (i, x) in projects.iter().enumerate() {
        let card = card(s, ops, p, x, others, alone);
        let shell = with_prefixed_key("setting-project-", &x.directory, |k| col().key(k))
            .w_full()
            .px(if alone { 0.0 } else { 4.0 })
            .py(if alone { 0.0 } else { 4.0 })
            .child(card)
            // `.settings-project-row-shell` (`margin-inline: 4px`) + `::after { inset-inline: 12px }` = 16 pt from card edge.
            .children((i + 1 < n).then(|| el().pin(Some(16.0), None, Some(16.0), Some(0.0)).h(0.5).fill(p.border)));
        list = list.child(with_prefixed_key("project-", &x.directory, |target| {
            revealable_op(s, p, target, 0.0, shell)
        }));
    }
    list
}

/// `SettingsProjectRow`: the project's avatar and name, which open its own pages, and its menu.
#[inline(never)]
fn card(s: &dyn SettingsHost, ops: &dyn ProjectsOps, p: &Pal, x: &Project, _other: bool, alone: bool) -> El {
    let label = project_name_op(x);
    let menu_open = with_prefixed_key("settings-project-menu-", &x.directory, |k| ops.menu_open(k));
    let st = &s.settings_pages().project;
    let renaming = st.renaming.as_deref() == Some(x.directory.as_str());
    let card = with_prefixed_key("settings-project-", &x.directory, |k| row().key(k))
        .role("listitem")
        .label(label.clone())
        .w_full()
        .h(if alone { 48.0 } else { 40.0 })
        .px(if alone { 16.0 } else { 12.0 })
        .gap(8.0)
        .center_y()
        .radius(if alone { 8.0 } else { 4.0 })
        .fill(if menu_open || renaming { p.layer2 } else { Color::TRANSPARENT })
        .hover(p.layer2);
    if renaming {
        let field = ops.wire_rename(
            opencode_ui::style::field(&st.rename, NAME)
                .key("settings-project-rename")
                .spellcheck(s.settings().spellcheck)
                .single_line()
                .dir(rune::Direction::Auto)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .color(p.text)
                .caret(p.text, p.selection)
                .selection_style(p.field_selection)
                .label_static(t!("common.rename")),
        );
        return card.child(row().grow(1.0).shrink().min_w(0.0).gap(8.0).center_y().child(SettingsHost::project_badge(s, p, Some(x), &label)).child(field));
    }
    // The button opens the project and covers the whole row, so its inset ring is the row's, as
    // `.settings-project-card:has(> button:first-child:focus-visible)` draws it (opencode#64909);
    // the menu's button sits over its end with a ring of its own.
    let open = ops
        .wire_open(
            row()
                .key("open")
                .role("button")
                .label(label.clone())
                .help(x.directory.clone())
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .pl(if alone { 16.0 } else { 12.0 })
                .pr(if alone { 16.0 } else { 12.0 } + 20.0 + 8.0)
                .radius(if alone { 8.0 } else { 4.0 })
                .focus_inset(p)
                .gap(8.0)
                .center_y(),
            x.directory.clone(),
        )
        .child(SettingsHost::project_badge(s, p, Some(x), &label))
        .child(text(label).font(NAME).color(p.text).truncate());
    let menu = with_prefixed_key("settings-project-menu-", &x.directory, |k| ops.row_menu(p, x, k));
    card.child(open).child(rune::spacer()).child(menu)
}

/// A row's field lost focus: the rename is dropped, as a click away drops Desktop's.
pub fn poll(s: &mut dyn SettingsHost) -> bool {
    #[cfg(target_arch = "wasm32")]
    { split_bridge::projects_poll(s) }
    #[cfg(not(target_arch = "wasm32"))]
    { poll_impl(s) }
}

pub(super) fn poll_impl(s: &mut dyn SettingsHost) -> bool {
    let st = &s.settings_pages().project;
    if st.renaming.is_none() || st.rename.focused {
        return false;
    }
    s.settings_pages_mut().project.renaming = None;
    true
}
