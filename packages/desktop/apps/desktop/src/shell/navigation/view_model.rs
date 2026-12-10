//! Pure projection engine for New navigation's Sessions list
//! (`packages/app/src/shell/navigation/view.ts`, `opencode#67793`).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use opencode_feature_settings::new_navigation::{GroupBy, NavigationSettings, ShowWindow};

use super::groups::nav_key;
pub use super::model::*;
pub use super::source::collect_input;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The windows Show more widens through, in days (`SHOW_STEPS`, `view.ts`, `opencode#69404`).
const SHOW_STEPS: [Option<i64>; 4] = [Some(1), Some(7), Some(30), None];

pub fn show_window_days(settings: &NavigationSettings) -> Option<i64> {
    match settings.show {
        ShowWindow::Day => Some(1),
        ShowWindow::Week => Some(7),
        ShowWindow::Month => Some(30),
        ShowWindow::Custom => Some(i64::from(settings.show_days)),
        ShowWindow::All => None,
    }
}

/// Where a section's time window starts, or `None` when it shows everything (`sectionSince`,
/// `view.ts`, `opencode#69404`). Each Show more click widens to the next step that adds a row.
fn section_since(
    section_id: &str,
    entries: &[SessionEntry],
    input: &ViewInput,
    settings: &NavigationSettings,
    is_forced: &dyn Fn(usize, &NavSession) -> bool,
) -> Option<i64> {
    let base = show_window_days(settings)?;
    let inside = |days: Option<i64>| -> usize {
        entries
            .iter()
            .filter(|e| {
                let s = &input.sessions[e.idx];
                is_forced(e.idx, s)
                    || days.is_none_or(|d| s.activity >= input.now.saturating_sub(d.saturating_mul(DAY_MS)))
            })
            .count()
    };
    let mut reveals: Vec<Option<i64>> = Vec::with_capacity(SHOW_STEPS.len());
    for step in SHOW_STEPS {
        let wider = step.is_none_or(|d| d > base);
        if wider {
            let prev = reveals.last().copied().unwrap_or(Some(base));
            if inside(step) > inside(prev) {
                reveals.push(step);
            }
        }
    }
    let clicks = input.expanded.get(section_id).copied().unwrap_or(0).min(reveals.len());
    let days = if clicks == 0 { Some(base) } else { reveals[clicks - 1] };
    days.map(|d| input.now.saturating_sub(d.saturating_mul(DAY_MS)))
}

