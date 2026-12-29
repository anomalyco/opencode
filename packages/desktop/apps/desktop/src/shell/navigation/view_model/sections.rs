//! Apply a section's collapse state to its rows.

use std::rc::Rc;

use opencode_kit::model::SharedStr;
use opencode_kit::servers::ServerKey;
use rustc_hash::{FxHashMap, FxHasher};

use super::{
    DateSection, FamilyRequest, HiddenMark, NavLine, NavSession, PROJECT_INACTIVE_LIMIT, PROJECT_MORE_PREFIX, ProjectMore,
    Row, Section, SectionHeading, SectionKind, SessionEntry, Spec, SpecEntries, Status, ViewInput,
};

pub(super) fn finish(
    item: Spec,
    input: &ViewInput,
    requests: &FxHashMap<usize, FamilyRequest>,
    status_of: &dyn Fn(usize, &NavSession) -> Status,
    make_session_row: &dyn Fn(SessionEntry) -> Row,
) -> Section {
    // Today can't collapse: at midnight its sessions would slide into a collapsed Yesterday.
    let collapsible = item.heading.is_some() && !matches!(item.heading, Some(SectionHeading::Date(DateSection::Today)));
    // Hidden starts folded: its id in `collapsed` means it was opened.
    let collapsed = collapsible && input.collapsed.contains(&item.id) != (item.kind == super::SectionKind::Hidden);
    let selected_key = input.selected.as_deref();
    let vhdr_key = format!("nav-vhdr-{}", item.id);
    let mut project_more = None;
    let (rows, hidden_mark, hidden_sessions, unread, read, running) = match item.entries {
        SpecEntries::Drafts(drafts) => {
            let rows = drafts.into_iter().filter(|d| !collapsed || selected_key == Some(d.draft.key.as_ref())).map(Row::Draft).collect();
            let empty_keys: Rc<[(ServerKey, SharedStr)]> = Rc::from([]);
            (rows, None, Rc::clone(&empty_keys), Rc::clone(&empty_keys), empty_keys, 0)
        }
        SpecEntries::Sessions(entries) => {
            let mut unread: Vec<(ServerKey, SharedStr)> = Vec::new();
            let mut read: Vec<(ServerKey, SharedStr)> = Vec::new();
            let mut running = 0usize;
            for e in &entries {
                let s = &input.sessions[e.idx];
                match status_of(e.idx, s) {
                    Status::Unread | Status::Failed => unread.push((s.server.clone(), s.id.clone())),
                    Status::Idle => read.push((s.server.clone(), s.id.clone())),
                    Status::Working => running += 1,
                    Status::Approval | Status::Question => {}
                }
            }
            // A collapsed section keeps only the selected row, except the Running tray, which folds
            // away entirely.
            let keep_selected = item.kind != SectionKind::Working;
            let project_preview = !collapsed && entries.len() > PROJECT_INACTIVE_LIMIT
                && matches!(item.heading, Some(SectionHeading::Project { project_id: Some(_), .. }));
            // Like Hidden, the project preview starts folded. Its own key in `collapsed` opens it.
            let expanded = project_preview && opencode_ui::virtual_key::with_prefixed_key(
                PROJECT_MORE_PREFIX, &item.id, |key| input.collapsed.contains(key),
            );
            let row_capacity = if collapsed { 1 }
                else if project_preview && !expanded { PROJECT_INACTIVE_LIMIT }
                else { entries.len() };
            let mut rows = Vec::with_capacity(row_capacity);
            let mut hidden_mark = None;
            let mut hidden_sessions: Vec<(ServerKey, SharedStr)> = Vec::new();
            let active = |e: &SessionEntry| {
                let ses = &input.sessions[e.idx];
                selected_key == Some(ses.key.as_ref()) || ses.running_children > 0
                    || matches!(status_of(e.idx, ses), Status::Working | Status::Approval | Status::Question)
            };
            let mut entries = entries.into_iter();
            let mut inactive = 0;
            let mut omit_branch = false;
            while let Some(mut e) = entries.next() {
                let ses = &input.sessions[e.idx];
                if project_preview && e.depth == 0 {
                    // Keep the whole branch when a listed subagent is active.
                    let descendants = entries.as_slice().iter().take_while(|child| child.depth > 0);
                    let inactive_branch = !std::iter::once(&e).chain(descendants).any(active);
                    inactive += usize::from(inactive_branch);
                    omit_branch = inactive_branch && inactive > PROJECT_INACTIVE_LIMIT && !expanded;
                }
                if !collapsed && !omit_branch {
                    rows.push(make_session_row(e));
                    continue;
                }
                if keep_selected && selected_key == Some(ses.key.as_ref()) {
                    e.subagents = None;
                    e.more.clear();
                    rows.push(make_session_row(e));
                    continue;
                }
                hidden_sessions.push((ses.server.clone(), ses.id.clone()));
                let st = status_of(e.idx, ses);
                if requests.contains_key(&e.idx) {
                    hidden_mark = Some(HiddenMark::Attention);
                } else if matches!(st, Status::Unread | Status::Failed) && hidden_mark != Some(HiddenMark::Attention) {
                    hidden_mark = Some(HiddenMark::Unread);
                } else if st == Status::Working && hidden_mark.is_none() {
                    hidden_mark = Some(HiddenMark::Working);
                }
            }
            if inactive > PROJECT_INACTIVE_LIMIT {
                project_more = Some(if expanded { ProjectMore::Expanded } else { ProjectMore::Preview });
            }
            (rows, hidden_mark, Rc::from(hidden_sessions), Rc::from(unread), Rc::from(read), running)
        }
    };
    Section { id: item.id, vhdr_key, kind: item.kind, heading: item.heading, collapsible, collapsed, rows, project_more, hidden_mark, hidden_sessions, unread, read, running }
}

