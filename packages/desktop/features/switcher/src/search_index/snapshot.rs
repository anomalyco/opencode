//! The root sessions read off the host: the newest few for an empty query, and the whole list as
//! the worker needs it.

use std::collections::HashMap;

use super::built::{Row, Snapshot};
use super::session_version;
use crate::SwitcherHost;

/// The newest `limit` roots, for an empty query while a large list's index builds: one pass
/// over the sessions (about 1 ms at 100,000), kept for the frames after it.
pub(super) fn recent_sessions(host: &dyn SwitcherHost, archived: bool, limit: usize) -> Vec<(i32, i64, Box<str>)> {
    let mut rows: Vec<(i64, &str)> = host
        .sessions()
        .iter()
        .filter(|s| s.parent.is_none() && s.is_archived() == archived && !crate::is_automation(&s.title))
        .map(|s| (host.session_active_ms(s), s.id.as_str()))
        .collect();
    if limit < rows.len() {
        rows.select_nth_unstable_by_key(limit, |r| std::cmp::Reverse(r.0));
        rows.truncate(limit);
    }
    rows.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    rows.into_iter().map(|(active, id)| (0, active, id.into())).collect()
}

/// The roots as the worker needs them. About 2-3 ms at 100,000 roots, once per build.
pub(super) fn session_snapshot(host: &dyn SwitcherHost) -> Snapshot {
    let mut labels: HashMap<(&str, &str), (String, u32)> = HashMap::new();
    let mut projects: Vec<Box<str>> = Vec::new();
    let root_count = host.sessions().iter().filter(|s| s.parent.is_none()).count();
    let mut text = String::with_capacity(root_count.saturating_mul(64));
    let mut id_data = String::with_capacity(root_count.saturating_mul(32));
    let mut id_ends = Vec::with_capacity(root_count);
    let mut ends = Vec::with_capacity(root_count);
    let mut rows = Vec::with_capacity(root_count);
    for s in host.sessions().iter().filter(|s| s.parent.is_none()) {
        let (label, project) = labels.entry((s.project.as_str(), s.directory.as_str())).or_insert_with(|| {
            let project = host.project_for_session(s).map_or(u32::MAX, |p| match projects.iter().position(|x| x.as_ref() == p.id) {
                Some(i) => i as u32,
                None => {
                    projects.push(p.id.as_str().into());
                    projects.len() as u32 - 1
                }
            });
            (crate::project_label(host, s), project)
        });
        let title = opencode_ui::style::single_line_title(&s.title, opencode_i18n::t!("rune.session.untitled"));
        let Some(id_end) = id_data.len().checked_add(s.id.len()).and_then(|n| u32::try_from(n).ok()) else {
            break;
        };
        let Some(text_end) = text
            .len()
            .checked_add(title.len())
            .and_then(|n| n.checked_add(1))
            .and_then(|n| n.checked_add(label.len()))
            .and_then(|n| u32::try_from(n).ok())
        else {
            break;
        };
        text.push_str(&title);
        text.push('\0');
        text.push_str(label);
        id_data.push_str(&s.id);
        id_ends.push(id_end);
        ends.push(text_end);
        rows.push(Row { active_ms: host.session_active_ms(s), archived: s.is_archived(), automation: crate::is_automation(&s.title), project: *project });
    }
    Snapshot { version: session_version(host), text, id_data, id_ends, ends, rows, projects }
}
