//! The rows the Customize and Recent sidebars share: a session under a group
//! (`ProjectSessionRow`, `project-session-row.tsx`), a group's header (`GroupHeaderView`,
//! `sidebar-customized.tsx:543-644`), a section's title and the small ghost buttons.

use super::*;
use crate::popup::{self, Item, Menu, MenuButton as _};
use crate::session_menu::{Spot, Target};
use opencode_i18n::t;
use session_view::style::{DOT, Dot, status_dot};

/// A collapsible section's title (`text-[12px] font-medium`) and a group's (`text-[13px]`, 440).
const SECTION: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const GROUP: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
/// The Sessions, Pinned and Recent headers (`text-[13px] leading-4 font-medium`).
pub(super) const HEADER: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);
/// A row's faint trailing label and a collapsed group's count (`text-[11px]`).
const LABEL: TextStyle = TextStyle::new(11.0, 400.0).lh(16.0);
/// A ghost-muted Button's label.
const BUTTON: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);

/// What a session row shows (`ProjectSessionRow`'s props).
pub(super) struct SessionRow<'a> {
    pub server: &'a opencode_kit::servers::ServerKey,
    pub session: &'a SessionInfo,
    pub active: bool,
    pub open_tab: bool,
    /// The faint trailing label: the session's server where several mix.
    pub label: Option<String>,
    /// Extra 14 pt steps in, for subagents.
    pub depth: usize,
    /// The project avatar at its start, where no project header names it.
    pub project: Option<&'a model::Project>,
    /// Multi-select key override (`ProjectSessionRow`'s `selectionKey`).
    pub selection_key: Option<String>,
}

