//! Session and draft row views, inline row actions, and session context menu for New navigation
//! (`packages/app/src/shell/navigation/{row,row-actions}.tsx`, `opencode#67793`).

use opencode_feature_settings::new_navigation::RowAction;
use opencode_feature_settings::row_layout::{FormItem, ItemForm, RowItem, RowLayout};
use opencode_i18n::{plural, t};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use rune::{Color, El, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::row_actions::{ACTION_CLEAR_GAP, ArchiveAction, ROW_END_PAD, actions_clear, inline_actions, open_session_menu, visible_action_count};
use super::view_model::{DraftRow, NavServer, NavSession, Row, Section, SectionHeading, SessionRow, Status, SubagentMore};
use crate::App;
use crate::session_menu::{Spot, Target};
use crate::view::{INSTANT, UI, UI_MED};

const SUB_META: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0);
/// Dual-layer zero-rebuild hover swap (`sidebar.rs` `action_row` / `sections/row.rs` pattern):
/// `rest` stays in flow at full width to drive row height; `hovered` overlays inset by
/// `end_clear` so truncation shifts left of the action bar without rebuilds or layout shifts.
fn hover_swap(key: &'static str, rest_el: El, hovered_el: El, end_clear: f32) -> El {
    let hovered = row().key("hovered").pin(Some(0.0), Some(0.0), Some(end_clear), Some(0.0)).center_y().a11y_hidden().group_opacity(0.0, 1.0).child(hovered_el);
    el().key(key).grow(1.0).shrink().min_w(0.0).child(row().key("rest").w_full().center_y().group_opacity(1.0, 0.0).child(rest_el)).child(hovered)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_row(
    s: &App,
    p: &Pal,
    r: &Row,
    next_depth: Option<usize>,
    pos: usize,
    size: usize,
    layout: Option<&RowLayout>,
    servers: &[NavServer],
    under_project: bool,
    under_server: bool,
    actions: &[RowAction],
) -> El {
    match r {
        Row::Draft(d) => render_draft_row(p, d, pos, size),
        Row::Session(sr) => {
            let row_el = render_session_row(s, p, sr, next_depth, pos, size, layout, servers, under_project, under_server, actions);
            if sr.more.is_empty() {
                return row_el;
            }
            let nesting = nesting_of(layout, under_project);
            let mut mores = sr.more.clone();
            mores.sort_by(|a, b| b.depth.cmp(&a.depth));
            let mut stack = col().w_full().gap(2.0).child(row_el);
            for more in mores {
                stack = stack.child(render_subagent_more(p, nesting, more));
            }
            stack
        }
    }
}

pub(super) fn render_section_rows(
    s: &App,
    p: &Pal,
    sec: &Section,
    layout: Option<&RowLayout>,
    servers: &[NavServer],
    actions: &[RowAction],
) -> El {
    let under_project = matches!(sec.heading, Some(SectionHeading::Project { .. }));
    let under_server = matches!(sec.heading, Some(SectionHeading::Server { .. }));
    let size = sec.rows.len();
    let mut list = col().w_full().gap(2.0);
    for (idx, r) in sec.rows.iter().enumerate() {
        let next_depth = sec.rows.get(idx + 1).and_then(|n| match n {
            Row::Session(sr) => Some(sr.depth),
            Row::Draft(_) => None,
        });
        list = list.child(render_row(s, p, r, next_depth, idx + 1, size, layout, servers, under_project, under_server, actions));
    }
    list
}

fn render_draft_row(p: &Pal, d: &DraftRow, pos: usize, size: usize) -> El {
    let uid = d.uid.clone();
    let title = crate::tabs::draft_title(Some(&d.draft.preview));
    row()
        .key(format!("nav-draft-{}", d.draft.id))
        .role("button")
        .label(title.clone())
        .focus_selected(d.selected)
        .position_in_set(pos, size)
        .w_full()
        .h(28.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .clip_x()
        .fill(if d.selected { p.pressed } else { Color::TRANSPARENT })
        .hover(if d.selected { p.pressed } else { p.hover })
        .focus_inset(p)
        .on_press(move |s: &mut App, tx: &mut Tx| s.select_tab(&uid, tx))
        .child(icon(&ic::EDIT, 14.0).color(p.icon_muted))
        .child(
            text(title)
                .font(if d.selected { UI_MED } else { UI })
                .color(p.text)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate()
                .dir(rune::Direction::Auto),
        )
}

/// The sidebar's status dots (`status_dot`), so switching layouts keeps them.
fn status_mark(p: &Pal, st: Status) -> Option<El> {
    use session_view::style::{DOT, Dot, status_dot};
    match st {
        // `ActivityRing`'s 14 (`navigation/row.tsx`).
        Status::Working => Some(session_view::style::activity_ring_sized(p, 14.0)),
        Status::Approval | Status::Question => Some(status_dot(p, Dot::Attention, DOT)),
        Status::Failed => Some(status_dot(p, Dot::Failed, DOT)),
        Status::Unread => Some(status_dot(p, Dot::Unread, DOT)),
        Status::Idle => None,
    }
}

fn session_project<'a>(s: &'a App, sr: &SessionRow) -> Option<&'a opencode_kit::model::Project> {
    if let Some(pid) = sr.session.project_id.as_deref().filter(|id| *id != "global")
        && let Some(proj) = s.project(pid)
    {
        return Some(proj);
    }
    if let Some(si) = s.session_untracked(&sr.session.id) {
        return s.project_for_session(si);
    }
    if let Some(si) = s.inbox_archived().iter().find(|a| a.id == sr.session.id) {
        return s.project_for_session(si);
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Nesting {
    Compact,
    Iconless,
    Named,
}

/// The line whose first item is the project's avatar, counting only lines the layout fills
/// (`avatarLine`, `row.tsx`, `opencode#69404`).
fn avatar_line(layout: &RowLayout) -> Option<usize> {
    if layout.form(FormItem::ProjectName) == ItemForm::Text {
        return None;
    }
    layout.visible_lines().into_iter().position(|line| line.first() == Some(&RowItem::ProjectName))
}

fn nesting_of(layout: Option<&RowLayout>, under_project: bool) -> Nesting {
    match layout {
        Some(l) => {
            if !under_project && avatar_line(l).is_some() {
                Nesting::Named
            } else {
                Nesting::Iconless
            }
        }
        None if under_project => Nesting::Iconless,
        None => Nesting::Compact,
    }
}

fn indent_step(nesting: Nesting) -> f32 {
    match nesting {
        Nesting::Compact | Nesting::Named => 22.0,
        Nesting::Iconless => 16.0,
    }
}

fn indent_at(nesting: Nesting, depth: usize) -> f32 {
    if depth == 0 {
        return 0.0;
    }
    let step = indent_step(nesting);
    match nesting {
        Nesting::Iconless | Nesting::Named => depth as f32 * step,
        Nesting::Compact => (depth - 1) as f32 * step,
    }
}

fn guide_for(nesting: Nesting, depth: usize) -> f32 {
    let base = match nesting {
        Nesting::Iconless => 8.0,
        Nesting::Compact | Nesting::Named => 15.5,
    };
    (depth.saturating_sub(1)) as f32 * indent_step(nesting) + base
}

fn render_subagent_more(p: &Pal, nesting: Nesting, more: SubagentMore) -> El {
    let start = indent_at(nesting, more.depth) + if nesting == Nesting::Compact { 32.0 } else { 8.0 };
    let guide_x = guide_for(nesting, more.depth);
    let label = if more.expanded {
        t!("ui.common.showLess").to_owned()
    } else {
        t!("navigation.subagents.viewAll", count = more.count)
    };
    let btn_key = more.element_key();
    let wrap_key = format!("nav-sub-more-wrap-{}-{}", more.parent_uid, more.depth);
    let parent_key = more.parent_key;
    el().key(wrap_key)
        .w_full()
        .child(
            el().key("guide")
                .pin(Some(guide_x), Some(0.0), None, Some(6.0))
                .w(1.0)
                .fill(p.q.border_strong),
        )
        .child(
            row()
                .key(btn_key)
                .role("button")
                .label(label.clone())
                .expanded(more.expanded)
                .w_full()
                .h(28.0)
                .pl(start)
                .pr(8.0)
                .center_y()
                .radius(6.0)
                .hover(p.hover)
                .focus_inset(p)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    tx.instant();
                    let expanded = &mut super::state_mut(s).expanded_subagents;
                    if !expanded.remove(&parent_key) {
                        expanded.insert(parent_key.clone());
                    }
                })
                .child(text(label).font(UI_MED).color(p.faint).truncate()),
        )
}

