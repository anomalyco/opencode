//! Pure projection engine for New navigation's Sessions list
//! (`packages/app/src/shell/navigation/view.ts`, `opencode#67793`).

pub(crate) mod dates;
mod family;
mod sections;

use std::cmp::Ordering;
use std::rc::Rc;

use opencode_feature_settings::new_navigation::{GroupBy, NavSection, NavigationSettings};
use rustc_hash::{FxHashMap, FxHashSet};

use super::groups::nav_key_in;
pub use super::model::*;
pub use super::source::collect_input;

use dates::{date_sectioner, date_windows};
use family::{family_requests, resolve_ancestors, running_subtree};
use sections::finish;
pub use sections::show_window_days;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Zone { Pinned, Archived, Active }

#[derive(Clone)]
struct SessionEntry {
    idx: usize,
    depth: usize,
    parent_pos: Option<usize>,
    subagents: Option<SubagentView>,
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
    running_below: &'a [bool],
    listed_below: &'a dyn Fn(usize) -> bool,
    cmp_recent: &'a dyn Fn(&usize, &usize) -> Ordering,
}

impl FlattenCtx<'_> {
    fn push_node(&self, cur: usize, depth: usize, parent_pos: Option<usize>, under_fold: bool, out: &mut Vec<SessionEntry>) {
        let pos = out.len();
        out.push(SessionEntry { idx: cur, depth, parent_pos, subagents: None, more: Vec::new() });
        let parent = &self.input.sessions[cur];
        let saved = self.input.subagents.get(&*parent.key);
        let Some(kids) = self.children.get(&cur) else {
            if !under_fold && saved.is_some() {
                out[pos].subagents = Some(SubagentView::FoldedAll);
            }
            return;
        };
        let view = saved.copied().unwrap_or_default();
        // A folded branch lists only paths to selection, requests needing input, and running
        // descendants (through idle ancestors); inactive siblings stay folded away. Sort only
        // those paths, even for a parent with hundreds of children.
        if under_fold || view.folded() {
            if !under_fold {
                out[pos].subagents = Some(if kids.iter().copied().any(self.listed_below) { view } else { SubagentView::FoldedAll });
            }
            let mut forced: Vec<_> = kids.iter().copied().filter(|&c| (self.listed_below)(c)).collect();
            forced.sort_unstable_by(self.cmp_recent);
            for child in forced {
                self.push_node(child, depth + 1, Some(pos), true, out);
            }
            return;
        }
        let mut all = kids.clone();
        all.sort_unstable_by(self.cmp_recent);
        let expanded = view == SubagentView::All;
        let filtered: Vec<usize> = all.iter().copied().filter(|&c| (self.listed_below)(c)).collect();
        // Directly running children still cap to the newest few behind View all (Electron's
        // three-running rule), but an idle ancestor of a running grandchild stays forced into
        // the preview so the running path is never capped out.
        let preview = cap_children(&filtered, |c| {
            let running_path = self.running_below.get(c).copied().unwrap_or(false)
                || self.input.sessions[c].running_children > 0;
            self.must_show[c] || (running_path && self.input.sessions[c].status != Status::Working)
        });
        let kept = if expanded { &all } else { &preview };
        if kept.is_empty() {
            // Finished children leave the preview, but remain reachable from their parent.
            out[pos].subagents = Some(SubagentView::FoldedAll);
            return;
        }
        out[pos].subagents = Some(view);
        for &child in kept {
            self.push_node(child, depth + 1, Some(pos), false, out);
        }
        if !preview.is_empty() && preview.len() < all.len() && let Some(last) = out.last_mut() {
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
        if self.children.is_empty() && self.input.subagents.is_empty() {
            return roots
                .into_iter()
                .map(|idx| SessionEntry { idx, depth: 0, parent_pos: None, subagents: None, more: Vec::new() })
                .collect();
        }
        let mut out = Vec::with_capacity(roots.len());
        for root in roots { self.push_node(root, 0, None, false, &mut out); }
        out
    }
}

