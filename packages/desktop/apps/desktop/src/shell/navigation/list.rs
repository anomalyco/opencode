//! New navigation Sessions mode sidebar view
//! (`packages/app/src/shell/navigation/{sidebar,list,row}.tsx`, `opencode#67793`).

use opencode_feature_settings::new_navigation::RowAction;
use opencode_feature_settings::row_layout::{FormItem, ItemForm, RowItem, RowLayout};
use opencode_i18n::{plural, t};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{self, Item, Menu};
use rune::{Color, El, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;

use super::customize;
use super::groups::{self, nav_key};
use super::view_model::{
    DraftRow, Filters, HiddenMark, Row, Section, SectionHeading, SectionKind, SessionRow, Status, StatusBucket,
    collect_input, more_step, project,
};
use crate::session_menu::{Spot, Target};
use crate::tabs::pins::{self, PinRef};
use crate::view::{INSTANT, UI, UI_MED, UI_SMALL};
use crate::{App, Route};

const SECTION_HEAD: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0);
const SUB_META: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0);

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

/// Visible row UIDs in exact rendered top-to-bottom order (for `App::nav_order`).
pub fn visible_uids(s: &App) -> Vec<String> {
    let input = collect_input(s);
    project(&input, &s.settings.new_navigation).order
}

/// Full Sessions-mode sidebar body: action buttons, Customize bar, scrollable sections, and
/// optional Running-at-bottom shelf.
pub fn view(s: &App, p: &Pal) -> El {
    let input = collect_input(s);
    let list_view = project(&input, &s.settings.new_navigation);
    let settings = &s.settings.new_navigation;
    let layout = settings.shown_layout();
    let multi_server = input.servers.len() > 1;

    let home_active = *s.route == Route::Home && !s.settings_open();
    let auto_active = *s.route == Route::Automations && !s.settings_open();
    let (_, home_glyph) = crate::view::sidebar::pinned_area::home_label(s);
    let actions = col()
        .key("nav-sessions-actions")
        .w_full()
        .gap(3.0)
        .child(
            action_btn(p, "nav-new", &ic::EDIT, t!("command.session.new"), false)
                .on_press_tx(|s: &mut App, tx: &mut Tx| s.new_session(tx)),
        )
        // Under New navigation Sessions mode, Home hosts inline search (`homeSearch`, `opencode#67795`).
        .child(
            action_btn(p, "nav-home", home_glyph, t!("navigation.allSessions"), home_active)
                .on_press_tx(|s: &mut App, tx: &mut Tx| {
                    s.toggle_home(tx);
                }),
        )
        .child(
            action_btn(p, "nav-automations", &crate::automations::CLOCK, t!("automations.title"), auto_active)
                .on_press_tx(|s: &mut App, tx: &mut Tx| crate::automations::toggle(s, tx)),
        )
        .child(
            action_btn(p, "nav-settings", &ic::SETTINGS_GEAR, t!("sidebar.settings"), s.settings_open())
                .on_press_tx(|s: &mut App, tx: &mut Tx| s.toggle_settings(tx)),
        );

    let bar = row()
        .key("nav-sessions-bar")
        .w_full()
        .h(28.0)
        .mt(10.0)
        .mb(4.0)
        .px(8.0)
        .center_y()
        .justify_between()
        .child(text(t!("navigation.setting.mode.sessions")).font(SECTION_HEAD).color(p.faint))
        .child(customize::button(s, p, input.projects, input.servers));

    let mut shelf_section: Option<&Section> = None;
    let mut body = col().key("nav-sessions-body").w_full().gap(10.0).pb(8.0);

    if list_view.empty {
        body = body.child(
            col()
                .key("nav-empty")
                .w_full()
                .py(28.0)
                .px(12.0)
                .gap(4.0)
                .center()
                .child(text(t!("navigation.empty.title")).font(UI_MED).color(p.muted))
                .child(text(t!("navigation.empty.description")).font(UI_SMALL).color(p.faint)),
        );
    } else if list_view.filtered_out {
        body = body.child(
            col()
                .key("nav-filtered-empty")
                .w_full()
                .py(28.0)
                .px(12.0)
                .gap(8.0)
                .center()
                .child(text(t!("navigation.empty.noMatch")).font(UI_MED).color(p.muted))
                .child(
                    row()
                        .key("nav-clear-filters")
                        .role("button")
                        .label_static(t!("navigation.filter.clear"))
                        .h(26.0)
                        .px(10.0)
                        .radius(6.0)
                        .center()
                        .fill(p.layer1)
                        .hover(p.hover)
                        .press(p.pressed)
                        .focus_inset(p)
                        .on_press_tx(|s: &mut App, tx: &mut Tx| {
                            tx.instant();
                            super::state_mut(s).filters = Filters::default();
                        })
                        .child(text(t!("navigation.filter.clear")).font(UI_SMALL).color(p.text)),
                ),
        );
    } else {
        for sec in &list_view.sections {
            if sec.kind == SectionKind::Working && settings.running_at_bottom {
                shelf_section = Some(sec);
                continue;
            }
            body = body.child(render_section(s, p, sec, layout.as_ref(), multi_server, &settings.row_actions));
        }
    }

    let scroller = opencode_ui::scroller::scroller("nav-sessions-scroll").hidden(
        col().w_full().grow(1.0).shrink().min_h(0.0),
        body,
    );

    let shelf = shelf_section.map(|sec| {
        let label = plural!("navigation.running", sec.total);
        col()
            .key("nav-running-shelf")
            .w_full()
            .pt(6.0)
            .border_sides([0.5, 0.0, 0.0, 0.0], p.border_muted)
            .gap(4.0)
            .child(
                row()
                    .w_full()
                    .h(22.0)
                    .px(8.0)
                    .gap(6.0)
                    .center_y()
                    .child(text(label).font(SECTION_HEAD).color(p.muted)),
            )
            .child(render_section_rows(s, p, sec, layout.as_ref(), multi_server, &settings.row_actions))
    });

    col()
        .key("nav-sessions-root")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(actions)
        .child(bar)
        .child(scroller)
        .children(shelf)
}