pub(super) fn build_lines(sections: &[Rc<Section>], skip_working: bool) -> (Rc<[NavLine]>, u64) {
    let cap: usize = sections.iter()
        .filter(|s| !(skip_working && s.kind == SectionKind::Working))
        .map(|s| usize::from(s.heading.is_some()) + s.rows.len() + usize::from(s.project_more.is_some()))
        .sum();
    let mut lines = Vec::with_capacity(cap);
    for (sec_idx, sec) in sections.iter().enumerate() {
        if skip_working && sec.kind == SectionKind::Working {
            continue;
        }
        let index = sec_idx as u32;
        if sec.heading.is_some() {
            lines.push(NavLine::Header { sec: index });
        }
        let size = sec.rows.len() as u32;
        lines.extend((0..size).map(|row| NavLine::Row { sec: index, row, pos: row + 1, size }));
        if sec.project_more.is_some() {
            lines.push(NavLine::ProjectMore { sec: index });
        }
    }
    let version = compute_lines_version(sections, &lines);
    (Rc::from(lines), version)
}

fn compute_lines_version(sections: &[Rc<Section>], lines: &[NavLine]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = FxHasher::default();
    lines.len().hash(&mut h);
    for &line in lines {
        match line {
            NavLine::Header { sec } => {
                0u8.hash(&mut h);
                sections[sec as usize].collapsed.hash(&mut h);
            }
            NavLine::Row { sec, row, .. } => {
                1u8.hash(&mut h);
                if let Row::Session(sr) = &sections[sec as usize].rows[row as usize] {
                    sr.subagents.hash(&mut h);
                    sr.more.len().hash(&mut h);
                    for m in &sr.more {
                        m.expanded.hash(&mut h);
                        m.count.hash(&mut h);
                        m.depth.hash(&mut h);
                    }
                }
            }
            NavLine::ProjectMore { .. } => 2u8.hash(&mut h),
        }
        super::super::model::emit_section_line_vkey(sections, line, &mut |k| k.hash(&mut h));
    }
    h.finish()
}