fn is_slot_status(st: Status) -> bool {
    matches!(st, Status::Working | Status::Approval | Status::Question | Status::Failed)
}

struct LayoutCtx<'a> {
    layout: &'a RowLayout,
    servers: &'a [NavServer],
    under_project: bool,
    under_server: bool,
    named_project: bool,
}

/// Resolves a session's server display label from the collected `NavServer` list, falling back to
/// `servers::registry::label_of` (which yields display name or stripped address;
/// `packages/app/src/shell/navigation/row.tsx:463`).
fn server_name(s: &App, servers: &[NavServer], key: &opencode_kit::servers::ServerKey) -> String {
    servers
        .iter()
        .find(|srv| srv.key == *key && !srv.name.is_empty())
        .map(|srv| srv.name.clone())
        .unwrap_or_else(|| crate::servers::registry::label_of(s, key))
}

fn branch_label(info: &NavSession) -> Option<&str> {
    info.branch.as_deref().or_else(|| info.detached.then(|| t!("navigation.detached")))
}

fn item_shows(sr: &SessionRow, ctx: &LayoutCtx<'_>, item: RowItem) -> bool {
    let info = &sr.session;
    match item {
        RowItem::Title | RowItem::Time => true,
        RowItem::ProjectName => !ctx.under_project && !info.project_name.is_empty(),
        RowItem::Branch => branch_label(info).is_some(),
        RowItem::Worktree => info.worktree.is_some(),
        RowItem::Server => !ctx.under_server && ctx.servers.len() > 1,
        RowItem::Subagents => info.running_children > 0,
    }
}