fn family_requests(sessions: &[Rc<NavSession>], subagents: bool) -> HashMap<usize, FamilyRequest> {
    if !sessions.iter().any(|s| matches!(s.status, Status::Approval | Status::Question)) {
        return HashMap::new();
    }
    let by_key: HashMap<&str, usize> = if !subagents {
        sessions.iter().enumerate().map(|(i, s)| (s.key.as_str(), i)).collect()
    } else {
        HashMap::new()
    };
    let mut out: HashMap<usize, FamilyRequest> = HashMap::new();
    let mut record = |target: usize, req: FamilyRequest| {
        out.entry(target)
            .and_modify(|cur| {
                if req.since < cur.since {
                    *cur = req;
                }
            })
            .or_insert(req);
    };
    for (idx, s) in sessions.iter().enumerate() {
        if !matches!(s.status, Status::Approval | Status::Question) {
            continue;
        }
        let req = FamilyRequest { kind: s.status, since: s.request_since.unwrap_or(s.activity) };
        record(idx, req);
        if !subagents && s.parent_id.is_some() {
            let mut seen = HashSet::with_capacity(8);
            seen.insert(idx);
            let mut cur = idx;
            while let Some(pid) = sessions[cur].parent_id.as_deref() {
                let pkey = nav_key(&sessions[cur].server, pid);
                let Some(&pidx) = by_key.get(pkey.as_str()) else { break };
                if !seen.insert(pidx) {
                    break;
                }
                cur = pidx;
                if sessions[cur].parent_id.is_none() {
                    record(cur, req);
                    break;
                }
            }
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Zone { Pinned, Archived, Active }

#[derive(Clone, Copy, Default)]
struct AncestorState {
    archived: bool,
    hidden: bool,
    missing: bool,
}

fn resolve_ancestors(
    sessions: &[Rc<NavSession>],
    by_key: &HashMap<&str, usize>,
    is_hidden: &dyn Fn(&NavSession) -> bool,
) -> Vec<AncestorState> {
    let n = sessions.len();
    let mut out = vec![AncestorState::default(); n];
    let mut seen = HashSet::with_capacity(8);
    for (idx, slot) in out.iter_mut().enumerate() {
        if sessions[idx].parent_id.is_none() {
            continue;
        }
        seen.clear();
        seen.insert(idx);
        let mut cur = idx;
        let mut state = AncestorState::default();
        while let Some(pid) = sessions[cur].parent_id.as_deref() {
            let pkey = nav_key(&sessions[cur].server, pid);
            let Some(&pidx) = by_key.get(pkey.as_str()) else {
                state.missing = true;
                break;
            };
            if !seen.insert(pidx) {
                state.missing = true;
                break;
            }
            let anc: &NavSession = &sessions[pidx];
            if anc.archived {
                state.archived = true;
            }
            if is_hidden(anc) {
                state.hidden = true;
            }
            cur = pidx;
        }
        *slot = state;
    }
    out
}

#[derive(Clone)]
struct SessionEntry {
    idx: usize,
    depth: usize,
    parent_pos: Option<usize>,
    more: Vec<SubagentMore>,
}

enum SpecEntries {
    Drafts(Vec<DraftRow>),
    Sessions(Vec<SessionEntry>),
}

impl SpecEntries {
    fn is_empty(&self) -> bool {
        match self { Self::Drafts(v) => v.is_empty(), Self::Sessions(v) => v.is_empty() }
    }
}

struct Spec {
    id: String,
    kind: SectionKind,
    heading: Option<SectionHeading>,
    entries: SpecEntries,
}

pub fn project(input: &ViewInput, settings: &NavigationSettings) -> ListView {
    let n = input.sessions.len();
    let requests = family_requests(&input.sessions, settings.subagents);
    let needs_you = |idx: usize| requests.contains_key(&idx);
    let is_hidden = |s: &NavSession| s.hidden || super::hide::is_hidden_until_reply(s, s.hidden_at);
    let status_of = |idx: usize, s: &NavSession| requests.get(&idx).map_or(s.status, |r| r.kind);
    let listed = |s: &NavSession| settings.subagents || s.parent_id.is_none();

    let need_by_key = settings.subagents || !input.pins.is_empty();
    let by_key: HashMap<&str, usize> = if need_by_key {
        input.sessions.iter().enumerate().map(|(i, s)| (s.key.as_str(), i)).collect()
    } else {
        HashMap::new()
    };

    let ancestors = if settings.subagents {
        resolve_ancestors(&input.sessions, &by_key, &is_hidden)
    } else {
        Vec::new()
    };
    let eff_archived = |idx: usize, s: &NavSession| -> bool {
        if s.parent_id.is_none() || !settings.subagents {
            s.archived
        } else {
            let anc = ancestors[idx];
            anc.archived || (anc.missing && s.archived)
        }
    };
    let eff_hidden = |idx: usize, s: &NavSession| -> bool {
        if s.parent_id.is_none() || !settings.subagents {
            is_hidden(s)
        } else {
            is_hidden(s) || ancestors[idx].hidden
        }
    };
    let active = |idx: usize, s: &NavSession| -> bool {
        if needs_you(idx) {
            return true;
        }
        if settings.subagents && s.parent_id.is_some() && ancestors[idx].missing {
            return false;
        }
        !eff_archived(idx, s) && !eff_hidden(idx, s)
    };

    let pin_set: HashSet<&str> = input.pins.iter().map(String::as_str).collect();
    let selected_key = input.selected.as_deref();

    let mut zones: Vec<Option<Zone>> = Vec::with_capacity(n);
    let mut base_count = 0usize;
    for (idx, s) in input.sessions.iter().enumerate() {
        let is_listed = listed(s);
        let is_active = active(idx, s);
        let is_sel = selected_key == Some(s.key.as_str());
        let orphan_subagent = settings.subagents && s.parent_id.is_some() && ancestors[idx].missing;
        if is_listed && !orphan_subagent && (is_active || settings.archived) {
            base_count += 1;
        }
        if !is_listed || (orphan_subagent && !is_sel && !needs_you(idx)) {
            zones.push(None);
            continue;
        }
        if !is_sel && !is_active && !settings.archived {
            zones.push(None);
            continue;
        }
        let z = if pin_set.contains(s.key.as_str()) && (is_active || is_sel) {
            Zone::Pinned
        } else if !is_active && settings.archived && !orphan_subagent {
            Zone::Archived
        } else {
            Zone::Active
        };
        zones.push(Some(z));
    }

    let mut parent_idx: Vec<Option<usize>> = vec![None; n];
    let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
    if settings.subagents {
        for (idx, s) in input.sessions.iter().enumerate() {
            let Some(oz) = zones[idx] else { continue };
            if oz == Zone::Pinned {
                continue;
            }
            let Some(pid) = s.parent_id.as_deref() else { continue };
            let pkey = nav_key(&s.server, pid);
            let Some(&pidx) = by_key.get(pkey.as_str()) else { continue };
            let Some(pz) = zones[pidx] else { continue };
            if (pz == Zone::Archived) == (oz == Zone::Archived) {
                parent_idx[idx] = Some(pidx);
                children.entry(pidx).or_default().push(idx);
            }
        }
    }

    let manual_rank: HashMap<&str, usize> = input.groups.order.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
    let cmp_recent = |&a: &usize, &b: &usize| {
        let (sa, sb) = (&input.sessions[a], &input.sessions[b]);
        sb.activity.cmp(&sa.activity).then_with(|| sa.key.cmp(&sb.key))
    };
    let cmp_manual = |&a: &usize, &b: &usize| {
        let ra = manual_rank.get(input.sessions[a].key.as_str()).map_or(0, |&i| i + 1);
        let rb = manual_rank.get(input.sessions[b].key.as_str()).map_or(0, |&i| i + 1);
        ra.cmp(&rb).then_with(|| cmp_recent(&a, &b))
    };
    let cmp_started = |&a: &usize, &b: &usize| {
        let (sa, sb) = (&input.sessions[a], &input.sessions[b]);
        sa.run_since.unwrap_or(i64::MAX).cmp(&sb.run_since.unwrap_or(i64::MAX)).then_with(|| sa.key.cmp(&sb.key))
    };

    // A subagent must show while it, or one below it, needs you or is selected; otherwise it lists
    // while it or a descendant is running, capped to `SUBAGENT_LIMIT` (`view.ts`, `opencode#68891`).
    let mut must_show_cache: Vec<Option<bool>> = vec![None; n];
    fn compute_must_show(
        idx: usize,
        input: &ViewInput,
        requests: &HashMap<usize, FamilyRequest>,
        children: &HashMap<usize, Vec<usize>>,
        cache: &mut [Option<bool>],
    ) -> bool {
        if let Some(v) = cache[idx] {
            return v;
        }
        // Break cycles defensively before recursing.
        cache[idx] = Some(false);
        let direct = requests.contains_key(&idx) || input.selected.as_deref() == Some(input.sessions[idx].key.as_str());
        let v = direct
            || children
                .get(&idx)
                .is_some_and(|kids| kids.iter().any(|&c| compute_must_show(c, input, requests, children, cache)));
        cache[idx] = Some(v);
        v
    }
    let mut must_show = vec![false; n];
    if !children.is_empty() {
        for idx in 0..n {
            must_show[idx] = compute_must_show(idx, input, &requests, &children, &mut must_show_cache);
        }
    }
    let listed_below = |idx: usize| -> bool {
        let s = &input.sessions[idx];
        must_show[idx] || status_of(idx, s) == Status::Working || s.running_children > 0
    };

    #[allow(clippy::too_many_arguments)]
    fn flatten_node(
        cur: usize,
        depth: usize,
        parent_pos: Option<usize>,
        input: &ViewInput,
        children: &HashMap<usize, Vec<usize>>,
        must_show: &[bool],
        listed_below: &dyn Fn(usize) -> bool,
        cmp_recent: &dyn Fn(&usize, &usize) -> Ordering,
        out: &mut Vec<SessionEntry>,
    ) {
        let pos = out.len();
        out.push(SessionEntry { idx: cur, depth, parent_pos, more: Vec::new() });
        let Some(kids) = children.get(&cur) else { return };
        let mut all = kids.clone();
        all.sort_by(cmp_recent);
        let parent = &input.sessions[cur];
        let expanded = input.expanded_subagents.contains(parent.key.as_str());
        let filtered: Vec<usize> = all.iter().copied().filter(|&c| listed_below(c)).collect();
        let collapsed_kept = cap_children(&filtered, |c| must_show[c]);
        let kept = if expanded { &all } else { &collapsed_kept };
        let before_kids = out.len();
        for child in kept {
            flatten_node(*child, depth + 1, Some(pos), input, children, must_show, listed_below, cmp_recent, out);
        }
        if collapsed_kept.len() < all.len()
            && out.len() > before_kids
            && let Some(last) = out.last_mut()
        {
            last.more.push(SubagentMore {
                parent_key: parent.key.clone(),
                parent_uid: parent.uid.clone(),
                count: all.len(),
                depth: depth + 1,
                expanded,
            });
        }
    }

    let flatten_roots = |roots: Vec<usize>| -> Vec<SessionEntry> {
        if children.is_empty() {
            return roots
                .into_iter()
                .map(|idx| SessionEntry { idx, depth: 0, parent_pos: None, more: Vec::new() })
                .collect();
        }
        let mut out = Vec::with_capacity(roots.len());
        for root in roots {
            flatten_node(root, 0, None, input, &children, &must_show, &listed_below, &cmp_recent, &mut out);
        }
        out
    };

    let build_entries = |mut list: Vec<usize>, sort: &dyn Fn(&usize, &usize) -> Ordering| -> Vec<SessionEntry> {
        list.sort_by(sort);
        flatten_roots(list)
    };

    let mut placed: Vec<usize> = Vec::new();
    let mut archived_list: Vec<usize> = Vec::new();
    for idx in 0..n {
        if parent_idx[idx].is_some() {
            continue;
        }
        let s = &input.sessions[idx];
        if s.parent_id.is_some() {
            let direct_forced = requests.contains_key(&idx) || selected_key == Some(s.key.as_str());
            let locally_hidden = settings.subagents
                && !eff_archived(idx, s)
                && is_hidden(s)
                && !ancestors[idx].missing
                && !ancestors[idx].hidden;
            if !must_show[idx] && !direct_forced && !locally_hidden {
                continue;
            }
        }
        match zones[idx] {
            Some(Zone::Active) => placed.push(idx),
            Some(Zone::Archived) => archived_list.push(idx),
            _ => {}
        }
    }

    let pinned_roots: Vec<usize> = input
        .pins
        .iter()
        .filter_map(|k| by_key.get(k.as_str()).copied().filter(|&idx| zones[idx] == Some(Zone::Pinned)))
        .collect();
    let pinned_entries = flatten_roots(pinned_roots);
    let archived_entries = build_entries(archived_list, &cmp_recent);

    let mut drafts_sorted = input.drafts.clone();
    drafts_sorted.sort_by_key(|d| std::cmp::Reverse(d.updated));
    let draft_rows: Vec<DraftRow> = drafts_sorted
        .into_iter()
        .map(|d| DraftRow {
            selected: selected_key == Some(d.key.as_str()),
            uid: d.uid.clone(),
            vkey: format!("nav-vdraft-{}", d.id),
            draft: d,
        })
        .collect();

    let mut body_sessions: Vec<usize> = Vec::with_capacity(placed.len());
    let mut shelf_list: Vec<usize> = Vec::new();
    for &idx in &placed {
        if settings.running_at_bottom && status_of(idx, &input.sessions[idx]) == Status::Working {
            shelf_list.push(idx);
        } else {
            body_sessions.push(idx);
        }
    }

    let mut specs = vec![
        Spec { id: "drafts".into(), kind: SectionKind::Drafts, heading: None, entries: SpecEntries::Drafts(draft_rows) },
        Spec { id: "pinned".into(), kind: SectionKind::Pinned, heading: Some(SectionHeading::Pinned), entries: SpecEntries::Sessions(pinned_entries) },
    ];

    // User-created manual groups always show first, regardless of GroupBy (`model.ts:12`, `opencode#67795`).
    let group_ids: HashSet<&str> = input.groups.groups.iter().map(|g| g.id.as_str()).collect();
    for g in &input.groups.groups {
        let mut members: Vec<usize> = body_sessions
            .iter()
            .copied()
            .filter(|&idx| input.groups.membership.get(&input.sessions[idx].key).map(String::as_str) == Some(g.id.as_str()))
            .collect();
        members.sort_by(&cmp_manual);
        specs.push(Spec {
            id: format!("group:{}", g.id),
            kind: SectionKind::Group,
            heading: Some(SectionHeading::Group(g.clone())),
            entries: SpecEntries::Sessions(flatten_roots(members)),
        });
    }
    let ungrouped_sessions: Vec<usize> = if group_ids.is_empty() {
        body_sessions
    } else {
        body_sessions
            .into_iter()
            .filter(|&idx| input.groups.membership.get(&input.sessions[idx].key).is_none_or(|gid| !group_ids.contains(gid.as_str())))
            .collect()
    };

    match settings.group_by.effective(input.servers.len()) {
        GroupBy::None => {
            specs.push(Spec { id: "main".into(), kind: SectionKind::Main, heading: None, entries: SpecEntries::Sessions(build_entries(ungrouped_sessions, &cmp_recent)) });
        }
        GroupBy::Status => {
            let (mut attn, mut run, mut rec) = (Vec::new(), Vec::new(), Vec::new());
            for idx in ungrouped_sessions {
                if requests.contains_key(&idx) {
                    attn.push(idx);
                } else if status_of(idx, &input.sessions[idx]) == Status::Working {
                    run.push(idx);
                } else {
                    rec.push(idx);
                }
            }
            attn.sort_by(|&a, &b| {
                requests
                    .get(&a)
                    .map_or(0, |r| r.since)
                    .cmp(&requests.get(&b).map_or(0, |r| r.since))
                    .then_with(|| input.sessions[a].key.cmp(&input.sessions[b].key))
            });
            specs.push(Spec { id: "status:attention".into(), kind: SectionKind::Group, heading: Some(SectionHeading::Status(StatusBucket::Attention)), entries: SpecEntries::Sessions(flatten_roots(attn)) });
            specs.push(Spec { id: "status:running".into(), kind: SectionKind::Group, heading: Some(SectionHeading::Status(StatusBucket::Running)), entries: SpecEntries::Sessions(build_entries(run, &cmp_started)) });
            specs.push(Spec { id: "status:recent".into(), kind: SectionKind::Group, heading: Some(SectionHeading::Status(StatusBucket::Recent)), entries: SpecEntries::Sessions(build_entries(rec, &cmp_recent)) });
        }
        GroupBy::Project => {
            struct ProjectBucket {
                rank: usize,
                project_id: Option<String>,
                name: String,
                list: Vec<usize>,
            }
            let mut buckets: HashMap<String, ProjectBucket> = HashMap::new();
            for idx in ungrouped_sessions {
                let s = &input.sessions[idx];
                let (bid, rank, project_id, name) = match &s.project_id {
                    Some(pid) => {
                        let name = input
                            .projects
                            .iter()
                            .find(|p| p.server == s.server && p.id == *pid)
                            .map_or_else(|| s.project_name.clone(), |p| p.name.clone());
                        (format!("project:{}", nav_key(&s.server, pid)), 0usize, Some(pid.clone()), name)
                    }
                    None => ("project:none".to_owned(), 1usize, None, String::new()),
                };
                buckets.entry(bid).or_insert_with(|| ProjectBucket { rank, project_id, name, list: Vec::new() }).list.push(idx);
            }
            let mut ordered: Vec<(String, ProjectBucket)> = buckets.into_iter().collect();
            ordered.sort_by(|a, b| a.1.rank.cmp(&b.1.rank).then_with(|| rune::text::compare_names(&a.1.name, &b.1.name)));
            for (id, bucket) in ordered {
                specs.push(Spec {
                    id,
                    kind: SectionKind::Group,
                    heading: Some(SectionHeading::Project { project_id: bucket.project_id, name: bucket.name }),
                    entries: SpecEntries::Sessions(build_entries(bucket.list, &cmp_recent)),
                });
            }
        }
        GroupBy::Server => {
            let mut buckets: HashMap<String, (usize, String, Vec<usize>)> = HashMap::new();
            for idx in ungrouped_sessions {
                let s = &input.sessions[idx];
                let rank = input.servers.iter().position(|srv| srv.key == s.server).unwrap_or(input.servers.len());
                let name = input.servers.get(rank).map_or_else(|| s.server.as_str().to_owned(), |srv| srv.name.clone());
                buckets.entry(format!("server:{}", s.server.as_str())).or_insert_with(|| (rank, name, Vec::new())).2.push(idx);
            }
            let mut ordered: Vec<(String, usize, String, Vec<usize>)> = buckets.into_iter().map(|(id, (r, nm, list))| (id, r, nm, list)).collect();
            ordered.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| rune::text::compare_names(&a.2, &b.2)));
            for (id, _, name, list) in ordered {
                specs.push(Spec { id, kind: SectionKind::Group, heading: Some(SectionHeading::Server { name }), entries: SpecEntries::Sessions(build_entries(list, &cmp_recent)) });
            }
        }
    }

    specs.push(Spec { id: "archived".into(), kind: SectionKind::Archived, heading: Some(SectionHeading::Archived), entries: SpecEntries::Sessions(archived_entries) });
    specs.push(Spec { id: "working".into(), kind: SectionKind::Working, heading: Some(SectionHeading::Running), entries: SpecEntries::Sessions(build_entries(shelf_list, &cmp_started)) });

    let make_session_row = |idx: usize, depth: usize, more: Vec<SubagentMore>| -> Row {
        let s = &input.sessions[idx];
        Row::Session(SessionRow {
            session: Rc::clone(s),
            status: status_of(idx, s),
            depth,
            pinned: pin_set.contains(s.key.as_str()),
            selected: selected_key == Some(s.key.as_str()),
            archived: zones[idx] == Some(Zone::Archived),
            hidden_until_reply: !eff_archived(idx, s) && super::hide::is_hidden_until_reply(s, s.hidden_at),
            more,
        })
    };

    let mut finished = Vec::with_capacity(specs.len());
    for item in specs {
        if item.entries.is_empty() && !matches!(item.heading, Some(SectionHeading::Group(_))) {
            continue;
        }
        finished.push(finish(item, input, settings, &requests, &status_of, &make_session_row));
    }
    // A project or server with nothing inside Show's window drops out, and projects get no Show
    // more, unless none of them would keep a row; then they all stay with Show more so older
    // sessions stay reachable (`view.ts`, `opencode#69404`).
    let headed = |sec: &Section| matches!(sec.heading, Some(SectionHeading::Project { .. } | SectionHeading::Server { .. }));
    let has_headed_rows = finished.iter().any(|sec| headed(sec) && !sec.rows.is_empty());
    let sections: Vec<Section> = if has_headed_rows {
        finished
            .into_iter()
            .filter_map(|mut sec| {
                if !headed(&sec) {
                    return Some(sec);
                }
                if !sec.collapsed && sec.rows.is_empty() {
                    return None;
                }
                if matches!(sec.heading, Some(SectionHeading::Project { .. })) {
                    sec.more = 0;
                }
                Some(sec)
            })
            .collect()
    } else {
        finished
    };
    let total_rows: usize = sections.iter().map(|sec| sec.rows.len()).sum();
    let mut order = Vec::with_capacity(total_rows);
    for sec in &sections {
        for r in &sec.rows {
            order.push(r.uid().to_owned());
        }
    }
    let empty = base_count == 0 && input.drafts.is_empty();
    ListView { sections, order, empty }
}

fn finish(
    item: Spec,
    input: &ViewInput,
    settings: &NavigationSettings,
    requests: &HashMap<usize, FamilyRequest>,
    status_of: &dyn Fn(usize, &NavSession) -> Status,
    make_session_row: &dyn Fn(usize, usize, Vec<SubagentMore>) -> Row,
) -> Section {
    let collapsible = item.heading.is_some();
    let collapsed = collapsible && input.collapsed.contains(&item.id);
    let selected_key = input.selected.as_deref();
    let vhdr_key = format!("nav-vhdr-{}", item.id);
    let vmore_key = format!("nav-vmore-{}", item.id);

    match item.entries {
        SpecEntries::Drafts(drafts) => {
            let rows: Vec<Row> = if collapsed {
                drafts.into_iter().filter(|d| d.selected).map(Row::Draft).collect()
            } else {
                drafts.into_iter().map(Row::Draft).collect()
            };
            Section {
                id: item.id,
                vhdr_key,
                vmore_key,
                kind: item.kind,
                heading: item.heading,
                collapsed,
                more: 0,
                rows,
                hidden_mark: None,
                unread: Vec::new(),
                read: Vec::new(),
                running: 0,
            }
        }
        SpecEntries::Sessions(entries) => {
            let total = entries.len();
            let mut unread = Vec::new();
            let mut read = Vec::new();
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
            let is_forced = |idx: usize, s: &NavSession| -> bool {
                selected_key == Some(s.key.as_str())
                    || requests.contains_key(&idx)
                    || status_of(idx, s) == Status::Working
            };
            let mut keep = vec![false; total];
            if collapsed {
                for (pos, e) in entries.iter().enumerate() {
                    if selected_key == Some(input.sessions[e.idx].key.as_str()) {
                        keep[pos] = true;
                    }
                }
            } else if matches!(item.kind, SectionKind::Group | SectionKind::Main) {
                if let Some(since) = section_since(&item.id, &entries, input, settings, &is_forced) {
                    for (pos, e) in entries.iter().enumerate() {
                        let s = &input.sessions[e.idx];
                        if s.activity >= since || is_forced(e.idx, s) {
                            let mut cur = Some(pos);
                            while let Some(p) = cur {
                                if keep[p] {
                                    break;
                                }
                                keep[p] = true;
                                cur = entries[p].parent_pos;
                            }
                        }
                    }
                    if !input.expanded_subagents.is_empty() {
                        for (pos, e) in entries.iter().enumerate() {
                            if !keep[pos]
                                && let Some(ppos) = e.parent_pos
                                && keep[ppos]
                                && input.expanded_subagents.contains(input.sessions[entries[ppos].idx].key.as_str())
                            {
                                keep[pos] = true;
                            }
                        }
                    }
                } else {
                    keep.fill(true);
                }
            } else {
                keep.fill(true);
            }

            let mut kept_count = 0usize;
            let mut hidden_attn = false;
            let mut hidden_unread = false;
            let mut hidden_working = false;
            for (pos, e) in entries.iter().enumerate() {
                if keep[pos] {
                    kept_count += 1;
                } else if collapsed {
                    let st = status_of(e.idx, &input.sessions[e.idx]);
                    if requests.contains_key(&e.idx) {
                        hidden_attn = true;
                    } else if matches!(st, Status::Unread | Status::Failed) {
                        hidden_unread = true;
                    } else if st == Status::Working {
                        hidden_working = true;
                    }
                }
            }
            let hidden_mark = if !collapsed {
                None
            } else if hidden_attn {
                Some(HiddenMark::Attention)
            } else if hidden_unread {
                Some(HiddenMark::Unread)
            } else if hidden_working {
                Some(HiddenMark::Working)
            } else {
                None
            };
            let mut rows = Vec::with_capacity(kept_count);
            for (pos, e) in entries.into_iter().enumerate() {
                if keep[pos] {
                    rows.push(make_session_row(e.idx, e.depth, e.more));
                }
            }
            Section {
                id: item.id,
                vhdr_key,
                vmore_key,
                kind: item.kind,
                heading: item.heading,
                collapsed,
                more: if collapsed { 0 } else { total - kept_count },
                rows,
                hidden_mark,
                unread,
                read,
                running,
            }
        }
    }
}

/// The newest `SUBAGENT_LIMIT` children, plus any that must show, preserving order
/// (`capChildren`, `packages/app/src/shell/navigation/view.ts`, `opencode#68891`).
fn cap_children(children: &[usize], must: impl Fn(usize) -> bool) -> Vec<usize> {
    if children.len() <= SUBAGENT_LIMIT {
        return children.to_vec();
    }
    let forced_count = children.iter().copied().filter(|&c| must(c)).count();
    let mut rest_budget = SUBAGENT_LIMIT.saturating_sub(forced_count);
    let mut out = Vec::with_capacity(children.len().min(SUBAGENT_LIMIT.max(forced_count)));
    for &c in children {
        if must(c) {
            out.push(c);
        } else if rest_budget > 0 {
            rest_budget -= 1;
            out.push(c);
        }
    }
    out
}
