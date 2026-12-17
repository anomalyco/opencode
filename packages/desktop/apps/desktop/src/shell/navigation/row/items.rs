//! The items a detailed session row lays out on its lines: title, age, project, branch, worktree,
//! server and running subagents, and the status mark beside them.

use opencode_feature_settings::row_layout::{FormItem, ItemForm, RowItem, RowLayout};
use opencode_i18n::{plural, t};
use opencode_ui::palette::Pal;
use rune::{El, TextStyle, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::super::view_model::{NavServer, NavSession, SessionRow, Status};
use crate::App;
use crate::view::{UI, UI_MED};

pub(super) const SUB_META: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0);
/// The busy spinner's size in its 16 pt status cell, which the row actions line up with.
pub(in crate::shell::navigation) const BUSY_GLYPH: f32 = 14.0;

/// The sidebar's status dots (`status_dot`), so switching layouts keeps them.
pub(super) fn status_mark(p: &Pal, st: Status) -> Option<El> {
    use session_view::style::{DOT, Dot, status_dot};
    match st {
        // `ActivityRing`'s 14 (`navigation/row.tsx`).
        Status::Working => Some(session_view::style::activity_ring_sized(p, BUSY_GLYPH)),
        Status::Approval | Status::Question => Some(status_dot(p, Dot::Attention, DOT)),
        Status::Failed => Some(status_dot(p, Dot::Failed, DOT)),
        Status::Unread => Some(status_dot(p, Dot::Unread, DOT)),
        Status::Idle => None,
    }
}

pub(super) fn session_project<'a>(s: &'a App, sr: &SessionRow) -> Option<std::borrow::Cow<'a, opencode_kit::model::Project>> {
    if sr.session.server != *crate::servers::runtime::active(s) {
        return s
            .checkout
            .parked_project_for_dir(&sr.session.server, sr.session.project_id.as_deref(), &sr.session.directory)
            .map(std::borrow::Cow::Owned);
    }
    if let Some(pid) = sr.session.project_id.as_deref().filter(|id| *id != "global")
        && let Some(proj) = s.project(pid)
    {
        return Some(std::borrow::Cow::Borrowed(proj));
    }
    if let Some(si) = s.session_untracked(&sr.session.id) {
        return s.project_for_session(si).map(std::borrow::Cow::Borrowed);
    }
    if let Some(si) = s.inbox_archived().iter().find(|a| a.id == sr.session.id) {
        return s.project_for_session(si).map(std::borrow::Cow::Borrowed);
    }
    None
}

pub(super) fn is_slot_status(st: Status) -> bool {
    matches!(st, Status::Working | Status::Approval | Status::Question | Status::Failed)
}

#[derive(Clone, Copy)]
pub(super) struct LayoutCtx<'a> {
    pub(super) s: &'a App,
    pub(super) p: &'a Pal,
    pub(super) sr: &'a SessionRow,
    pub(super) title: &'a str,
    pub(super) layout: &'a RowLayout,
    pub(super) servers: &'a [NavServer],
    pub(super) under_project: bool,
    pub(super) under_server: bool,
    pub(super) named_project: bool,
    pub(super) age: Option<&'a str>,
    pub(super) highlighted: bool,
    pub(super) lower: bool,
    pub(super) fade: f32,
    pub(super) hint: Option<usize>,
    pub(super) hover_actions: bool,
}

/// Resolves a session's server display label from the collected `NavServer` list, falling back to
/// `servers::registry::label_of` (which yields display name or stripped address;
/// `packages/app/src/shell/navigation/row.tsx:463`).
pub(super) fn server_name(s: &App, servers: &[NavServer], key: &opencode_kit::servers::ServerKey) -> String {
    servers
        .iter()
        .find(|srv| srv.key == *key && !srv.name.is_empty())
        .map(|srv| srv.name.clone())
        .unwrap_or_else(|| crate::servers::registry::label_of(s, key))
}

fn branch_label(info: &NavSession) -> Option<&str> {
    info.branch.as_deref().or_else(|| info.detached.then(|| t!("navigation.detached")))
}