/// `ProjectSessionRow`: 28 tall, 32 in (14 more per step), its title in the text colour while
/// current and faint otherwise, a ring while it works or a status dot while unread or failed;
/// its menu on a right-click. A press opens it.
pub(super) fn session_row(s: &App, p: &Pal, key: String, r: SessionRow) -> El {
    let SessionRow { server, session, active, open_tab, label, depth, project, selection_key } = r;
    let id = session.id.as_str();
    let sel_key = selection_key.unwrap_or_else(|| format!("project:{}\0{id}", server.as_str()));
    let multi_selected = super::selection::is_selected(s, &sel_key);
    let status = s.session_row_status(session);
    let muted = crate::session_menu::preferences::muted(server, id);
    let has_draft = super::pins::session_has_draft(s, server, id, active);
    let show_avatar = !open_tab && project.is_some();
    let icons_ver = show_avatar.then(|| {
        let _ = &*s.appearance_state.icons;
        (rune::Tracked::id(&s.appearance_state.icons), rune::Tracked::version(&s.appearance_state.icons))
    });
    let project_key = show_avatar
        .then_some(project)
        .flatten()
        .map(|pr| (pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str()));
    let heard = s.session_browser_heard(server, id);
    let row_ver = {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            session_view::scroller::device_scale().to_bits(),
            session_view::style::hover_none(),
            icons_ver,
            (server.as_str(), id, &*session.title, sel_key.as_str(), label.as_deref(), project_key),
            (active, multi_selected, open_tab, depth, status, muted, has_draft, heard),
        )
            .hash(&mut h);
        h.finish()
    };
    rune::memo(key.as_str(), row_ver, || {
        let highlighted = active || multi_selected;
        let mark = match status {
            Some(crate::TabStatus::Busy) => Some(activity_ring(p).key("ring")),
            _ if muted => Some(super::pins::muted_mark(p)),
            Some(crate::TabStatus::Attention) => Some(status_dot(p, Dot::Attention, DOT)),
            Some(crate::TabStatus::Unread) if !active => Some(status_dot(p, Dot::Unread, DOT)),
            Some(crate::TabStatus::Failed) if !active => Some(status_dot(p, Dot::Failed, DOT)),
            _ => None,
        };
        let start = 32.0 + 14.0 * depth as f32;
        let title = crate::tabs::tab_title(&session.title);
        let open = id.to_owned();
        let sel_press = sel_key.clone();
        let sel_ctx = sel_key;
        let mut row = row()
            .key(key.clone())
            .role("button")
            .label(title.clone())
            .w_full()
            .h(28.0)
            .pl(start)
            .pr(if mark.is_some() { 4.0 } else { 8.0 })
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .focus_inset(p)
            .hover(if highlighted { Color::TRANSPARENT } else { p.hover })
            .on_press(move |s: &mut App, tx: &mut Tx| {
                if super::selection::handle_press(s, &sel_press, tx) {
                    return;
                }
                s.open(&open, tx);
            });
        // Rename from its menu opens the Rename dialog (`project-session-row.tsx:185-197`).
        let target = Target::on(server, id, Spot::Row);
        row = row.child(text(title).key("title").font(UI_MED).color(if highlighted { p.text } else { p.faint }).grow(1.0).shrink().min_w(0.0).truncate().dir(rune::Direction::Auto));
        row = row.children(heard.map(|tab| super::pins::speaker_mark(p, tab)));
        if let Some(label) = label {
            row = row.child(text(label).key("server").font(LABEL).color(p.faint).shrink().truncate());
        }
        if has_draft {
            row = row.child(el().key("draft-badge").size(16.0, 16.0).center().child(super::pins::draft_mark(p)));
        }
        if let Some(m) = mark {
            row = row.child(el().key("status").size(20.0, 20.0).center().child(m));
        }
        if muted || has_draft {
            let tab_status = status.map(|st| match st {
                crate::TabStatus::Busy => rune_kit::shell::TabItemStatus::Busy,
                crate::TabStatus::Attention => rune_kit::shell::TabItemStatus::Attention,
                crate::TabStatus::Unread => rune_kit::shell::TabItemStatus::Unread,
                crate::TabStatus::Failed => rune_kit::shell::TabItemStatus::Failed,
            });
            row = row.description(super::pins::row_description(tab_status, muted, has_draft));
        }
        if open_tab {
            row = row.child(el().key("open-tab").label(t!("sidebar.organize.openTab")).pin(Some(8.0), None, None, None).size(16.0, 16.0).center().child(el().size(4.0, 4.0).radius(2.0).fill(p.icon_faint)));
        } else if let Some(proj) = project {
            row = row.child(el().key("avatar").pin(Some(8.0), None, None, None).size(16.0, 16.0).center().child(crate::icons::badge(s, p, Some(proj), &proj.name)));
        }
        if highlighted {
            row = row.fill(p.pressed);
        }
        row.on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| {
            if super::selection::handle_context_menu(s, &sel_ctx, press, tx) {
                return;
            }
            crate::session_menu::open_dialog(s, target.clone(), press, tx);
        })
    })
}

/// A group's lead: a project's avatar, a server's glyph, or Other's dots.
#[derive(Clone, Copy)]
pub(super) enum Lead<'a> {
    Project(&'a model::Project),
    Server,
    Other,
}

