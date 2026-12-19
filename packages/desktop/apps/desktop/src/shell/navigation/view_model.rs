//! Pure projection engine for New navigation's Sessions list
//! (`packages/app/src/shell/navigation/view.ts`, `opencode#67793`).

pub(crate) mod dates;
mod family;
mod sections;

use std::cmp::Ordering;
use std::rc::Rc;

use opencode_feature_settings::new_navigation::{GroupBy, NavigationSettings};
use opencode_kit::servers::ServerKey;
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};

use super::nav_key_in;
pub use super::model::*;
pub use super::source::collect_input;

use dates::date_sectioner;
use family::{family_requests, resolve_ancestors};
use sections::finish;

/// Group by Project's group of sessions in no project.
pub(crate) const NO_PROJECT: &str = "project:none";

/// The Hidden section's id. It starts folded, so in `ViewInput::collapsed` it means opened.
pub(crate) const HIDDEN: &str = "hidden";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Zone { Pinned, Hidden, Active }

#[derive(Clone)]
struct SessionEntry {
    idx: usize,
    depth: usize,
    subagents: Option<SubagentView>,
    more: Vec<SubagentMore>,
}

enum SpecEntries {
    Drafts(Vec<DraftRow>),
    Sessions(Vec<SessionEntry>),
    DraftsAndSessions { drafts: Vec<DraftRow>, sessions: Vec<SessionEntry> },
}

impl SpecEntries {
    fn is_empty(&self) -> bool {
        match self {
            Self::Drafts(v) => v.is_empty(),
            Self::Sessions(v) => v.is_empty(),
            Self::DraftsAndSessions { drafts, sessions } => drafts.is_empty() && sessions.is_empty(),
        }
    }
}

struct ProjectDraftBucket {
    server: ServerKey,
    project_id: String,
    name: String,
    drafts: Vec<DraftRow>,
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
    fn push_node(&self, cur: usize, depth: usize, under_fold: bool, out: &mut Vec<SessionEntry>) {
        let pos = out.len();
        out.push(SessionEntry { idx: cur, depth, subagents: None, more: Vec::new() });
        let parent = &self.input.sessions[cur];
        let saved = self.input.subagents.get(&*parent.key);
        let Some(kids) = self.children.get(&cur) else {
            if !under_fold && saved.is_some() {
                out[pos].subagents = Some(SubagentView::FoldedAll);
            }
            return;
        };
        let view = saved.copied().unwrap_or_default();
        // A folded branch only lists paths to the selection and requests needing input.
        // Sort only those paths, even for a parent with hundreds of children.
        if under_fold || view.folded() {
            if !under_fold {
                out[pos].subagents = Some(if kids.iter().copied().any(self.listed_below) { view } else { SubagentView::FoldedAll });
            }
            let mut forced: Vec<_> = kids.iter().copied().filter(|&c| self.must_show[c]).collect();
            forced.sort_unstable_by(self.cmp_recent);
            for child in forced {
                self.push_node(child, depth + 1, true, out);
            }
            return;
        }
        let mut all = kids.clone();
        all.sort_unstable_by(self.cmp_recent);
        let expanded = view == SubagentView::All;
        let filtered: Vec<usize> = all.iter().copied().filter(|&c| (self.listed_below)(c)).collect();
        let preview = cap_children(&filtered, |c| self.must_show[c]);
        let kept = if expanded { &all } else { &preview };
        if kept.is_empty() {
            // Finished children leave the preview, but remain reachable from their parent.
            out[pos].subagents = Some(SubagentView::FoldedAll);
            return;
        }
        out[pos].subagents = Some(view);
        for &child in kept {
            self.push_node(child, depth + 1, false, out);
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
            return roots.into_iter().map(|idx| SessionEntry { idx, depth: 0, subagents: None, more: Vec::new() }).collect();
        }
        let mut out = Vec::with_capacity(roots.len());
        for root in roots { self.push_node(root, 0, false, &mut out); }
        out
    }
}