/// Beside a project name, the project name truncates first down to ~56 pt (80 pt with its avatar),
/// and only then the branch name. Only `Worktree` may sit between them so items outside the run
/// (status, time, subagents) keep their place (`branchRun`, `opencode#69404`).
fn branch_run(ctx: &LayoutCtx<'_>, line: &[RowItem]) -> Option<(usize, usize)> {
    if line.contains(&RowItem::Title)
        || ctx.layout.form(FormItem::ProjectName) == ItemForm::Icon
        || ctx.layout.form(FormItem::Branch) != ItemForm::Name
    {
        return None;
    }
    let start = line.iter().position(|&x| x == RowItem::ProjectName)?;
    let end = line.iter().position(|&x| x == RowItem::Branch)?;
    if start >= end || !line[start + 1..end].iter().all(|&x| x == RowItem::Worktree) {
        return None;
    }
    Some((start, end + 1))
}

#[allow(clippy::too_many_arguments)]
fn push_layout_item(
    s: &App,
    p: &Pal,
    sr: &SessionRow,
    ctx: &LayoutCtx<'_>,
    line: &[RowItem],
    item: RowItem,
    title: &str,
    include_spinner: bool,
    in_run: bool,
    out: &mut Vec<El>,
) {
    let info = &sr.session;
    match item {
        RowItem::Title => out.push(
            text(title.to_owned())
                .font(if sr.selected { UI_MED } else { UI })
                .color(if sr.archived { p.faint } else { p.text })
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate()
                .dir(rune::Direction::Auto),
        ),
        RowItem::Time => {
            // Working/approval/question/failed replace the age; Unread keeps the age and shows its
            // dot at the end of line 1 (`SLOT_STATUSES`, `opencode#68891`).
            let el = if is_slot_status(sr.status) {
                if !include_spinner && sr.status == Status::Working {
                    (line.len() == 1).then(|| el().size(0.0, 14.0))
                } else {
                    status_mark(p, sr.status)
                }
            } else {
                let age = crate::switcher::relative_time(s.now_minute_ms(), info.activity);
                (!age.is_empty()).then(|| text(age).font(SUB_META).color(p.faint))
            };
            if let Some(node) = el {
                out.push(node);
            }
        }
        RowItem::ProjectName if !ctx.under_project && !info.project_name.is_empty() => {
            if ctx.layout.form(FormItem::ProjectName) == ItemForm::Icon {
                let project = session_project(s, sr);
                out.push(
                    el().key("project-avatar")
                        .size(16.0, 16.0)
                        .center()
                        .help(info.project_name.clone())
                        .help_above()
                        .child(crate::icons::badge(s, p, project, &info.project_name)),
                );
                return;
            }
            let label = text(info.project_name.clone()).font(SUB_META).color(p.faint).truncate();
            let floor = if ctx.named_project { 80.0 } else { 56.0 };
            let min_w = if in_run {
                let natural = rune::text::measure(&info.project_name, &[], SUB_META, None).0
                    + if ctx.named_project { 20.0 } else { 0.0 };
                natural.min(floor)
            } else {
                0.0
            };
            if ctx.named_project {
                let project = session_project(s, sr);
                out.push(
                    row()
                        .gap(4.0)
                        .center_y()
                        .shrink()
                        .min_w(min_w)
                        .child(el().key("project-avatar").size(16.0, 16.0).center().child(crate::icons::badge(s, p, project, &info.project_name)))
                        .child(label),
                );
            } else {
                out.push(label.shrink().min_w(min_w));
            }
        }
        RowItem::ProjectName => {}
        RowItem::Branch => {
            let Some(br) = branch_label(info) else { return };
            if in_run {
                out.push(
                    el().size(14.0, 16.0)
                        .center()
                        .help(br.to_owned())
                        .help_above()
                        .child(icon(&ic::BRANCH, 12.0).color(p.icon_muted)),
                );
                out.push(
                    text(br.to_owned())
                        .font(SUB_META)
                        .color(p.faint)
                        .min_w(0.0)
                        .shrink()
                        .truncate()
                        .dir(rune::Direction::Auto)
                        .ml(-3.0),
                );
                return;
            }
            let show_name = ctx.layout.form(FormItem::Branch) == ItemForm::Name;
            let mut r = row().gap(3.0).center_y().shrink().min_w(0.0).child(icon(&ic::BRANCH, 12.0).color(p.icon_muted));
            if show_name {
                r = r.child(text(br.to_owned()).font(SUB_META).color(p.faint).truncate());
            } else {
                r = r.help(br.to_owned()).help_above();
            }
            out.push(r);
        }
        RowItem::Worktree => {
            if let Some(wt) = info.worktree.as_ref() {
                let short = opencode_kit::path::basename(wt);
                let mut r = row().gap(3.0).center_y().shrink().min_w(0.0).child(icon(&ic::OUTLINE_WORKTREE, 12.0).color(p.icon_muted));
                if ctx.layout.form(FormItem::Worktree) == ItemForm::Name {
                    if in_run {
                        // In the branch run a long worktree name truncates rather than squeezing project and branch (`opencode#69404`).
                        r = r.max_w(96.0);
                    }
                    r = r.child(text(short.to_owned()).font(SUB_META).color(p.faint).truncate());
                    if short != wt.as_str() {
                        r = r.help(wt.clone()).help_above();
                    }
                } else {
                    r = r.help(wt.clone()).help_above();
                }
                out.push(r);
            }
        }
        RowItem::Server if !ctx.under_server && ctx.servers.len() > 1 => {
            let name = server_name(s, ctx.servers, &info.server);
            let mut r = row().gap(3.0).center_y().shrink().min_w(0.0).child(icon(&ic::SERVER, 12.0).color(p.icon_muted));
            if ctx.layout.form(FormItem::Server) == ItemForm::Name {
                r = r.child(text(name).font(SUB_META).color(p.faint).truncate().dir(rune::Direction::Auto));
            } else {
                r = r.help(name).help_above();
            }
            out.push(r);
        }
        RowItem::Server => {}
        RowItem::Subagents if info.running_children > 0 => {
            out.push(text(plural!("navigation.running", info.running_children)).font(SUB_META).color(p.faint).shrink().min_w(0.0).truncate());
        }
        RowItem::Subagents => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn render_session_row(
    s: &App,
    p: &Pal,
    sr: &SessionRow,
    next_depth: Option<usize>,
    pos: usize,
    size: usize,
    layout: Option<&RowLayout>,
    servers: &[NavServer],
    under_project: bool,
    under_server: bool,
    actions: &[RowAction],
) -> El {
    let info = &sr.session;
    let title = crate::tabs::tab_title(&info.title);
    let nesting = nesting_of(layout, under_project);
    let indent = indent_at(nesting, sr.depth);
    let (srv_open, id_open) = (info.server.clone(), info.id.clone());
    let (srv_hover, id_hover) = (info.server.clone(), info.id.clone());
    let (srv_menu, id_menu, archived, pinned, archive_action) = (
        info.server.clone(),
        info.id.clone(),
        sr.archived,
        sr.pinned,
        ArchiveAction::for_row(sr),
    );
    let uid_menu = sr.uid().to_owned();
    let act_menu = info.activity;
    let target_mark = Target::on(&info.server, &info.id, Spot::Row);
    let marked = s.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref() == Some(&target_mark);
    let muted = crate::session_menu::preferences::muted(&info.server, &info.id);
    let act_count = visible_action_count(sr, actions);
    let end_clear = actions_clear(act_count);
    let always_show_actions = act_count > 0 && (marked || session_view::style::hover_none());
    let hover_actions = act_count > 0 && !always_show_actions;
    let inline = inline_actions(p, sr, actions, always_show_actions);
    let detailed = layout.is_some();
    let mut visible_line_count = 1usize;
    let make_title = || {
        text(title.clone())
            .font(if sr.selected { UI_MED } else { UI })
            .color(if sr.archived { p.faint } else { p.text })
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .truncate()
            .dir(rune::Direction::Auto)
    };

    let body = if let Some(base_layout) = layout {
        let ctx = LayoutCtx {
            layout: base_layout,
            servers,
            under_project,
            under_server,
            named_project: !under_project && base_layout.form(FormItem::ProjectName) != ItemForm::Text,
        };
        let mut lines: Vec<Vec<RowItem>> = base_layout
            .visible_lines()
            .into_iter()
            .map(|lane| lane.iter().copied().filter(|&item| item_shows(sr, &ctx, item)).collect())
            .collect();
        lines.retain(|l| !l.is_empty());
        visible_line_count = lines.len();
        let has_time = lines.iter().any(|l| l.contains(&RowItem::Time));
        let in_slot = is_slot_status(sr.status) && has_time;

        let build_stack = |include_spinner: bool| {
            let mut stack = col().grow(1.0).shrink().min_w(0.0).gap(1.0);
            for (line_idx, line) in lines.iter().enumerate() {
                let mut cells: Vec<El> = Vec::with_capacity(line.len() + 2);
                if let Some((start, end)) = branch_run(&ctx, line) {
                    for &item in &line[..start] {
                        push_layout_item(s, p, sr, &ctx, line, item, &title, include_spinner, false, &mut cells);
                    }
                    let mut run_cells: Vec<El> = Vec::with_capacity(end - start + 1);
                    for &item in &line[start..end] {
                        push_layout_item(s, p, sr, &ctx, line, item, &title, include_spinner, true, &mut run_cells);
                    }
                    if !run_cells.is_empty() {
                        cells.push(
                            row()
                                .key("nav-branch-run")
                                .h(16.0)
                                .min_w(80.0)
                                .shrink()
                                .gap(6.0)
                                .center_y()
                                .clip_soft(0.0)
                                .children(run_cells),
                        );
                    }
                    for &item in &line[end..] {
                        push_layout_item(s, p, sr, &ctx, line, item, &title, include_spinner, false, &mut cells);
                    }
                } else {
                    for &item in line {
                        push_layout_item(s, p, sr, &ctx, line, item, &title, include_spinner, false, &mut cells);
                    }
                }
                if line_idx == 0 {
                    if !line.contains(&RowItem::Title) {
                        cells.push(el().grow(1.0).shrink().min_w(0.0));
                    }
                    if !in_slot
                        && sr.status != Status::Idle
                        && (include_spinner || sr.status != Status::Working)
                        && let Some(m) = status_mark(p, sr.status)
                    {
                        cells.push(el().key("nav-row-status").size(16.0, 16.0).center().child(m));
                    } else if muted && sr.status != Status::Working {
                        cells.push(el().key("nav-row-muted").size(16.0, 16.0).center().child(crate::view::sidebar::pins::muted_mark(p)));
                    }
                }
                if !cells.is_empty() {
                    stack = stack.child(row().w_full().gap(6.0).center_y().children(cells));
                }
            }
            if sr.hidden_until_reply {
                stack = stack.child(text(t!("navigation.archived.hidden")).font(SUB_META).color(p.faint).truncate());
            }
            stack
        };
        if hover_actions {
            hover_swap("body", build_stack(true), build_stack(false), end_clear)
        } else {
            build_stack(true)
        }
    } else if under_project || sr.depth > 0 {
        let show_muted = muted && sr.status != Status::Working;
        let make_content = || {
            if show_muted {
                row().grow(1.0).shrink().min_w(0.0).gap(8.0).center_y().child(make_title()).child(crate::view::sidebar::pins::muted_mark(p))
            } else {
                make_title()
            }
        };
        let title_slot = if hover_actions {
            hover_swap("title", make_content(), make_content(), end_clear)
        } else {
            make_content()
        };
        row()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(8.0)
            .center_y()
            .children(status_mark(p, sr.status))
            .child(title_slot)
    } else {
        // Match `packages/app/src/shell/navigation/row.tsx` (`NavigationSessionRow` compact
        // `TabNavItem`): 16 pt project avatar (activity ring while working, unread cutout when
        // unread), with trailing dot for attention/failure.
        let project = session_project(s, sr);
        let leading = match sr.status {
            Status::Working => el().key("avatar").size(16.0, 16.0).center().child(session_view::style::activity_ring_sized(p, 12.0)),
            Status::Unread => crate::icons::session_avatar(s, p, project, &info.project_name, false, true).key("avatar"),
            _ => el().key("avatar").size(16.0, 16.0).center().child(crate::icons::badge(s, p, project, &info.project_name)),
        };
        let has_trailing = matches!(sr.status, Status::Approval | Status::Question | Status::Failed);
        let show_muted = !has_trailing && muted && sr.status != Status::Working;
        let make_content = || {
            if has_trailing {
                row().grow(1.0).shrink().min_w(0.0).gap(8.0).center_y().child(make_title()).children(status_mark(p, sr.status))
            } else if show_muted {
                row().grow(1.0).shrink().min_w(0.0).gap(8.0).center_y().child(make_title()).child(crate::view::sidebar::pins::muted_mark(p))
            } else {
                make_title()
            }
        };
        let content = if hover_actions { hover_swap("title", make_content(), make_content(), end_clear) } else { make_content() };
        row()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(8.0)
            .center_y()
            .child(leading)
            .child(content)
    };

    let h = if detailed && visible_line_count > 1 { 44.0 } else { 28.0 };
    let has_child_next = next_depth.is_some_and(|d| d > sr.depth);
    let guide_continues = next_depth.is_some_and(|d| d >= sr.depth) || sr.more.iter().any(|m| m.depth == sr.depth);
    // Start the parent stem 2 pt below the parent's leading icon/avatar (or subagent title)
    // and pin to the row's bottom edge so it connects down to the first child at any row height.
    let stem_top = has_child_next.then(|| {
        if !detailed {
            // 28 pt row with 16 pt icon centered at y = 6..22.
            Some(24.0)
        } else if nesting == Nesting::Named {
            // Detailed row: py 6 + preceding 16 pt lines (with 1 pt gap) + 16 pt avatar + 2 pt gap.
            layout.and_then(avatar_line).map(|line| 24.0 + line as f32 * 17.0)
        } else if sr.depth > 0 {
            Some(24.0)
        } else {
            None
        }
    }).flatten();

    let sel_key = format!("nav:{}", sr.session.key);
    let multi_selected = crate::view::sidebar::selection::is_selected(s, &sel_key);
    let highlighted = sr.selected || multi_selected;
    let (sel_press, sel_ctx) = (sel_key.clone(), sel_key);
    let row_el = row()
        .key(format!("nav-row-{}", sr.uid()))
        .role("button")
        .label(title)
        .focus_selected(sr.selected)
        .position_in_set(pos, size)
        .w_full()
        .min_h(h)
        .pl(8.0 + indent)
        .pr(ROW_END_PAD)
        .py(if detailed { 6.0 } else { 0.0 })
        .gap(ACTION_CLEAR_GAP)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
        .fill(if highlighted || marked { p.pressed } else { Color::TRANSPARENT })
        .hover(if highlighted { p.pressed } else { p.hover })
        .press(p.pressed)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            if crate::view::sidebar::selection::handle_press(s, &sel_press, tx) {
                return;
            }
            use crate::session_menu::SessionMenuHost as _;
            s.open_session(&srv_open, &id_open, tx);
        })
        .on_hover_change(move |s: &mut App, inside, tx: &mut Tx| {
            tx.live_only();
            if srv_hover == *crate::servers::runtime::active(s) {
                s.hover_prefetch(&id_hover, inside, tx);
            }
        })
        .on_secondary_press(move |s: &mut App, press, tx| {
            if crate::view::sidebar::selection::handle_context_menu(s, &sel_ctx, press, tx) {
                return;
            }
            open_session_menu(s, &srv_menu, &id_menu, &uid_menu, act_menu, pinned, archived, archive_action, press, tx);
        })
        .child(body)
        .children(inline);
    let row_el = if muted {
        let tab_status = match sr.status {
            Status::Working => Some(rune_kit::shell::TabItemStatus::Busy),
            Status::Approval | Status::Question => Some(rune_kit::shell::TabItemStatus::Attention),
            Status::Failed => Some(rune_kit::shell::TabItemStatus::Failed),
            Status::Unread => Some(rune_kit::shell::TabItemStatus::Unread),
            Status::Idle => None,
        };
        row_el.description(crate::view::sidebar::pins::muted_description(tab_status))
    } else {
        row_el
    };

    if sr.depth == 0 && stem_top.is_none() {
        return row_el;
    }
    let mut wrap = el().w_full().child(row_el);
    if sr.depth > 0 {
        let guide_bottom = if guide_continues { 0.0 } else if detailed { 8.0 } else { 6.0 };
        wrap = wrap.child(
            el().key("guide")
                .pin(Some(guide_for(nesting, sr.depth)), Some(0.0), None, Some(guide_bottom))
                .w(1.0)
                .fill(p.q.border_strong),
        );
    }
    if let Some(top) = stem_top {
        wrap = wrap.child(
            el().key("stem")
                .pin(Some(guide_for(nesting, sr.depth + 1)), Some(top), None, Some(0.0))
                .w(1.0)
                .fill(p.q.border_strong),
        );
    }
    wrap
}
