//! Session and draft row views, inline row actions, and session context menu for New navigation
//! (`packages/app/src/shell/navigation/{row,row-actions}.tsx`, `opencode#67793`).

use opencode_feature_settings::new_navigation::RowAction;
use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::tab::TabExt;
use opencode_ui::virtual_key::{format_u64, with_prefixed_key, with_stack_key_parts};
use rune::{Color, El, GrowthSpec, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::row_actions::{ArchiveAction, ROW_END_PAD, STATUS_OVERHANG, actions_clear, inline_actions, open_session_menu, visible_action_count};
use super::view_model::{DraftRow, More, MoreOf, NavServer, Row, Section, SectionHeading, SessionRow, Status, SubagentAction, SubagentView, listed_in_full_id};
use crate::App;
use crate::session_menu::{Spot, Target};
use crate::view::sidebar::row_motion::{self, GLIDE};
use crate::view::sidebar::section_head::{self, FADE, fade};
use crate::view::UI_MED;

pub(crate) mod design;
mod items;
mod nesting;
mod pinned;

pub(crate) use design::{Design, LINE_GAP, Shown, TWO_LINE_H, slot_age_el, slot_age_width};
pub(crate) use pinned::{PinActions, PinDetails, PinTitle};
use items::{SUB_META, session_project, status_mark};
use nesting::{Nesting, guides, nesting_of, row_start, stem};

/// Side tabs' rows sit 3 pt apart (`SLOT_H`, `sections/model.rs`); Recent's match.
pub(super) const ROW_GAP: f32 = 3.0;

#[allow(clippy::too_many_arguments)]
pub(super) fn render_row(
    s: &App,
    p: &Pal,
    r: &Row,
    selected: bool,
    next_depth: Option<usize>,
    pos: usize,
    size: usize,
    shown: Shown,
    servers: &[NavServer],
    under_project: bool,
    under_server: bool,
    actions: &[RowAction],
    shortcuts: &[&str],
) -> El {
    let el = match r {
        Row::Draft(d) => render_draft_row(s, p, d, selected, pos, size, shortcut_in(shortcuts, &d.uid)),
        Row::Session(sr) => {
            let row_el = render_session_row(s, p, sr, selected, next_depth, pos, size, shown, servers, under_project, under_server, actions, shortcut_in(shortcuts, sr.uid()));
            if sr.more.is_empty() {
                row_el
            } else {
                let nesting = nesting_of(Design::of(shown, under_project, under_server), under_project);
                let mut stack = col().w_full().gap(ROW_GAP).child(row_el);
                // push_node appends these as it returns from each subtree, deepest first.
                for (i, more) in sr.more.iter().enumerate() {
                    let next = sr.more.get(i + 1).map(|m| m.depth).or(next_depth).unwrap_or(0);
                    stack = stack.child(render_more(p, nesting, more, next));
                }
                stack
            }
        }
    };
    // Every move, between sections, to or from the pins, or a jump within a section, mounts the
    // row under a new key: it fades out where it was and in where it lands, as Manual's rows do
    // (`row_motion`), while its slots fold.
    el.transition(row_motion::fade(*s.appearance_state.reduced_motion))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_section_rows(
    s: &App,
    p: &Pal,
    sec: &Section,
    selected: Option<&str>,
    shown: Shown,
    servers: &[NavServer],
    actions: &[RowAction],
    shortcuts: &[&str],
) -> El {
    let under_project = matches!(sec.heading, Some(SectionHeading::Project { .. }));
    let under_server = matches!(sec.heading, Some(SectionHeading::Server { .. }));
    let size = sec.rows.len();
    let mut list = col().w_full().gap(ROW_GAP).growth(GrowthSpec { spring: GLIDE, ..GrowthSpec::default() });
    for (idx, r) in sec.rows.iter().enumerate() {
        let next_depth = sec.rows.get(idx + 1).and_then(|n| match n {
            Row::Session(sr) => Some(sr.depth),
            Row::Draft(_) => None,
        });
        let row_el = render_row(s, p, r, selected == Some(r.selection_key()), next_depth, idx + 1, size, shown, servers, under_project, under_server, actions, shortcuts);
        list = list.child(slot(s, el().key(r.vkey(&sec.id)).w_full().child(row_el)));
    }
    list
}

/// A row's place in a growth stack (the list's virtual rows, the Running shelf). The row inside
/// keeps its full height, so a row fading in arrives whole rather than cropped to a place that is
/// still opening. The place folds open and shut on `GLIDE` with no hold, so the place a row
/// leaves closes as the one it lands in opens, and the rows between glide. A folding section's
/// rows wipe shut or open as Manual's do (`row_motion::fold`).
pub(super) fn slot(s: &App, wrap: El) -> El {
    wrap.fold_glide(GLIDE).transition(row_motion::fold(*s.appearance_state.reduced_motion))
}

fn shortcut_in(order: &[&str], uid: &str) -> Option<usize> {
    order.iter().position(|u| *u == uid).map(|i| i + 1)
}

fn render_draft_row(s: &App, p: &Pal, d: &DraftRow, selected: bool, pos: usize, size: usize, shortcut: Option<usize>) -> El {
    // Keep the fixed-height wrapper on both selected and inactive rows so `nav-draft-{id}` keeps one path.
    let wrap = col().key(format!("nav-draft-wrap-{}", d.draft.id)).w_full().h(28.0);
    if selected
        && !s.settings_open()
        && let Some(slot) = s.kernel.slots.try_untracked(&crate::view::COMPOSER_EDITOR_REGION)
    {
        let uid = d.uid.as_str().to_owned();
        let id = d.draft.id.as_ref().to_owned();
        return wrap.retained(&slot.sidebar_draft_region, move |s: &App, cx: &mut rune::Cx<App>| {
            let p = &crate::view::WindowPalette::sync_retained(s, cx);
            let title = crate::tabs::draft_title(super::drafts::draft_text_untracked(s, &id));
            crate::view::note_draft_title_rendered(s, &id);
            render_draft_row_inner(p, &uid, &id, title, true, pos, size, shortcut)
        });
    }
    let title = crate::tabs::draft_title(Some(&d.draft.preview));
    wrap.child(render_draft_row_inner(p, d.uid.as_str(), d.draft.id.as_ref(), title, selected, pos, size, shortcut))
}

fn render_draft_row_inner(p: &Pal, uid: &str, id: &str, title: String, selected: bool, pos: usize, size: usize, shortcut: Option<usize>) -> El {
    let ver = {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            session_view::scroller::device_scale().to_bits(),
            (uid, id, title.as_str(), selected, pos, size, shortcut),
        )
            .hash(&mut h);
        h.finish()
    };
    with_prefixed_key("nav-draft-", id, |draft_key| {
        rune::memo(draft_key, ver, || {
            let close_uid = uid.to_owned();
            let uid = uid.to_owned();
            row()
                .key(draft_key)
                .role("button")
                .label(title.clone())
                .focus_selected(selected)
                .position_in_set(pos, size)
                .w_full()
                .h(28.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .clip_x()
                .fill(if selected { p.pressed } else { Color::TRANSPARENT })
                .hover(if selected { p.pressed } else { p.hover })
                .focus_inset(p)
                .on_press(move |s: &mut App, tx: &mut Tx| s.select_tab(&uid, tx))
                .closable_tab(move |s: &mut App, tx: &mut Tx| {
                    let before = (*s.route).clone();
                    super::archive::select_next_if_current(s, &close_uid, tx);
                    s.close_tab(&close_uid, tx);
                    if *s.route != before {
                        tx.instant();
                    } else if s.animate_sidebar_tabs() {
                        tx.animated();
                    }
                })
                .child(match shortcut {
                    Some(n) => el().size(16.0, 16.0).center().child(crate::icons::shortcut_badge(p, n)),
                    None => icon(&ic::EDIT, 14.0).color(p.icon_muted),
                })
                .child(
                    // Draft rows match session rows: muted idle and text selected.
                    { let font = section_head::row_font(p, selected); let t = text(title).font(font).color(section_head::row_ink(p, selected)); let t = if !selected { t.group_color(p.text) } else { t }; fade(t.grow(1.0).shrink().min_w(0.0), font) }
                        .dir(rune::Direction::Auto),
                )
        })
    })
}

const TOGGLE_SIZE: f32 = 20.0;

fn subagent_toggle(p: &Pal, sr: &SessionRow, view: SubagentView) -> El {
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
        .pin(None, None, Some(ROW_END_PAD), None)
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

fn render_more(p: &Pal, nesting: Nesting, more: &More, next_depth: usize) -> El {
    let mut depth_buf = [0u8; 20];
    let depth = format_u64(more.depth as u64, &mut depth_buf);
    let wrap = match &more.of {
        MoreOf::Subagents { parent_uid, .. } => ["nav-sub-more-wrap-", parent_uid.as_str(), "-", depth],
        MoreOf::Project { section } => ["nav-sec-more-wrap-", section.as_str(), "", ""],
    };
    let ver = {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            session_view::scroller::device_scale().to_bits(),
            (nesting as u8, &more.of, more.count, more.depth, more.expanded, next_depth),
        )
            .hash(&mut h);
        h.finish()
    };
    with_stack_key_parts(&wrap, |wrap_key| {
        rune::memo(wrap_key, ver, || {
            let start = row_start(nesting, more.depth);
            let label = if more.expanded { t!("ui.common.showLess").to_owned() } else { t!("navigation.subagents.viewAll", count = more.count) };
            let btn_key = more.element_key();
            let (of, toggle_key) = (more.of.clone(), btn_key.clone());
            let view = if more.expanded { SubagentView::All } else { SubagentView::Preview };
            el().key(wrap_key).w_full()
                .child(
                    row().key(btn_key).role("button").label(label.clone()).expanded(more.expanded)
                        .w_full().h(28.0).pl(start).pr(8.0).center_y().radius(6.0).hover(p.hover).focus_inset(p)
                        .on_press(move |s: &mut App, tx: &mut Tx| match &of {
                            MoreOf::Subagents { parent_key, .. } => {
                                tx.instant();
                                super::subagents::set(s, parent_key, view.step(SubagentAction::ToggleLimit));
                            }
                            MoreOf::Project { section } => toggle_project_rows(s, section, &toggle_key, tx),
                        })
                        .child(fade(text(label).font(UI_MED).color(p.faint), UI_MED)),
                )
                .children(guides(p, nesting, more.depth, next_depth, 6.0))
        })
    })
}

/// Lists all of a project's sessions, or its first few again (`limit::cut_project`), on the
/// list's growth springs, as folding the project does. Focus and the view go on from the press:
/// to the first session that came in, or with the row up to the last session kept. Either can be
/// far above the press, the first with sessions that must list after it, where a long list
/// builds no rows: so it is held as the arrow keys' target is (`DeferredFocus`), with their ring
/// for a key press only.
fn toggle_project_rows(s: &mut App, section: &str, toggle_key: &str, tx: &mut Tx) {
    let listed = |s: &App| super::cached_view(s).1.sections.iter().find(|sec| sec.id == section).cloned();
    let before = listed(s);
    let (c, id) = (&mut super::state_mut(s).collapsed, listed_in_full_id(section));
    let all = !c.remove(&id);
    if all {
        c.insert(id);
    }
    let (Some(before), Some(after)) = (before, listed(s)) else { return };
    let next = if all { after.rows.iter().find(|r| !before.rows.iter().any(|b| b.uid() == r.uid())) } else { after.rows.last() };
    let Some(next) = next else { return };
    tx.scroll_into_view_in(super::list::SCROLL_KEY, next.vkey(&after.id));
    let focus = if all { next.element_key() } else { toggle_key.to_owned() };
    tx.focus_when_shown(focus.clone(), tx.by_keys());
    *super::state(s).deferred_focus.borrow_mut() = super::DeferredFocus::Row(focus, tx.by_keys());
    tx.wake_after(std::time::Duration::ZERO);
}

#[allow(clippy::too_many_arguments)]
fn render_session_row(
    s: &App,
    p: &Pal,
    sr: &SessionRow,
    selected: bool,
    next_depth: Option<usize>,
    pos: usize,
    size: usize,
    shown: Shown,
    servers: &[NavServer],
    under_project: bool,
    under_server: bool,
    actions: &[RowAction],
    shortcut: Option<usize>,
) -> El {
    let info = &sr.session;
    let design = Design::of(shown, under_project, under_server);
    let nesting = nesting_of(design, under_project);
    // Subagents nest under their parent's tile instead of repeating it.
    let tile = design.tile() && !under_project && sr.depth == 0;
    let stacked = design.two_line() || sr.hidden_until_reply;
    let target_mark = Target::on(&info.server, &info.id, Spot::Row);
    let menus = s.kernel.slots.get(&crate::session_menu::MENUS);
    let marked = menus.on.as_ref() == Some(&target_mark);
    // Reuse `Spot::Tab` (mutually exclusive with top tabs and Manual sidebar) so the inline field
    // fills the row, saves on blur like Manual rows, and never collides with Home's `Spot::Row`.
    let editing = menus
        .renaming()
        .filter(|r| r.spot == Spot::Tab && r.id.as_str() == info.id.as_str() && r.server == info.server)
        .and_then(|t| crate::session_menu_view::field(s, p, &t, UI_MED));
    let muted = crate::session_menu::preferences::muted(&info.server, &info.id);
    let has_draft = crate::view::sidebar::pins::session_has_draft(s, &info.server, &info.id, selected);
    let multi_selected = with_prefixed_key("nav:", &sr.session.key, |sel_key| {
        crate::view::sidebar::selection::is_selected(s, sel_key)
    });
    let hover_none = session_view::style::hover_none();
    let age = design.shows_time().then(|| AgeBucket::of(s.now_minute_ms(), info.activity));
    let project_ref = tile.then(|| session_project(s, sr)).flatten();
    let project_key = project_ref
        .as_deref()
        .map(|pr| (pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str()));
    let server_label = design.shows_server().then(|| items::server_name(s, servers, &info.server));
    // Read `PIN_DRAG` outside the row's `rune::memo` so the sidebar region subscribes to it; the
    // row's drag offset and lifted flag join `row_ver` so only rows whose place changes rebuild.
    let draggable = sr.pinned && sr.depth == 0 && !sr.archived && editing.is_none();
    let (drag_offset, drag_lifted) = if draggable {
        let drag = s.kernel.slots.get(&super::pin_drag::PIN_DRAG);
        (drag.offset(sr.uid()), drag.lifted(sr.uid()))
    } else {
        (0.0, false)
    };
    let heard = s.session_browser_heard(&info.server, &info.id);
    let row_ver = {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            session_view::scroller::device_scale().to_bits(),
            hover_none,
            (rune::Tracked::id(&s.appearance_state.icons), rune::Tracked::version(&s.appearance_state.icons)),
            (&*info.key, &*info.uid, info.server.as_str(), info.id.as_str(), info.parent_id.as_deref(), &*info.title),
            (&*info.directory, info.project_id.as_deref(), &*info.project_name, project_key),
            (info.running_children, info.status, info.activity, info.archived, info.hidden),
            (sr.status, sr.depth, sr.subagents, sr.pinned, selected, sr.archived, sr.hidden_until_reply, ArchiveAction::for_row(sr)),
            (drag_offset.to_bits(), drag_lifted),
            (pos, size, under_project, under_server, marked, muted, has_draft, multi_selected, heard, shortcut),
            (design, actions, server_label.as_deref(), age),
        )
            .hash(&mut h);
        h.finish()
    };

    let h = design.height();
    let row_el = with_prefixed_key("nav-row-", sr.uid(), |row_key| {
        let build_row = |editing: Option<El>| {
            let is_editing = editing.is_some();
            let title = crate::tabs::tab_title(&info.title);
            // Reserve the trailing slot beside the status column; the title stays at its
            // usual depth when the last running subagent disappears.
            let end_pad = ROW_END_PAD + if sr.subagents.is_some() { TOGGLE_SIZE + 4.0 } else { 0.0 };
            let (srv_open, id_open) = (info.server.clone(), info.id.clone());
            let (srv_hover, id_hover) = (info.server.clone(), info.id.clone());
            let (srv_mid, id_mid) = (info.server.clone(), info.id.clone());
            let hideable = !sr.archived && !sr.session.archived;
            let (srv_menu, id_menu, archived, pinned, archive_action) = (
                info.server.clone(),
                info.id.clone(),
                sr.archived,
                sr.pinned,
                ArchiveAction::for_row(sr),
            );
            let uid_menu = sr.uid().to_owned();
            let act_menu = info.activity;
            let act_count = visible_action_count(&super::row_actions::ActionRow::of(sr), actions);
            // The actions take the status column's place, ending on it, and cover the time column
            // beside it; the title only gives way to whatever reaches past those.
            let mark = match sr.status {
                Status::Idle if muted => Some(crate::view::sidebar::pins::muted_mark(p)),
                st => status_mark(p, st),
            };
            // A draft takes the status column when there's no mark, as side tabs' rows do.
            let draft_beside = has_draft && mark.is_some();
            // Time alone on row: with nothing in the status column the age takes it, right-aligned
            // to its end and as wide as it reads, so the title stops before whichever is there.
            let age_label = age.map(AgeBucket::format);
            let slot_age = design.slot_age(age_label.as_deref(), mark.is_some() || has_draft);
            let slot_w = slot_age.map_or(16.0, |a| slot_age_width(a).max(16.0));
            // An empty status column takes no room, so an idle title fades out at the row's end
            // instead of a blank column's width before it, as pinned rows do (`row/pinned.rs`).
            let status_empty = slot_age.is_none() && mark.is_none() && !has_draft;
            let trail = if status_empty { 0.0 } else { slot_w + 6.0 + if draft_beside { 22.0 } else { 0.0 } };
            let always_show_actions = act_count > 0 && (marked || hover_none);
            let hover_actions = act_count > 0 && !always_show_actions;
            // On touch (`hover_none`), inline actions stay visible; keep the status mark beside them
            // instead of hiding it, since inactive titles share `p.muted`.
            let keep_status = hover_none && act_count > 0 && (mark.is_some() || slot_age.is_some());
            let actions_span = if keep_status { actions_clear(act_count) - STATUS_OVERHANG } else { 0.0 };
            let end_clear = if keep_status {
                0.0
            } else {
                (actions_clear(act_count) - STATUS_OVERHANG - trail).max(0.0)
            };
            let inline = if is_editing { None } else { inline_actions(p, sr, actions, always_show_actions, 16.0) };
            let highlighted = selected || multi_selected;
            // Active rows use text ink; inactive rows stay calm muted ink.
            let title_color = if sr.archived { p.faint } else { section_head::row_ink(p, highlighted) };
            let meta = if highlighted { p.muted } else { p.faint };
            let title_font = section_head::row_font(p, highlighted);
            let lane = |hovered: bool| {
                let label = text(title.clone()).font(title_font).color(title_color);
                let label = if !highlighted && !sr.archived { label.group_color(p.text) } else { label };
                let label = label.grow(1.0).shrink().min_w(0.0).dir(rune::Direction::Auto);
                // Under the actions the title keeps its full-width layout and fades out at the lane's
                // end before them, as side tabs' rows do (`sections/row.rs`).
                let title_el = if hovered {
                    row().key("title").grow(1.0).shrink().min_w(0.0).h_full().center_y()
                        .clip_fade_x_linear(0.0, FADE).child(label.truncate_fade_width(0.0).mr(-end_clear))
                } else {
                    fade(label, title_font)
                };
                row().h(16.0).center_y().child(title_el)
            };
            // The title's lane: the actions overlay its end, so the title fades out left of them while
            // the time and status columns stay put. On hover `rest` fades out under a copy inset by
            // `end_clear`, a zero-rebuild swap that never shifts the row.
            let space = match editing {
                Some(field) => row().key("space").grow(1.0).shrink().min_w(0.0).h(16.0).center_y().child(field),
                None => {
                    let space = el().key("space").grow(1.0).shrink().min_w(0.0).h(16.0);
                    if hover_actions && end_clear > 0.0 {
                        space
                            .child(lane(false).key("rest").w_full().group_opacity(1.0, 0.0))
                            // Not `w_full`: a full width would override the pin's end inset.
                            .child(lane(true).key("hovered").pin(Some(0.0), Some(0.0), Some(end_clear), Some(0.0)).a11y_hidden().group_opacity(0.0, 1.0))
                    } else if always_show_actions && end_clear > 0.0 {
                        space.child(lane(true).w_full().pr(end_clear))
                    } else {
                        space.child(lane(false).w_full())
                    }
                }
            };
            // Status sits in one column at the row's end, on the first line: the activity ring while
            // working, a dot when unread (blue), waiting on you (yellow) or failed (red), or the muted
            // bell. On hover the actions replace it and the time beside it.
            let line1 = row()
                .key("line1")
                .w_full()
                .gap(6.0)
                .center_y()
                .child(space)
                .children((!status_empty && !is_editing).then(|| {
                    // Never shrinks: a long title squeezing it moved the title's end under the actions.
                    let trail = row()
                        .key("trail")
                        .gap(6.0)
                        .center_y()
                        .children((draft_beside && !keep_status).then(|| el().key("nav-row-draft").size(16.0, 16.0).center().child(crate::view::sidebar::pins::draft_mark(p))))
                        .child(match slot_age {
                            Some(a) => slot_age_el(a, 16.0, meta).key("nav-row-status"),
                            None => el().key("nav-row-status").size(16.0, 16.0).center().children(match mark {
                                Some(mark) => Some(mark),
                                None if has_draft => Some(crate::view::sidebar::pins::draft_mark(p)),
                                None => None,
                            }),
                        });
                    match () {
                        _ if keep_status => trail.mr(actions_span),
                        _ if always_show_actions => trail.opacity(0.0),
                        _ if hover_actions => trail.group_opacity(1.0, 0.0),
                        _ => trail,
                    }
                }))
                .children(inline);
            let line2 = design.second_line(p, &info.project_name, server_label.as_deref(), age_label.as_deref(), meta);
            let hidden = sr.hidden_until_reply.then(|| fade(text(t!("navigation.archived.hidden")).font(SUB_META).color(p.faint), SUB_META));
            let stack = col().grow(1.0).shrink().min_w(0.0).gap(design.line_gap()).child(line1).children(line2).children(hidden);
            let leading = (tile || shortcut.is_some()).then(|| {
                let face = match shortcut {
                    Some(n) => crate::icons::shortcut_badge(p, n),
                    None => crate::icons::badge(s, p, project_ref.as_deref(), &info.project_name),
                };
                el().key("avatar").size(16.0, 16.0).center().child(face)
            });

            let sel_press = format!("nav:{}", sr.session.key);
            let sel_ctx = sel_press.clone();
            let uid_press = sr.uid().to_owned();
            let row_el = row()
                .key(row_key.to_owned())
                .role("button")
                .label(title)
                .focus_selected(selected)
                .position_in_set(pos, size)
                .w_full()
                .min_h(h)
                .pl(row_start(nesting, sr.depth))
                .pr(end_pad)
                .pt(if stacked { 6.0 } else { 0.0 })
                .pb(if stacked { design.pad_bottom() } else { 0.0 })
                .gap(design.gap());
            // Two-line rows hang their tile, time and status from the first line.
            let row_el = if stacked { row_el.items_start() } else { row_el.center_y() };
            let mut row_el = row_el
                .radius(6.0)
                .focus_inset(p)
                .hover_group_focus()
                .fill(if highlighted || marked { p.pressed } else { Color::TRANSPARENT })
                .hover(if highlighted { p.pressed } else if is_editing { Color::TRANSPARENT } else { p.hover })
                .children(leading)
                .child(stack)
                .children(heard.map(|tab| crate::view::sidebar::pins::speaker_mark(p, tab)))
                .children(sr.subagents.map(|view| subagent_toggle(p, sr, view)));
            if !is_editing {
                let (srv_rename, id_rename) = (info.server.clone(), info.id.clone());
                row_el = row_el
                    .press(p.pressed)
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        if draggable && super::pin_drag::take_press(s, &uid_press) {
                            return;
                        }
                        if crate::view::sidebar::selection::handle_press(s, &sel_press, tx) {
                            return;
                        }
                        // Opening a hidden session shows it again, as opening it from search does.
                        if archive_action == ArchiveAction::ShowAgain {
                            super::hide::unhide(s, &srv_open, &id_open);
                        }
                        use crate::session_menu::SessionMenuHost as _;
                        s.open_session(&srv_open, &id_open, tx);
                    })
                    .on_double_press(move |s: &mut App, tx: &mut Tx| {
                        tx.instant();
                        s.begin_rename(&Target::on(&srv_rename, &id_rename, Spot::Tab));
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
                    });
                row_el = if hideable {
                    row_el.closable_tab(move |s: &mut App, tx: &mut Tx| {
                        super::row_actions::quick_hide(s, &srv_mid, &id_mid, act_menu, tx);
                    })
                } else {
                    row_el.non_closable_tab::<App>()
                };
            }
            let row_el = if draggable { pinned_drag(row_el, sr.uid(), drag_offset, drag_lifted) } else { row_el };
            let show_draft = has_draft && !is_editing;
            if muted || show_draft {
                let tab_status = match sr.status {
                    Status::Working => Some(rune_kit::shell::TabItemStatus::Busy),
                    Status::Approval | Status::Question => Some(rune_kit::shell::TabItemStatus::Attention),
                    Status::Failed => Some(rune_kit::shell::TabItemStatus::Failed),
                    Status::Unread => Some(rune_kit::shell::TabItemStatus::Unread),
                    Status::Idle => None,
                };
                row_el.description(crate::view::sidebar::pins::row_description(tab_status, muted, show_draft))
            } else {
                row_el
            }
        };
        if editing.is_some() {
            build_row(editing)
        } else {
            rune::memo(row_key, row_ver, || build_row(None))
        }
    });

    let has_child_next = next_depth.is_some_and(|d| d > sr.depth);
    // Start the parent stem 2 pt below the project tile the children nest under and pin it to the
    // row's bottom edge so it connects down to the first child without crossing text. Rows without
    // a tile draw no stem; the guide starts cleanly at the first child row.
    let stem_top = match nesting {
        _ if !has_child_next => None,
        // The 16 pt tile, centred on a single-line row or on a stacked row's first line.
        Nesting::Compact => Some(if stacked { 6.0 } else { (h - 16.0) * 0.5 } + 16.0 + 2.0),
        // The 14 pt tile at the start of the second line.
        Nesting::Named => Some(6.0 + 16.0 + design.line_gap() + 1.0 + 14.0 + 2.0),
        Nesting::Iconless => None,
    };

    if sr.depth == 0 && stem_top.is_none() {
        return row_el;
    }
    let next = sr.more.first().map(|m| m.depth).or(next_depth).unwrap_or(0);
    el().w_full()
        .child(row_el)
        .children(guides(p, nesting, sr.depth, next, if stacked { 8.0 } else { 6.0 }))
        .children(stem_top.map(|top| stem(p, nesting, sr.depth, top)))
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
        row_el.offset_motion(GLIDE)
    }
}