fn action_btn(p: &Pal, key: &'static str, glyph: &'static rune::Icon, label: &'static str, pressed: bool) -> El {
    let ink = if pressed { p.text } else { p.faint };
    row()
        .key(key)
        .role("button")
        .label(label)
        .h(28.0)
        .w_full()
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .hover_group_focus()
        .fill(if pressed { p.pressed } else { Color::TRANSPARENT })
        .hover(if pressed { Color::TRANSPARENT } else { p.hover })
        .press(if pressed { Color::TRANSPARENT } else { p.pressed })
        .hover_motion(INSTANT, INSTANT)
        .child(icon(glyph, 16.0).color(ink).group_color(p.text))
        .child(text(label).font(UI).color(ink).group_color(p.text).truncate())
}

fn section_title(heading: &SectionHeading) -> String {
    match heading {
        SectionHeading::Pinned => t!("navigation.section.pinned").to_owned(),
        SectionHeading::Status(StatusBucket::Attention) => t!("navigation.section.attention").to_owned(),
        SectionHeading::Status(StatusBucket::Running) => t!("navigation.section.running").to_owned(),
        SectionHeading::Status(StatusBucket::Recent) => t!("navigation.section.recent").to_owned(),
        SectionHeading::Project { name, .. } if name.is_empty() => t!("navigation.section.noProject").to_owned(),
        SectionHeading::Project { name, .. } | SectionHeading::Server { name } => name.clone(),
        SectionHeading::Group(g) => g.name.clone(),
        SectionHeading::Running => t!("navigation.section.running").to_owned(),
        SectionHeading::Archived => t!("navigation.section.archived").to_owned(),
    }
}