/// Projects `input` into the list, carrying each row's `epoch` over from `prev`, the list shown
/// before it. `dropped`: a pinned row was just let go after a drag, and lands where it was dropped.
pub fn project(input: &ViewInput, settings: &NavigationSettings, prev: Option<&ListView>, dropped: bool) -> ListView {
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
        // Hidden for any while (an hour to forever, or until reply): listed only in Hidden, at the
        // bottom. Server-archived sessions aren't read into the list, so they stay out.
        let in_hidden = !is_active && !orphan_subagent && eff_hidden(idx, s) && !eff_archived(idx, s);
        if is_listed && !orphan_subagent && (is_active || in_hidden) {
            base_count += 1;
        }
        if !is_listed || (orphan_subagent && !is_sel && !needs_you(idx)) {
            zones.push(None);
            continue;
        }
        if !is_sel && !is_active && !in_hidden {
            zones.push(None);
            continue;
        }
        let z = if in_hidden {
            Zone::Hidden
        } else if pin_set.contains(&*s.key) && (is_active || is_sel) {
            Zone::Pinned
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
            if (pz == Zone::Hidden) == (oz == Zone::Hidden) {
                parent_idx[idx] = Some(pidx);
                children.entry(pidx).or_default().push(idx);
            }
        }
    }

    let cmp_recent = |&a: &usize, &b: &usize| {
        let (sa, sb) = (&input.sessions[a], &input.sessions[b]);
        sb.activity.cmp(&sa.activity).then_with(|| sa.key.cmp(&sb.key))
    };
    let cmp_started = |&a: &usize, &b: &usize| {
        let (sa, sb) = (&input.sessions[a], &input.sessions[b]);
        sa.run_since.unwrap_or(i64::MAX).cmp(&sb.run_since.unwrap_or(i64::MAX)).then_with(|| sa.key.cmp(&sb.key))
    };

    let must_show = family::must_show(input, &requests, &children);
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
    let mut hidden_list: Vec<usize> = Vec::new();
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
            Some(Zone::Hidden) => hidden_list.push(idx),
            _ => {}
        }
    }

    let mut pinned_roots: Vec<usize> = Vec::new();
    let mut hidden_pins = Vec::new();
    for k in &input.pins {
        if let Some(&idx) = by_key.get(k.as_str()) {
            match zones[idx] {
                Some(Zone::Pinned) => pinned_roots.push(idx),
                Some(Zone::Hidden) => {
                    let s = &input.sessions[idx];
                    hidden_pins.push((s.server.clone(), s.id.clone()));
                }
                _ => {}
            }
        }
    }
    let pinned_entries = flatten.flatten_roots(pinned_roots);
    let hidden_entries = build_entries(hidden_list, &cmp_recent);

    let group_by = settings.group_by.effective(input.servers.len());
    let mut draft_rows = build_draft_rows(&input.drafts);
    let mut draft_buckets: FxHashMap<String, ProjectDraftBucket> = FxHashMap::default();
    let top_draft_rows = if group_by == GroupBy::Project {
        let mut top = Vec::new();
        for row in draft_rows.drain(..) {
            let project = row
                .draft
                .project_id
                .as_deref()
                .and_then(|pid| input.projects.iter().find(|p| p.server == row.draft.server && &*p.id == pid));
            if let (Some(pid), Some(project)) = (row.draft.project_id.as_deref(), project) {
                let id = format!("project:{}\0{}", row.draft.server.as_str(), pid);
                draft_buckets
                    .entry(id)
                    .or_insert_with(|| ProjectDraftBucket {
                        server: row.draft.server.clone(),
                        project_id: pid.to_owned(),
                        name: project.name.to_string(),
                        drafts: Vec::new(),
                    })
                    .drafts
                    .push(row);
            } else {
                top.push(row);
            }
        }
        top
    } else {
        std::mem::take(&mut draft_rows)
    };

    let mut body_sessions: Vec<usize> = Vec::with_capacity(placed.len());
    let mut shelf_list: Vec<usize> = Vec::new();
    for &idx in &placed {
        if settings.running_tray() && status_of(idx, &input.sessions[idx]) == Status::Working {
            shelf_list.push(idx);
        } else {
            body_sessions.push(idx);
        }
    }
    let shelf_entries = build_entries(shelf_list, &cmp_started);

    let mut specs = vec![
        Spec::sessions("pinned", SectionKind::Pinned, None, pinned_entries),
        Spec { id: "drafts".into(), kind: SectionKind::Drafts, heading: None, entries: SpecEntries::Drafts(top_draft_rows) },
    ];

    // A person's own sections sit right under the pins, above the automatic ones; a session in one
    // shows only there.
    if !input.user_sections.is_empty() {
        let in_user: FxHashMap<&str, usize> =
            input.user_sections.iter().enumerate().flat_map(|(i, u)| u.members.iter().map(move |m| (m.as_str(), i))).collect();
        let mut lists: Vec<Vec<usize>> = vec![Vec::new(); input.user_sections.len()];
        body_sessions.retain(|&idx| match in_user.get(&*input.sessions[idx].uid) {
            Some(&i) => {
                lists[i].push(idx);
                false
            }
            None => true,
        });
        for (u, list) in input.user_sections.iter().zip(lists) {
            let heading = SectionHeading::User { id: u.id.clone(), name: u.name.clone() };
            specs.push(Spec::sessions(crate::tabs::sections::sessions::list_id(&u.id), SectionKind::User, Some(heading), build_entries(list, &cmp_recent)));
        }
    }

    match group_by {
        GroupBy::None => specs.push(Spec::sessions(
            "main",
            SectionKind::Main,
            Some(SectionHeading::Status(StatusBucket::Idle)),
            build_entries(body_sessions, &cmp_recent),
        )),
        GroupBy::Status => {
            // Unread: waiting on an approval or answer, and (unless `needs_attention_only` is on)
            // failed or finished and not looked at yet.
            let (mut needs, mut run, mut idle) = (Vec::new(), Vec::new(), Vec::new());
            for idx in body_sessions {
                match status_of(idx, &input.sessions[idx]) {
                    Status::Approval | Status::Question => needs.push(idx),
                    Status::Failed | Status::Unread if !settings.needs_attention_only => needs.push(idx),
                    Status::Working => run.push(idx),
                    Status::Failed | Status::Unread | Status::Idle => idle.push(idx),
                }
            }
            // Questions, then approvals, then failed and unread, each newest first.
            let tier = |k: Status| if k == Status::Question { 0 } else { 1 };
            needs.sort_unstable_by(|&a, &b| match (requests.get(&a), requests.get(&b)) {
                (Some(ra), Some(rb)) => tier(ra.kind)
                    .cmp(&tier(rb.kind))
                    .then(rb.since.cmp(&ra.since))
                    .then_with(|| input.sessions[a].key.cmp(&input.sessions[b].key)),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => cmp_recent(&a, &b),
            });
            let needs_bucket = if settings.needs_attention_only {
                StatusBucket::NeedsAttention
            } else {
                StatusBucket::NeedsYou
            };
            specs.push(Spec::sessions("status:needs-you", SectionKind::Group, Some(SectionHeading::Status(needs_bucket)), flatten.flatten_roots(needs)));
            specs.push(Spec::sessions("status:running", SectionKind::Group, Some(SectionHeading::Status(StatusBucket::Running)), build_entries(run, &cmp_started)));
            specs.push(Spec::sessions("status:idle", SectionKind::Group, Some(SectionHeading::Status(StatusBucket::Idle)), build_entries(idle, &cmp_recent)));
        }
        GroupBy::Project => {
            struct ProjectBucket {
                rank: usize,
                server: Option<ServerKey>,
                project_id: Option<String>,
                name: String,
                list: Vec<usize>,
                drafts: Vec<DraftRow>,
                shelf: Option<RunningLink>,
            }
            // Buckets borrow `(server, project)`: the section id, server key, owned project id and
            // name are built once per bucket (its first session) instead of once per session.
            let mut buckets: FxHashMap<Option<(&str, &str)>, ProjectBucket> = FxHashMap::default();
            // packages/app/src/shell/navigation/view.ts buckets only unshelved sessions. That
            // loses the project (and its menu) as soon as its last visible session starts.
            // Count shelved roots in tray order, but keep each row in just one place.
            let shelved = shelf_entries.iter().filter(|e| e.depth == 0 && input.sessions[e.idx].project_id.is_some());
            for (idx, on_shelf) in body_sessions.into_iter().map(|i| (i, false)).chain(shelved.map(|e| (e.idx, true))) {
                let s = &input.sessions[idx];
                let pid = s.project_id.as_deref();
                let bucket = buckets
                    .entry(pid.map(|pid| (s.server.as_str(), pid)))
                    .or_insert_with(|| match pid {
                        Some(pid) => {
                            let name = input.projects.iter().find(|p| p.server == s.server && &*p.id == pid)
                                .map_or_else(|| s.project_name.to_string(), |p| p.name.to_string());
                            ProjectBucket { rank: 0, server: Some(s.server.clone()), project_id: Some(pid.to_owned()), name, list: Vec::new(), drafts: Vec::new(), shelf: None }
                        }
                        None => ProjectBucket { rank: 1, server: None, project_id: None, name: String::new(), list: Vec::new(), drafts: Vec::new(), shelf: None },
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
                        None => NO_PROJECT.to_owned(),
                    };
                    (id, bucket)
                })
                .collect();
            for (id, bucket) in draft_buckets {
                if let Some((_, existing)) = ordered.iter_mut().find(|(bucket_id, _)| *bucket_id == id) {
                    existing.drafts = bucket.drafts;
                } else {
                    ordered.push((
                        id,
                        ProjectBucket {
                            rank: 0,
                            server: Some(bucket.server),
                            project_id: Some(bucket.project_id),
                            name: bucket.name,
                            list: Vec::new(),
                            drafts: bucket.drafts,
                            shelf: None,
                        },
                    ));
                }
            }
            // Where they were dragged to (`group_drag`), then by name, no project last: a group
            // keeps its place as its sessions update. Manual's groups share the order, and its
            // no-project group is `GROUP` alone.
            let dragged: FxHashMap<&str, usize> = input.group_order.iter().enumerate().map(|(i, id)| (id.as_str(), i)).collect();
            let at = |id: &str| {
                let id = if id == NO_PROJECT { crate::tabs::sections::model::GROUP } else { id };
                dragged.get(id).copied().unwrap_or(usize::MAX)
            };
            let pinned = super::project_order::preferences();
            let pin_rank = |id: &str| u8::from(!pinned.pinned(id));
            ordered.sort_unstable_by(|a, b| {
                pin_rank(&a.0)
                    .cmp(&pin_rank(&b.0))
                    .then_with(|| at(&a.0).cmp(&at(&b.0)))
                    .then_with(|| a.1.rank.cmp(&b.1.rank))
                    .then_with(|| rune::text::compare_names(&a.1.name, &b.1.name))
                    .then_with(|| a.0.cmp(&b.0))
            });
            for (id, b) in ordered {
                let heading = SectionHeading::Project { server: b.server, project_id: b.project_id, name: b.name, shelf: b.shelf };
                let sessions = build_entries(b.list, &cmp_recent);
                let entries = match (b.drafts.is_empty(), sessions.is_empty()) {
                    (true, _) => SpecEntries::Sessions(sessions),
                    (false, true) => SpecEntries::Drafts(b.drafts),
                    (false, false) => SpecEntries::DraftsAndSessions { drafts: b.drafts, sessions },
                };
                specs.push(Spec { id, kind: SectionKind::Group, heading: Some(heading), entries });
            }
        }
        GroupBy::Server => {
            // Buckets borrow the server key: rank, name and section id are resolved once per server.
            let mut buckets: FxHashMap<&str, (usize, String, Vec<usize>)> = FxHashMap::default();
            for idx in body_sessions {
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
            for idx in body_sessions {
                lists[section_of(input.sessions[idx].activity) as usize].push(idx);
            }
            for (date, list) in DateSection::ALL.into_iter().zip(lists) {
                let heading = Some(SectionHeading::Date(date));
                specs.push(Spec::sessions(format!("date:{}", date.id()), SectionKind::Group, heading, build_entries(list, &cmp_recent)));
            }
        }
    }

    specs.push(Spec::sessions(HIDDEN, SectionKind::Hidden, Some(SectionHeading::Hidden), hidden_entries));
    specs.push(Spec::sessions("working", SectionKind::Working, Some(SectionHeading::Running), shelf_entries));

    let make_session_row = |entry: SessionEntry| -> Row {
        let idx = entry.idx;
        let s = &input.sessions[idx];
        Row::Session(SessionRow {
            session: Rc::clone(s),
            status: status_of(idx, s),
            depth: entry.depth,
            subagents: entry.subagents,
            pinned: pin_set.contains(&*s.key),
            archived: zones[idx] == Some(Zone::Hidden),
            hidden_until_reply: !eff_archived(idx, s) && super::hide::is_hidden_until_reply(s, s.hidden_at),
            more: entry.more,
            epoch: 0,
        })
    };

    let mut sections: Vec<Rc<Section>> = specs
        .into_iter()
        .filter_map(|item| {
            let empty = item.entries.is_empty();
            if empty && !matches!(item.heading, Some(SectionHeading::Project { shelf: Some(_), .. })) {
                return None;
            }
            let mut sec = finish(item, input, &requests, &status_of, &make_session_row);
            // An ordinary, even collapsed, section wins over the shortcut.
            if !empty && let Some(SectionHeading::Project { shelf, .. }) = &mut sec.heading {
                *shelf = None;
            }
            Some(Rc::new(sec))
        })
        .collect();
    if let Some(prev) = prev {
        carry_epochs(prev, &mut sections, dropped);
    }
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
        let inline = build_lines(&sections, false);
        let shelf = if shelf_idx.is_some() { build_lines(&sections, true) } else { (Rc::clone(&inline.0), inline.1) };
        (inline, shelf)
    };
    ListView { sections, order: Rc::from(order), empty, lines_inline, lines_shelf, shelf_idx, hidden_pins: Rc::from(hidden_pins) }
}