/// `GroupHeaderView`: a leaf group's 28 pt row, or a Server → Project section's 24 pt title.
/// The label toggles the group; at its end a collapsed group counts its open tabs, and a
/// project's pencil (shown on hover, over the count) starts a session there.
#[allow(clippy::too_many_arguments)]
pub(super) fn group_header(s: &App, p: &Pal, key: &str, label: String, lead: Lead, section: bool, first: bool, collapsed: bool, open: usize, hidden_draft: bool, new_session: Option<(String, opencode_kit::servers::ServerKey)>, project_menu: Option<(String, opencode_kit::servers::ServerKey)>) -> El {
    let menu_anchor = format!("{key}-menu");
    let menu_open = project_menu.is_some() && s.popup.open_at(&menu_anchor);
    let icons_ver = matches!(lead, Lead::Project(_)).then(|| {
        let _ = &*s.appearance_state.icons;
        (rune::Tracked::id(&s.appearance_state.icons), rune::Tracked::version(&s.appearance_state.icons))
    });
    let lead_key = match &lead {
        Lead::Project(pr) => (
            0u8,
            Some((pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str())),
        ),
        Lead::Server => (1u8, None),
        Lead::Other => (2u8, None),
    };
    let hdr_key = format!("head-{key}");
    let hdr_ver = {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            session_view::scroller::device_scale().to_bits(),
            icons_ver,
            lead_key,
            (key, label.as_str(), section, first, collapsed, open, hidden_draft, menu_open),
            new_session.as_ref().map(|(dir, srv)| (dir.as_str(), srv.as_str())),
            project_menu.as_ref().map(|(pid, srv)| (pid.as_str(), srv.as_str())),
        )
            .hash(&mut h);
        h.finish()
    };
    rune::memo(hdr_key.as_str(), hdr_ver, || {
        let toggle_key = key.to_owned();
        let glyph = match lead {
            Lead::Project(proj) => crate::icons::badge(s, p, Some(proj), &proj.name),
            Lead::Server => icon(&ic::SERVER, 14.0).color(p.icon_muted),
            Lead::Other => icon(&ic::OUTLINE_DOTS, 14.0).color(p.icon_muted),
        };
        let (font, ink, hover_ink) = if section { (SECTION, p.faint, p.muted) } else { (GROUP, p.muted, p.text) };
        let button = row()
            .key("toggle")
            .role("button")
            .label(label.clone())
            .expanded(!collapsed)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h_full()
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .focus_inset(p)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                let c = &mut s.project_state.customize.collapsed;
                let next = !c.get(&toggle_key).copied().unwrap_or(false);
                c.insert(toggle_key.clone(), next);
            })
            .child(el().size(16.0, 16.0).center().child(glyph))
            .child(text(label).font(font).color(ink).group_color(hover_ink).grow(1.0).shrink().truncate().dir(rune::Direction::Auto));
        let button = if hidden_draft {
            button.description_static(t!("rune.sidebar.unsentDraft")).child(super::pins::draft_mark(p))
        } else { button };
        let opts_btn = project_menu.map(|(pid, server)| {
            let anchor = menu_anchor.clone();
            let b = super::super::home::projects::icon_button(p, &anchor, t!("common.moreOptions"), &ic::OUTLINE_DOTS, menu_open)
                .menu_button(anchor.clone(), move |s: &mut App, tx: &mut Tx| {
                    let menu = Menu::new(t!("common.moreOptions"))
                        .align(rune::Align::End)
                        .gap(4.0)
                        .item(Item::new("edit", t!("dialog.project.edit.title")))
                        .separator()
                        .item(Item::new("close", t!("common.close")));
                    let (srv, id) = (server.clone(), pid.clone());
                    popup::open_drawn(s, menu, anchor.clone(), tx, move |s: &mut App, picked, tx| match picked {
                        Some("edit") => s.open_project_settings(&srv, &id, tx),
                        Some("close") => s.close_project(&srv, &id, tx),
                        _ => {}
                    });
                });
            if menu_open { b } else { b.group_opacity(0.0, 1.0) }
        });
        let mut end = el().key("end").size(20.0, 20.0).center();
        if collapsed && open > 0 {
            let count = text(open.to_string()).key("count").font(LABEL).color(p.faint);
            end = end.child(if new_session.is_some() { if menu_open { count.opacity(0.0) } else { count.group_opacity(1.0, 0.0) } } else { count });
        }
        if let Some((dir, server)) = new_session {
            let b = super::super::home::projects::icon_button(p, &format!("{key}-new"), t!("command.session.new"), &ic::EDIT, false)
                .absolute(0.0, 0.0)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    if server != *crate::servers::runtime::active(s) {
                        crate::servers::runtime::switch(s, &server);
                    }
                    s.new_session_in(&dir, tx)
                });
            end = end.child(if menu_open { b } else { b.group_opacity(0.0, 1.0) });
        }
        let r = row()
            .key(hdr_key.clone())
            .w_full()
            .pr(4.0)
            .center_y()
            .radius(6.0)
            .hover_group()
            .child(button)
            .children(opts_btn)
            .child(end);
        if section {
            r.h(24.0).mt(if first { 0.0 } else { 8.0 })
        } else if menu_open {
            r.h(28.0).fill(p.hover).hover(p.hover)
        } else {
            r.h(28.0).hover(p.hover)
        }
    })
}