fn render_section(s: &App, p: &Pal, sec: &Section, layout: Option<&RowLayout>, multi_server: bool, actions: &[RowAction]) -> El {
    let mut out = col().key(format!("nav-sec-{}", sec.id)).w_full().gap(2.0);
    if let Some(heading) = &sec.heading {
        let title = section_title(heading);
        let sec_id = sec.id.clone();
        // Match `packages/app/src/shell/navigation/list.tsx` (`SectionView` `leading`): group color
        // dot, project avatar, or server icon.
        let dot = match heading {
            SectionHeading::Group(g) => Some(el().size(8.0, 8.0).radius(4.0).fill(groups::swatch_color(p, g.color))),
            SectionHeading::Project { project_id: Some(pid), name } => {
                let proj = s.project(pid);
                Some(el().key("avatar").size(16.0, 16.0).center().child(crate::icons::badge(s, p, proj, name)))
            }
            SectionHeading::Server { .. } => Some(icon(&ic::SERVER, 12.0).color(p.icon_muted)),
            _ => None,
        };
        let hidden_dot = sec.hidden_mark.map(|m| {
            let col = match m { HiddenMark::Attention => p.v1_icon_warning, HiddenMark::Unread => p.bg_accent };
            el().size(6.0, 6.0).radius(3.0).fill(col)
        });
        let mut hdr = row()
            .key(format!("nav-sec-hdr-{}", sec.id))
            .role("button")
            .label(title.clone())
            .expanded(!sec.collapsed)
            .w_full()
            .h(24.0)
            .px(8.0)
            .gap(6.0)
            .center_y()
            .radius(4.0)
            .hover(p.hover)
            .focus_inset(p)
            .on_press_tx(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                let c = &mut super::state_mut(s).collapsed;
                if !c.remove(&sec_id) {
                    c.insert(sec_id.clone());
                }
            })
            .child(
                icon(&ic::CHEVRON_DOWN, 12.0)
                    .color(p.icon_muted)
                    .rotate(if sec.collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
                    .mirror_in_rtl(),
            )
            .children(dot)
            .child(text(title).font(SECTION_HEAD).color(p.faint).truncate())
            .child(spacer())
            .children(hidden_dot);
        if let SectionHeading::Group(g) = heading {
            let gid = g.id.clone();
            hdr = hdr.on_secondary_press(move |s: &mut App, press, tx| {
                groups::open_group_options(s, &gid, press.into(), tx);
            });
        }
        out = out.child(hdr);
    }
    out = out.child(render_section_rows(s, p, sec, layout, multi_server, actions));
    if sec.more > 0 {
        let sec_id = sec.id.clone();
        let kind = sec.kind;
        out = out.child(
            row()
                .key(format!("nav-more-{}", sec.id))
                .role("button")
                .label_static(t!("navigation.section.showMore"))
                .w_full()
                .h(26.0)
                .px(8.0)
                .center_y()
                .radius(6.0)
                .hover(p.hover)
                .focus_inset(p)
                .on_press_tx(move |s: &mut App, tx: &mut Tx| {
                    tx.instant();
                    let step = more_step(kind, &s.settings.new_navigation);
                    *super::state_mut(s).expanded.entry(sec_id.clone()).or_insert(0) += step;
                })
                .child(text(t!("navigation.section.showMore")).font(UI_SMALL).color(p.faint)),
        );
    }
    out
}

fn render_section_rows(s: &App, p: &Pal, sec: &Section, layout: Option<&RowLayout>, multi_server: bool, actions: &[RowAction]) -> El {
    let under_project = matches!(sec.heading, Some(SectionHeading::Project { .. }));
    let mut list = col().w_full().gap(2.0);
    for r in &sec.rows {
        list = list.child(match r {
            Row::Draft(d) => render_draft_row(p, d),
            Row::Session(sr) => render_session_row(s, p, sr, layout, multi_server, under_project, actions),
        });
    }
    list
}

fn render_draft_row(p: &Pal, d: &DraftRow) -> El {
    let uid = d.uid.clone();
    let title = crate::tabs::draft_title(Some(&d.draft.preview));
    row()
        .key(format!("nav-draft-{}", d.draft.id))
        .role("button")
        .label(title.clone())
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
                .font(UI_MED)
                .color(p.text)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate()
                .dir(rune::Direction::Auto),
        )
}