pub(super) fn item_shows(sr: &SessionRow, ctx: &LayoutCtx<'_>, item: RowItem) -> bool {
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
pub(super) fn branch_run(ctx: &LayoutCtx<'_>, line: &[RowItem]) -> Option<(usize, usize)> {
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

fn meta_chip(ctx: &LayoutCtx<'_>, glyph: &'static rune::Icon, label: String, show_name: bool, help: Option<String>, max_w: Option<f32>, auto_dir: bool) -> El {
    let p = ctx.p;
    let enabled = ctx.s.settings.new_navigation.enabled;
    let mut r = row().gap(if enabled { 4.0 } else { 3.0 }).center_y()
        .child(icon(glyph, if enabled { 16.0 } else { 12.0 }).color(p.icon_muted));
    if show_name || !enabled { r = r.shrink().min_w(0.0); }
    if show_name {
        if let Some(w) = max_w { r = r.max_w(w); }
        let t = text(label).font(ctx.meta()).color(ctx.ink()).truncate();
        r = r.child(if enabled || auto_dir { t.dir(rune::Direction::Auto) } else { t });
        if let Some(h) = help { r = r.help(h).help_above(); }
    } else {
        r = r.help(help.unwrap_or(label)).help_above();
    }
    r
}

impl LayoutCtx<'_> {
    fn meta(&self) -> TextStyle {
        if self.s.settings.new_navigation.enabled { UI } else { SUB_META }
    }

    fn ink(&self) -> rune::Color {
        if self.lower { self.p.muted } else { self.p.faint }
    }

    fn avatar(&self) -> El {
        if let Some(number) = self.hint {
            return crate::icons::shortcut_badge(self.p, number);
        }
        let project = session_project(self.s, self.sr);
        crate::icons::badge(self.s, self.p, project.as_deref(), &self.sr.session.project_name)
    }

    pub(super) fn push_items(&self, line: &[RowItem], slice: &[RowItem], include_spinner: bool, in_run: bool, out: &mut Vec<El>) {
        for &item in slice {
            self.push_item(line, item, include_spinner, in_run, out);
        }
    }

    fn push_item(&self, line: &[RowItem], item: RowItem, include_spinner: bool, in_run: bool, out: &mut Vec<El>) {
        let (s, p, sr) = (self.s, self.p, self.sr);
        let info = &sr.session;
        let enabled = s.settings.new_navigation.enabled;
        match item {
            RowItem::Title if enabled => {
                let title = text(self.title.to_owned()).font(if sr.selected { UI_MED } else { UI })
                    .color(p.text).grow(1.0).shrink().min_w(0.0).dir(rune::Direction::Auto);
                out.push(if self.fade > 0.0 { title.truncate_fade_width(self.fade / 13.0) } else { title.truncate() });
            }
            RowItem::Title => out.push(
                text(self.title.to_owned()).font(if sr.selected { UI_MED } else { UI }).color(if self.highlighted && !sr.archived { p.text } else { p.faint })
                    .grow(1.0).shrink().min_w(0.0).truncate().dir(rune::Direction::Auto),
            ),
            RowItem::Time if enabled => {
                if !include_spinner { return; }
                let node = if is_slot_status(sr.status) {
                    status_mark(p, sr.status).map(|mark| el().size(16.0, 16.0).center().child(mark))
                } else {
                    self.age.map(|age| text(age.to_owned()).font(opencode_ui::style::UI_SMALL).color(p.faint))
                };
                if let Some(node) = node {
                    out.push(if self.lower && self.hover_actions { node.group_opacity(1.0, 0.0) } else { node });
                }
            }
            RowItem::Time => {
                // Working/approval/question/failed replace the age; Unread keeps the age and shows its
                // dot at the end of line 1 (`SLOT_STATUSES`, `opencode#68891`).
                let node = if is_slot_status(sr.status) {
                    if !include_spinner && sr.status == Status::Working { (line.len() == 1).then(|| el().size(0.0, 14.0)) } else { status_mark(p, sr.status) }
                } else {
                    self.age.filter(|a| !a.is_empty()).map(|age| text(age.to_owned()).font(self.meta()).color(self.ink()))
                };
                if let Some(node) = node { out.push(node); }
            }
            RowItem::ProjectName if !self.under_project && !info.project_name.is_empty() => {
                if self.layout.form(FormItem::ProjectName) == ItemForm::Icon {
                    out.push(el().key("project-avatar").size(16.0, 16.0).center().help(info.project_name.to_string()).help_above().child(self.avatar()));
                    return;
                }
                let label = text(info.project_name.to_string()).font(self.meta()).color(self.ink()).truncate();
                let label = if enabled { label.dir(rune::Direction::Auto) } else { label };
                let floor = if self.named_project { 80.0 } else { 56.0 };
                let min_w = if in_run {
                    (rune::text::measure(&info.project_name, &[], self.meta(), None).0 + if self.named_project && enabled { 22.0 } else if self.named_project { 20.0 } else { 0.0 }).min(floor)
                } else {
                    0.0
                };
                if self.named_project {
                    out.push(row().gap(if enabled { 6.0 } else { 4.0 }).center_y().shrink().min_w(min_w).child(el().key("project-avatar").size(16.0, 16.0).center().child(self.avatar())).child(label));
                } else {
                    out.push(label.shrink().min_w(min_w));
                }
            }
            RowItem::ProjectName => {}
            RowItem::Branch => {
                let Some(br) = branch_label(info) else { return };
                if in_run {
                    out.push(el().size(if enabled { 16.0 } else { 14.0 }, 16.0).center().help(br.to_owned()).help_above().child(icon(&ic::BRANCH, if enabled { 16.0 } else { 12.0 }).color(p.icon_muted)));
                    out.push(text(br.to_owned()).font(self.meta()).color(self.ink()).min_w(0.0).shrink().truncate().dir(rune::Direction::Auto).ml(if enabled { -4.0 } else { -3.0 }));
                    return;
                }
                out.push(meta_chip(self, &ic::BRANCH, br.to_owned(), self.layout.form(FormItem::Branch) == ItemForm::Name, None, None, false));
            }
            RowItem::Worktree => {
                if let Some(wt) = info.worktree.as_deref() {
                    let short = opencode_kit::path::basename(wt);
                    let show_name = self.layout.form(FormItem::Worktree) == ItemForm::Name;
                    // In the branch run a long worktree name truncates rather than squeezing project and branch (`opencode#69404`).
                    let help = (!show_name || short != wt).then(|| wt.to_owned());
                    out.push(meta_chip(self, &ic::OUTLINE_WORKTREE, short.to_owned(), show_name, help, in_run.then_some(96.0), false));
                }
            }
            RowItem::Server if !self.under_server && self.servers.len() > 1 => {
                let name = server_name(s, self.servers, &info.server);
                out.push(meta_chip(self, &ic::SERVER, name, self.layout.form(FormItem::Server) == ItemForm::Name, None, None, true));
            }
            RowItem::Server => {}
            RowItem::Subagents if info.running_children > 0 => {
                out.push(text(plural!("navigation.running", info.running_children)).font(self.meta()).color(self.ink()).shrink().min_w(0.0).truncate());
            }
            RowItem::Subagents => {}
        }
    }
}

pub(super) fn age(now: i64, activity: i64) -> String {
    let seconds = now.saturating_sub(activity) / 1000;
    match seconds {
        ..60 => t!("sidebar.inbox.time.now").to_owned(),
        60..3600 => plural!("sidebar.inbox.elapsed.minutes", seconds / 60),
        3600..86400 => plural!("sidebar.inbox.elapsed.hours", seconds / 3600),
        _ => plural!("sidebar.inbox.elapsed.days", seconds / 86400),
    }
}

pub(super) fn location(sr: &SessionRow) -> Option<&'static str> {
    if sr.session.archived {
        Some(t!("navigation.section.archived"))
    } else if sr.hidden_until_reply || sr.archived || sr.surfaced {
        Some(t!("navigation.archived.hidden"))
    } else {
        None
    }
}

/// Announce the effective mark (including family requests and masked unread state).
pub(super) fn describe(node: El, sr: &SessionRow, muted: bool, has_draft: bool) -> El {
    let status = match sr.status {
        Status::Approval => Some(t!("navigation.status.approval")),
        Status::Question => Some(t!("navigation.status.question")),
        Status::Working => Some(t!("navigation.status.working")),
        Status::Failed => Some(t!("navigation.status.failed")),
        Status::Unread => Some(t!("navigation.status.unread")),
        Status::Idle => None,
    };
    let mut description = String::new();
    for word in [
        status,
        sr.pinned.then(|| t!("sidebar.recent.pinned")),
        location(sr),
        muted.then(|| t!("sidebar.recent.muted")),
        has_draft.then(|| t!("rune.sidebar.unsentDraft")),
    ].into_iter().flatten() {
        if !description.is_empty() { description.push_str(", "); }
        description.push_str(word);
    }
    if description.is_empty() { node } else { node.description(description) }
}