/// Carries each session row's `epoch` over from `prev` and bumps it on the rows that jumped
/// within their section (`row_motion::jumped`), as a row does when a reply sends it to the top.
/// A row changing section already mounts under a new key; a row that jumps gets one too, so
/// every move fades out of its old slot and into its new one while the rows it passed glide on
/// their slots. A pinned row let go after a drag (`dropped`) lands where it was dropped.
fn carry_epochs(prev: &ListView, sections: &mut [Rc<Section>], dropped: bool) {
    for sec in sections.iter_mut() {
        let Some(was) = prev.sections.iter().find(|p| p.id == sec.id) else { continue };
        // UIDs are unique per section, so an unchanged sequence has no jumps.
        if was.rows.len() == sec.rows.len() && was.rows.iter().zip(&sec.rows).all(|(a, b)| a.uid() == b.uid()) {
            if was.rows.iter().any(|r| matches!(r, Row::Session(sr) if sr.epoch != 0)) && let Some(sec) = Rc::get_mut(sec) {
                for (old, row) in was.rows.iter().zip(&mut sec.rows) {
                    let Row::Session(sr) = row else { continue };
                    let epoch = match old { Row::Session(o) => o.epoch, Row::Draft(_) => 0 };
                    if sr.epoch != epoch { sr.epoch = epoch; }
                }
            }
            continue;
        }
        let epochs: FxHashMap<&str, u32> =
            was.rows.iter().filter_map(|r| match r { Row::Session(sr) if sr.epoch != 0 => Some((sr.uid(), sr.epoch)), _ => None }).collect();
        let jumped: FxHashSet<&str> = if dropped && sec.kind == SectionKind::Pinned {
            FxHashSet::default()
        } else {
            let before: Vec<&str> = was.rows.iter().map(Row::uid).collect();
            let after: Vec<&str> = sec.rows.iter().map(Row::uid).collect();
            crate::view::sidebar::row_motion::jumped(&before, &after).into_iter().collect()
        };
        if epochs.is_empty() && jumped.is_empty() { continue; }
        let Some(sec) = Rc::get_mut(sec) else { continue };
        for row in &mut sec.rows {
            let Row::Session(sr) = row else { continue };
            let epoch = epochs.get(sr.uid()).copied().unwrap_or(0);
            sr.epoch = if jumped.contains(sr.uid()) { epoch.wrapping_add(1).max(1) } else { epoch };
        }
    }
}