fn status_mark(p: &Pal, st: Status) -> Option<El> {
    match st {
        // `ActivityRing`'s 14 (`navigation/row.tsx`).
        Status::Working => Some(session_view::style::activity_ring_sized(p, 14.0)),
        Status::Approval | Status::Question => Some(el().size(7.0, 7.0).radius(3.5).fill(p.v1_icon_warning)),
        Status::Failed => Some(el().size(7.0, 7.0).radius(3.5).fill(p.danger)),
        Status::Unread => Some(el().size(7.0, 7.0).radius(3.5).fill(p.bg_accent)),
        Status::Idle => None,
    }
}

fn session_project<'a>(s: &'a App, sr: &SessionRow) -> Option<&'a opencode_kit::model::Project> {
    if let Some(si) = s.session(&sr.session.id) {
        return s.project_for_session(si);
    }
    if let Some(si) = s.inbox_archived().iter().find(|a| a.id == sr.session.id) {
        return s.project_for_session(si);
    }
    sr.session.project_id.as_deref().filter(|id| *id != "global").and_then(|id| s.project(id))
}

struct LayoutCtx<'a> {
    layout: &'a RowLayout,
    multi_server: bool,
    under_project: bool,
}

fn render_layout_item(
    s: &App,
    p: &Pal,
    sr: &SessionRow,
    ctx: &LayoutCtx<'_>,
    item: RowItem,
    title: &str,
) -> Option<El> {
    let info = &sr.session;
    match item {
        // Match `packages/app/src/shell/navigation/row.tsx` (`RowLines` `projectIcon`): 16 pt
        // project avatar via `crates/project-icon`, omitted on subagents and under Project headers.
        RowItem::ProjectIcon => (!ctx.under_project && sr.depth == 0).then(|| {
            let project = session_project(s, sr);
            el().key("avatar").size(16.0, 16.0).center().child(crate::icons::badge(s, p, project, &info.project_name))
        }),
        RowItem::Title => Some(
            text(title.to_owned())
                .font(UI_MED)
                .color(if sr.archived { p.faint } else { p.text })
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        ),
        RowItem::Time => {
            if let Some(m) = status_mark(p, sr.status) {
                Some(m)
            } else {
                let age = crate::switcher::relative_time(s.now_minute_ms(), info.activity);
                (!age.is_empty()).then(|| text(age).font(SUB_META).color(p.faint))
            }
        }
        RowItem::ProjectName => (!ctx.under_project && !info.project_name.is_empty())
            .then(|| text(info.project_name.clone()).font(SUB_META).color(p.faint).truncate()),
        RowItem::Branch => info.branch.as_ref().map(|br| {
            let mut r = row().gap(3.0).center_y().child(icon(&ic::BRANCH, 12.0).color(p.icon_muted));
            if ctx.layout.form(FormItem::Branch) == ItemForm::Name {
                r = r.child(text(br.clone()).font(SUB_META).color(p.faint).truncate());
            }
            r
        }),
        RowItem::Worktree => info.worktree.as_ref().map(|wt| {
            row()
                .gap(3.0)
                .center_y()
                .child(icon(&ic::OUTLINE_WORKTREE, 12.0).color(p.icon_muted))
                .child(text(wt.clone()).font(SUB_META).color(p.faint).truncate())
        }),
        RowItem::Server => ctx.multi_server.then(|| {
            let mut r = row().gap(3.0).center_y().child(icon(&ic::SERVER, 12.0).color(p.icon_muted));
            if ctx.layout.form(FormItem::Server) == ItemForm::Name {
                r = r.child(text(info.server.as_str().to_owned()).font(SUB_META).color(p.faint).truncate());
            }
            r
        }),
        RowItem::Subagents => (info.running_children > 0).then(|| {
            text(plural!("navigation.running", info.running_children)).font(SUB_META).color(p.faint)
        }),
    }
}

