//! The remote directory picker dialog view (`workspaces/selection/dialog.tsx:574-736`,
//! `dialog.css`): `<Dialog size="large" fit>` (`DialogSize::Large`, `Fit::Content`), its title and
//! the server's name, a hairline, then the path row, the recent projects, breadcrumbs and the
//! folder tree, and the selection beside Cancel and Select folder.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::popover::MENU;
use opencode_ui::virtual_key::{emit_prefixed_key, format_index_key, with_prefixed_key};
use opencode_ui::widgets::{DialogSize, Fit, button, dialog_window, sized_modal};
use rune::{Align, Color, Cx, Direction, El, EscapeBand, GrowthSpec, Side, TextStyle, Tx, col, icon, row, text};
use rune_kit::{Button, ButtonVariant, TextInput};
use rune_theme_opencode::icons as ic;
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::style::{UI, UI_MED};

use super::{BrowsingTree, Dir, Node, Open, Suggest, Tree};
use crate::host::ProjectsHost;

/// One tree row (`--trees-item-height`) and the indent each level adds.
const ROW_H: f32 = 24.0;
const INDENT: f32 = 16.0;

#[derive(Clone, Copy)]
enum PickerAction {
    Close,
    ToggleMore,
    ResolvePick,
}

fn run_picker_action(s: &mut dyn ProjectsHost, action: PickerAction, tx: &mut Tx) {
    match action {
        PickerAction::Close => super::close(s, tx),
        PickerAction::ToggleMore => super::toggle_more_projects(s, tx),
        PickerAction::ResolvePick => super::resolve_pick(s, tx),
    }
}

trait RemotePickerOps {
    fn wire_close(&self, el: El) -> El;
    fn wire_action_btn(&self, btn: Button, action: PickerAction) -> Button;
    fn wire_input(&self, input: TextInput, has_text: bool) -> TextInput;
    fn suggestions_shell(&self, p: &Pal) -> El;
    fn wire_escape(&self, el: El) -> El;
    fn wire_choose(&self, el: El, to: String) -> El;
    fn wire_nav_btn(&self, btn: Button, to: String) -> Button;
    fn wire_nav_el(&self, el: El, to: String) -> El;
    fn browser(&self, o: &Open, p: &Pal) -> El;
    fn wire_modal(&self, el: El) -> El;
    fn window(&self, zoom: f32) -> [f32; 2];
}

const _: Option<&dyn RemotePickerOps> = None;

struct HostPicker<'a, H>(&'a Cx<H>);

impl<H: ProjectsHost + 'static> RemotePickerOps for HostPicker<'_, H> {
    fn wire_close(&self, el: El) -> El {
        el.on_press(|s: &mut H, tx: &mut Tx| super::close(s, tx))
    }

    fn wire_action_btn(&self, btn: Button, action: PickerAction) -> Button {
        btn.on_press(move |s: &mut H, tx: &mut Tx| run_picker_action(s, action, tx))
    }

    fn wire_input(&self, mut input: TextInput, has_text: bool) -> TextInput {
        if has_text {
            input = input.clear_button().on_action(|s: &mut H, tx: &mut Tx| super::clear_input(s, tx));
        }
        input
            .on_edit_opt(|s: &mut H| super::input_edit(s))
            .on_change(|s: &mut H, tx: &mut Tx| super::typed(s, tx))
            .on_key(|s: &mut H, ev, tx| super::key(s, ev, tx))
    }

    fn suggestions_shell(&self, p: &Pal) -> El {
        suggestions_shell::<H>(p)
    }

    fn wire_escape(&self, el: El) -> El {
        el.on_escape(|s: &mut H, tx: &mut Tx| super::dismiss(s, tx))
    }

    fn wire_choose(&self, el: El, to: String) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| super::choose_input(s, to.clone(), tx))
    }

    fn wire_nav_btn(&self, btn: Button, to: String) -> Button {
        btn.on_press(move |s: &mut H, tx: &mut Tx| super::navigate(s, to.clone(), tx))
    }

    fn wire_nav_el(&self, el: El, to: String) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| super::navigate(s, to.clone(), tx))
    }

    fn browser(&self, o: &Open, p: &Pal) -> El {
        browser::<H>(o, p)
    }

    fn wire_modal(&self, el: El) -> El {
        el.modal_tx(true, |s: &mut H, tx: &mut Tx| super::dismiss(s, tx))
    }

    fn window(&self, zoom: f32) -> [f32; 2] {
        dialog_window(self.0, zoom)
    }
}

