//! Session and draft row views, inline row actions, and session context menu for New navigation
//! (`packages/app/src/shell/navigation/{row,row-actions}.tsx`, `opencode#67793`).

use opencode_feature_settings::new_navigation::RowAction;
use opencode_feature_settings::row_layout::{FormItem, ItemForm, RowItem, RowLayout};
use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use rune::{Color, El, GrowthSpec, Transition, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::row_actions::{ArchiveAction, ROW_END_PAD, actions_clear, inline_actions, open_session_menu, visible_action_count};
use super::view_model::{NavServer, Row, Section, SectionHeading, SessionRow, Status, SubagentAction, SubagentMore, SubagentView};
use crate::App;
use crate::session_menu::{Spot, Target};
use crate::view::{INSTANT, UI, UI_MED};

mod draft;
mod items;
mod nesting;

use items::{LayoutCtx, SUB_META, branch_run, is_slot_status, item_shows, session_project, status_mark};
use nesting::{Nesting, guides, nesting_of, row_start, stem};

pub(super) const ROW_GAP: f32 = 2.0;

fn row_gap(enabled: bool) -> f32 {
    if enabled { 0.0 } else { ROW_GAP }
}

// The list already resolved the display order. Only inspect its first nine live entries
// while the modifier is held; never collect the session index for an individual row.
fn shortcut(s: &App, uid: &str) -> Option<usize> {
    if !s.settings.new_navigation.enabled || !crate::tab_hints::shown(s) {
        return None;
    }
    let cache = s.kernel.slots.untracked(&super::NEW_NAV).view_cache.borrow();
    cache.as_ref()?.list.order.iter()
        .filter(|key| !crate::tabs::strip_motion::closing_uid(s, key))
        .take(9)
        .position(|key| key == uid)
        .map(|index| index + 1)
}

/// Returns `(show_project, show_server)` for a compact session row's second-line subtitle.
#[inline]
fn compact_subtitle_parts(
    show_project: bool,
    show_server: bool,
    project_name: &str,
    servers_multi: bool,
    under_project: bool,
    under_server: bool,
) -> (bool, bool) {
    (
        show_project && !under_project && !project_name.is_empty(),
        show_server && servers_multi && !under_server,
    )
}

/// Whether `row` shows a compact second-line subtitle (`"project · server"`).
#[inline]
pub(super) fn has_compact_subtitle(
    row: &Row,
    show_project: bool,
    show_server: bool,
    servers_multi: bool,
    under_project: bool,
    under_server: bool,
) -> bool {
    let Row::Session(sr) = row else { return false };
    let (project, server) = compact_subtitle_parts(
        show_project,
        show_server,
        &sr.session.project_name,
        servers_multi,
        under_project,
        under_server,
    );
    project || server
}

/// Dual-layer zero-rebuild hover swap (`sidebar.rs` `action_row` / `sections/row.rs` pattern):
/// `rest` stays in flow at full width to drive row height; `hovered` overlays inset by
/// `end_inset` so truncation shifts left of the action bar without rebuilds or layout shifts.
fn hover_swap(key: &'static str, rest_el: El, hovered_el: El, end_inset: f32) -> El {
    let hovered = row().key("hovered").pin(Some(0.0), Some(0.0), Some(end_inset), Some(0.0)).center_y().a11y_hidden().group_opacity(0.0, 1.0).child(hovered_el);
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
    render_section_row(s, p, r, next_depth, pos, size, layout, servers, under_project, under_server, None, actions)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_section_row(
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
    section: Option<&str>,
    actions: &[RowAction],
) -> El {
    let el = match r {
        Row::Draft(d) => draft::render_draft_row(s, p, d, pos, size),
        Row::Session(sr) => {
            let row_el = render_session_row(s, p, sr, next_depth, pos, size, layout, servers, under_project, under_server, section, actions);
            if sr.more.is_empty() {
                row_el
            } else {
                let nesting = nesting_of(layout, under_project);
                let mut stack = col().w_full().gap(row_gap(s.settings.new_navigation.enabled)).child(row_el);
                // push_node appends these as it returns from each subtree, deepest first.
                for (i, more) in sr.more.iter().enumerate() {
                    let next = sr.more.get(i + 1).map(|m| m.depth).or(next_depth).unwrap_or(0);
                    stack = stack.child(render_subagent_more(p, nesting, more, next, s.settings.new_navigation.enabled));
                }
                stack
            }
        }
    };
    // A row that changes status section, or crosses between the pinned block and the list,
    // mounts under a new key: it flies from where it was drawn on the list's growth spring
    // rather than fading out and in. A row new to the list slides down into its slot as the
    // slot grows open. Reduce Motion turns both into Rune's short fade in place.
    el.matched(["nav-fly-", r.uid()].concat())
        .matched_crop()
        .matched_motion(GrowthSpec::default().spring)
        .transition(Transition::offset(0.0, -6.0).combined(Transition::opacity()))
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
    let label = super::list::row_section_label(sec, s.settings.new_navigation.enabled);
    let size = sec.rows.len();
    let mut list = col().w_full().gap(row_gap(s.settings.new_navigation.enabled)).growth(GrowthSpec::default());
    for (idx, r) in sec.rows.iter().enumerate() {
        let next_depth = sec.rows.get(idx + 1).and_then(|n| match n {
            Row::Session(sr) => Some(sr.depth),
            Row::Draft(_) => None,
        });
        list = list.child(render_section_row(s, p, r, next_depth, idx + 1, size, layout, servers, under_project, under_server, label, actions));
    }
    list
}

const TOGGLE_SIZE: f32 = 20.0;
/// A trailing draft or muted mark's slot on a row's first line.
const MARK_SLOT: f32 = 16.0;
/// `muted_mark`'s bell, which compact rows place without a slot.
const MUTED_MARK: f32 = 14.0;

fn subagent_toggle(p: &Pal, sr: &SessionRow, view: SubagentView, first_line: bool) -> El {
    let key = sr.session.key.clone();
    let name = t!("navigation.setting.subagents.title");
    let label = if view.folded() { t!("navigation.section.expand", name = name) } else { t!("navigation.section.collapse", name = name) };
    el().key(format!("nav-sub-toggle-{}", sr.uid()))
        .role("button")
        .label(label.clone())
        .help(label)
        .expanded(!view.folded())
        .focusable(true)
        .focus_inset(p)
        .pin(None, first_line.then_some(6.0), Some(ROW_END_PAD), None)
        .size(TOGGLE_SIZE, TOGGLE_SIZE)
        .radius(4.0)
        .center()
        .hover(p.layer2)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            super::subagents::set(s, &key, view.step(SubagentAction::ToggleBranch));
        })
        .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted)
            .icon_rotation(if view.folded() { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
            .mirror_in_rtl())
}

