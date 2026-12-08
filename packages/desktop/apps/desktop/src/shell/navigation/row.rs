//! Session and draft row views, inline row actions, and session context menu for New navigation
//! (`packages/app/src/shell/navigation/{row,row-actions}.tsx`, `opencode#67793`).

use opencode_feature_settings::new_navigation::RowAction;
use opencode_feature_settings::row_layout::{FormItem, ItemForm, RowItem, RowLayout};
use opencode_i18n::{plural, t};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu};
use rune::{Color, El, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::groups::{self, nav_key};
use super::view_model::{DraftRow, NavServer, Row, Section, SectionHeading, SessionRow, Status, SubagentMore};
use crate::App;
use crate::session_menu::{Spot, Target};
use crate::tabs::pins::{self, PinRef};
use crate::view::{INSTANT, UI, UI_MED};

const SUB_META: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0);
const ACTION_BTN: f32 = 22.0;
const ACTION_GAP: f32 = 2.0;
const ACTION_CLEAR_GAP: f32 = 4.0;
const ROW_END_PAD: f32 = 6.0;

fn visible_action_count(sr: &SessionRow, actions: &[RowAction]) -> usize {
    actions.iter().filter(|&&a| !(a == RowAction::HideUntilReply && (sr.archived || sr.session.archived))).count()
}

fn actions_clear(count: usize) -> f32 {
    if count == 0 { 0.0 } else { count as f32 * ACTION_BTN + (count - 1) as f32 * ACTION_GAP + ACTION_CLEAR_GAP }
}

/// Dual-layer zero-rebuild hover swap (`sidebar.rs` `action_row` / `sections/row.rs` pattern):
/// `rest` stays in flow at full width to drive row height; `hovered` overlays inset by
/// `end_clear` so truncation shifts left of the action bar without rebuilds or layout shifts.
fn hover_swap(key: &'static str, rest_el: El, hovered_el: El, end_clear: f32) -> El {
    let hovered = row().key("hovered").pin(Some(0.0), Some(0.0), Some(end_clear), Some(0.0)).center_y().a11y_hidden().group_opacity(0.0, 1.0).child(hovered_el);
    el().key(key).grow(1.0).shrink().min_w(0.0).child(row().key("rest").w_full().center_y().group_opacity(1.0, 0.0).child(rest_el)).child(hovered)
}

/// Desktop's `pin` glyph (`packages/ui/src/icons/catalog.ts`).
static PIN: rune::Icon = rune::Icon {
    name: "pin",
    view: 16.0,
    body: r#"<path d="M9.5 2.5L13.5 6.5M10.5 3.5L7.5 6.5H5.5L9.5 10.5V8.5L12.5 5.5M7.5 8.5L2.5 13.5" stroke-linecap="round" stroke-linejoin="round" stroke="currentColor"/>"#,
};