/// Renders the remote directory picker modal dialog while open; returns an empty `Vec` when closed.
pub fn view<H: ProjectsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    view_inner(s, p, &HostPicker(cx))
}

#[inline(never)]
fn view_inner(host: &dyn ProjectsHost, p: &Pal, ops: &dyn RemotePickerOps) -> Vec<El> {
    let Some(o) = host.remote_picker().open() else { return Vec::new() };
    let k = &kit(p);
    let titles = header_titles(o, p);
    let close = ops.wire_close(close_button_shell(p));
    let header = row().key("directory-picker-header").w_full().padding(16.0).items_start().child(titles).child(close);

    let placeholder = t!("dialog.directory.search.placeholder");
    let active_suggestion = match &o.suggest {
        Suggest::Shown { items, active: Some(i) } if *i < items.len() => Some(format!("suggestion-{i}")),
        _ => None,
    };
    let input = TextInput::new(&o.input).placeholder(placeholder).label(placeholder).active_descendant(active_suggestion).width(None).spellcheck(false).selection_style(p.field_selection);
    // `showClearButton`: only while something is typed.
    let mut input = ops.wire_input(input, !o.input.text.is_empty()).build(k).key("directory-picker-input").grow(1.0).shrink().min_w(0.0);
    if let Suggest::Shown { items, active } = &o.suggest {
        let list = ops.suggestions_shell(p)
            .anchored_fit("directory-picker-input", Side::Bottom, Align::Start, 4.0)
            .anchored_round()
            .escape_band(EscapeBand::POPOVER);
        // Keep in the `.raise()` pass so `popup-modal` (context menu from `CHROME_POPUP`,
        // portaled into `POPOVERS` after `DIALOG`) sorts in tree order above suggestions.
        let mut list = ops.wire_escape(list).raise();
        if let Some(w) = rune::memo::layout_with("directory-picker-input", |r| r[2])
            && w > 0.0
        {
            list = list.w(w);
        }
        for (i, item) in items.iter().enumerate() {
            let lit = Some(i) == *active;
            list = list.child(ops.wire_choose(suggestion_row_shell(p, i, item, &o.home, lit), item.clone()));
        }
        input = input.portal(opencode_ui::portal::POPOVERS, list);
    }
    let path = row().key("directory-picker-path").w_full().gap(8.0).center_y().child(input);

    let mut body = col().key("directory-picker-body").w_full().grow(1.0).min_h(0.0).gap(12.0).pt(14.0).px(16.0).child(path);
    if !o.recent.is_empty() {
        let mut chips = row().key("directory-picker-recent-list").w_full().gap(8.0).wrap();
        for proj in o.recent.iter().take(3) {
            let to = proj.directory.clone();
            let name = proj.name.clone();
            let full = super::display(&proj.directory, &o.home);
            let avatar = host.project_badge(p, Some(proj), &proj.name);
            let chip = button(name.clone(), ButtonVariant::Neutral)
                .label_with(move |font, color| row().gap(6.0).center_y().max_w(214.0).child(avatar).child(text(name).font(font).color(color).truncate().shrink().min_w(0.0)))
                .help(full);
            let chip = ops.wire_nav_btn(chip, to).build(k);
            let chip = with_prefixed_key("recent-", &proj.id, |key| chip.key(key)).focus_default(p);
            chips = chips.child(chip);
        }
        if o.recent.len() > 3 {
            let expanded = matches!(o.suggest, Suggest::MoreProjects { .. });
            let more = ops.wire_action_btn(button("…", ButtonVariant::Ghost).help(t!("dialog.directory.moreProjects")), PickerAction::ToggleMore);
            chips = chips.child(more.build(k).key("directory-picker-more-projects").label_static(t!("dialog.directory.moreProjects")).expanded(expanded).focus_default(p));
        }
        body = body.child(chips);
        if let Suggest::MoreProjects { active } = o.suggest {
            let menu = col().key("directory-picker-more-menu").role("menu").label_static(t!("dialog.directory.moreProjects"));
            let mut menu = menu.padding(MENU.inset).radius(MENU.radius()).fill(p.layer1).elevate(p.floating);
            let mut key_buf = [0u8; 32];
            for (i, project) in o.recent.iter().skip(3).enumerate() {
                let dir = project.directory.clone();
                let lit = i == active;
                let item = row()
                    .key(format_index_key(b"more-project-", i, &mut key_buf))
                    .role("menuitem")
                    .label(project.name.clone())
                    .help(dir.clone())
                    .focusable(true);
                let item = item.w_full().h(MENU.row_h).px(8.0).center_y().radius(MENU.row_radius).fill(if lit { p.row_active } else { Color::TRANSPARENT });
                let item = ops.wire_nav_el(item.hover(p.row_active).press(p.pressed).focus_inset(p), dir);
                menu = menu.child(item.child(text(project.name.clone()).font(UI).color(p.text).truncate()));
            }
            body = body.child(menu);
        }
    }

    if let Tree::Browsing(b) = &o.tree {
        let crumbs = breadcrumbs(&b.root, &o.home);
        let mut nav = row().role("navigation").label_static(t!("dialog.directory.breadcrumbs")).center_y().gap(2.0);
        for (i, (label, path)) in crumbs.into_iter().enumerate() {
            if i > 0 {
                nav = nav.child(icon(&ic::CHEVRON_RIGHT, 14.0).color(p.faint));
            }
            let crumb = ops.wire_nav_btn(button(label, ButtonVariant::Ghost).help(path.clone()), path);
            nav = nav.child(crumb.build(k).focus_default(p));
        }
        body = body.child(nav);
    }

    body = body.child(ops.browser(o, p));
    let picked = o.pickable().is_some();
    let cancel = ops.wire_action_btn(button(t!("common.cancel"), ButtonVariant::Neutral), PickerAction::Close);
    let cancel = cancel.build(k).key("directory-picker-cancel").focus_default(p);
    let select = button(t!("dialog.directory.action.selectFolder"), ButtonVariant::Contrast).disabled(!picked);
    let select = ops.wire_action_btn(select, PickerAction::ResolvePick).build(k).key("directory-picker-select").focus_default(p);
    let select = opencode_ui::widgets::not_allowed(select, !picked);
    let footer = row().key("directory-picker-footer").w_full().padding(16.0).gap(8.0).center_y().child(selection_label(o, p)).child(cancel).child(select);

    // `<Dialog size="large" fit>` (`workspaces/selection/dialog.tsx`): large, on bg-base with
    // 12 pt corners, as tall as its content up to the large height.
    let card = col()
        .w_full()
        .radius(12.0)
        .fill(p.bg_base)
        .elevate(p.overlay)
        // The clip on a child: on the card it would clip the card's own shadow too.
        .child(
            col()
                .w_full()
                .clip_rounded(12.0)
                .child(header)
                // `divider-v2`: a 1 point rule drawn at half its height (`scaleY(0.5)`).
                .child(rune::hairline(p.q.border_strong).w_full())
                .child(body)
                .child(footer),
        );
    let card = ops.wire_modal(col().key("directory-picker").role("dialog").label(o.title.clone())).child(card);
    sized_modal("directory-picker-modal", p, DialogSize::Large, Fit::Content, ops.window(host.zoom()), card)
}