pub fn project(input: &ViewInput, settings: &NavigationSettings) -> ListView {
    let enabled = settings.enabled;
    let show_subagents = settings.effective_subagents();
    let show_archived = settings.effective_archived();
    let pinned_on = settings.section_on(NavSection::Pinned);
    let needs_on = settings.section_on(NavSection::NeedsYou);
    let running_on = settings.section_on(NavSection::Running);
    let n = input.sessions.len();
    let requests = family_requests(&input.sessions, show_subagents);
    let needs_you = |idx: usize| requests.contains_key(&idx);
    let is_hidden = |s: &NavSession| s.hidden || super::hide::is_hidden_until_reply(s, s.hidden_at);
    let status_of = |idx: usize, s: &NavSession| requests.get(&idx).map_or(s.status, |r| r.kind);
    let listed = |s: &NavSession| show_subagents || s.parent_id.is_none();

    let need_by_key = show_subagents || !input.pins.is_empty();
    let by_key: FxHashMap<&str, usize> = if need_by_key {
        input.sessions.iter().enumerate().map(|(i, s)| (&*s.key, i)).collect()
    } else {
        FxHashMap::default()
    };

    let ancestors = if show_subagents {
        resolve_ancestors(&input.sessions, &by_key, &is_hidden)
    } else {
        Vec::new()
    };
    let eff_archived = |idx: usize, s: &NavSession| -> bool {
        if s.parent_id.is_none() || !show_subagents {
            s.archived
        } else {
            let anc = ancestors[idx];
            anc.archived || (anc.missing && s.archived)
        }
    };
    let eff_hidden = |idx: usize, s: &NavSession| -> bool {
        if s.parent_id.is_none() || !show_subagents {
            is_hidden(s)
        } else {
            is_hidden(s) || ancestors[idx].hidden
        }
    };
    let active = |idx: usize, s: &NavSession| -> bool {
        if needs_you(idx) {
            return true;
        }
        if show_subagents && s.parent_id.is_some() && ancestors[idx].missing {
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
        let orphan_subagent = show_subagents && s.parent_id.is_some() && ancestors[idx].missing;
        if is_listed && !orphan_subagent && (is_active || show_archived) {
            base_count += 1;
        }
        if !is_listed || (orphan_subagent && !is_sel && !needs_you(idx)) {
            zones.push(None);
            continue;
        }
        if !is_sel && !is_active && !show_archived {
            zones.push(None);
            continue;
        }
        let z = if pinned_on && pin_set.contains(&*s.key) && (is_active || is_sel) {
            Zone::Pinned
        } else if !is_active && show_archived && !orphan_subagent {
            Zone::Archived
        } else {
            Zone::Active
        };
        zones.push(Some(z));
    }

    let mut parent_idx: Vec<Option<usize>> = vec![None; n];
    let mut children: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
    if show_subagents {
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

    let must_show = family::must_show(input, &requests, &children);
    let running_below = if show_subagents { running_subtree(input, &children) } else { Vec::new() };
    let listed_below = |idx: usize| -> bool {
        let s = &input.sessions[idx];
        must_show[idx]
            || running_below.get(idx).copied().unwrap_or(false)
            || status_of(idx, s) == Status::Working
            || s.running_children > 0
    };

    let flatten = FlattenCtx {
        input,
        children: &children,
        must_show: &must_show,
        running_below: &running_below,
        listed_below: &listed_below,
        cmp_recent: &cmp_recent,
    };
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
            let locally_hidden = show_subagents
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

    // Needs you holds only questions and approvals, so reading a finished session never moves it.
    let cmp_request = |&a: &usize, &b: &usize| match (requests.get(&a), requests.get(&b)) {
        (Some(ra), Some(rb)) => ra.since.cmp(&rb.since).then_with(|| input.sessions[a].key.cmp(&input.sessions[b].key)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => cmp_recent(&a, &b),
    };
    let mut body_sessions: Vec<usize> = Vec::with_capacity(placed.len());
    let (mut needs_list, mut shelf_list) = (Vec::new(), Vec::new());
    for &idx in &placed {
        match status_of(idx, &input.sessions[idx]) {
            Status::Approval | Status::Question if needs_on => needs_list.push(idx),
            Status::Working if running_on => shelf_list.push(idx),
            _ => body_sessions.push(idx),
        }
    }
    let needs_entries = build_entries(needs_list, &cmp_request);
    let shelf_entries = build_entries(shelf_list, &cmp_started);
    let surfaced_groups: FxHashSet<&str> = pinned_entries
        .iter()
        .chain(needs_entries.iter())
        .chain(shelf_entries.iter())
        .filter_map(|e| input.groups.membership.get(&*input.sessions[e.idx].key).map(String::as_str))
        .collect();

    // Sessions gets a Recent heading once a section with rows sits above it, so its rows don't
    // read as part of that section.
    let shown = settings.shown_sections();
    let running_inline = !settings.effective_running_at_bottom();
    let recent_heading = enabled
        && shown.iter().take_while(|&&id| id != NavSection::Sessions).any(|&id| match id {
            NavSection::Pinned => !pinned_entries.is_empty(),
            NavSection::NeedsYou => !needs_entries.is_empty(),
            NavSection::Running => running_inline && !shelf_entries.is_empty(),
            NavSection::Archived => !archived_entries.is_empty(),
            NavSection::Sessions => false,
        });
    let mut pinned_spec = Some(Spec::sessions("pinned", SectionKind::Pinned, enabled.then_some(SectionHeading::Pinned), pinned_entries));
    let mut needs_spec = Some(Spec::sessions(
        "status:needs-you",
        SectionKind::Group,
        Some(SectionHeading::Status(StatusBucket::NeedsYou)),
        needs_entries,
    ));
    let mut specs = Vec::new();

    // User-created manual groups always show first, regardless of GroupBy (`model.ts:12`, `opencode#67795`).
    let group_ids: FxHashSet<&str> = input.groups.groups.iter().map(|g| g.id.as_str()).collect();
    for g in &input.groups.groups {
        let mut members: Vec<usize> = body_sessions.iter().copied()
            .filter(|&idx| input.groups.membership.get(&*input.sessions[idx].key).map(String::as_str) == Some(g.id.as_str()))
            .collect();
        members.sort_unstable_by(&cmp_manual);
        specs.push(Spec::sessions(format!("group:{}", g.id), SectionKind::Group, Some(SectionHeading::Group(g.clone())), flatten.flatten_roots(members)));
    }
    let ungrouped = |idx: usize| input.groups.membership.get(&*input.sessions[idx].key).is_none_or(|gid| !group_ids.contains(gid.as_str()));
    let ungrouped_sessions: Vec<usize> = if group_ids.is_empty() {
        body_sessions
    } else {
        body_sessions.into_iter().filter(|&idx| ungrouped(idx)).collect()
    };

    match settings.effective_group_by(input.servers.len()) {
        GroupBy::None => {
            let heading = recent_heading.then_some(SectionHeading::Status(StatusBucket::Idle));
            specs.push(Spec::sessions("main", SectionKind::Main, heading, build_entries(ungrouped_sessions, &cmp_recent)));
        }
        GroupBy::Status => {
            // Enabled follows Electron's Status sections: Needs you holds only approval/question
            // requests (matching Alt+J), Running holds working sessions, and Recent holds
            // idle/unread/failed replies. Production/off keeps its existing failed/unread buckets.
            let (mut needs, mut run, mut idle) = (Vec::new(), Vec::new(), Vec::new());
            for idx in ungrouped_sessions {
                match status_of(idx, &input.sessions[idx]) {
                    Status::Approval | Status::Question => needs.push(idx),
                    Status::Working => run.push(idx),
                    Status::Failed | Status::Unread if enabled => idle.push(idx),
                    Status::Failed | Status::Unread => needs.push(idx),
                    Status::Idle => idle.push(idx),
                }
            }
            // Needs you: oldest waiting request first; production's failed/unread rows then newest first.
            needs.sort_unstable_by(|&a, &b| match (requests.get(&a), requests.get(&b)) {
                (Some(ra), Some(rb)) => ra.since.cmp(&rb.since).then_with(|| input.sessions[a].key.cmp(&input.sessions[b].key)),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => cmp_recent(&a, &b),
            });
            specs.push(Spec::sessions("status:needs-you", SectionKind::Group, Some(SectionHeading::Status(StatusBucket::NeedsYou)), flatten.flatten_roots(needs)));
            specs.push(Spec::sessions("status:running", SectionKind::Group, Some(SectionHeading::Status(StatusBucket::Running)), build_entries(run, &cmp_started)));
            specs.push(Spec::sessions("status:idle", SectionKind::Group, Some(SectionHeading::Status(StatusBucket::Idle)), build_entries(idle, &cmp_recent)));
        }
        GroupBy::Project => {
            struct ProjectBucket {
                rank: usize,
                server: Option<opencode_kit::servers::ServerKey>,
                project_id: Option<String>,
                name: String,
                list: Vec<usize>,
                shelf: Option<RunningLink>,
            }
            // Buckets borrow `(server, project)`: the section id, server key, owned project id and
            // name are built once per bucket (its first session) instead of once per session.
            let mut buckets: FxHashMap<Option<(&str, &str)>, ProjectBucket> = FxHashMap::default();
            // packages/app/src/shell/navigation/view.ts buckets only unshelved sessions. That
            // loses the project (and its menu) as soon as its last visible session starts.
            // Count shelved roots in tray order, but keep each row in just one place.
            let shelved = shelf_entries.iter().filter(|e| e.depth == 0 && input.sessions[e.idx].project_id.is_some() && ungrouped(e.idx));
            for (idx, on_shelf) in ungrouped_sessions.into_iter().map(|i| (i, false)).chain(shelved.map(|e| (e.idx, true))) {
                let s = &input.sessions[idx];
                let pid = s.project_id.as_deref();
                let bucket = buckets
                    .entry(pid.map(|pid| (s.server.as_str(), pid)))
                    .or_insert_with(|| match pid {
                        Some(pid) => {
                            let name = input.projects.iter().find(|p| p.server == s.server && &*p.id == pid)
                                .map_or_else(|| s.project_name.to_string(), |p| p.name.to_string());
                            ProjectBucket { rank: 0, server: Some(s.server.clone()), project_id: Some(pid.to_owned()), name, list: Vec::new(), shelf: None }
                        }
                        None => ProjectBucket { rank: 1, server: None, project_id: None, name: String::new(), list: Vec::new(), shelf: None },
                    });
                if on_shelf {
                    bucket.shelf.get_or_insert_with(|| RunningLink { first_uid: s.uid.clone(), count: 0 }).count += 1;
                } else {
                    bucket.list.push(idx);
                }
            }
            let mut ordered: Vec<(String, ProjectBucket)> = buckets
                .into_iter()
                .map(|(key, bucket)| {
                    let id = match key {
                        Some((server, pid)) => format!("project:{server}\0{pid}"),
                        None => "project:none".to_owned(),
                    };
                    (id, bucket)
                })
                .collect();
            ordered.sort_unstable_by(|a, b| a.1.rank.cmp(&b.1.rank).then_with(|| rune::text::compare_names(&a.1.name, &b.1.name)).then_with(|| a.0.cmp(&b.0)));
            for (id, b) in ordered {
                let heading = SectionHeading::Project { server: b.server, project_id: b.project_id, name: b.name, shelf: b.shelf };
                specs.push(Spec::sessions(id, SectionKind::Group, Some(heading), build_entries(b.list, &cmp_recent)));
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
        GroupBy::Date => {
            let section_of = date_sectioner(input.now, opencode_i18n::date::week_start());
            let mut lists: [Vec<usize>; 6] = Default::default();
            for idx in ungrouped_sessions {
                lists[section_of(input.sessions[idx].activity) as usize].push(idx);
            }
            for (date, list) in DateSection::ALL.into_iter().zip(lists) {
                let heading = Some(SectionHeading::Date(date));
                specs.push(Spec::sessions(format!("date:{}", date.id()), SectionKind::Group, heading, build_entries(list, &cmp_recent)));
            }
        }
    }

    let mut session_specs = Some(specs);
    let mut archived_spec = Some(Spec::sessions("archived", SectionKind::Archived, Some(SectionHeading::Archived), archived_entries));
    let mut working_spec = Some(Spec::sessions("working", SectionKind::Working, Some(SectionHeading::Running), shelf_entries));
    let mut specs = vec![Spec { id: "drafts".into(), kind: SectionKind::Drafts, heading: None, entries: SpecEntries::Drafts(draft_rows) }];
    for id in shown {
        match id {
            NavSection::Pinned => specs.extend(pinned_spec.take()),
            NavSection::NeedsYou => specs.extend(needs_spec.take()),
            NavSection::Sessions => specs.extend(session_specs.take().into_iter().flatten()),
            NavSection::Running => specs.extend(working_spec.take()),
            NavSection::Archived => specs.extend(archived_spec.take()),
        }
    }

    let make_session_row = |entry: SessionEntry| -> Row {
        let idx = entry.idx;
        let s = &input.sessions[idx];
        let archived = zones[idx] == Some(Zone::Archived);
        Row::Session(SessionRow {
            session: Rc::clone(s),
            status: status_of(idx, s),
            depth: entry.depth,
            subagents: entry.subagents,
            pinned: pin_set.contains(&*s.key),
            selected: selected_key == Some(s.key.as_ref()),
            archived,
            surfaced: needs_you(idx) && (eff_archived(idx, s) || eff_hidden(idx, s)),
            hidden_until_reply: !eff_archived(idx, s) && super::hide::is_hidden_until_reply(s, s.hidden_at),
            more: entry.more,
        })
    };

    let is_forced = |idx: usize, s: &NavSession| {
        selected_key == Some(s.key.as_ref()) || requests.contains_key(&idx) || status_of(idx, s) == Status::Working
    };
    let dates = date_windows(&specs, input, settings, &is_forced);
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Content {
        Empty,
        Older,
        InWindow,
    }
    let mut finished = Vec::with_capacity(specs.len());
    for item in specs {
        let empty = item.entries.is_empty();
        if empty && !matches!(item.heading, Some(SectionHeading::Group(_) | SectionHeading::Project { shelf: Some(_), .. })) {
            continue;
        }
        // A date section outside Show's window lists only what must show, and drops out when that's nothing.
        // Check `in_window` rather than rendered rows: a collapsed section keeps only the selected row, so
        // a hidden forced row leaves `rows` empty while its header and hidden mark must stay visible.
        let date = dates.get(&item.id).copied();
        let (section, in_window) = finish(item, input, settings, date, &requests, &status_of, &make_session_row);
        if date.is_some_and(|d| !d.open) && !in_window {
            continue;
        }
        let content = if empty { Content::Empty } else if in_window { Content::InWindow } else { Content::Older };
        finished.push((section, content));
    }
    // Under a time-window filter, any project, server, or manual group with nothing inside Show's
    // window drops out (and projects get no Show more), unless no group or main section would keep
    // a row; then they stay with Show more so older sessions stay reachable (`view.ts`,
    // `opencode#69404`). Keep manual groups whose assigned sessions are currently surfaced in
    // Pinned or the Running shelf so newly created/assigned groups stay visible.
    let windowed = show_window_days(settings).is_some();
    let headed = |sec: &Section| match &sec.heading {
        Some(SectionHeading::Project { .. } | SectionHeading::Server { .. }) => true,
        Some(SectionHeading::Group(g)) => windowed && !surfaced_groups.contains(g.id.as_str()),
        _ => false,
    };
    let has_window_rows = finished
        .iter()
        .any(|(sec, content)| matches!(sec.kind, SectionKind::Group | SectionKind::Main) && *content == Content::InWindow);
    let sections: Vec<Rc<Section>> = finished
        .into_iter()
        .filter_map(|(mut sec, content)| {
            let keep = !has_window_rows || content == Content::InWindow || !headed(&sec);
            if let Some(SectionHeading::Project { shelf, .. }) = &mut sec.heading {
                // An ordinary, even collapsed, section wins over the shortcut. Preserve Show more
                // when the whole list is outside the window and older rows are still reachable.
                if has_window_rows {
                    sec.more = 0;
                }
                if keep && content != Content::Empty {
                    *shelf = None;
                } else if shelf.is_some() {
                    return Some(Rc::new(sec));
                }
            }
            keep.then(|| Rc::new(sec))
        })
        .collect();
    let total_rows: usize = sections.iter().map(|sec| sec.rows.len()).sum();
    let mut order = Vec::with_capacity(total_rows);
    for sec in &sections {
        for r in &sec.rows {
            order.push(r.uid().to_owned());
        }
    }
    let empty = base_count == 0 && input.drafts.is_empty();
    let shelf_idx = (!empty).then(|| sections.iter().position(|sec| sec.kind == SectionKind::Working)).flatten();
    let (lines_inline, lines_shelf) = if empty {
        let empty_lines: Rc<[NavLine]> = Rc::from([]);
        ((Rc::clone(&empty_lines), 0), (empty_lines, 0))
    } else {
        let inline = build_lines(&sections, false, enabled);
        let shelf = if shelf_idx.is_some() { build_lines(&sections, true, enabled) } else { (Rc::clone(&inline.0), inline.1) };
        (inline, shelf)
    };
    let pinned_idx = if enabled {
        None
    } else {
        sections.iter().position(|sec| sec.kind == SectionKind::Pinned && !sec.rows.is_empty())
    };
    ListView { sections, order: Rc::from(order), empty, lines_inline, lines_shelf, shelf_idx, pinned_idx }
}

fn build_lines(sections: &[Rc<Section>], skip_working: bool, enabled: bool) -> (Rc<[NavLine]>, u64) {
    let mut lines = Vec::new();
    for (sec_idx, sec) in sections.iter().enumerate() {
        if (skip_working && sec.kind == SectionKind::Working) || (!enabled && sec.kind == SectionKind::Pinned) {
            continue;
        }
        if sec.heading.is_some() {
            lines.push(NavLine::Header { sec: sec_idx as u32 });
        }
        let size = sec.rows.len() as u32;
        lines.extend((0..size).map(|row| NavLine::Row { sec: sec_idx as u32, row, pos: row + 1, size }));
        if sec.more > 0 {
            lines.push(NavLine::More { sec: sec_idx as u32 });
        }
    }
    let version = compute_lines_version(sections, &lines);
    (Rc::from(lines), version)
}

fn compute_lines_version(sections: &[Rc<Section>], lines: &[NavLine]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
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
            NavLine::More { .. } => 2u8.hash(&mut h),
        }
        super::model::emit_section_line_vkey(sections, line, &mut |k| k.hash(&mut h));
    }
    h.finish()
}

/// Fast-path selection update for [`ListView`] when only `selected` changed and neither the old
/// nor new selected row can alter section collapse reveal, Show window membership, archived/hidden
/// visibility, or subagent branch folding. Returns `None` to fall back cleanly to full [`project`].
pub(super) fn try_patch_selection(
    prev_list: &ListView,
    prev_input: &ViewInput,
    settings: &NavigationSettings,
    next_selected: Option<&str>,
) -> Option<ListView> {
    let prev_selected = prev_input.selected.as_deref();
    if prev_selected == next_selected {
        return Some(ListView {
            sections: prev_list.sections.clone(),
            order: Rc::clone(&prev_list.order),
            empty: prev_list.empty,
            lines_inline: (Rc::clone(&prev_list.lines_inline.0), prev_list.lines_inline.1),
            lines_shelf: (Rc::clone(&prev_list.lines_shelf.0), prev_list.lines_shelf.1),
            shelf_idx: prev_list.shelf_idx,
            pinned_idx: prev_list.pinned_idx,
        });
    }
    const DAY_MS: i64 = 24 * 60 * 60 * 1000;
    let base_cutoff = show_window_days(settings).map(|d| prev_input.now.saturating_sub(d.saturating_mul(DAY_MS)));
    let locate_safe = |key: &str| -> Option<(usize, usize)> {
        for (si, sec) in prev_list.sections.iter().enumerate() {
            for (ri, r) in sec.rows.iter().enumerate() {
                match r {
                    Row::Draft(d) if &*d.draft.key == key => {
                        return (!sec.collapsed).then_some((si, ri));
                    }
                    Row::Session(sr) if &*sr.session.key == key => {
                        if sec.collapsed
                            || sr.archived
                            || sr.session.archived
                            || sr.session.hidden
                            || sr.hidden_until_reply
                            || sr.session.parent_id.is_some()
                            || sr.subagents.is_some()
                        {
                            return None;
                        }
                        if matches!(sec.kind, SectionKind::Group | SectionKind::Main)
                            && base_cutoff.is_some_and(|cutoff| sr.session.activity < cutoff)
                        {
                            return None;
                        }
                        return Some((si, ri));
                    }
                    _ => {}
                }
            }
        }
        None
    };
    let old_loc = match prev_selected { Some(k) => Some(locate_safe(k)?), None => None };
    let new_loc = match next_selected { Some(k) => Some(locate_safe(k)?), None => None };
    let mut sections = prev_list.sections.clone();
    if let Some((si, ri)) = old_loc {
        match &mut Rc::make_mut(&mut sections[si]).rows[ri] {
            Row::Draft(d) => d.selected = false,
            Row::Session(sr) => sr.selected = false,
        }
    }
    if let Some((si, ri)) = new_loc {
        match &mut Rc::make_mut(&mut sections[si]).rows[ri] {
            Row::Draft(d) => d.selected = true,
            Row::Session(sr) => sr.selected = true,
        }
    }
    Some(ListView {
        sections,
        order: Rc::clone(&prev_list.order),
        empty: prev_list.empty,
        lines_inline: (Rc::clone(&prev_list.lines_inline.0), prev_list.lines_inline.1),
        lines_shelf: (Rc::clone(&prev_list.lines_shelf.0), prev_list.lines_shelf.1),
        shelf_idx: prev_list.shelf_idx,
        pinned_idx: prev_list.pinned_idx,
    })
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