/// A section's title (`SectionHeader`, `recent-sessions.tsx:651-660`): 24 tall, `px-2`.
pub(crate) fn section_title(p: &Pal, key: &str, label: &str) -> El {
    row().key(key.to_owned()).role("heading").label(label.to_owned()).w_full().h(24.0).px(8.0).center_y().child(text(label.to_owned()).font(HEADER).color(p.muted).shrink().truncate())
}

/// A ghost-muted Button: `small` 24 tall, 23 in from the list's start (`ms-[23px] self-start`),
/// or `normal` 28 tall across the list (`w-full justify-start px-2`).
pub(super) fn ghost_button(p: &Pal, key: &str, label: &str, small: bool) -> El {
    let b = row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .px(8.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .child(text(label.to_owned()).font(BUTTON).color(p.muted));
    if small { b.ml(23.0).self_start().h(24.0) } else { b.w_full().h(28.0) }
}

/// Explicit top-proximity state for a virtualized sidebar scroll viewport.
///
/// While [`TopAnchor::PinnedTop`] (`scrollY <= 0.5`), the viewport opts out of scroll anchoring
/// (`El::no_scroll_anchor`) so inserting rows above the top row keeps `scrollY == 0` instead of
/// compensating downward. Once scrolled away (`TopAnchor::Free`), Rune's native scroll anchoring
/// stays active so mutations above the viewport hold the visible row in place.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TopAnchor {
    #[default]
    PinnedTop,
    Free,
}

impl TopAnchor {
    pub(crate) fn step(&mut self, near_top: bool) -> bool {
        let next = if near_top { Self::PinnedTop } else { Self::Free };
        if *self == next {
            return false;
        }
        *self = next;
        true
    }

    pub(crate) const fn is_pinned_top(self) -> bool {
        matches!(self, Self::PinnedTop)
    }
}

#[derive(Default)]
pub(crate) struct SidebarTopAnchors {
    pub nav_sessions: TopAnchor,
    pub inbox: TopAnchor,
    pub recent: TopAnchor,
}

pub(crate) static SIDEBAR_TOP_ANCHORS: opencode_kernel::Slot<SidebarTopAnchors> =
    opencode_kernel::Slot::new();

/// A new draft and its first send replace rows above the viewport. Pin before layout
/// so Rune doesn't restore the old visible row or follow it when the list reorders.
pub(crate) fn start_at_top(s: &mut App, tx: &mut Tx) {
    use crate::tabs::actions::NavSurface;
    use crate::shell::navigation;
    // A keyboard reveal can still be waiting for its virtual row to mount.
    let (key, anchor) = match s.nav_surface() {
        NavSurface::NewNavSessions => {
            *navigation::state(s).deferred_focus.borrow_mut() = navigation::DeferredFocus::Idle;
            (navigation::list::SCROLL_KEY, &mut s.kernel.slots.get_mut(&SIDEBAR_TOP_ANCHORS).nav_sessions)
        }
        NavSurface::Inbox => {
            if s.sidebar_inbox.focus_next.is_some() {
                s.sidebar_inbox.focus_next = None;
            }
            ("inbox-scroll", &mut s.kernel.slots.get_mut(&SIDEBAR_TOP_ANCHORS).inbox)
        }
        NavSurface::Recent | NavSurface::ConsolidatedList => {
            ("recent-scroll", &mut s.kernel.slots.get_mut(&SIDEBAR_TOP_ANCHORS).recent)
        }
        _ => return,
    };
    anchor.step(true);
    tx.scroll_to_instant(key, 0.0, 0.0);
}