fn header_titles(o: &Open, p: &Pal) -> El {
    let title = text(o.title.clone()).font(TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04)).color(p.text);
    let subtitle = text(o.subtitle.clone()).font(TextStyle::new(11.0, 440.0).lh(12.0).tracking(0.05)).color(p.muted).truncate().dir(Direction::Ltr);
    col().key("directory-picker-titles").grow(1.0).shrink().min_w(0.0).gap(8.0).child(title).child(subtitle)
}

fn close_button_shell(p: &Pal) -> El {
    let close_label = t!("common.close");
    let shell = row().key("directory-picker-close").role("button").label_static(close_label).help(close_label).help_keys([t!("common.key.esc")]);
    let shell = shell.size(20.0, 20.0).mt(-2.0).mr(-2.0).radius(4.0).center().focus_default(p).hover(p.hover).press(p.pressed);
    shell.child(icon(&ic::CLOSE, 20.0).color(p.icon_muted))
}

fn suggestions_shell<H: ProjectsHost + 'static>(p: &Pal) -> El {
    let shell = col()
        .key("directory-picker-suggestions")
        .role("listbox")
        .label_static(t!("rune.composer.directories"))
        .min_w(160.0)
        .padding(MENU.inset)
        .radius(MENU.radius());
    shell.fill(p.layer1).elevate(p.floating).on_press(|_: &mut H| {})
}