/// Hide-until-reply glyph (eye with diagonal slash, matching `packages/ui/src/icons/catalog.ts` eye).
static EYE_OFF: rune::Icon = rune::Icon {
    name: "eye-off",
    view: 16.0,
    body: r#"<path d="M2.5 2.5L13.5 13.5M6.3 6.3A2 2 0 0 0 9.7 9.7M4.2 5.4C2.9 6.2 2 7.1 1.5 8C2.5 9.5 4.5 12 8 12C9.2 12 10.3 11.7 11.2 11.1M7 4.1C7.3 4 7.7 4 8 4C11.5 4 13.5 6.5 14.5 8C14.1 8.6 13.5 9.3 12.8 10" stroke-linecap="round" stroke-linejoin="round" stroke="currentColor"/>"#,
};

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
        .clip_soft(0.0)
        .fill(if d.selected { p.pressed } else { Color::TRANSPARENT })
        .hover(if d.selected { p.pressed } else { p.hover })
        .focus_inset(p)
        .on_press_tx(move |s: &mut App, tx: &mut Tx| s.select_tab(&uid, tx))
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
    if let Some(si) = s.session(&sr.session.id) {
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

fn nesting_of(layout: Option<&RowLayout>, under_project: bool) -> Nesting {
    match layout {
        Some(l) => {
            if !under_project && l.line2.contains(&RowItem::ProjectName) {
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
        Nesting::Named if depth > 1 => 8.0,
        Nesting::Compact | Nesting::Named => 15.5,
    };
    (depth.saturating_sub(1)) as f32 * indent_step(nesting) + base
}

fn render_subagent_more(p: &Pal, nesting: Nesting, more: SubagentMore) -> El {
    let start = indent_at(nesting, more.depth) + if nesting == Nesting::Compact { 32.0 } else { 8.0 };
    let guide_x = guide_for(nesting, more.depth);
    let label = t!("navigation.subagents.viewAll", count = more.count);
    let (srv, id) = (more.parent_server, more.parent_id);
    el().key(format!("nav-sub-more-{}-{}", id, more.depth))
        .w_full()
        .child(
            el().key("guide")
                .pin(Some(guide_x), Some(0.0), None, Some(6.0))
                .w(1.0)
                .fill(p.q.border_strong),
        )
        .child(
            row()
                .role("button")
                .label(label.clone())
                .w_full()
                .h(28.0)
                .pl(start)
                .pr(8.0)
                .center_y()
                .radius(6.0)
                .hover(p.hover)
                .focus_inset(p)
                .on_press_tx(move |s: &mut App, tx: &mut Tx| {
                    use crate::session_menu::SessionMenuHost as _;
                    s.open_session(&srv, &id, tx);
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

fn item_shows(sr: &SessionRow, ctx: &LayoutCtx<'_>, item: RowItem) -> bool {
    let info = &sr.session;
    match item {
        // Detailed rows always flush titles with headings; ProjectIcon is omitted there
        // (`headed = () => props.row.depth === 0`, `opencode#68891`).
        RowItem::ProjectIcon => false,
        RowItem::Title | RowItem::Time => true,
        RowItem::ProjectName => !ctx.under_project && !info.project_name.is_empty(),
        RowItem::Branch => info.branch.is_some(),
        RowItem::Worktree => info.worktree.is_some(),
        RowItem::Server => !ctx.under_server && ctx.servers.len() > 1,
        RowItem::Subagents => info.running_children > 0,
    }
}

/// Beside a project name, the branch name shows in full or not at all: only the project name
/// truncates, and when the branch name can't fit too it wraps out of the clipped line, leaving
/// its icon (`fitsBranch`, `packages/app/src/shell/navigation/row.tsx`, `opencode#69104`).
fn fits_branch(ctx: &LayoutCtx<'_>, line: &[RowItem]) -> bool {
    line.contains(&RowItem::ProjectName)
        && line.contains(&RowItem::Branch)
        && !line.contains(&RowItem::Title)
        && ctx.layout.form(FormItem::Branch) == ItemForm::Name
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
    out: &mut Vec<El>,
) {
    let info = &sr.session;
    match item {
        RowItem::ProjectIcon => {}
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
            let label = text(info.project_name.clone()).font(SUB_META).color(p.faint).truncate();
            let min_w = if fits_branch(ctx, line) {
                let natural = rune::text::measure(&info.project_name, &[], SUB_META, None).0
                    + if ctx.named_project { 20.0 } else { 0.0 };
                natural.min(56.0)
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
            let Some(br) = info.branch.as_ref() else { return };
            if fits_branch(ctx, line) {
                out.push(
                    el().size(14.0, 16.0)
                        .center()
                        .help(br.clone())
                        .help_above()
                        .child(icon(&ic::BRANCH, 12.0).color(p.icon_muted)),
                );
                out.push(text(br.clone()).font(SUB_META).color(p.faint).single_line().dir(rune::Direction::Auto).ml(-3.0));
                return;
            }
            // A branch set to icon form still names itself when no project name shares its line.
            let show_name = ctx.layout.form(FormItem::Branch) == ItemForm::Name || !line.contains(&RowItem::ProjectName);
            let mut r = row().gap(3.0).center_y().shrink().min_w(0.0).child(icon(&ic::BRANCH, 12.0).color(p.icon_muted));
            if show_name {
                r = r.child(text(br.clone()).font(SUB_META).color(p.faint).truncate());
            } else {
                r = r.help(br.clone()).help_above();
            }
            out.push(r);
        }
        RowItem::Worktree => {
            if let Some(wt) = info.worktree.as_ref() {
                let mut r = row().gap(3.0).center_y().shrink().min_w(0.0).child(icon(&ic::OUTLINE_WORKTREE, 12.0).color(p.icon_muted));
                if ctx.layout.form(FormItem::Worktree) == ItemForm::Name {
                    r = r.child(text(wt.clone()).font(SUB_META).color(p.faint).truncate());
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
    let (srv_menu, id_menu, archived, pinned) = (info.server.clone(), info.id.clone(), sr.archived, sr.pinned);
    let uid_menu = sr.uid().to_owned();
    let act_menu = info.activity;
    let target_mark = Target::on(&info.server, &info.id, Spot::Row);
    let marked = s.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref() == Some(&target_mark);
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
        let effective = if sr.depth > 0 { base_layout.one_line() } else { base_layout.clone() };
        let ctx = LayoutCtx {
            layout: &effective,
            servers,
            under_project,
            under_server,
            named_project: !under_project,
        };
        let shown: Vec<Vec<RowItem>> = [&effective.line1, &effective.line2, &effective.line3]
            .into_iter()
            .map(|lane| lane.iter().copied().filter(|&item| item_shows(sr, &ctx, item)).collect())
            .collect();
        // Split Server onto its own line rather than squeezing project + branch beside it (`row.tsx:545`).
        let split = shown.iter().any(|l| l.contains(&RowItem::Server) && l.len() > 1);
        let mut lines: Vec<Vec<RowItem>> = if split {
            let mut v: Vec<Vec<RowItem>> = shown
                .into_iter()
                .map(|l| l.into_iter().filter(|&x| x != RowItem::Server).collect())
                .collect();
            v.push(vec![RowItem::Server]);
            v
        } else {
            shown
        };
        lines.retain(|l| !l.is_empty());
        visible_line_count = lines.len();
        let has_time = lines.iter().any(|l| l.contains(&RowItem::Time));
        let in_slot = is_slot_status(sr.status) && has_time;

        let build_stack = |include_spinner: bool| {
            let mut stack = col().grow(1.0).shrink().min_w(0.0).gap(1.0);
            for (line_idx, line) in lines.iter().enumerate() {
                let mut cells: Vec<El> = Vec::with_capacity(line.len() + 2);
                for &item in line {
                    push_layout_item(s, p, sr, &ctx, line, item, &title, include_spinner, &mut cells);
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
                    }
                }
                if !cells.is_empty() {
                    let mut line_row = row().w_full().gap(6.0).center_y();
                    if fits_branch(&ctx, line) {
                        line_row = line_row.h(16.0).wrap().clip_soft(0.0);
                    }
                    stack = stack.child(line_row.children(cells));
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
        let title_slot = if hover_actions {
            hover_swap("title", make_title(), make_title(), end_clear)
        } else {
            make_title()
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
        let make_content = || {
            if has_trailing {
                row().grow(1.0).shrink().min_w(0.0).gap(8.0).center_y().child(make_title()).children(status_mark(p, sr.status))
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

    let h = if detailed && sr.depth == 0 { 44.0 } else { 28.0 };
    let has_child_next = next_depth.is_some_and(|d| d > sr.depth);
    let guide_continues = next_depth.is_some_and(|d| d >= sr.depth) || sr.more.iter().any(|m| m.depth == sr.depth);
    // Start the parent stem 2 pt below the parent's leading icon/avatar (or subagent title)
    // and pin to the row's bottom edge so it connects down to the first child at any row height.
    let stem_top = has_child_next.then(|| {
        if !detailed || sr.depth > 0 {
            // 28 pt row with 16 pt icon/title centered at y = 6..22.
            Some(24.0)
        } else if nesting == Nesting::Named && visible_line_count < 3 {
            // Detailed root row: py 6 + line 1 (16) + gap 1 + line 2 project avatar (16) = 39.
            Some(41.0)
        } else {
            None
        }
    }).flatten();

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
        .fill(if sr.selected || marked { p.pressed } else { Color::TRANSPARENT })
        .hover(if sr.selected { p.pressed } else { p.hover })
        .press(p.pressed)
        .on_press_tx(move |s: &mut App, tx: &mut Tx| {
            use crate::session_menu::SessionMenuHost as _;
            s.open_session(&srv_open, &id_open, tx);
        })
        .on_hover_change(move |s: &mut App, inside, tx: &mut Tx| {
            tx.live_only();
            if inside && srv_hover == *crate::servers::runtime::active(s) {
                s.prefetch_session(&id_hover);
            }
        })
        .on_secondary_press(move |s: &mut App, press, tx| {
            open_session_menu(s, &srv_menu, &id_menu, &uid_menu, act_menu, pinned, archived, press, tx);
        })
        .child(body)
        .children(inline);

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

fn inline_actions(p: &Pal, sr: &SessionRow, actions: &[RowAction], always_show: bool) -> Option<El> {
    let mut bar = row().key("nav-actions").gap(ACTION_GAP).center_y();
    let mut count = 0usize;
    for &act in actions {
        if act == RowAction::HideUntilReply && (sr.archived || sr.session.archived) {
            continue;
        }
        count += 1;
        let (srv, id, uid, activity, pinned, archived) = (
            sr.session.server.clone(),
            sr.session.id.clone(),
            sr.uid().to_owned(),
            sr.session.activity,
            sr.pinned,
            sr.archived,
        );
        let (glyph, label) = match act {
            RowAction::Archive => (&ic::ARCHIVE, if archived { t!("navigation.rowAction.undo.archive") } else { t!("navigation.rowAction.archive") }),
            RowAction::Pin => (&PIN, if pinned { t!("navigation.rowAction.undo.pin") } else { t!("navigation.rowAction.pin") }),
            RowAction::MarkRead => (&ic::CHECK, if sr.status == Status::Unread { t!("navigation.rowAction.markRead") } else { t!("navigation.rowAction.undo.markRead") }),
            RowAction::HideUntilReply => (&EYE_OFF, t!("navigation.rowAction.hideUntilReply")),
        };
        let btn = el()
            .key(format!("nav-act-{}-{}", act.name(), sr.uid()))
            .role("button")
            .label_static(label)
            .help(label)
            .focusable(true)
            .size(ACTION_BTN, ACTION_BTN)
            .radius(4.0)
            .center()
            .focus_inset(p)
            .hover(p.layer2)
            .on_press_tx(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                match act {
                    RowAction::Archive => {
                        if archived {
                            crate::session_menu::preferences::show_again(s, &srv, &id);
                            crate::servers::runtime::with_server(s, &srv, |s| s.unarchive_session(&id));
                        } else {
                            super::archive::select_next_if_current(s, &uid, tx);
                            crate::servers::runtime::with_server(s, &srv, |s| s.archive_session(&id, tx));
                        }
                    }
                    RowAction::Pin => {
                        let r = PinRef::new(srv.clone(), id.clone());
                        pins::update(s, |d| if pinned { d.unpin(&r) } else { d.pin(r) });
                    }
                    RowAction::MarkRead => {
                        let target = Target::on(&srv, &id, Spot::Row);
                        let cmd = if crate::session_menu::unread::manual(s, &srv, &id) { "read" } else { "unread" };
                        crate::session_menu::run(s, &target, cmd, tx);
                    }
                    RowAction::HideUntilReply => {
                        super::archive::select_next_if_current(s, &uid, tx);
                        crate::session_menu::preferences::hide_until_reply(s, &srv, &id, activity);
                    }
                }
            })
            .child(icon(glyph, 13.0).color(p.icon_muted));
        bar = bar.child(btn);
    }
    if count == 0 {
        return None;
    }
    if always_show {
        Some(bar)
    } else {
        Some(bar.pin(None, Some(0.0), Some(ROW_END_PAD), Some(0.0)).group_opacity(0.0, 1.0))
    }
}

#[allow(clippy::too_many_arguments)]
fn open_session_menu(
    s: &mut App,
    server: &opencode_kit::servers::ServerKey,
    id: &str,
    uid: &str,
    activity: i64,
    pinned: bool,
    archived: bool,
    press: rune::PointerPress,
    tx: &mut Tx,
) {
    crate::session_menu::hydrate(s);
    let target = Target::on(server, id, Spot::Row);
    let key = nav_key(server, id);
    let regenerating = s.kernel.slots.get(&crate::session_menu::MENUS).generating(server, id);
    let subagent = crate::servers::runtime::with_server(s, server, |s| s.session(id).is_some_and(|i| i.parent.is_some())).unwrap_or(false);
    let read = crate::servers::runtime::with_server(s, server, |s| {
        crate::session_menu::lines(s, &target).into_iter().find_map(|line| match line {
            crate::session_menu::Line::Item(i) if matches!(i.id, "read" | "unread") => Some(Item::new(i.id, i.title)),
            _ => None,
        })
    })
    .flatten();
    let copy_sub = crate::servers::runtime::with_server(s, server, |s| crate::session_menu::copy::submenu(s, server, id)).flatten();
    let mut menu = Menu::new(t!("command.category.session"))
        .item(Item::new("rename", t!("common.rename")).enabled(!regenerating))
        .item(Item::new("regenerate-title", t!("common.regenerateTitle")).enabled(!subagent && !regenerating))
        .item(Item::new("pin", if pinned { t!("sidebar.recent.unpin") } else { t!("sidebar.recent.pin") }));
    for line in groups::group_menu_lines(s, &key) {
        if let crate::session_menu::Line::Sub { id: sid, title, menu: sub } = line {
            menu = menu.submenu(sid, title, sub);
        }
    }
    menu = menu.items(read).separator();
    if let Some(crate::session_menu::Line::Sub { id: sid, title, menu: sub }) = copy_sub {
        menu = menu.submenu(sid, title, sub);
    }
    menu = menu
        .item(Item::new("export", format!("{}\u{2026}", t!("common.export"))).enabled(!s.exporting(server, id)))
        .separator()
        .items((!archived).then(|| Item::new("hide-until-reply", t!("navigation.rowAction.hideUntilReply"))))
        .item(if archived { Item::new("unarchive", t!("sidebar.inbox.unarchive")) } else { Item::new("archive", t!("common.archive")) })
        .item(Item::new("delete", format!("{}\u{2026}", t!("common.delete"))).danger(true));
    let (srv, sid, row_uid) = (server.clone(), id.to_owned(), uid.to_owned());
    s.kernel.slots.get_mut(&crate::session_menu::MENUS).on = Some(target.clone());
    tx.instant();
    popup::open(s, menu, press, tx, move |s: &mut App, picked, tx| {
        s.kernel.slots.get_mut(&crate::session_menu::MENUS).on = None;
        tx.instant();
        let Some(picked) = picked else { return };
        if groups::run_group_menu(s, &key, picked) {
            return;
        }
        match picked {
            "rename" => s.open_rename_dialog(&target),
            "pin" => {
                let r = PinRef::new(srv.clone(), sid.clone());
                pins::update(s, |d| if pinned { d.unpin(&r) } else { d.pin(r) });
            }
            "hide-until-reply" => {
                super::archive::select_next_if_current(s, &row_uid, tx);
                crate::session_menu::preferences::hide_until_reply(s, &srv, &sid, activity);
            }
            "archive" => {
                super::archive::select_next_if_current(s, &row_uid, tx);
                crate::servers::runtime::with_server(s, &srv, |s| s.archive_session(&sid, tx));
            }
            "unarchive" => {
                crate::session_menu::preferences::show_again(s, &srv, &sid);
                crate::servers::runtime::with_server(s, &srv, |s| s.unarchive_session(&sid));
            }
            "delete" => s.ask_delete_on(&srv, &sid),
            other => crate::session_menu::run(s, &target, other, tx),
        }
    });
}