/// Binds `viewport` to its [`TopAnchor`] slot before `Scroller::hidden` / `Scroller::build`:
/// disables scroll anchoring while `PinnedTop` (`scrollY <= 0.5`) and re-enables it once `Free`,
/// touching `get_mut` only on `PinnedTop <-> Free` threshold crossings.
pub(crate) fn bind_top_anchor(
    s: &App,
    viewport: El,
    lens_get: fn(&SidebarTopAnchors) -> TopAnchor,
    lens_mut: fn(&mut SidebarTopAnchors) -> &mut TopAnchor,
) -> El {
    let state = lens_get(s.kernel.slots.get(&SIDEBAR_TOP_ANCHORS));
    let viewport = viewport.on_near_top_if(0.5, move |s: &mut App, near_top| {
        if lens_get(s.kernel.slots.untracked(&SIDEBAR_TOP_ANCHORS)).is_pinned_top() == near_top {
            return false;
        }
        lens_mut(s.kernel.slots.get_mut(&SIDEBAR_TOP_ANCHORS)).step(near_top)
    });
    if state.is_pinned_top() { viewport.no_scroll_anchor() } else { viewport }
}

/// Standard scroll viewport for `recent-scroll`, bound to `SidebarTopAnchors::recent`.
pub(crate) fn recent_viewport(s: &App) -> El {
    bind_top_anchor(s, col().grow(1.0).shrink().min_h(0.0), |a| a.recent, |a| &mut a.recent)
}

/// Single-line and two-line heights plus vertical gap for virtualized Recent / Consolidated rows.
pub(super) const RECENT_ROW_H: f32 = 28.0;
pub(super) const RECENT_TWO_LINE_H: f32 = 45.0;
pub(super) const RECENT_ROW_GAP: f32 = 3.0;

/// One row of a virtualized Recent or Consolidated List section.
pub(super) enum RecentLine<H> {
    Header { key: String, data: H },
    Session { vkey: String, id: String, pos: usize, size: usize, shortcut: Option<usize> },
    More,
}

impl<H> RecentLine<H> {
    pub(super) fn session(group: Option<&str>, id: String, pos: usize, size: usize, shortcut: Option<usize>) -> Self {
        let vkey = match group {
            Some(g) => format!("rg-row-{g}\0{id}"),
            None => format!("rg-row-{id}"),
        };
        Self::Session { vkey, id, pos, size, shortcut }
    }

    pub(super) fn key(&self) -> String {
        match self {
            RecentLine::Header { key, .. } => format!("rg-head-{key}"),
            RecentLine::Session { vkey, .. } => vkey.clone(),
            RecentLine::More => "rg-more".to_owned(),
        }
    }
}

pub(super) fn recent_space_above<H>(lines: &[RecentLine<H>], i: usize) -> f32 {
    let Some(prev) = i.checked_sub(1).map(|j| &lines[j]) else { return 0.0 };
    match (prev, &lines[i]) {
        (_, RecentLine::Header { .. } | RecentLine::More) => 10.0,
        (RecentLine::Header { .. }, RecentLine::Session { .. }) => 8.0,
        (RecentLine::Session { .. }, RecentLine::Session { .. }) => RECENT_ROW_GAP,
        (RecentLine::More, _) => 0.0,
    }
}

pub(super) fn recent_lines_version<H>(lines: &[RecentLine<H>]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    lines.len().hash(&mut h);
    for line in lines {
        match line {
            RecentLine::Header { key, .. } => {
                0u8.hash(&mut h);
                key.hash(&mut h);
            }
            RecentLine::Session { vkey, .. } => {
                1u8.hash(&mut h);
                vkey.hash(&mut h);
            }
            RecentLine::More => 2u8.hash(&mut h),
        }
    }
    h.finish()
}

