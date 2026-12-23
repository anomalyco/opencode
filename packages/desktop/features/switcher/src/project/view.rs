//! The project/worktree/branch switcher dialog view (`new-session/location/dialog.tsx`):
//! `<Dialog size="large" fit>` on `bg-base` with `--v2-elevation-overlay` and 12 pt corners.

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_search::query::{Highlight, Lit};
use opencode_ui::dialog as dlg;
use opencode_ui::focus::FocusExt as _;
use opencode_ui::keycap::{self, Size as KeycapSize, Tone as KeycapTone};
use opencode_ui::keymap::Bind;
use opencode_ui::palette::Pal;
use opencode_ui::popover::ViewportWindow;
use opencode_ui::scroller::{Bar, scroller};
use opencode_ui::style::{UI, hover_reveal};
use opencode_ui::widgets::DialogSize;
use rune::{Cx, Direction, El, PointerEvent, Transition, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::{ProjectSwitcherHost, RowKind, StepMode, SwitcherRow, active, branches, rows_slice, same_directory, servers};

/// Row-count threshold above which [`view`] windows offscreen rows behind exact-height spacers.
const WINDOW_THRESHOLD: usize = 24;
const ROW_STRIDE: f32 = dlg::COMPACT_ROW_H + dlg::COMPACT_ROW_GAP;

static DASHED_SQUARE: rune::Icon = rune::Icon {
    name: "dashed-square",
    view: 16.0,
    body: r#"<path d="M4 2.5H2.5V4 M6.5 2.5H9.5 M12 2.5H13.5V4 M13.5 6.5V9.5 M13.5 12V13.5H12 M9.5 13.5H6.5 M4 13.5H2.5V12 M2.5 9.5V6.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

struct ProjectRowSpec<'a> {
    r: &'a SwitcherRow,
    active: bool,
    q: &'a str,
    w: f32,
    reveal_on_hover: bool,
}

trait ProjectSwitcherOps {
    fn wire_back(&self, node: El) -> El;
    fn wire_input(&self, input: El) -> El;
    fn wire_row(&self, line: El, key: &str) -> El;
    fn wire_choose(&self, node: El, key: &'static str) -> El;
    fn wire_drill_worktrees(&self, node: El, server: Option<ServerKey>, pid: String, key: String) -> El;
    fn scroll(&self, p: &Pal, viewport: El, list: El) -> El;
    fn wire_modal_close(&self, card: El) -> El;
}

const _: Option<&dyn ProjectSwitcherOps> = None;

impl<H: ProjectSwitcherHost + 'static> ProjectSwitcherOps for H {
    fn wire_back(&self, node: El) -> El {
        node.on_press(|s: &mut H, tx: &mut Tx| super::back(s, tx))
    }

    fn wire_input(&self, input: El) -> El {
        input
            .on_edit(|s: &mut H| &mut s.project_switcher_mut().search)
            .on_input_change(|s: &mut H, tx: &mut Tx| super::branch_search(s, tx))
            .on_input_key(|s: &mut H, ev, tx| super::key_or_shortcut(s, ev, tx))
    }

    fn wire_row(&self, line: El, key: &str) -> El {
        let hover = key.to_owned();
        let press = key.to_owned();
        line.on_pointer_move_local(move |s: &mut H, ev: PointerEvent, tx: &mut Tx| super::row_pointer_move(s, &hover, ev, tx))
            .on_press(move |s: &mut H, tx: &mut Tx| super::choose(s, &press, tx))
    }

    fn wire_choose(&self, node: El, key: &'static str) -> El {
        node.on_press(move |s: &mut H, tx: &mut Tx| super::choose(s, key, tx))
    }

    fn wire_drill_worktrees(&self, node: El, server: Option<ServerKey>, pid: String, key: String) -> El {
        node.on_press(move |s: &mut H, tx: &mut Tx| super::drill_server_worktrees(s, server.clone(), &pid, key.clone(), tx))
    }

    fn scroll(&self, p: &Pal, viewport: El, list: El) -> El {
        scroller("project-switcher-scroll").bar(Bar::MenuScroll).build::<H>(p, viewport, list)
    }

    fn wire_modal_close(&self, card: El) -> El {
        card.modal_tx(true, |s: &mut H, tx: &mut Tx| super::close_with_tx(s, true, tx))
    }
}

/// The dialog (`<Dialog size="large" fit>`, `new-session/location/dialog.tsx`): large, on bg-base
/// with `--v2-elevation-overlay` and 12 pt corners, as tall as it needs up to the size's height,
/// growing down from the size's top edge. The search field (28 tall, transparent, the placeholder
/// in the base ink at half strength), a hairline 8 below it, and the rows 4 apart under it.
pub fn view<H: ProjectSwitcherHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> [El; 2] {
    let win = cx
        .layout_size("window")
        .or_else(|| cx.layout_size("zoomed"))
        .unwrap_or([1280.0 / s.zoom().max(1e-3), 820.0 / s.zoom().max(1e-3)]);
    view_inner(s, s, p, win)
}

#[inline(never)]
fn view_inner(host: &dyn ProjectSwitcherHost, ops: &dyn ProjectSwitcherOps, p: &Pal, win: [f32; 2]) -> [El; 2] {
    let size = DialogSize::Large;
    let (w, max_h) = (size.width(win[0]), size.height(win[1]));
    let Some(open) = host.project_switcher().state.open_state() else {
        return [el().key("project-switcher-scrim"), el().key("project-switcher")];
    };
    let q = host.project_switcher().query();
    let list_rows = rows_slice(host);
    let lit = active(host, &list_rows);
    let (placeholder, step_title) = step_meta(&open.mode);

    // Every step past the first steps back from the search field's arrow (`dialog.tsx`:
    // `view().ownsEscape`), the worktree step too (opencode#66090). A dialog opened on one
    // project's worktrees alone has no step to go back to (`step().history.length > 0`,
    // opencode#66096).
    let leading = if !matches!(open.mode, StepMode::Projects) && !open.history.is_empty() {
        ops.wire_back(search_back_shell(p))
    } else {
        dlg::compact_search_icon(p)
    };
    let input = ops.wire_input(dlg::combobox_field(
        dlg::compact_search_field(&host.project_switcher().search, p, "project-switcher-input", placeholder).label_static(placeholder),
        lit.as_deref().map(|k| format!("psw-{k}")),
    ));
    let search = dlg::compact_search_row("project-switcher-field", dlg::COMPACT_SEARCH_ROW, leading, input, None);

    // Keep project-step actions (`Other projects`, `No project`, `Add project`) pinned below the
    // scrollable project list so long lists never hide them. Fall back to scrolling everything
    // together on very short windows that cannot fit even one project row above the footer.
    let raw_footer_start = list_rows.iter().position(|r| is_footer_row(&r.kind)).unwrap_or(list_rows.len());
    let raw_footer_len = list_rows.len() - raw_footer_start;
    let has_scroll_rows = raw_footer_start > 0;
    let min_pinned_h = footer_height(raw_footer_len, has_scroll_rows) + if has_scroll_rows { dlg::COMPACT_ROW_H } else { 0.0 };
    let pin_footer = raw_footer_len > 0 && max_h - dlg::COMPACT_HEAD_H >= min_pinned_h;
    let footer_start = if pin_footer { raw_footer_start } else { list_rows.len() };
    let (scroll_rows, footer_rows) = list_rows.split_at(footer_start);
    let show_scroll = !scroll_rows.is_empty() || footer_rows.is_empty();
    let footer_h = footer_height(footer_rows.len(), show_scroll);
    let content_h = if show_scroll { total_content_h(scroll_rows, &open.mode, q, step_title.is_some()) } else { 0.0 };
    let scroll_h = if show_scroll { content_h.min(max_h - dlg::COMPACT_HEAD_H - footer_h).max(0.0) } else { 0.0 };
    // `currentDestination`: the drilled project's row the draft runs in shows a check.
    let current = match &open.mode {
        StepMode::Worktrees { project, .. } if host.draft_project().is_some_and(|d| &d.id == project) => host.draft_dir(),
        _ => None,
    };
    let numbered = host.offers_scratch();
    let total_rows = list_rows.len();
    let build_row = |idx: usize, r: &SwitcherRow| {
        let is_active = lit.as_deref() == Some(r.key.as_str());
        let checked = current.is_some_and(|dir| matches!(&r.kind, RowKind::Worktree { directory, .. } if same_directory(directory, dir)));
        let shortcut = match r.kind {
            RowKind::Project { .. } if numbered => Bind::TABS.get(idx).copied(),
            RowKind::NoProject => Some(Bind::NoProject),
            RowKind::Add => Some(Bind::OpenProject),
            _ => None,
        };
        let tone = if is_active { KeycapTone::Selected } else { KeycapTone::Row };
        // The default first highlight isn't a keyboard choice.
        let keyboard = matches!(&open.active, Highlight::Chosen { key, by: Lit::Keys } if key == &r.key);
        draw_row(host, ops, p, ProjectRowSpec { r, active: is_active, q, w, reveal_on_hover: numbered && !keyboard })
            .position_in_set(idx + 1, total_rows)
            .children(shortcut.map(|bind| keycap::chord(p, bind.keycaps(), KeycapSize::Md, tone)))
            .children(checked.then(|| icon(&ic::CHECK, 16.0).color(p.icon_muted)))
    };

    let build_scroll = |as_listbox: bool| {
        // `command-palette-results` (`location/dialog.css:51-62`): 6 in at the sides and foot, rows
        // 2 apart, 4 above the first row unless a group title starts the group.
        let mut list = dlg::compact_results_col("project-switcher-results").pt(if step_title.is_some() { 0.0 } else { 4.0 });
        let window = (scroll_rows.len() > WINDOW_THRESHOLD)
            .then(|| ViewportWindow::read("project-switcher-scroll", "project-switcher-results", scroll_h).clamped(content_h, scroll_h));
        let mut y = if step_title.is_some() { 0.0_f32 } else { 4.0 };
        if let Some(title) = step_title {
            // The list's heading, not a control or a Tab stop (opencode#66090): it was the step's
            // back button.
            list = list.role("group").label_static(title).child(dlg::compact_group_heading(p, "project-switcher-title", title));
            y += 32.0;
        }
        if scroll_rows.is_empty() {
            let waiting = matches!(open.mode, StepMode::Branches { list: branches::List::Loading(_), .. });
            list = list.child(dlg::compact_empty_box(p, "project-switcher-empty", (!waiting).then(|| t!("palette.empty"))));
        }
        let mut shown_other_heading = false;
        let mut children = Vec::with_capacity(if window.is_some() { 32 } else { scroll_rows.len() });
        let mut skipped: Option<(usize, usize)> = None;
        for (idx, r) in scroll_rows.iter().enumerate() {
            if !q.is_empty() && open.mode == StepMode::Projects && r.section == "Other projects" && !shown_other_heading {
                shown_other_heading = true;
                flush_gap(&mut children, &mut skipped);
                children.push(dlg::compact_group_heading(p, "psw-other-heading", t!("session.new.location.otherProjects")));
                y += 32.0;
            }
            // A hairline across the dialog before Add project, and between New worktree and the
            // worktrees (`dialog.tsx:371-382`).
            if has_divider(scroll_rows, idx) {
                flush_gap(&mut children, &mut skipped);
                // `new-session-location-action-divider`: a 1 pt rule at half its height, 2 above and below (`5 pt` + `2 pt` flex gap = `7 pt`).
                children.push(rune::hairline(p.border).key(format!("psw-divider-{idx}")).my(2.0).mx(-6.0));
                y += 7.0;
            }
            let row_y = y;
            y += ROW_STRIDE;
            let is_active = lit.as_deref() == Some(r.key.as_str());
            if !is_active && window.is_some_and(|vp| !vp.contains(row_y, dlg::COMPACT_ROW_H)) {
                if let Some((_, count)) = &mut skipped {
                    *count += 1;
                } else {
                    skipped = Some((idx, 1));
                }
                continue;
            }
            flush_gap(&mut children, &mut skipped);
            children.push(build_row(idx, r));
        }
        flush_gap(&mut children, &mut skipped);
        if !children.is_empty() {
            list = list.children(children);
        }
        let mut viewport = col().w_full().h(scroll_h).shrink().min_h(0.0);
        if as_listbox {
            viewport = viewport.role("listbox").label_static(placeholder);
        } else {
            // Soften overflowing edges against the pinned footer hairline and keep keyboard-revealed
            // rows clear of the fade (and inset by the list's bottom padding at the end).
            viewport = viewport.scroll_fade(rune::ScrollFade::strength(16.0).linear()).scroll_margin(16.0);
        }
        if window.is_some() {
            // Opt out of GPU pose-only scroll so `window_layout_with` wakes on band crossings.
            viewport = viewport.on_scroll_offset(|_| {});
        }
        ops.scroll(p, viewport, list)
    };

    let body = if footer_rows.is_empty() {
        build_scroll(true)
    } else {
        let scroll = show_scroll.then(|| build_scroll(false).shrink().min_h(0.0));
        let footer = col()
            .key("project-switcher-footer")
            .w_full()
            .px(6.0)
            .pt(if show_scroll { 6.0 } else { 4.0 })
            .pb(6.0)
            .gap(dlg::COMPACT_ROW_GAP)
            .children(footer_rows.iter().enumerate().map(|(offset, r)| build_row(footer_start + offset, r)));
        // Wrap both the scroller and the pinned footer in one listbox so `active_descendant` and
        // `position_in_set` stay scoped to a single listbox for every row.
        col()
            .key("project-switcher-listbox")
            .role("listbox")
            .label_static(placeholder)
            .w_full()
            .children(scroll)
            .children(show_scroll.then(|| rune::hairline(p.border).key("project-switcher-footer-divider").w_full()))
            .child(footer)
    };
    let card = dlg::CompactCard { dialog: "project-switcher", label: placeholder, search: "project-switcher-search", divider: "project-switcher-divider" };
    let card_h = (dlg::COMPACT_HEAD_H + scroll_h + footer_h).min(max_h);
    let dialog = ops.wire_modal_close(dlg::compact_dialog_card(p, card, [w, card_h], search, None, body));
    dlg::compact_modal_layer("project-switcher-scrim", p, size, win, dialog)
}

fn step_meta(mode: &StepMode) -> (&'static str, Option<&'static str>) {
    match mode {
        StepMode::Projects => (t!("session.new.project.search"), None),
        StepMode::Others => (t!("session.new.project.other.search"), None),
        StepMode::Servers => (t!("session.new.location.servers.search"), None),
        StepMode::Branches { .. } => (t!("session.new.workspace.branch.search.placeholder"), Some(t!("session.new.workspace.runIn"))),
        StepMode::Worktrees { .. } => (t!("session.new.workspace.search.placeholder"), Some(t!("session.new.workspace.runIn"))),
    }
}

fn search_back_shell(p: &Pal) -> El {
    el().key("project-switcher-search-back")
        .role("button")
        .label_static(t!("session.new.location.back"))
        .size(24.0, 24.0)
        .mx(-4.0)
        .center()
        .radius(4.0)
        .focus_inset(p)
        .hover(p.hover)
        .child(icon(&ic::ARROW_LEFT, 16.0).color(p.icon_muted).mirror_in_rtl())
}

fn is_footer_row(kind: &RowKind) -> bool {
    matches!(kind, RowKind::Other { .. } | RowKind::NoProject | RowKind::Add)
}

fn footer_height(count: usize, with_divider: bool) -> f32 {
    if count == 0 {
        return 0.0;
    }
    // `1 pt` hairline + `6 pt` top padding when below the scroll region, else `4 pt` under the
    // search divider's `2 pt` bottom margin; `compact_rows_height` includes `6 pt` bottom padding.
    (if with_divider { 7.0 } else { 4.0 }) + dlg::compact_rows_height(count)
}

fn has_divider(list_rows: &[SwitcherRow], idx: usize) -> bool {
    let Some(prev) = idx.checked_sub(1).and_then(|i| list_rows.get(i)) else {
        return false;
    };
    let kind = &list_rows[idx].kind;
    let after_actions = matches!(kind, RowKind::Worktree { main: false, .. }) && !matches!(prev.kind, RowKind::Worktree { main: false, .. });
    *kind == RowKind::Add || after_actions
}

fn total_content_h(list_rows: &[SwitcherRow], mode: &StepMode, q: &str, has_title: bool) -> f32 {
    let mut h = if has_title { 6.0 + 32.0 } else { 10.0 };
    if list_rows.is_empty() {
        return h + dlg::COMPACT_EMPTY_H - dlg::COMPACT_ROW_GAP;
    }
    if !q.is_empty() && *mode == StepMode::Projects && list_rows.iter().any(|r| r.section == "Other projects") {
        h += 32.0;
    }
    if matches!(mode, StepMode::Projects | StepMode::Worktrees { .. }) {
        let dividers = (1..list_rows.len()).filter(|&i| has_divider(list_rows, i)).count();
        h += dividers as f32 * 7.0;
    }
    h + list_rows.len() as f32 * ROW_STRIDE - dlg::COMPACT_ROW_GAP
}

fn flush_gap(children: &mut Vec<El>, skipped: &mut Option<(usize, usize)>) {
    if let Some((first, count)) = skipped.take() {
        let spacer_h = count as f32 * ROW_STRIDE - dlg::COMPACT_ROW_GAP;
        children.push(el().key(format!("psw-gap-{first}")).w_full().h(spacer_h).transition(Transition::none()));
    }
}

/// A row (`palette-menu-row` at `data-size="compact"`, `dialog.css:97-121`): 28 tall, 6 in, 6 pt
/// corners, the hover overlay while lit; its glyph, then its title (13 at 530) and its folder
/// or description in faint, both cut with an ellipsis, and a chevron where it steps in.
#[inline(never)]
fn draw_row(host: &dyn ProjectSwitcherHost, ops: &dyn ProjectSwitcherOps, p: &Pal, spec: ProjectRowSpec<'_>) -> El {
    let ProjectRowSpec { r, active, q, w, reveal_on_hover } = spec;
    let multi = !host.project_switcher().servers().is_empty();
    let main = row_main(host, p, r, q, w);
    // Only a moving pointer takes the row (`dialog.tsx:395-399`), so rows the keys scroll
    // under a still one leave the highlight alone.
    let line = ops.wire_row(
        dlg::compact_option_row(p, format!("psw-{}", r.key), r.title.clone(), active, 8.0).child(main),
        &r.key,
    );
    match &r.kind {
        RowKind::Add => line.children(multi.then(|| ops.wire_choose(drill_shell(p, "psw-drill-servers", t!("session.new.location.servers")), "+add"))),
        RowKind::Other { .. } => line.child(ops.wire_choose(drill_shell(p, "psw-drill-other", t!("session.new.location.otherProjects")), "other")),
        RowKind::Project { id, drillable: true, server, .. } => {
            let button = ops.wire_drill_worktrees(
                drill_shell(p, &format!("psw-drill-{id}"), t!("session.new.location.worktrees")),
                server.clone(),
                id.clone(),
                r.key.clone(),
            );
            line.hover_group().child(if reveal_on_hover { hover_reveal(button) } else { button })
        }
        _ => line,
    }
}

fn row_main(s: &dyn ProjectSwitcherHost, p: &Pal, r: &SwitcherRow, q: &str, w: f32) -> El {
    let option = matches!(r.kind, RowKind::Other { .. } | RowKind::Add);
    let title_ink = if option { p.muted } else { p.text };
    let title = dlg::highlight_folded(&r.title, q, UI, title_ink, p.accent);
    let description = |t: &str| dlg::highlight_folded(t, q, UI, p.faint, p.accent).grow(1.0).shrink().min_w(0.0);
    // The name keeps up to 55% of its text (a worktree's title 60%) while the folder gives way:
    // the row less its insets, glyph and chevron.
    let text_w = w - 12.0 - 12.0 - 24.0 - if matches!(r.kind, RowKind::Project { drillable: true, .. }) { 24.0 } else { 0.0 };
    let named = |t: El, share: f32| row().key("name").max_w(text_w * share).center_y().child(t.shrink().min_w(0.0));
    let main = row().key("main").grow(1.0).shrink().min_w(0.0).gap(8.0).center_y();
    match &r.kind {
        RowKind::Project { id, server, .. } | RowKind::Worktree { project_id: id, main: true, server, .. } => {
            // Another server's project shows its server's tag after its name (`ServerTag`).
            let (project, tag) = match server {
                Some(k) => (servers::project(s, k, id), servers::tag(s, p, k)),
                None => (s.project(id), None),
            };
            let branch = (matches!(r.kind, RowKind::Worktree { main: true, .. }) && tag.is_none()).then(|| branches::checkout(s, server.as_ref(), &r.subtitle)).flatten();
            let name = row()
                .key("name")
                .max_w(text_w * 0.55)
                .gap(6.0)
                .center_y()
                .child(title.shrink().min_w(0.0))
                .children(tag)
                .children(branch.map(|b| row().gap(4.0).center_y().child(icon(&ic::BRANCH, 16.0).color(p.icon_muted)).child(text(b.to_owned()).font(UI).color(p.muted).truncate())));
            main.child(s.project_badge(p, project, &r.title))
                .child(row().key("text").grow(1.0).shrink().min_w(0.0).gap(6.0).center_y().child(name).child(description(&r.subtitle)))
        }
        RowKind::Branch => main.child(icon(&ic::BRANCH_OUT, 16.0).color(p.icon_muted)).child(title.dir(Direction::Auto)),
        RowKind::Server { key } => main.child(icon(servers::glyph(servers::kind(s, key)), 16.0).color(p.icon_muted)).child(
            row()
                .key("text")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(title.shrink().min_w(0.0))
                .children((!r.subtitle.is_empty()).then(|| description(&r.subtitle))),
        ),
        RowKind::Worktree { main: false, .. } | RowKind::Create { .. } => {
            let glyph = if matches!(r.kind, RowKind::Create { .. }) { &ic::PLUS } else { &ic::OUTLINE_WORKTREE };
            main.child(icon(glyph, 16.0).color(p.icon_muted))
                .child(row().key("text").grow(1.0).shrink().min_w(0.0).gap(6.0).center_y().child(named(title, 0.6)).child(description(&r.subtitle)))
        }
        RowKind::Other { count } => main
            .child(icon(&ic::MENU, 16.0).color(p.icon_muted))
            .child(title.shrink().min_w(0.0))
            .child(text(count.to_string()).font(UI.features("\"tnum\"")).color(p.faint)),
        RowKind::NoProject => main
            .child(icon(&DASHED_SQUARE, 16.0).color(p.icon_muted))
            .child(title.shrink().min_w(0.0))
            .children(s.draft_dir().is_some_and(opencode_kit::path::is_scratch).then(|| icon(&ic::CHECK, 16.0).color(p.icon_muted))),
        RowKind::Add => main.child(icon(&ic::PLUS, 16.0).color(p.icon_muted)).child(title.shrink().min_w(0.0)),
    }
}

fn drill_shell(p: &Pal, key: &str, label: &str) -> El {
    el().key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .size(20.0, 20.0)
        .mx(-2.0)
        .radius(4.0)
        .center()
        .focus_inset(p)
        .hover_group()
        .hover(p.hover)
        .child(icon(&ic::CHEVRON_RIGHT, 16.0).mirror_in_rtl().color(p.icon_faint).group_color(p.icon))
}