fn suggestion_row_shell(p: &Pal, i: usize, item: &str, home: &str, lit: bool) -> El {
    let shown = super::display(item, home);
    let sep = if shown.contains('\\') { '\\' } else { '/' };
    let display = if shown.ends_with(['/', '\\']) { shown } else { format!("{shown}{sep}") };
    let label = text(display).font(UI).color(if lit { p.text } else { p.muted }).truncate().dir(Direction::Ltr);
    let mut key_buf = [0u8; 32];
    let shell = row()
        .key(format_index_key(b"suggestion-", i, &mut key_buf))
        .role("option")
        .focus_selected(lit)
        .w_full()
        .px(8.0)
        .py(6.0)
        .radius(MENU.row_radius);
    shell.fill(if lit { p.row_active } else { Color::TRANSPARENT }).hover(p.row_active).focus_inset(p).child(label)
}

fn breadcrumbs(root: &str, home: &str) -> Vec<(String, String)> {
    let mut crumbs = Vec::new();
    let mut path = root.to_owned();
    loop {
        let parent = super::parent_of(&path);
        let label = if path == home {
            "~"
        } else if parent == path {
            &path
        } else {
            opencode_kit::path::basename(&path)
        };
        crumbs.push((label.to_owned(), path.clone()));
        if parent == path {
            break;
        }
        path = if path == home { super::root_of(&path) } else { parent };
    }
    crumbs.reverse();
    let lead = if crumbs.get(1).is_some_and(|(label, _)| label == "~") { 2 } else { 1 };
    if crumbs.len() > lead + 3 {
        crumbs.drain(lead..crumbs.len() - 3);
        if let Some(slot) = crumbs.get_mut(lead) {
            slot.0 = "…".into();
        }
    }
    crumbs
}

fn selection_label(o: &Open, p: &Pal) -> El {
    let picked = o.pickable();
    let selection = picked.as_deref().map(|r| super::shorten(r, &o.home)).unwrap_or_default();
    let full = picked.as_deref().map(|r| super::display(r, &o.home)).unwrap_or_default();
    let mut chosen = text(selection.clone()).key("directory-picker-selection").font(UI).color(p.faint).truncate().dir(Direction::Ltr).grow(1.0).shrink().min_w(0.0);
    if full != selection {
        chosen = chosen.help(full);
    }
    chosen
}

/// `directory-picker-browser`: 280 tall, 6 in, a 0.5 pt border (a whole device pixel that
/// takes its room, as a CSS border does), 6 pt corners on bg-base; the root's folders as a
/// tree, or Loading, or why it can't be read.
fn browser<H: ProjectsHost + 'static>(o: &Open, p: &Pal) -> El {
    let frame = col().key("directory-picker-browser").w_full().h(280.0).shrink().min_h(0.0).padding(6.0).radius(6.0);
    let frame = frame.fill(p.bg_base).border(0.5, p.border).border_layout();
    let state = |words: &str| frame.clone().center().child(text(words.to_owned()).font(UI).color(p.muted));
    let Tree::Browsing(b) = &o.tree else {
        return if o.tree == Tree::Failed { state(t!("dialog.directory.readError")) } else { state(t!("common.loading")) };
    };
    match b.nodes.get(&b.root) {
        Some(Node::Loading { .. }) | None => return state(t!("common.loading")),
        Some(Node::Failed) => return state(t!("dialog.directory.readError")),
        Some(Node::Loaded(_)) => {}
    }
    let mut out: Vec<(Dir, usize)> = Vec::new();
    flatten(&b.root, 0, &b.nodes, &b.expanded, &mut out);
    let rows: Rc<[(Dir, usize)]> = Rc::from(out);
    let count = rows.len();
    let version = tree_rows_version(o, b, &rows, p);
    let keys = Rc::clone(&rows);
    let pal = *p;
    let list = col()
        .key("directory-picker-tree-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows_key_with(
            count,
            ROW_H,
            move |_: &H, i, emit| {
                if let Some((d, _)) = keys.get(i) {
                    emit_prefixed_key("dir-", &d.absolute, emit);
                }
            },
            move |s: &H, i| {
                let Some((d, depth)) = rows.get(i) else { return rune::el() };
                let Some(open_state) = s.remote_picker().open() else { return rune::el() };
                let Tree::Browsing(b) = &open_state.tree else { return rune::el() };
                let open = b.expanded.contains(&d.absolute);
                let lit = b.selected.as_deref() == Some(d.absolute.as_str());
                let failed = matches!(b.nodes.get(&d.absolute), Some(Node::Failed));
                let is_git = open_state.git(&d.absolute);
                let to = d.absolute.clone();
                tree_row_shell(&pal, d, *depth, open, lit, failed, is_git)
                    .on_press(move |s: &mut H, tx: &mut Tx| super::toggle(s, &to, tx))
            },
        )
        .virtual_rows_version(version);
    // Desktop's Pierre tree scrolls itself with its own bar (`workspaces/selection/dialog.tsx:533`),
    // its `--trees-fg` left at the tree's default, text-base on bg-base.
    let bar = opencode_ui::scroller::Bar::Tree { fg: p.text, bg: p.bg_base };
    frame.child(opencode_ui::scroller::scroller("directory-picker-tree").bar(bar).build::<H>(
        p,
        col().role("tree").label_static(t!("rune.composer.directories")).w_full().grow(1.0).min_h(0.0),
        list,
    ))
}