fn render_subagent_more(p: &Pal, nesting: Nesting, more: &SubagentMore, next_depth: usize, enabled: bool) -> El {
    let wrap_key = format!("nav-sub-more-wrap-{}-{}", more.parent_uid, more.depth);
    let ver = {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            session_view::scroller::device_scale().to_bits(),
            (nesting as u8, more.parent_key.as_str(), more.parent_uid.as_str(), more.count, more.depth, more.expanded, next_depth, enabled),
        )
            .hash(&mut h);
        h.finish()
    };
    rune::memo(wrap_key.as_str(), ver, || {
        let start = row_start(nesting, more.depth);
        let label = if more.expanded { t!("ui.common.showLess").to_owned() } else { t!("navigation.subagents.viewAll", count = more.count) };
        let btn_key = more.element_key();
        let parent_key = more.parent_key.clone();
        let view = if more.expanded { SubagentView::All } else { SubagentView::Preview };
        let button = row().key(btn_key).role("button").label(label.clone()).expanded(more.expanded);
        let button = if enabled { button.hover_group_focus() } else { button };
        el().key(wrap_key.clone()).w_full()
            .child(
                button
                    .w_full().h(28.0).pl(start).pr(8.0).center_y().radius(6.0).hover(p.hover).focus_inset(p)
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        tx.instant();
                        super::subagents::set(s, &parent_key, view.step(SubagentAction::ToggleLimit));
                    })
                    .child(if enabled { text(label).font(UI).color(p.faint).group_color(p.text).truncate() }
                        else { text(label).font(UI_MED).color(p.faint).truncate() }),
            )
            .children(guides(p, nesting, more.depth, next_depth, 6.0, enabled))
    })
}

