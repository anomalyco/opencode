//! The root sessions read off the host: the newest few for an empty query, and the whole list as
//! the worker needs it.

use std::collections::HashMap;

use rustc_hash::FxHashMap;

use super::built::{Row, Snapshot};
use super::{SessionSearchHost, session_version};

/// The newest `limit` roots, for an empty query while a large list's index builds: one pass
/// over the sessions (about 1 ms at 100,000), kept for the frames after it.
pub(super) fn recent_sessions(host: &dyn SessionSearchHost, archived: bool, limit: usize) -> Vec<(i32, i64, Box<str>)> {
    if limit == 0 {
        return Vec::new();
    }
    let cmp = |a: &(i64, &str), b: &(i64, &str)| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1));
    let rows: Vec<(i64, &str)> = if limit <= 64 {
        let mut top = Vec::with_capacity(limit.min(host.sessions().len()));
        for s in host.sessions().iter() {
            if s.parent.is_none() && s.is_archived() == archived && !crate::is_automation(&s.title) {
                crate::insert_top_k(&mut top, limit, (host.session_active_ms(s), s.id.as_str()), cmp);
            }
        }
        top
    } else {
        let mut all: Vec<(i64, &str)> = host
            .sessions()
            .iter()
            .filter(|s| s.parent.is_none() && s.is_archived() == archived && !crate::is_automation(&s.title))
            .map(|s| (host.session_active_ms(s), s.id.as_str()))
            .collect();
        if limit < all.len() {
            all.select_nth_unstable_by(limit, cmp);
            all.truncate(limit);
        }
        all.sort_unstable_by(cmp);
        all
    };
    rows.into_iter().map(|(active, id)| (0, active, id.into())).collect()
}

/// The roots as the worker needs them. About 2-3 ms at 100,000 roots, once per build.
pub(super) fn session_snapshot(host: &dyn SessionSearchHost) -> Snapshot {
    const PROJECT_INDEX_THRESHOLD: usize = 8;
    let mut labels: FxHashMap<(&str, &str), (String, u32)> = FxHashMap::default();
    let mut projects: Vec<Box<str>> = Vec::new();
    let mut project_idx: Option<HashMap<Box<str>, u32>> = None;
    let root_count = host.sessions().iter().filter(|s| s.parent.is_none()).count();
    let mut text = String::with_capacity(root_count.saturating_mul(64));
    let mut id_data = String::with_capacity(root_count.saturating_mul(32));
    let mut id_ends = Vec::with_capacity(root_count);
    let mut ends = Vec::with_capacity(root_count);
    let mut rows = Vec::with_capacity(root_count);
    for s in host.sessions().iter().filter(|s| s.parent.is_none()) {
        let (label, project) = labels.entry((s.project.as_str(), s.directory.as_str())).or_insert_with(|| {
            let proj = host.project_for_session(s);
            let project = proj.map_or(u32::MAX, |p| {
                if let Some(idx) = &mut project_idx {
                    if let Some(&i) = idx.get(p.id.as_str()) {
                        return i;
                    }
                    let i = projects.len() as u32;
                    let id: Box<str> = p.id.as_str().into();
                    projects.push(id.clone());
                    *idx.entry(id).or_insert(i)
                } else if let Some(i) = projects.iter().position(|x| x.as_ref() == p.id) {
                    i as u32
                } else {
                    let i = projects.len() as u32;
                    projects.push(p.id.as_str().into());
                    if projects.len() > PROJECT_INDEX_THRESHOLD {
                        let mut idx = HashMap::with_capacity(projects.len());
                        for (pos, id) in projects.iter().enumerate() {
                            idx.entry(id.clone()).or_insert(pos as u32);
                        }
                        project_idx = Some(idx);
                    }
                    i
                }
            });
            (crate::project_or_dir(proj, &s.directory), project)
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
