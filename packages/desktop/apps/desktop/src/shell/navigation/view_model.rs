//! Pure projection engine for New navigation's Sessions list
//! (`packages/app/src/shell/navigation/view.ts`, `opencode#67793`).

use std::cmp::Ordering;
use std::rc::Rc;

use opencode_feature_settings::new_navigation::{GroupBy, NavigationSettings, ShowWindow};
use rustc_hash::{FxHashMap, FxHashSet};

use super::groups::nav_key_in;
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

fn family_requests(sessions: &[Rc<NavSession>], subagents: bool) -> FxHashMap<usize, FamilyRequest> {
    if !sessions.iter().any(|s| matches!(s.status, Status::Approval | Status::Question)) {
        return FxHashMap::default();
    }
    let by_key: FxHashMap<&str, usize> = if !subagents {
        sessions.iter().enumerate().map(|(i, s)| (&*s.key, i)).collect()
    } else {
        FxHashMap::default()
    };
    let mut out: FxHashMap<usize, FamilyRequest> = FxHashMap::default();
    let mut seen: FxHashSet<usize> = FxHashSet::default();
    let mut pkey = String::new();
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
            seen.clear();
            seen.insert(idx);
            let mut cur = idx;
            while let Some(pid) = sessions[cur].parent_id.as_deref() {
                let Some(&pidx) = by_key.get(nav_key_in(&mut pkey, &sessions[cur].server, pid)) else { break };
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
    by_key: &FxHashMap<&str, usize>,
    is_hidden: &dyn Fn(&NavSession) -> bool,
) -> Vec<AncestorState> {
    let n = sessions.len();
    let mut out = vec![AncestorState::default(); n];
    let mut seen: FxHashSet<usize> = FxHashSet::with_capacity_and_hasher(8, Default::default());
    let mut pkey = String::new();
    for (idx, slot) in out.iter_mut().enumerate() {
        if sessions[idx].parent_id.is_none() {
            continue;
        }
        seen.clear();
        seen.insert(idx);
        let mut cur = idx;
        let mut state = AncestorState::default();
        while let Some(pid) = sessions[cur].parent_id.as_deref() {
            let Some(&pidx) = by_key.get(nav_key_in(&mut pkey, &sessions[cur].server, pid)) else {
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

impl Spec {
    fn sessions(id: impl Into<String>, kind: SectionKind, heading: Option<SectionHeading>, entries: Vec<SessionEntry>) -> Self {
        Self { id: id.into(), kind, heading, entries: SpecEntries::Sessions(entries) }
    }
}

struct FlattenCtx<'a> {
    input: &'a ViewInput,
    children: &'a FxHashMap<usize, Vec<usize>>,
    must_show: &'a [bool],
    listed_below: &'a dyn Fn(usize) -> bool,
    cmp_recent: &'a dyn Fn(&usize, &usize) -> Ordering,
}

impl FlattenCtx<'_> {
    fn push_node(&self, cur: usize, depth: usize, parent_pos: Option<usize>, out: &mut Vec<SessionEntry>) {
        let pos = out.len();
        out.push(SessionEntry { idx: cur, depth, parent_pos, more: Vec::new() });
        let Some(kids) = self.children.get(&cur) else { return };
        let mut all = kids.clone();
        all.sort_unstable_by(self.cmp_recent);
        let parent = &self.input.sessions[cur];
        let expanded = self.input.expanded_subagents.contains(&*parent.key);
        let filtered: Vec<usize> = all.iter().copied().filter(|&c| (self.listed_below)(c)).collect();
        let collapsed_kept = cap_children(&filtered, |c| self.must_show[c]);
        let kept = if expanded { &all } else { &collapsed_kept };
        let before_kids = out.len();
        for &child in kept {
            self.push_node(child, depth + 1, Some(pos), out);
        }
        if collapsed_kept.len() < all.len() && out.len() > before_kids && let Some(last) = out.last_mut() {
            last.more.push(SubagentMore {
                parent_key: parent.key.to_string(),
                parent_uid: parent.uid.to_string(),
                count: all.len(),
                depth: depth + 1,
                expanded,
            });
        }
    }

    fn flatten_roots(&self, roots: Vec<usize>) -> Vec<SessionEntry> {
        if self.children.is_empty() {
            return roots.into_iter().map(|idx| SessionEntry { idx, depth: 0, parent_pos: None, more: Vec::new() }).collect();
        }
        let mut out = Vec::with_capacity(roots.len());
        for root in roots { self.push_node(root, 0, None, &mut out); }
        out
    }
}

pub fn project(input: &ViewInput, settings: &NavigationSettings) -> ListView {
    let n = input.sessions.len();
    let requests = family_requests(&input.sessions, settings.subagents);
    let needs_you = |idx: usize| requests.contains_key(&idx);
    let is_hidden = |s: &NavSession| s.hidden || super::hide::is_hidden_until_reply(s, s.hidden_at);
    let status_of = |idx: usize, s: &NavSession| requests.get(&idx).map_or(s.status, |r| r.kind);
    let listed = |s: &NavSession| settings.subagents || s.parent_id.is_none();

    let need_by_key = settings.subagents || !input.pins.is_empty();
    let by_key: FxHashMap<&str, usize> = if need_by_key {
        input.sessions.iter().enumerate().map(|(i, s)| (&*s.key, i)).collect()
    } else {
        FxHashMap::default()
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

    let pin_set: FxHashSet<&str> = input.pins.iter().map(String::as_str).collect();
    let selected_key = input.selected.as_deref();

    let mut zones: Vec<Option<Zone>> = Vec::with_capacity(n);
    let mut base_count = 0usize;
    for (idx, s) in input.sessions.iter().enumerate() {
        let is_listed = listed(s);
        let is_active = active(idx, s);
        let is_sel = selected_key == Some(s.key.as_ref());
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
        let z = if pin_set.contains(&*s.key) && (is_active || is_sel) {
            Zone::Pinned
        } else if !is_active && settings.archived && !orphan_subagent {
            Zone::Archived
        } else {
            Zone::Active
        };
        zones.push(Some(z));
    }

    let mut parent_idx: Vec<Option<usize>> = vec![None; n];
    let mut children: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
    if settings.subagents {
        let mut pkey = String::new();
        for (idx, s) in input.sessions.iter().enumerate() {
            let Some(oz) = zones[idx] else { continue };
            if oz == Zone::Pinned {
                continue;
            }
            let Some(pid) = s.parent_id.as_deref() else { continue };
            let Some(&pidx) = by_key.get(nav_key_in(&mut pkey, &s.server, pid)) else { continue };
            let Some(pz) = zones[pidx] else { continue };
            if (pz == Zone::Archived) == (oz == Zone::Archived) {
                parent_idx[idx] = Some(pidx);
                children.entry(pidx).or_default().push(idx);
            }
        }
    }

    let manual_rank: FxHashMap<&str, usize> = input.groups.order.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
    let cmp_recent = |&a: &usize, &b: &usize| {
        let (sa, sb) = (&input.sessions[a], &input.sessions[b]);
        sb.activity.cmp(&sa.activity).then_with(|| sa.key.cmp(&sb.key))
    };
    let cmp_manual = |&a: &usize, &b: &usize| {
        let ra = manual_rank.get(&*input.sessions[a].key).map_or(0, |&i| i + 1);
        let rb = manual_rank.get(&*input.sessions[b].key).map_or(0, |&i| i + 1);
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
        requests: &FxHashMap<usize, FamilyRequest>,
        children: &FxHashMap<usize, Vec<usize>>,
        cache: &mut [Option<bool>],
    ) -> bool {
        if let Some(v) = cache[idx] {
            return v;
        }
        // Break cycles defensively before recursing.
        cache[idx] = Some(false);
        let direct = requests.contains_key(&idx) || input.selected.as_deref() == Some(input.sessions[idx].key.as_ref());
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

    let flatten = FlattenCtx { input, children: &children, must_show: &must_show, listed_below: &listed_below, cmp_recent: &cmp_recent };
    let build_entries = |mut list: Vec<usize>, sort: &dyn Fn(&usize, &usize) -> Ordering| -> Vec<SessionEntry> {
        list.sort_unstable_by(sort);
        flatten.flatten_roots(list)
    };

    let mut placed: Vec<usize> = Vec::new();
    let mut archived_list: Vec<usize> = Vec::new();
    for idx in 0..n {
        if parent_idx[idx].is_some() {
            continue;
        }
        let s = &input.sessions[idx];
        if s.parent_id.is_some() {
            let direct_forced = requests.contains_key(&idx) || selected_key == Some(s.key.as_ref());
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
    let pinned_entries = flatten.flatten_roots(pinned_roots);
    let archived_entries = build_entries(archived_list, &cmp_recent);

    let mut drafts_sorted: Vec<&NavDraft> = input.drafts.iter().collect();
    drafts_sorted.sort_unstable_by_key(|&d| (std::cmp::Reverse(d.updated), std::ptr::from_ref(d).addr()));
    let draft_rows: Vec<DraftRow> = drafts_sorted
        .into_iter()
        .map(|d| DraftRow {
            selected: selected_key == Some(d.key.as_ref()),
            uid: d.uid.to_string(),
            vkey: format!("nav-vdraft-{}", d.id),
            draft: d.clone(),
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
        Spec::sessions("pinned", SectionKind::Pinned, Some(SectionHeading::Pinned), pinned_entries),
    ];

    // User-created manual groups always show first, regardless of GroupBy (`model.ts:12`, `opencode#67795`).
    let group_ids: FxHashSet<&str> = input.groups.groups.iter().map(|g| g.id.as_str()).collect();
    for g in &input.groups.groups {
        let mut members: Vec<usize> = body_sessions.iter().copied()
            .filter(|&idx| input.groups.membership.get(&*input.sessions[idx].key).map(String::as_str) == Some(g.id.as_str()))
            .collect();
        members.sort_unstable_by(&cmp_manual);
        specs.push(Spec::sessions(format!("group:{}", g.id), SectionKind::Group, Some(SectionHeading::Group(g.clone())), flatten.flatten_roots(members)));
    }
    let ungrouped_sessions: Vec<usize> = if group_ids.is_empty() {
        body_sessions
    } else {
        body_sessions.into_iter()
            .filter(|&idx| input.groups.membership.get(&*input.sessions[idx].key).is_none_or(|gid| !group_ids.contains(gid.as_str())))
            .collect()
    };

    match settings.group_by.effective(input.servers.len()) {
        GroupBy::None => specs.push(Spec::sessions("main", SectionKind::Main, None, build_entries(ungrouped_sessions, &cmp_recent))),
        GroupBy::Status => {
            let (mut attn, mut run, mut rec) = (Vec::new(), Vec::new(), Vec::new());
            for idx in ungrouped_sessions {
                if requests.contains_key(&idx) { attn.push(idx); }
                else if status_of(idx, &input.sessions[idx]) == Status::Working { run.push(idx); }
                else { rec.push(idx); }
            }
            attn.sort_unstable_by(|&a, &b| {
                requests.get(&a).map_or(0, |r| r.since).cmp(&requests.get(&b).map_or(0, |r| r.since))
                    .then_with(|| input.sessions[a].key.cmp(&input.sessions[b].key))
            });
            specs.push(Spec::sessions("status:attention", SectionKind::Group, Some(SectionHeading::Status(StatusBucket::Attention)), flatten.flatten_roots(attn)));
            specs.push(Spec::sessions("status:running", SectionKind::Group, Some(SectionHeading::Status(StatusBucket::Running)), build_entries(run, &cmp_started)));
            specs.push(Spec::sessions("status:recent", SectionKind::Group, Some(SectionHeading::Status(StatusBucket::Recent)), build_entries(rec, &cmp_recent)));
        }
        GroupBy::Project => {
            // Buckets borrow `(server, project)`: the section id, owned project id and name are built
            // once per bucket (its first session, as before) instead of once per session.
            let mut buckets: FxHashMap<Option<(&str, &str)>, (usize, Option<String>, String, Vec<usize>)> = FxHashMap::default();
            for idx in ungrouped_sessions {
                let s = &input.sessions[idx];
                let pid = s.project_id.as_deref();
                buckets
                    .entry(pid.map(|pid| (s.server.as_str(), pid)))
                    .or_insert_with(|| match pid {
                        Some(pid) => {
                            let name = input.projects.iter().find(|p| p.server == s.server && &*p.id == pid)
                                .map_or_else(|| s.project_name.to_string(), |p| p.name.to_string());
                            (0usize, Some(pid.to_owned()), name, Vec::new())
                        }
                        None => (1usize, None, String::new(), Vec::new()),
                    })
                    .3
                    .push(idx);
            }
            let mut ordered: Vec<(String, _)> = buckets
                .into_iter()
                .map(|(key, bucket)| {
                    let id = match key {
                        Some((server, pid)) => format!("project:{server}\0{pid}"),
                        None => "project:none".to_owned(),
                    };
                    (id, bucket)
                })
                .collect();
            ordered.sort_unstable_by(|a, b| a.1.0.cmp(&b.1.0).then_with(|| rune::text::compare_names(&a.1.2, &b.1.2)).then_with(|| a.0.cmp(&b.0)));
            for (id, (_, project_id, name, list)) in ordered {
                specs.push(Spec::sessions(id, SectionKind::Group, Some(SectionHeading::Project { project_id, name }), build_entries(list, &cmp_recent)));
            }
        }
        GroupBy::Server => {
            // Buckets borrow the server key: rank, name and section id are resolved once per server.
            let mut buckets: FxHashMap<&str, (usize, String, Vec<usize>)> = FxHashMap::default();
            for idx in ungrouped_sessions {
                let s = &input.sessions[idx];
                buckets
                    .entry(s.server.as_str())
                    .or_insert_with(|| {
                        let rank = input.servers.iter().position(|srv| srv.key == s.server).unwrap_or(input.servers.len());
                        let name = input.servers.get(rank).map_or_else(|| s.server.as_str().to_owned(), |srv| srv.name.clone());
                        (rank, name, Vec::new())
                    })
                    .2
                    .push(idx);
            }
            let mut ordered: Vec<(String, _)> =
                buckets.into_iter().map(|(server, bucket)| (format!("server:{server}"), bucket)).collect();
            ordered.sort_unstable_by(|a, b| a.1.0.cmp(&b.1.0).then_with(|| rune::text::compare_names(&a.1.1, &b.1.1)).then_with(|| a.0.cmp(&b.0)));
            for (id, (_, name, list)) in ordered {
                specs.push(Spec::sessions(id, SectionKind::Group, Some(SectionHeading::Server { name }), build_entries(list, &cmp_recent)));
            }
        }
    }

    specs.push(Spec::sessions("archived", SectionKind::Archived, Some(SectionHeading::Archived), archived_entries));
    specs.push(Spec::sessions("working", SectionKind::Working, Some(SectionHeading::Running), build_entries(shelf_list, &cmp_started)));

    let make_session_row = |idx: usize, depth: usize, more: Vec<SubagentMore>| -> Row {
        let s = &input.sessions[idx];
        Row::Session(SessionRow {
            session: Rc::clone(s),
            status: status_of(idx, s),
            depth,
            pinned: pin_set.contains(&*s.key),
            selected: selected_key == Some(s.key.as_ref()),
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
    requests: &FxHashMap<usize, FamilyRequest>,
    status_of: &dyn Fn(usize, &NavSession) -> Status,
    make_session_row: &dyn Fn(usize, usize, Vec<SubagentMore>) -> Row,
) -> Section {
    let collapsible = item.heading.is_some();
    let collapsed = collapsible && input.collapsed.contains(&item.id);
    let selected_key = input.selected.as_deref();
    let vhdr_key = format!("nav-vhdr-{}", item.id);
    let vmore_key = format!("nav-vmore-{}", item.id);
    let (more, rows, hidden_mark, unread, read, running) = match item.entries {
        SpecEntries::Drafts(drafts) => {
            let rows = drafts.into_iter().filter(|d| !collapsed || d.selected).map(Row::Draft).collect();
            (0, rows, None, Vec::new(), Vec::new(), 0)
        }
        SpecEntries::Sessions(entries) => {
            let total = entries.len();
            let (mut unread, mut read, mut running) = (Vec::new(), Vec::new(), 0usize);
            for e in &entries {
                let s = &input.sessions[e.idx];
                match status_of(e.idx, s) {
                    Status::Unread | Status::Failed => unread.push((s.server.clone(), s.id.clone())),
                    Status::Idle => read.push((s.server.clone(), s.id.clone())),
                    Status::Working => running += 1,
                    Status::Approval | Status::Question => {}
                }
            }
            let is_forced = |idx: usize, s: &NavSession| {
                selected_key == Some(s.key.as_ref()) || requests.contains_key(&idx) || status_of(idx, s) == Status::Working
            };
            let mut keep = vec![false; total];
            if collapsed {
                for (pos, e) in entries.iter().enumerate() {
                    keep[pos] = selected_key == Some(input.sessions[e.idx].key.as_ref());
                }
            } else if matches!(item.kind, SectionKind::Group | SectionKind::Main)
                && let Some(since) = section_since(&item.id, &entries, input, settings, &is_forced)
            {
                for (pos, e) in entries.iter().enumerate() {
                    let s = &input.sessions[e.idx];
                    if s.activity >= since || is_forced(e.idx, s) {
                        let mut cur = Some(pos);
                        while let Some(p) = cur {
                            if keep[p] { break; }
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
                            && input.expanded_subagents.contains(&*input.sessions[entries[ppos].idx].key)
                        {
                            keep[pos] = true;
                        }
                    }
                }
            } else {
                keep.fill(true);
            }

            let mut kept_count = 0usize;
            let mut hidden_mark = None;
            for (pos, e) in entries.iter().enumerate() {
                if keep[pos] {
                    kept_count += 1;
                } else if collapsed {
                    let st = status_of(e.idx, &input.sessions[e.idx]);
                    if requests.contains_key(&e.idx) {
                        hidden_mark = Some(HiddenMark::Attention);
                    } else if matches!(st, Status::Unread | Status::Failed) && hidden_mark != Some(HiddenMark::Attention) {
                        hidden_mark = Some(HiddenMark::Unread);
                    } else if st == Status::Working && hidden_mark.is_none() {
                        hidden_mark = Some(HiddenMark::Working);
                    }
                }
            }
            let mut rows = Vec::with_capacity(kept_count);
            for (pos, e) in entries.into_iter().enumerate() {
                if keep[pos] { rows.push(make_session_row(e.idx, e.depth, e.more)); }
            }
            (if collapsed { 0 } else { total - kept_count }, rows, hidden_mark, unread, read, running)
        }
    };
    Section { id: item.id, vhdr_key, vmore_key, kind: item.kind, heading: item.heading, collapsed, more, rows, hidden_mark, unread, read, running }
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
