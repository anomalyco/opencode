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

/// The sidebar's status dots (`status_dot`), so switching layouts keeps them.
pub(super) fn status_mark(p: &Pal, st: Status) -> Option<El> {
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

fn meta_chip(p: &Pal, glyph: &'static rune::Icon, label: String, show_name: bool, help: Option<String>, max_w: Option<f32>, auto_dir: bool) -> El {
    let mut r = row().gap(3.0).center_y().shrink().min_w(0.0).child(icon(glyph, 12.0).color(p.icon_muted));
    if show_name {
        if let Some(w) = max_w { r = r.max_w(w); }
        let t = text(label).font(SUB_META).color(p.faint).truncate();
        r = r.child(if auto_dir { t.dir(rune::Direction::Auto) } else { t });
        if let Some(h) = help { r = r.help(h).help_above(); }
    } else {
        r = r.help(help.unwrap_or(label)).help_above();
    }
    r
}

impl LayoutCtx<'_> {
    pub(super) fn push_items(&self, line: &[RowItem], slice: &[RowItem], include_spinner: bool, in_run: bool, out: &mut Vec<El>) {
        for &item in slice {
            self.push_item(line, item, include_spinner, in_run, out);
        }
    }

    fn push_item(&self, line: &[RowItem], item: RowItem, include_spinner: bool, in_run: bool, out: &mut Vec<El>) {
        let (s, p, sr) = (self.s, self.p, self.sr);
        let info = &sr.session;
        match item {
            RowItem::Title => out.push(
                text(self.title.to_owned()).font(if sr.selected { UI_MED } else { UI }).color(if self.highlighted && !sr.archived { p.text } else { p.faint })
                    .grow(1.0).shrink().min_w(0.0).truncate().dir(rune::Direction::Auto),
            ),
            RowItem::Time => {
                // Working/approval/question/failed replace the age; Unread keeps the age and shows its
                // dot at the end of line 1 (`SLOT_STATUSES`, `opencode#68891`).
                let node = if is_slot_status(sr.status) {
                    if !include_spinner && sr.status == Status::Working { (line.len() == 1).then(|| el().size(0.0, 14.0)) } else { status_mark(p, sr.status) }
                } else {
                    self.age.filter(|a| !a.is_empty()).map(|age| text(age.to_owned()).font(SUB_META).color(p.faint))
                };
                if let Some(node) = node { out.push(node); }
            }
            RowItem::ProjectName if !self.under_project && !info.project_name.is_empty() => {
                if self.layout.form(FormItem::ProjectName) == ItemForm::Icon {
                    let project = session_project(s, sr);
                    out.push(el().key("project-avatar").size(16.0, 16.0).center().help(info.project_name.to_string()).help_above().child(crate::icons::badge(s, p, project.as_deref(), &info.project_name)));
                    return;
                }
                let label = text(info.project_name.to_string()).font(SUB_META).color(p.faint).truncate();
                let floor = if self.named_project { 80.0 } else { 56.0 };
                let min_w = if in_run {
                    (rune::text::measure(&info.project_name, &[], SUB_META, None).0 + if self.named_project { 20.0 } else { 0.0 }).min(floor)
                } else {
                    0.0
                };
                if self.named_project {
                    let project = session_project(s, sr);
                    out.push(row().gap(4.0).center_y().shrink().min_w(min_w).child(el().key("project-avatar").size(16.0, 16.0).center().child(crate::icons::badge(s, p, project.as_deref(), &info.project_name))).child(label));
                } else {
                    out.push(label.shrink().min_w(min_w));
                }
            }
            RowItem::ProjectName => {}
            RowItem::Branch => {
                let Some(br) = branch_label(info) else { return };
                if in_run {
                    out.push(el().size(14.0, 16.0).center().help(br.to_owned()).help_above().child(icon(&ic::BRANCH, 12.0).color(p.icon_muted)));
                    out.push(text(br.to_owned()).font(SUB_META).color(p.faint).min_w(0.0).shrink().truncate().dir(rune::Direction::Auto).ml(-3.0));
                    return;
                }
                out.push(meta_chip(p, &ic::BRANCH, br.to_owned(), self.layout.form(FormItem::Branch) == ItemForm::Name, None, None, false));
            }
            RowItem::Worktree => {
                if let Some(wt) = info.worktree.as_deref() {
                    let short = opencode_kit::path::basename(wt);
                    let show_name = self.layout.form(FormItem::Worktree) == ItemForm::Name;
                    // In the branch run a long worktree name truncates rather than squeezing project and branch (`opencode#69404`).
                    let help = (!show_name || short != wt).then(|| wt.to_owned());
                    out.push(meta_chip(p, &ic::OUTLINE_WORKTREE, short.to_owned(), show_name, help, in_run.then_some(96.0), false));
                }
            }
            RowItem::Server if !self.under_server && self.servers.len() > 1 => {
                let name = server_name(s, self.servers, &info.server);
                out.push(meta_chip(p, &ic::SERVER, name, self.layout.form(FormItem::Server) == ItemForm::Name, None, None, true));
            }
            RowItem::Server => {}
            RowItem::Subagents if info.running_children > 0 => {
                out.push(text(plural!("navigation.running", info.running_children)).font(SUB_META).color(p.faint).shrink().min_w(0.0).truncate());
            }
            RowItem::Subagents => {}
        }
    }
}