/// Inputs for [`recent_tab_row`]: one virtualized session row in Recent or Consolidated List.
pub(super) struct RecentTabRow<'a> {
    pub vkey: &'a str,
    pub info: &'a SessionInfo,
    pub pos: usize,
    pub size: usize,
    pub shortcut: Option<usize>,
    pub active: bool,
    pub marked: bool,
    pub muted: bool,
    pub has_draft: bool,
    pub raw_mark: Option<rune_kit::shell::TabItemStatus>,
    pub mark: Option<rune_kit::shell::TabItemStatus>,
    pub subtitle: Option<String>,
    pub editor: Option<El>,
    pub hide_avatar: bool,
    pub show_hints: bool,
    pub selection_key: String,
}

/// One virtualized Recent / Consolidated List session row, matching vertical `TabStrip`
/// (`tab_strip/tab.rs`: 28 pt single-line, 45 pt with metadata subtitle, `px(8)`, 16 pt avatar,
/// fading title, and 20 pt trailing status/muted slot).
pub(super) fn recent_tab_row(
    s: &App,
    p: &Pal,
    row_data: RecentTabRow<'_>,
    on_menu: impl Fn(&mut App, rune::PointerPress, &mut Tx) + 'static,
) -> El {
    use rune_kit::shell::TabItemStatus;
    let id = &row_data.info.id;
    let multi_selected = super::selection::is_selected(s, &row_data.selection_key);
    let highlighted = row_data.active || multi_selected;
    let title = crate::tabs::tab_title(&row_data.info.title);
    let editing = row_data.editor.is_some();
    let two_line = row_data.subtitle.is_some();
    let h = if two_line { RECENT_TWO_LINE_H } else { RECENT_ROW_H };
    let avatar = if row_data.hide_avatar && !(row_data.show_hints && row_data.shortcut.is_some()) {
        el().size(16.0, 16.0)
    } else {
        crate::icons::tab_badge(s, p, s.project_for_session(row_data.info), &row_data.info.title, row_data.shortcut, row_data.show_hints)
    };
    let lead = row().key("avatar").size(16.0, 16.0).center().a11y_hidden().child(avatar);
    let font = TextStyle { weight: UI_MED.weight, tracking: 0.0, ..UI };
    let ink = if highlighted || editing { p.text } else { p.faint };
    let show_draft = row_data.has_draft && !editing;
    let draft_el = show_draft.then(|| el().key("draft-badge").size(16.0, 16.0).center().mr(if row_data.mark.is_some() { 18.0 } else { 0.0 }).child(super::pins::draft_mark(p)));
    let title_el = match row_data.editor {
        Some(field) => row().key("title").grow(1.0).shrink().min_w(0.0).mr(4.0).child(field),
        None if !show_draft && row_data.mark.is_some() => row()
            .key("title")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .mr(24.0)
            .dir(rune::Direction::Auto)
            .clip_fade_x_linear(0.0, 16.0)
            .child(text(title.clone()).key("label").font(font).color(ink).grow(1.0).shrink().truncate_fade_width(0.0).a11y_hidden()),
        None => row()
            .key("title")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .child(text(title.clone()).key("label").font(font).color(ink).grow(1.0).shrink().dir(rune::Direction::Auto).truncate_fade_width(16.0 / font.size).a11y_hidden()),
    };
    let mut r = row()
        .key(format!("t-{id}"))
        .label(title)
        .focusable(!editing)
        .focus_selected(row_data.active)
        .position_in_set(row_data.pos, row_data.size)
        .w_full()
        .h(h)
        .px(8.0)
        .gap(if two_line { 6.0 } else { 8.0 })
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
        .fill(if highlighted || editing { p.pressed } else if row_data.marked { p.hover } else { Color::TRANSPARENT });
    if !highlighted && !editing && !row_data.marked {
        r = r.hover(p.hover);
    }
    if let Some(sub) = row_data.subtitle {
        let sub_el = text(sub).key("subtitle").font(UI).color(p.muted).truncate_fade_width(16.0 / UI.size).a11y_hidden();
        let line1 = row().key("line1").w_full().gap(6.0).center_y().child(lead).child(title_el).children(draft_el);
        let line2 = row().key("line2").w_full().pl(22.0).pr(if row_data.mark.is_some() { 24.0 } else { 0.0 }).child(sub_el);
        r = r.child(col().key("lines").grow(1.0).shrink().min_w(0.0).child(line1).child(line2));
    } else {
        r = r.child(lead).child(title_el).children(draft_el);
    }
    if !editing && let Some(st) = row_data.mark {
        let glyph = super::sections::status_mark(p, st);
        r = r.child(row().key("status").pin(None, Some((h - 20.0) * 0.5), Some(4.0), None).size(20.0, 20.0).center().a11y_hidden().child(glyph));
    }
    if !editing {
        let (open_id, hover_id, scroll_vkey) = (id.clone(), id.clone(), row_data.vkey.to_owned());
        let sel_press = row_data.selection_key.clone();
        let sel_ctx = row_data.selection_key;
        r = r
            .on_press(move |s: &mut App, tx: &mut Tx| {
                if super::selection::handle_press(s, &sel_press, tx) {
                    return;
                }
                s.open(&open_id, tx);
                // Opening an unread/attention session under `GroupBy::Status` moves it to `status:read`;
                // skip the reveal so we neither target a stale key nor yank scroll out of the clicked group.
                let moved = scroll_vkey
                    .strip_prefix("rg-row-status:")
                    .and_then(|rest| rest.split_once('\0'))
                    .is_some_and(|(pre_status, _)| {
                        let here = crate::servers::runtime::active(s);
                        super::recent::recent_status(s, here, &open_id).id() != pre_status
                    });
                if !moved {
                    tx.scroll_into_view_in("recent-scroll", scroll_vkey.clone());
                }
            })
            .on_hover_change(move |s: &mut App, inside, tx: &mut Tx| {
                tx.live_only();
                s.hover_prefetch(&hover_id, inside, tx);
            })
            .non_closable_tab::<App>()
            .on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| {
                if super::selection::handle_context_menu(s, &sel_ctx, press, tx) {
                    return;
                }
                on_menu(s, press, tx);
            });
    }
    r = if row_data.muted {
        super::pins::marked_slot(r, super::pins::muted_mark(p), row_data.raw_mark)
            .description(super::pins::row_description(row_data.raw_mark, true, show_draft))
    } else if show_draft {
        r.description(super::pins::row_description(row_data.mark, false, true))
    } else {
        let words = crate::view::tab_strip::tab_words();
        match row_data.mark {
            Some(TabItemStatus::Busy) => r.description_static(words.busy),
            Some(TabItemStatus::Attention) => r.description_static(words.attention),
            Some(TabItemStatus::Unread) => r.description_static(words.unread),
            Some(TabItemStatus::Failed) => r.description_static(words.failed),
            Some(TabItemStatus::Saved) => r.description_static(words.saved),
            None => r.description_static(""),
        }
    };
    // After the handlers, which would make it a button.
    r.role("tab")
}

/// Side tab entering (⇧⌘T reopen) or closing: smoothly collapses height in lockstep with siblings
/// gliding up (0 bounce, quick fade + subtle 0.96 scale), or instant under Reduce Motion.
pub(crate) fn tab_transition(reduced_motion: bool) -> rune::Transition {
    if reduced_motion {
        rune::Transition::none()
    } else {
        rune::Transition::scale(0.96)
            .springs(rune::SpringPair::new(Spring::new(0.22, 0.0), Spring::new(0.20, 0.0)))
            .hold_layout()
    }
}

/// Section or tab-group block mounting or dissolving: holds flex layout height while collapsing so
/// sibling rows never glide on top of an exiting header/row.
pub(crate) fn block_transition(reduced_motion: bool) -> rune::Transition {
    if reduced_motion {
        rune::Transition::none()
    } else {
        rune::Transition::opacity()
            .springs(rune::SpringPair::new(Spring::new(0.22, 0.0), Spring::new(0.18, 0.0)))
            .hold_layout()
    }
}
