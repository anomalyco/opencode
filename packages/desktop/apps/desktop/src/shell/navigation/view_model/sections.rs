//! Apply a section's collapse state to its rows.

use std::rc::Rc;

use opencode_kit::model::SharedStr;
use opencode_kit::servers::ServerKey;
use rustc_hash::FxHashMap;

use super::{
    DateSection, FamilyRequest, HiddenMark, NavSession, Row, Section, SectionHeading, SessionEntry, Spec, SpecEntries,
    Status, ViewInput,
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
            for e in entries.iter().chain(&item.cut) {
                let s = &input.sessions[e.idx];
                match status_of(e.idx, s) {
                    Status::Unread | Status::Failed => unread.push((s.server.clone(), s.id.clone())),
                    Status::Idle => read.push((s.server.clone(), s.id.clone())),
                    Status::Working => running += 1,
                    Status::Approval | Status::Question => {}
                }
            }
            // A collapsed section keeps only the selected row, except the Running tray, which folds
            // away entirely. The header carries the mark of what isn't listed.
            let keep_selected = item.kind != super::SectionKind::Working;
            let mut rows = Vec::with_capacity(if collapsed { 1 } else { entries.len() });
            let mut hidden_mark = None;
            let mut hidden_sessions: Vec<(ServerKey, SharedStr)> = Vec::new();
            let listed = entries.len();
            for (at, mut e) in entries.into_iter().chain(item.cut).enumerate() {
                let ses = &input.sessions[e.idx];
                if !collapsed && at < listed {
                    rows.push(make_session_row(e));
                    continue;
                }
                // Left out: the section is collapsed, or this is past a project's limit.
                if collapsed && keep_selected && selected_key == Some(ses.key.as_ref()) {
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
            (rows, hidden_mark, Rc::from(hidden_sessions), Rc::from(unread), Rc::from(read), running)
        }
    };
    Section { id: item.id, vhdr_key, kind: item.kind, heading: item.heading, collapsible, collapsed, rows, hidden_mark, hidden_sessions, unread, read, running }
}
