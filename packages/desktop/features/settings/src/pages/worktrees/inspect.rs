//! What stops a worktree delete: the server-side check, its messages, and relative times.

use opencode_i18n::t;
use opencode_kit::client::Server;
use opencode_search::query::percent_encode;
use serde_json::Value;

use super::Inspection;
use super::list::contains;

/// What a check found that stops a delete (`inspectionMessages`): linked sessions, then local changes.
pub(super) fn messages(i: Inspection) -> Vec<String> {
    let mut out = Vec::new();
    if i.linked {
        out.push(t!("settings.workspaces.delete.blocked.linked").to_owned());
    }
    if i.dirty {
        out.push(t!("workspace.status.dirty").to_owned());
    }
    if i.unchecked {
        out.push(t!("workspace.status.unchecked").to_owned());
    }
    out
}

/// A worktree's check (`inspect`, `workspaces.tsx:208-235`, `opencode#67891`): working changes,
/// branch changes, project checkout presence, active folder, and linked sessions.
pub(crate) fn inspect_on_server(
    srv: &Server,
    directory: &str,
    project_worktree: &str,
    active: Option<&str>,
    linked: bool,
) -> Option<Inspection> {
    let loc = format!("location%5Bdirectory%5D={}", percent_encode(directory));
    let listed = |v: Value| v.get("data").unwrap_or(&v).as_array().is_some_and(|a| !a.is_empty());
    let working = listed(srv.get(&format!("/api/vcs/status?{loc}")).ok()?);
    let branch = listed(srv.get(&format!("/api/vcs/diff?{loc}&mode=branch&context=0")).ok()?);
    // A worktree's repository lives in the project's checkout; without it git can't read the
    // worktree and status/diff above come back empty instead of failing (`workspaces.tsx:219-227`).
    let checkout = match srv.get(&format!("/api/fs/list?{loc}&path={}", percent_encode(project_worktree))) {
        Ok(_) => true,
        Err(e) if matches!(e.kind, opencode_kit::wire_error::WireKind::Status { status: 404, .. }) => false,
        Err(_) => return None,
    };
    Some(Inspection {
        active: active.is_some_and(|a| contains(directory, a)),
        linked,
        dirty: checkout && (working || branch),
        unchecked: !checkout,
    })
}

/// `getRelativeTime` (`shell/time.ts`): "Just now", "5m ago", "3h ago", "2d ago", then local date.
pub fn relative_time(now: i64, then: i64) -> String {
    let s = (now - then).div_euclid(1000);
    let m = s.div_euclid(60);
    let h = s.div_euclid(3600);
    let d = s.div_euclid(86_400);
    match () {
        _ if s < 60 => t!("common.time.justNow").into(),
        _ if m < 60 => t!("common.time.minutesAgo.short", count = m),
        _ if h < 24 => t!("common.time.hoursAgo.short", count = h),
        _ if d < 7 => t!("common.time.daysAgo.short", count = d),
        _ => {
            let (at, today) = (rune::LocalTime::at(then), rune::LocalTime::at(now));
            let style = if at.year == today.year { opencode_i18n::date::Style::MonthDay } else { opencode_i18n::date::Style::MonthDayYear };
            opencode_i18n::date::format(style, opencode_ui::style::moment(at))
        }
    }
}