/// Pure line-count and avatar-position summary for a detailed row so parent guide stems can be
/// computed without entering `render_session_row`'s `rune::memo` on hits.
fn detailed_line_meta(
    sr: &SessionRow,
    layout: &RowLayout,
    servers_multi: bool,
    under_project: bool,
    under_server: bool,
) -> (usize, bool) {
    let info = &sr.session;
    let shows = |item: RowItem| match item {
        RowItem::Title | RowItem::Time => true,
        RowItem::ProjectName => !under_project && !info.project_name.is_empty(),
        RowItem::Branch => info.branch.is_some() || info.detached,
        RowItem::Worktree => info.worktree.is_some(),
        RowItem::Server => !under_server && servers_multi,
        RowItem::Subagents => info.running_children > 0,
    };
    let mut visible = 0usize;
    let mut last_first: Option<RowItem> = None;
    for lane in layout.visible_lines() {
        if let Some(first) = lane.iter().copied().find(|&item| shows(item)) {
            visible += 1;
            last_first = Some(first);
        }
    }
    let named_project = !under_project && layout.form(FormItem::ProjectName) != ItemForm::Text;
    let avatar_on_last = named_project && !sr.hidden_until_reply && last_first == Some(RowItem::ProjectName);
    (visible, avatar_on_last)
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
    section: Option<&str>,
    actions: &[RowAction],
) -> El {
    let info = &sr.session;
    let nesting = nesting_of(layout, under_project);
    let enabled = s.settings.new_navigation.enabled;
    let hint = shortcut(s, sr.uid());
    let detailed = layout.is_some();
    let servers_multi = servers.len() > 1;
    let (visible_line_count, avatar_on_last_line) = match layout {
        Some(base_layout) => detailed_line_meta(sr, base_layout, servers_multi, under_project, under_server),
        None => (1usize, false),
    };
    let target_mark = Target::on(&info.server, &info.id, Spot::Row);
    let marked = s.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref() == Some(&target_mark);
    let muted = crate::session_menu::preferences::muted(&info.server, &info.id);
    let has_draft = crate::view::sidebar::pins::session_has_draft(s, &info.server, &info.id, sr.selected);
    let sel_key = format!("nav:{}", sr.session.key);
    let multi_selected = crate::view::sidebar::selection::is_selected(s, &sel_key);
    let hover_none = session_view::style::hover_none();
    let age_label = layout
        .filter(|l| !is_slot_status(sr.status) && l.visible_lines().into_iter().any(|lane| lane.contains(&RowItem::Time)))
        .map(|_| {
            let now = s.now_minute_ms();
            if enabled { items::age(now, info.activity) } else { crate::switcher::relative_time(now, info.activity) }
        });
    let needs_project = (!detailed && !under_project && sr.depth == 0)
        || (detailed
            && !under_project
            && !info.project_name.is_empty()
            && layout.is_some_and(|l| l.form(FormItem::ProjectName) != ItemForm::Text));
    let project_ref = needs_project.then(|| session_project(s, sr)).flatten();
    let project_key = project_ref
        .as_deref()
        .map(|pr| (pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str()));
    let server_label = (detailed && !under_server && servers_multi)
        .then(|| items::server_name(s, servers, &info.server));
    // Compact rows' second line: "project · server", each part as the sidebar's menu turns it on.
    let subtitle = (!enabled && !detailed).then(|| {
        let nav = &s.settings.new_navigation;
        let (show_project, show_server) = compact_subtitle_parts(
            nav.effective_show_project(),
            nav.effective_show_server(),
            &info.project_name,
            servers_multi,
            under_project,
            under_server,
        );
        let project = show_project.then(|| info.project_name.to_string());
        let server = show_server.then(|| items::server_name(s, servers, &info.server));
        match (project, server) {
            (Some(p), Some(sv)) => Some(format!("{p} · {sv}")),
            (p, sv) => p.or(sv),
        }
    }).flatten();
    // Read `PIN_DRAG` outside the row's `rune::memo` so the sidebar region subscribes to it; the
    // row's drag offset and lifted flag join `row_ver` so only rows whose place changes rebuild.
    let draggable = sr.pinned && sr.depth == 0 && !sr.archived;
    let (drag_offset, drag_lifted) = if draggable {
        let drag = s.kernel.slots.get(&super::pin_drag::PIN_DRAG);
        (drag.offset(sr.uid()), drag.lifted(sr.uid()))
    } else {
        (0.0, false)
    };
    let row_key = format!("nav-row-{}", sr.uid());
    let heard = s.session_browser_heard(&info.server, &info.id);
    let row_ver = {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        let layout_key = layout.map(|l| {
            (&l.line1, &l.line2, &l.line3, &l.hidden, l.branch_form, l.worktree_form, l.server_form, l.project_name_form)
        });
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            session_view::scroller::device_scale().to_bits(),
            (hover_none, enabled, hint, section),
            (rune::Tracked::id(&s.appearance_state.icons), rune::Tracked::version(&s.appearance_state.icons)),
            (&*info.key, &*info.uid, info.server.as_str(), info.id.as_str(), info.parent_id.as_deref(), &*info.title),
            (&*info.directory, info.project_id.as_deref(), &*info.project_name, project_key, info.branch.as_deref(), info.detached, info.worktree.as_deref()),
            (info.running_children, info.status, info.activity, info.archived, info.hidden),
            (sr.status, sr.depth, sr.subagents, sr.pinned, sr.selected, sr.archived, sr.surfaced, sr.hidden_until_reply, ArchiveAction::for_row(sr, enabled)),
            (drag_offset.to_bits(), drag_lifted),
            (pos, size, under_project, under_server, marked, muted, has_draft, multi_selected, heard),
            (layout_key, actions, servers_multi, server_label.as_deref(), age_label.as_deref(), subtitle.as_deref()),
        )
            .hash(&mut h);
        h.finish()
    };

    let two_line = if detailed { visible_line_count > 1 } else { subtitle.is_some() };
    let h = if enabled && detailed {
        32.0 + visible_line_count.saturating_sub(1) as f32 * 22.0
    } else if two_line { 44.0 } else { 28.0 };
    let row_el = rune::memo(row_key.as_str(), row_ver, || {
        let title = crate::tabs::tab_title(&info.title);
        // Reserve the trailing slot beside the hover actions; the title stays at its
        // usual depth when the last running subagent disappears.
        let end_pad = if enabled { 8.0 } else { ROW_END_PAD };
        let end_pad = end_pad + if sr.subagents.is_some() { TOGGLE_SIZE + 4.0 } else { 0.0 };
        let (srv_open, id_open) = (info.server.clone(), info.id.clone());
        let (srv_hover, id_hover) = (info.server.clone(), info.id.clone());
        let (srv_menu, id_menu, archived, pinned, archive_action) = (
            info.server.clone(),
            info.id.clone(),
            sr.archived,
            sr.pinned,
            ArchiveAction::for_row(sr, enabled),
        );
        let uid_menu = sr.uid().to_owned();
        let act_menu = info.activity;
        let act_count = visible_action_count(sr, actions, enabled);
        let end_clear = actions_clear(act_count);
        let always_show_actions = act_count > 0 && (marked || hover_none);
        let hover_actions = act_count > 0 && !always_show_actions;
        let fade = if act_count > 1 { 24.0 } else { 16.0 };
        let action_pad = if enabled { end_pad - 4.0 } else { end_pad };
        let inline = inline_actions(p, sr, actions, always_show_actions, action_pad, enabled)
            .map(|bar| if enabled && detailed {
                el().pin(Some(0.0), Some(0.0), Some(0.0), None).h(32.0).child(bar)
            } else { bar });
        let highlighted = sr.selected || multi_selected;
        let mut always_clear = end_clear;
        let make_title = |hovered: bool| {
            let label = text(title.clone())
                .font(if sr.selected { UI_MED } else { UI })
                .color(if enabled || highlighted && !sr.archived { p.text } else { p.faint })
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .dir(rune::Direction::Auto);
            if enabled && hovered { label.truncate_fade_width(fade / 13.0) } else { label.truncate() }
        };

        let body = if let Some(base_layout) = layout {
            let ctx = LayoutCtx {
                s, p, sr, title: &title, layout: base_layout, servers, under_project, under_server,
                named_project: !under_project && base_layout.form(FormItem::ProjectName) != ItemForm::Text,
                age: age_label.as_deref(),
                highlighted, hint, hover_actions, lower: false, fade: 0.0,
            };
            let mut lines: Vec<Vec<RowItem>> = base_layout.visible_lines().into_iter()
                .map(|lane| lane.iter().copied().filter(|&item| item_shows(sr, &ctx, item)).collect())
                .collect();
            lines.retain(|l| !l.is_empty());
            let in_slot = is_slot_status(sr.status) && lines.iter().any(|l| l.contains(&RowItem::Time));

            let hint_before_title = hint.filter(|_| !ctx.named_project || !lines.iter().any(|line| line.contains(&RowItem::ProjectName)));
            let cell_gap = if enabled { 8.0 } else { 6.0 };
            // While the actions show, the draft and muted marks at the end of the first line keep
            // their place and slide under the action buttons instead of pushing left of them.
            let hover_status = !enabled && !in_slot && !matches!(sr.status, Status::Idle | Status::Working) && status_mark(p, sr.status).is_some();
            let hover_muted = muted && !hover_status && sr.status != Status::Working && (!enabled || sr.status == Status::Idle);
            let occluded_w = if hover_status || (!enabled && lines.len() > 1) {
                0.0
            } else {
                (usize::from(has_draft) + usize::from(hover_muted)) as f32 * (MARK_SLOT + cell_gap)
            };
            let actions_inset = (end_clear - occluded_w).max(0.0);
            let build_stack = |include_spinner: bool| {
                let mut stack = col().grow(1.0).shrink().min_w(0.0).gap(if enabled { 6.0 } else { 1.0 });
                for (line_idx, line) in lines.iter().enumerate() {
                    let build_line = |include_spinner: bool| {
                        let ctx = LayoutCtx {
                            lower: enabled && line_idx > 0,
                            fade: if enabled && line_idx == 0 && !include_spinner { fade } else { 0.0 },
                            ..ctx
                        };
                        let mut cells: Vec<El> = Vec::with_capacity(line.len() + 2);
                        if line_idx == 0 && let Some(number) = hint_before_title {
                            cells.push(crate::icons::shortcut_badge(p, number));
                        }
                        if let Some((start, end)) = branch_run(&ctx, line) {
                            ctx.push_items(line, &line[..start], include_spinner, false, &mut cells);
                            let mut run_cells = Vec::with_capacity(end - start + 1);
                            ctx.push_items(line, &line[start..end], include_spinner, true, &mut run_cells);
                            if !run_cells.is_empty() {
                                cells.push(row().key("nav-branch-run").h(16.0).min_w(80.0).shrink().gap(cell_gap).center_y().clip_soft(0.0).children(run_cells));
                            }
                            ctx.push_items(line, &line[end..], include_spinner, false, &mut cells);
                        } else {
                            ctx.push_items(line, line, include_spinner, false, &mut cells);
                        }
                        if line_idx == 0 {
                            if !line.contains(&RowItem::Title) { cells.push(el().grow(1.0).shrink().min_w(0.0)); }
                            if enabled && include_spinner && let Some(label) = items::location(sr).filter(|_| sr.surfaced || !info.archived) {
                                cells.push(text(label).font(opencode_ui::style::UI_SMALL).color(p.faint).truncate());
                            }
                            let occlude = !include_spinner && occluded_w > 0.0;
                            if has_draft {
                                let cell = el().key("nav-row-draft").size(MARK_SLOT, MARK_SLOT).center();
                                cells.push(if occlude { cell } else { cell.child(crate::view::sidebar::pins::draft_mark(p)) });
                            }
                            if !in_slot && sr.status != Status::Idle && (include_spinner || (!enabled && sr.status != Status::Working))
                                && let Some(m) = status_mark(p, sr.status)
                            {
                                cells.push(el().key("nav-row-status").size(16.0, 16.0).center().child(m));
                            } else if muted && sr.status != Status::Working && (!enabled || sr.status == Status::Idle) {
                                let cell = el().key("nav-row-muted").size(MARK_SLOT, MARK_SLOT).center();
                                cells.push(if occlude { cell } else { cell.child(crate::view::sidebar::pins::muted_mark(p)) });
                            }
                        }
                        let lane = row().w_full().gap(cell_gap).center_y().children(cells);
                        if enabled { lane.h(16.0).clip_x() } else { lane }
                    };
                    let lane = if enabled && line_idx == 0 && hover_actions {
                        row().w_full().h(16.0).child(hover_swap("first-line", build_line(true), build_line(false), actions_inset))
                    } else if enabled && line_idx == 0 && always_show_actions {
                        row().w_full().h(16.0).pr(actions_inset).child(build_line(false))
                    } else {
                        build_line(include_spinner)
                    };
                    stack = stack.child(lane);
                }
                if lines.is_empty() && has_draft {
                    stack = stack.child(row().w_full().gap(6.0).center_y().child(el().grow(1.0).shrink().min_w(0.0)).child(el().key("nav-row-draft").size(16.0, 16.0).center().child(crate::view::sidebar::pins::draft_mark(p))));
                }
                if sr.hidden_until_reply && !enabled {
                    stack = stack.child(text(t!("navigation.archived.hidden")).font(SUB_META).color(p.faint).truncate());
                }
                stack
            };
            if !enabled && hover_actions { hover_swap("body", build_stack(true), build_stack(false), actions_inset) } else { build_stack(true) }
        } else {
            let with_draft = |extra: Option<El>| match (has_draft, extra) {
                (true, Some(e)) => Some(row().gap(4.0).center_y().child(el().key("nav-row-draft").size(16.0, 16.0).center().child(crate::view::sidebar::pins::draft_mark(p))).child(e)),
                (true, None) => Some(el().key("nav-row-draft").size(16.0, 16.0).center().child(crate::view::sidebar::pins::draft_mark(p))),
                (false, e) => e,
            };
            // Status sits at the right end of the row at rest: the activity ring while working, a
            // dot when unread (blue), waiting on you (yellow) or failed (red). On hover, omit it so
            // inline actions take its place instead of overlapping; the project icon stays put.
            let has_status = sr.status != Status::Idle;
            let show_muted = !has_status && muted;
            // A one-line row's trailing draft and muted marks keep their place under the action
            // buttons while they show; the hovered title still ends clear of the buttons.
            let trailing_w = match (has_draft, show_muted) {
                (true, true) => MARK_SLOT + 4.0 + MUTED_MARK,
                (true, false) => MARK_SLOT,
                (false, true) => MUTED_MARK,
                (false, false) => 0.0,
            };
            let occluded_w = if subtitle.is_none() && trailing_w > 0.0 { trailing_w + 8.0 } else { 0.0 };
            let actions_inset = (end_clear - occluded_w).max(0.0);
            if enabled && always_show_actions { always_clear = actions_inset; }
            let leading = (hint.is_some() || !(under_project || sr.depth > 0)).then(|| {
                if let Some(number) = hint { return crate::icons::shortcut_badge(p, number); }
                let project = session_project(s, sr);
                el().key("avatar").size(16.0, 16.0).center().child(crate::icons::badge(s, p, project.as_deref(), &info.project_name))
            });
            let build_compact = |hovered: bool| -> El {
                let trailing_mark = if hovered && occluded_w > 0.0 {
                    Some(el().key("nav-row-marks").size(trailing_w, MARK_SLOT))
                } else {
                    with_draft(show_muted.then(|| crate::view::sidebar::pins::muted_mark(p)))
                };
                let content = match &subtitle {
                    Some(sub) => col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .child(row().key("line1").w_full().gap(8.0).center_y().child(make_title(hovered)).children(trailing_mark))
                        .child(text(sub.clone()).key("subtitle").font(SUB_META).color(p.icon_faint).w_full().truncate().dir(rune::Direction::Auto)),
                    None => match trailing_mark {
                        Some(t) => row().grow(1.0).shrink().min_w(0.0).gap(8.0).center_y().child(make_title(hovered)).child(t),
                        None => make_title(hovered),
                    },
                };
                let location = if enabled && !hovered && (sr.surfaced || sr.archived && !info.archived) {
                    items::location(sr).map(|label| text(label).font(opencode_ui::style::UI_SMALL).color(p.faint).truncate())
                } else { None };
                let status = if hovered {
                    None
                } else {
                    status_mark(p, sr.status).map(|m| el().key("nav-row-status").size(16.0, 16.0).center().child(m))
                };
                row().grow(1.0).shrink().min_w(0.0).gap(8.0).center_y().child(content).children(location).children(status)
            };
            let body = if hover_actions {
                hover_swap("body", build_compact(false), build_compact(true), actions_inset)
            } else {
                build_compact(enabled && always_show_actions)
            };
            row().grow(1.0).shrink().min_w(0.0).gap(8.0).center_y().children(leading).child(body)
        };

        let body = if enabled && sr.archived && !highlighted && !marked {
            body.group_opacity(0.5, 1.0)
        } else { body };
        let (sel_press, sel_ctx) = (sel_key.clone(), sel_key);
        let uid_press = sr.uid().to_owned();
        let row_el = row()
            .key(row_key.clone())
            .role("button")
            .label(match section {
                Some(label) => format!("{title}, {label}"),
                None => title,
            })
            .focus_selected(sr.selected)
            .position_in_set(pos, size)
            .w_full()
            .min_h(h)
            .pl(row_start(nesting, sr.depth))
            .pr(end_pad + if always_show_actions && !(enabled && detailed) { always_clear } else { 0.0 })
            .py(if enabled && detailed { 8.0 } else if detailed || subtitle.is_some() { 6.0 } else { 0.0 })
            .center_y()
            .radius(6.0)
            .focus_inset(p)
            .hover_group_focus()
            .hover_motion(INSTANT, INSTANT)
            .fill(if highlighted || marked { p.pressed } else { Color::TRANSPARENT })
            .hover(if highlighted { p.pressed } else { p.hover })
            .press(p.pressed)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                if draggable && super::pin_drag::take_press(s, &uid_press) {
                    return;
                }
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
            .children(heard.map(|tab| crate::view::sidebar::pins::speaker_mark(p, tab)))
            .children(sr.subagents.map(|view| subagent_toggle(p, sr, view, enabled && detailed)))
            .children(inline);
        let row_el = if draggable { pinned_drag(row_el, sr.uid(), drag_offset, drag_lifted) } else { row_el };
        if enabled {
            let row_el = if sr.selected { row_el.current(rune::Current::Page) } else { row_el };
            return items::describe(row_el, sr, muted, has_draft);
        }
        if muted || has_draft {
            let tab_status = match sr.status {
                Status::Working => Some(rune_kit::shell::TabItemStatus::Busy),
                Status::Approval | Status::Question => Some(rune_kit::shell::TabItemStatus::Attention),
                Status::Failed => Some(rune_kit::shell::TabItemStatus::Failed),
                Status::Unread => Some(rune_kit::shell::TabItemStatus::Unread),
                Status::Idle => None,
            };
            row_el.description(crate::view::sidebar::pins::row_description(tab_status, muted, has_draft))
        } else {
            row_el
        }
    });

    let has_child_next = next_depth.is_some_and(|d| d > sr.depth);
    // Start the parent stem 2 pt below the parent's leading icon/avatar and pin to the row's
    // bottom edge so it connects down to the first child without crossing text. In Detailed or
    // Custom layouts, only draw a stem when the project avatar sits on the last rendered line;
    // otherwise the guide starts cleanly at the first child row below the parent's last line.
    let stem_top = if !has_child_next || enabled {
        // A 28 pt compact row ends exactly at the guide start. In detailed rows a
        // server line below the avatar must stay clear of the rail.
        None
    } else if !detailed {
        // Compact row with 16 pt icon/title centered vertically (28 pt single-line, 44 pt two-line).
        Some((h + 16.0) * 0.5 + 2.0)
    } else if nesting == Nesting::Named && avatar_on_last_line {
        // Detailed row: py 6 + preceding 16 pt lines (with 1 pt gap) + 16 pt avatar + 2 pt gap.
        Some(24.0 + visible_line_count.saturating_sub(1) as f32 * 17.0)
    } else {
        None
    };

    if sr.depth == 0 && stem_top.is_none() {
        return row_el;
    }
    let next = sr.more.first().map(|m| m.depth).or(next_depth).unwrap_or(0);
    el().w_full()
        .child(row_el)
        .children(guides(p, nesting, sr.depth, next, if detailed || subtitle.is_some() { 8.0 } else { 6.0 }, enabled))
        .children(stem_top.map(|top| stem(p, nesting, sr.depth, top, enabled)))
}

/// A pinned row reorders by dragging (`pin_drag.rs`): it reports where it lays out, follows the
/// pointer above its neighbours while lifted, and steps aside as another passes it.
fn pinned_drag(row_el: El, uid: &str, offset: f32, lifted: bool) -> El {
    let (rect_uid, drag_uid) = (uid.to_owned(), uid.to_owned());
    let row_el = row_el
        .on_layout_tx(move |s: &mut App, rect: [f32; 4], tx: &mut Tx| {
            tx.live_only();
            super::pin_drag::note_rect(s, &rect_uid, rect);
        })
        .on_drag(move |s: &mut App, d: &mut rune::Drag, tx: &mut Tx| super::pin_drag::on_drag(s, &drag_uid, d, tx))
        .offset(0.0, offset);
    if lifted {
        row_el.raise().offset_motion(rune::Anim::INSTANT)
    } else {
        row_el.offset_motion(PIN_GLIDE)
    }
}

/// The spring rows step aside on (`view/sidebar/sections` `GLIDE`).
const PIN_GLIDE: rune::Spring = rune::Spring::new(0.26, 0.0);