fn render_session_row(
    s: &App,
    p: &Pal,
    sr: &SessionRow,
    layout: Option<&RowLayout>,
    multi_server: bool,
    under_project: bool,
    actions: &[RowAction],
) -> El {
    let info = &sr.session;
    let title = crate::tabs::tab_title(&info.title);
    let indent = (sr.depth.min(3) as f32) * 14.0;
    let (srv_open, id_open) = (info.server.clone(), info.id.clone());
    let (srv_menu, id_menu, archived, pinned) = (info.server.clone(), info.id.clone(), sr.archived, sr.pinned);
    let uid_menu = sr.uid.clone();
    let act_menu = info.activity;
    let mark = status_mark(p, sr.status);
    let inline = inline_actions(p, sr, actions);
    let detailed = layout.is_some();

    let body = if let Some(layout) = layout {
        let ctx = LayoutCtx { layout, multi_server, under_project };
        let mut stack = col().grow(1.0).shrink().min_w(0.0).gap(1.0);
        for lane in [&layout.line1, &layout.line2] {
            let cells: Vec<El> = lane
                .iter()
                .filter_map(|&item| render_layout_item(s, p, sr, &ctx, item, &title))
                .collect();
            if !cells.is_empty() {
                stack = stack.child(row().w_full().gap(6.0).center_y().children(cells));
            }
        }
        if sr.hidden_until_reply {
            stack = stack.child(text(t!("navigation.archived.hidden")).font(SUB_META).color(p.faint).truncate());
        }
        stack
    } else if under_project || sr.depth > 0 {
        row()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(8.0)
            .center_y()
            .children(mark)
            .child(text(title.clone()).font(UI_MED).color(if sr.archived { p.faint } else { p.text }).grow(1.0).shrink().min_w(0.0).truncate())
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
        let trailing = matches!(sr.status, Status::Approval | Status::Question | Status::Failed)
            .then(|| status_mark(p, sr.status))
            .flatten();
        row()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(8.0)
            .center_y()
            .child(leading)
            .child(text(title.clone()).font(UI_MED).color(if sr.archived { p.faint } else { p.text }).grow(1.0).shrink().min_w(0.0).truncate())
            .children(trailing)
    };

    let h = if detailed { 44.0 } else { 28.0 };
    let target_mark = Target::on(&info.server, &info.id, Spot::Row);
    let marked = s.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref() == Some(&target_mark);
    row()
        .key(format!("nav-row-{}", sr.uid))
        .role("button")
        .label(title)
        .w_full()
        .min_h(h)
        .pl(8.0 + indent)
        .pr(6.0)
        .py(if detailed { 6.0 } else { 0.0 })
        .gap(4.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .hover_group_pointer()
        .fill(if sr.selected || marked { p.pressed } else { Color::TRANSPARENT })
        .hover(if sr.selected { p.pressed } else { p.hover })
        .press(p.pressed)
        .on_press_tx(move |s: &mut App, tx: &mut Tx| {
            use crate::session_menu::SessionMenuHost as _;
            s.open_session(&srv_open, &id_open, tx);
        })
        .on_secondary_press(move |s: &mut App, press, tx| {
            open_session_menu(s, &srv_menu, &id_menu, &uid_menu, act_menu, pinned, archived, press, tx);
        })
        .child(body)
        .children(inline)
}

fn inline_actions(p: &Pal, sr: &SessionRow, actions: &[RowAction]) -> Option<El> {
    if actions.is_empty() {
        return None;
    }
    let mut bar = row().gap(2.0).center_y().group_opacity(0.0, 1.0);
    for &act in actions {
        if act == RowAction::HideUntilReply && (sr.archived || sr.session.archived) {
            continue;
        }
        let (srv, id, uid, activity, pinned, archived) = (
            sr.session.server.clone(),
            sr.session.id.clone(),
            sr.uid.clone(),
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
            .key(format!("nav-act-{}-{}", act.name(), sr.uid))
            .role("button")
            .label_static(label)
            .help(label)
            .size(22.0, 22.0)
            .radius(4.0)
            .center()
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
    Some(bar)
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