fn build_lines(sections: &[Rc<Section>], skip_working: bool) -> (Rc<[NavLine]>, u64) {
    let cap: usize = sections.iter().filter(|s| !(skip_working && s.kind == SectionKind::Working)).map(|s| usize::from(s.heading.is_some()) + s.rows.len()).sum();
    let mut lines = Vec::with_capacity(cap);
    for (sec_idx, sec) in sections.iter().enumerate() {
        if skip_working && sec.kind == SectionKind::Working { continue; }
        if sec.heading.is_some() { lines.push(NavLine::Header { sec: sec_idx as u32 }); }
        let size = sec.rows.len() as u32;
        lines.extend((0..size).map(|row| NavLine::Row { sec: sec_idx as u32, row, pos: row + 1, size }));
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
        }
        super::model::emit_section_line_vkey(sections, line, &mut |k| k.hash(&mut h));
    }
    h.finish()
}

/// Fast-path selection update for [`ListView`] when only `selected` changed and neither the old
/// nor new selected row can alter section collapse reveal, archived/hidden visibility, or subagent
/// branch folding. Returns `None` to fall back cleanly to full [`project`].
pub(super) fn try_patch_selection(
    prev_list: &ListView,
    prev_input: &ViewInput,
    next_selected: Option<&str>,
) -> Option<ListView> {
    let prev_selected = prev_input.selected.as_deref();
    if prev_selected != next_selected {
        let is_safe = |key: &str| -> bool {
            for sec in &prev_list.sections {
                for r in &sec.rows {
                    match r {
                        Row::Draft(d) if &*d.draft.key == key => return !sec.collapsed,
                        Row::Session(sr) if &*sr.session.key == key => {
                            return !(sec.collapsed
                                || sr.archived
                                || sr.session.archived
                                || sr.session.hidden
                                || sr.hidden_until_reply
                                || sr.session.parent_id.is_some()
                                || sr.subagents.is_some());
                        }
                        _ => {}
                    }
                }
            }
            false
        };
        if prev_selected.is_some_and(|k| !is_safe(k)) || next_selected.is_some_and(|k| !is_safe(k)) {
            return None;
        }
    }
    Some(ListView {
        sections: prev_list.sections.clone(),
        order: Rc::clone(&prev_list.order),
        empty: prev_list.empty,
        lines_inline: (Rc::clone(&prev_list.lines_inline.0), prev_list.lines_inline.1),
        lines_shelf: (Rc::clone(&prev_list.lines_shelf.0), prev_list.lines_shelf.1),
        shelf_idx: prev_list.shelf_idx,
        hidden_pins: Rc::clone(&prev_list.hidden_pins),
    })
}