/// Quantized age bucket for a row's relative timestamp ("now", "5m", "2h", "3d", "2w", "4mo",
/// "1y"). Depends solely on the floor-minute delta `(now - then).div_euclid(60_000)`; formatted with
/// the active locale inside `rune::memo` so memo hits allocate nothing and stay invariant across
/// minute ticks that format to the same label.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum AgeBucket {
    Now,
    Minutes(i64),
    Hours(i64),
    Days(i64),
    Weeks(i64),
    Months(i64),
    Years(i64),
}

impl AgeBucket {
    #[inline]
    pub(crate) fn of(now: i64, then: i64) -> Self {
        let m = (now - then).div_euclid(60_000);
        let (h, d) = (m.div_euclid(60), m.div_euclid(1_440));
        if m < 1 {
            Self::Now
        } else if m < 60 {
            Self::Minutes(m)
        } else if h < 24 {
            Self::Hours(h)
        } else if d < 7 {
            Self::Days(d)
        } else if d < 35 {
            Self::Weeks(d / 7)
        } else if d / 30 < 12 {
            Self::Months(d / 30)
        } else {
            Self::Years((d / 365).max(1))
        }
    }

    /// Formats the bucket with no "ago": "now", then "5m", "2h", "3d", "2w", "4mo", "1y".
    pub(crate) fn format(self) -> String {
        match self {
            Self::Now => t!("rune.navigation.age.now").into(),
            Self::Minutes(count) => t!("rune.navigation.age.minutes", count = count),
            Self::Hours(count) => t!("rune.navigation.age.hours", count = count),
            Self::Days(count) => t!("rune.navigation.age.days", count = count),
            Self::Weeks(count) => t!("rune.navigation.age.weeks", count = count),
            Self::Months(count) => t!("rune.navigation.age.months", count = count),
            Self::Years(count) => t!("rune.navigation.age.years", count = count),
        }
    }
}
