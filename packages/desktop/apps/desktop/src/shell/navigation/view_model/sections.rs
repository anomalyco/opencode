//! Apply a section's collapse state to its rows.

use std::rc::Rc;

use opencode_kit::model::SharedStr;
use opencode_kit::servers::ServerKey;
use rustc_hash::FxHashMap;

use super::{
    DateSection, FamilyRequest, HiddenMark, NavSession, Row, Section, SectionHeading, SectionMore, SessionEntry, Spec, SpecEntries,
    Status, ViewInput,
};

pub(super) fn finish(
    item: Spec,
    input: &ViewInput,
    project_limit: Option<usize>,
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
    let (rows, more, hidden_mark, hidden_count, unread, read, running) = match item.entries {
        SpecEntries::Drafts(drafts) => {
            let rows = drafts.into_iter().filter(|d| !collapsed || selected_key == Some(d.draft.key.as_ref())).map(Row::Draft).collect();
            let empty_keys: Rc<[(ServerKey, SharedStr)]> = Rc::from([]);
            (rows, None, None, 0, Rc::clone(&empty_keys), Rc::clone(&empty_keys), 0)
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
            let is_project = matches!(item.heading, Some(SectionHeading::Project { .. }));
            let limit = if is_project { project_limit } else { None };
            // Expanded All/flat/status sections show every entry: skip preview scans and hidden
            // bookkeeping entirely for the common default path.
            if limit.is_none() && !collapsed {
                return Section {
                    id: item.id,
                    vhdr_key,
                    kind: item.kind,
                    heading: item.heading,
                    collapsible,
                    collapsed,
                    rows: entries.into_iter().map(make_session_row).collect(),
                    more: None,
                    hidden_mark: None,
                    hidden_count: 0,
                    unread: Rc::from(unread),
                    read: Rc::from(read),
                    running,
                };
            }
            let show_all = limit.is_some() && input.project_show_all.contains(&item.id);
            let preview = limit.filter(|_| !collapsed && !show_all);
            // Only a limited expanded group can keep a selected root outside its preview; skip
            // this scan for collapsed and fully expanded groups.
            let selected_root = preview.is_some().then(|| {
                selected_key.and_then(|key| {
                    let pos = entries.iter().position(|e| input.sessions[e.idx].key.as_ref() == key)?;
                    Some(entries[..=pos].iter().filter(|e| e.depth == 0).count())
                })
            }).flatten();
            // A collapsed section keeps only the selected row, except the Running tray, which folds
            // away entirely. An expanded limited project keeps its configured root preview; the
            // selected root stays visible even beyond it so selection never disappears.
            let keep_selected = item.kind != super::SectionKind::Working;
            let total = entries.len();
            let mut rows = Vec::with_capacity(if collapsed { 1 } else { preview.map_or(total, |limit| total.min(limit + 1)) });
            let mut hidden_mark = None;
            let mut hidden_roots = 0usize;
            let mut root = 0usize;
            for mut e in entries {
                let is_root = e.depth == 0;
                if is_root {
                    root += 1;
                }
                let ses = &input.sessions[e.idx];
                if !collapsed
                    && preview.is_none_or(|limit| root <= limit || selected_root == Some(root))
                {
                    rows.push(make_session_row(e));
                    continue;
                }
                if collapsed && keep_selected && selected_key == Some(ses.key.as_ref()) {
                    e.subagents = None;
                    e.more.clear();
                    rows.push(make_session_row(e));
                    continue;
                }
                if !collapsed && is_root && selected_root != Some(root) {
                    hidden_roots += 1;
                }
                // Roll up only sessions that are not shown. Attention (approval/question) beats
                // unread/failed, which beat running, matching a collapsed section's header.
                if hidden_mark != Some(HiddenMark::Attention) {
                    if requests.contains_key(&e.idx) {
                        hidden_mark = Some(HiddenMark::Attention);
                    } else {
                        match status_of(e.idx, ses) {
                            Status::Unread | Status::Failed => hidden_mark = Some(HiddenMark::Unread),
                            Status::Working if hidden_mark.is_none() => hidden_mark = Some(HiddenMark::Working),
                            _ => {}
                        }
                    }
                }
            }
            let hidden_count = total.saturating_sub(rows.len());
            let show_less = !collapsed && show_all && limit.is_some_and(|limit| root > limit);
            let more = (hidden_roots > 0 || show_less).then(|| {
                Box::new(SectionMore { key: format!("nav-project-more-{}", item.id).into_boxed_str(), hidden: hidden_roots, all: show_all })
            });
            (rows, more, hidden_mark, hidden_count, Rc::from(unread), Rc::from(read), running)
        }
    };
    Section { id: item.id, vhdr_key, kind: item.kind, heading: item.heading, collapsible, collapsed, rows, more, hidden_mark, hidden_count, unread, read, running }
}