fn build_draft_rows(drafts: &[NavDraft]) -> Vec<DraftRow> {
    let mut drafts_sorted: Vec<&NavDraft> = drafts.iter().collect();
    drafts_sorted.sort_unstable_by_key(|&d| (std::cmp::Reverse(d.updated), std::ptr::from_ref(d).addr()));
    drafts_sorted
        .into_iter()
        .map(|d| DraftRow {
            uid: d.uid.to_string(),
            vkey: format!("nav-vdraft-{}", d.id),
            draft: d.clone(),
        })
        .collect()
}

/// Fast-path draft update for [`ListView`] when only `ViewInput.drafts` changed. Replaces the
/// `SectionKind::Drafts` section while sharing the remaining sections, and reuses `order`,
/// `lines_inline`, and `lines_shelf` in O(1) whenever draft row UIDs and virtual keys stay
/// identical (e.g. typing on line 1 of an active draft). Returns `None` when the `Drafts` section
/// appears, disappears, or breaks layout invariants so callers fall back cleanly to full [`project`].
pub(super) fn try_patch_drafts(prev_list: &ListView, next_drafts: &[NavDraft]) -> Option<ListView> {
    if prev_list.empty || next_drafts.is_empty() {
        return None;
    }
    let draft_idx = prev_list.sections.iter().position(|sec| sec.kind == SectionKind::Drafts)?;
    let prev_sec = &prev_list.sections[draft_idx];
    if prev_sec.id != "drafts"
        || prev_sec.heading.is_some()
        || prev_sec.collapsed
        || prev_sec.rows.is_empty()
        || !prev_sec.hidden_sessions.is_empty()
        || !prev_sec.unread.is_empty()
        || !prev_sec.read.is_empty()
    {
        return None;
    }
    let next_rows = build_draft_rows(next_drafts);
    let same_slots = prev_sec.rows.len() == next_rows.len()
        && prev_sec
            .rows
            .iter()
            .zip(&next_rows)
            .all(|(old, new)| matches!(old, Row::Draft(d) if d.uid == new.uid && d.vkey == new.vkey));
    let (prefix, tail) = if same_slots {
        (None, None)
    } else {
        let prefix_len: usize = prev_list.sections[..draft_idx].iter().map(|sec| sec.rows.len()).sum();
        (Some(prev_list.order.get(..prefix_len)?), Some(prev_list.order.get(prefix_len + prev_sec.rows.len()..)?))
    };
    let mut sections = prev_list.sections.clone();
    sections[draft_idx] = Rc::new(Section {
        id: prev_sec.id.clone(),
        vhdr_key: prev_sec.vhdr_key.clone(),
        kind: SectionKind::Drafts,
        heading: None,
        collapsible: false,
        collapsed: false,
        rows: next_rows.into_iter().map(Row::Draft).collect(),
        hidden_mark: None,
        hidden_sessions: Rc::clone(&prev_sec.hidden_sessions),
        unread: Rc::clone(&prev_sec.unread),
        read: Rc::clone(&prev_sec.read),
        running: 0,
    });
    let (order, lines_inline, lines_shelf) = if let (Some(prefix), Some(tail)) = (prefix, tail) {
        let mut next_order = Vec::with_capacity(prefix.len() + sections[draft_idx].rows.len() + tail.len());
        next_order.extend(prefix.iter().cloned());
        next_order.extend(sections[draft_idx].rows.iter().map(|r| r.uid().to_owned()));
        next_order.extend(tail.iter().cloned());
        let inline = build_lines(&sections, false);
        let shelf = if prev_list.shelf_idx.is_some() {
            build_lines(&sections, true)
        } else {
            (Rc::clone(&inline.0), inline.1)
        };
        (Rc::from(next_order), inline, shelf)
    } else {
        (
            Rc::clone(&prev_list.order),
            (Rc::clone(&prev_list.lines_inline.0), prev_list.lines_inline.1),
            (Rc::clone(&prev_list.lines_shelf.0), prev_list.lines_shelf.1),
        )
    };
    Some(ListView {
        sections,
        order,
        empty: false,
        lines_inline,
        lines_shelf,
        shelf_idx: prev_list.shelf_idx,
        hidden_pins: Rc::clone(&prev_list.hidden_pins),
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