fn f32_bits(v: f32) -> u32 {
    if v.is_nan() { f32::NAN.to_bits() } else if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() }
}

fn color_bits(c: Color) -> [u32; 4] {
    [f32_bits(c.r), f32_bits(c.g), f32_bits(c.b), f32_bits(c.a)]
}

fn tree_rows_version(o: &Open, b: &BrowsingTree, rows: &[(Dir, usize)], p: &Pal) -> u64 {
    let mut h = DefaultHasher::new();
    rows.len().hash(&mut h);
    for (d, depth) in rows {
        let open = b.expanded.contains(&d.absolute);
        let lit = b.selected.as_deref() == Some(d.absolute.as_str());
        let failed = matches!(b.nodes.get(&d.absolute), Some(Node::Failed));
        (&d.absolute, &d.name, depth, open, lit, failed).hash(&mut h);
    }
    o.git.hash(&mut h);
    (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()).hash(&mut h);
    (
        color_bits(p.text),
        color_bits(p.muted),
        color_bits(p.faint),
        color_bits(p.icon_muted),
        color_bits(p.layer3),
        color_bits(p.hover),
        color_bits(p.pressed),
        color_bits(p.border),
        color_bits(opencode_ui::focus::color(p)),
    )
        .hash(&mut h);
    (
        rune::text::font_epoch(),
        opencode_ui::style::settled_software(),
        opencode_i18n::locale().id(),
        opencode_i18n::I18N.locale_revision(),
        opencode_i18n::direction() as u8,
    )
        .hash(&mut h);
    h.finish()
}

fn tree_row_shell(p: &Pal, d: &Dir, depth: usize, open: bool, lit: bool, failed: bool, is_git: bool) -> El {
    let mut r = with_prefixed_key("dir-", &d.absolute, |k| row().key(k))
        .role("treeitem")
        .label(d.name.clone())
        .expanded(open)
        .w_full()
        .h(ROW_H)
        .pl(8.0 + depth as f32 * INDENT)
        .pr(8.0)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .focus_inset(p)
        .hover(p.hover)
        .child(
            opencode_ui::style::turn_icon(
                icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted),
                if open { 0.0 } else { -std::f32::consts::FRAC_PI_2 },
            )
            .mirror_in_rtl(),
        )
        .child(icon(&ic::FOLDER, 14.0).color(p.icon_muted))
        .child(
            text(d.name.clone())
                .font(if lit { UI_MED } else { UI })
                .color(if lit { p.text } else if failed { p.faint } else { p.muted })
                .truncate()
                .shrink()
                .min_w(0.0),
        );
    if is_git {
        let label = text(t!("dialog.directory.gitRepo")).font(TextStyle::new(11.0, 530.0).lh(12.0).tracking(0.05)).color(p.muted);
        r = r.child(row().key("git").h(16.0).px(4.0).radius(2.0).center_y().fill(p.layer3).child(label));
    }
    if lit {
        r = r.fill(p.pressed).box_shadow(Pal::ring_in(p.border));
    }
    r
}

/// The open folders' rows, each folder's children right under it.
fn flatten(dir: &str, depth: usize, nodes: &BTreeMap<String, Node>, expanded: &BTreeSet<String>, out: &mut Vec<(Dir, usize)>) {
    let Some(Node::Loaded(children)) = nodes.get(dir) else { return };
    for c in children {
        out.push((c.clone(), depth));
        if expanded.contains(&c.absolute) {
            flatten(&c.absolute, depth + 1, nodes, expanded, out);
        }
    }
}
