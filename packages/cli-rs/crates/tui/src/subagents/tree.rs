//! The `Subagents` tab's rows: the family as one indented tree, folded and filtered, from metadata alone.

use std::collections::HashSet;

use opencode_api::generated::{JobCodeMode, SessionInfo};
use opencode_store::State;

use super::{Family, Glyph, Names};
use crate::prelude::*;

/// A popup row's identity, which the selection, folds and arming follow across rebuilds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Key {
    Session(SessionID),
    Shell(String),
    Job(String),
    /// A terminal, or the `+ New terminal` row.
    Terminal(Option<String>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Tone {
    #[default]
    Muted,
    Warning,
    Error,
}

/// One popup row, whatever the tab.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Row {
    pub key: Option<Key>,
    pub depth: usize,
    /// `Some(open)` when the row has children to fold. The indent shows them; folded, the badge counts them.
    pub fold: Option<bool>,
    pub glyph: Option<Glyph>,
    /// A job's kind (`Script`, `Image`, `Video`), shown padded on the left while the Jobs tab mixes kinds.
    pub kind: Option<&'static str>,
    pub title: String,
    /// Inline detail right after the title (an image job's model), muted and truncated with it.
    pub detail: Option<String>,
    /// Live progress text (percent, message, or phase), shown muted before the elapsed clock.
    pub progress: Option<String>,
    /// The model and variant, shown muted on the right where the row is wide.
    pub model: Option<String>,
    /// A live clock's start, in milliseconds; the badge counts from it.
    pub clock: Option<f64>,
    /// Shown while a filter flattens the tree.
    pub parent: Option<String>,
    /// Formatted session spend (`$0.45`), shown before the badge when positive (muted, or focused foreground).
    pub cost: Option<String>,
    pub badge: String,
    pub tone: Tone,
    /// The viewed session or the shown terminal: the subtle `▪` the model picker gives its current item.
    pub current: bool,
    /// Sessions working below it, which the stop takes along.
    pub below: usize,
    /// It works itself, whatever its glyph says: an ask shows over the work it interrupts.
    pub working: bool,
}

impl Row {
    pub fn stoppable(&self) -> bool {
        self.working || self.below > 0
    }
}

/// What the tree lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Show {
    /// What works or asks, and the way to the viewed session.
    #[default]
    Active,
    /// Failed sessions and the way to them, newest first.
    Failed,
    All,
}

/// How the tree is drawn: what is folded, what shows, the filter, and the catalog's model names.
pub(super) struct Tree<'a> {
    pub folded: &'a HashSet<Key>,
    pub show: Show,
    pub filter: Option<&'a str>,
    pub names: &'a Names,
}

pub(super) struct Built {
    pub rows: Vec<Row>,
    /// The family's failed sessions, whatever shows.
    pub failed: usize,
    /// Sessions working in the family, for the children worth listing once.
    pub working: Vec<SessionID>,
}

/// What one session contributes to its row and its ancestors' rows.
#[derive(Clone, Copy)]
struct Facts {
    glyph: Glyph,
    working: bool,
    /// Itself or any session below works or asks.
    active: bool,
    /// The strongest ask in its subtree, itself included: a permission over a question.
    attention: Option<Glyph>,
    /// Itself or any session below failed.
    failed: bool,
    /// Sessions working below it, at any depth (`N agents`).
    below: usize,
    /// When it or anything below last settled or changed, for the newest-first failed view.
    recent: f64,
}

/// The order rows take at a level: asks first, then what works, oldest first, then what settled, newest first.
fn order(created: f64, active: bool, asking: bool, recent: f64) -> (bool, bool, i64) {
    (!asking, !active, if active { created as i64 } else { -(recent as i64) })
}

fn strongest(one: Option<Glyph>, other: Option<Glyph>) -> Option<Glyph> {
    match (one, other) {
        (Some(Glyph::Permission), _) | (_, None) => one,
        (_, Some(found)) => Some(found),
    }
}

fn sort_key(show: Show, created: f64, active: bool, asking: bool, recent: f64) -> (bool, bool, i64) {
    match show {
        // Newest first.
        Show::Failed => (false, false, -(recent as i64)),
        _ => order(created, active, asking, recent),
    }
}

fn script_summary(children: impl IntoIterator<Item = Facts>, started: f64) -> (Option<Glyph>, usize, f64) {
    children.into_iter().fold((None, 0, started), |(attention, below, recent), child| {
        (
            strongest(attention, child.attention),
            below + child.below + usize::from(child.working),
            recent.max(child.recent),
        )
    })
}

/// How many sessions below the family's root work, idle open, or ask, plus running scripts across the family. With
/// none, the popup opens on every row, newest first, rather than on an empty active view.
pub(super) fn active(state: &State, session: &SessionID) -> usize {
    let family = Family::read(state, session);
    let asking = |id: &str| !state.permissions(id).is_empty() || !state.forms(id, None).is_empty();
    let members = family.subtree(family.root);
    let sessions = members
        .iter()
        .filter(|id| {
            family.working(state, id)
                || asking(id)
                || state.session(**id).is_some_and(|info| family.glyph(state, info) == Glyph::Idle)
        })
        .count();
    let scripts: usize = std::iter::once(family.root).chain(members).map(|id| family.scripts(id).len()).sum();
    sessions + scripts
}

pub(super) fn build(state: &State, session: &SessionID, tree: &Tree<'_>) -> Built {
    let family = Family::read(state, session);
    let mut facts: HashMap<&str, Facts> = HashMap::new();
    fill(state, &family, family.root, &mut facts, &mut HashSet::new());
    let members = family.subtree(family.root);
    let failed = members.iter().filter(|id| facts.get(**id).is_some_and(|facts| facts.glyph == Glyph::Failed)).count();
    let working = members
        .iter()
        .filter(|id| facts.get(**id).is_some_and(|facts| facts.working))
        .map(|id| SessionID((*id).to_owned()))
        .collect();
    let mut rows = Vec::new();
    if let Some(query) = tree.filter.map(str::trim).filter(|query| !query.is_empty()) {
        let query = query.to_lowercase();
        let mut matched: Vec<((bool, bool, i64), Row)> = Vec::new();
        for id in &members {
            let (Some(info), Some(facts)) = (state.session(*id), facts.get(*id)) else { continue };
            let hit = match query.as_str() {
                "!" => facts.glyph.attention(),
                "✕" | "x" | "failed" => facts.glyph == Glyph::Failed,
                _ => format!("{} {}", super::agent(info), super::title(info)).to_lowercase().contains(&query),
            };
            if hit {
                let parent = info.parent_id.as_ref().and_then(|parent| state.session(parent));
                let key = order(info.time.created, facts.active, facts.attention.is_some(), facts.recent);
                matched.push((
                    key,
                    Row {
                        parent: parent.filter(|parent| parent.parent_id.is_some()).map(super::title),
                        ..session_row(info, facts, state.cost(id), 0, None, *id == session.as_str(), tree.names)
                    },
                ));
            }
        }
        for owner in std::iter::once(family.root).chain(members.iter().copied()) {
            let parent = state.session(owner).filter(|info| info.parent_id.is_some()).map(super::title);
            for job in family.scripts(owner) {
                let (attention, below, recent) = script_summary(
                    family.children(owner).iter().filter_map(|child| {
                        let same =
                            super::marker(child).and_then(|marker| marker.run).as_deref() == Some(job.id.as_str());
                        same.then(|| facts.get(child.id.as_str()).copied()).flatten()
                    }),
                    job.time.started,
                );
                let title = super::popup::script_row_title(state, &job.session_id, job);
                let hit = match query.as_str() {
                    "!" => attention.is_some(),
                    "✕" | "x" | "failed" => false,
                    _ => format!("script {title}").to_lowercase().contains(&query),
                };
                if hit {
                    let key = order(job.time.started, true, attention.is_some(), recent);
                    matched.push((
                        key,
                        Row { parent: parent.clone(), ..script_row(job, title, 0, None, attention, below) },
                    ));
                }
            }
        }
        matched.sort_by_key(|(key, _)| *key);
        rows.extend(matched.into_iter().map(|(_, row)| row));
        return Built { rows, failed, working };
    }
    let viewing: HashSet<&str> = std::iter::once(session.as_str())
        .chain(super::ancestors(state, session).into_iter().map(|info| info.id.as_str()))
        .collect();
    let cx = Level { state, family: &family, facts: &facts, session, viewing: &viewing, tree };
    level(&cx, family.root, 0, &mut rows, &mut HashSet::new());
    Built { rows, failed, working }
}

/// Post-order facts for `id` and everything below it; a `parentID` cycle ends the walk.
fn fill<'a>(
    state: &State,
    family: &Family<'a>,
    id: &'a str,
    facts: &mut HashMap<&'a str, Facts>,
    seen: &mut HashSet<&'a str>,
) -> Option<Facts> {
    if !seen.insert(id) {
        return facts.get(id).copied();
    }
    let info = state.session(id);
    let own = info.map_or(Glyph::Done, |info| family.glyph(state, info));
    let mut out = Facts {
        glyph: own,
        working: own == Glyph::Working || family.working(state, id),
        active: false,
        attention: own.attention().then_some(own),
        failed: own == Glyph::Failed,
        below: 0,
        recent: info.map_or(0.0, |info| info.time.idle.unwrap_or(info.time.updated)),
    };
    for child in family.children(id) {
        let Some(child) = fill(state, family, child.id.as_str(), facts, seen) else { continue };
        out.below += child.below + usize::from(child.working);
        out.attention = strongest(out.attention, child.attention);
        out.failed |= child.failed;
        out.active |= child.active;
        out.recent = out.recent.max(child.recent);
    }
    out.active |= out.working || out.glyph == Glyph::Idle || out.attention.is_some();
    facts.insert(id, out);
    Some(out)
}

fn session_row(
    info: &SessionInfo,
    facts: &Facts,
    cost: f64,
    depth: usize,
    fold: Option<bool>,
    current: bool,
    names: &Names,
) -> Row {
    // An ancestor's glyph shows the strongest ask in its subtree; its badge, its own state and clock.
    let shown = facts.attention.unwrap_or(facts.glyph);
    let (badge, tone, clock) = match facts.glyph {
        Glyph::Permission => ("needs permission".to_owned(), Tone::Warning, None),
        Glyph::Question => ("has a question".to_owned(), Tone::Warning, None),
        Glyph::Failed => ("failed".to_owned(), Tone::Error, None),
        Glyph::Working => (String::new(), Tone::Muted, Some(super::started(info))),
        Glyph::Idle => ("idle".to_owned(), Tone::Muted, None),
        Glyph::Interrupted => ("stopped".to_owned(), Tone::Muted, None),
        Glyph::Done => (super::clock(super::worked(info) as f64), Tone::Muted, None),
    };
    Row {
        key: Some(Key::Session(info.id.clone())),
        depth,
        fold,
        glyph: Some(shown),
        kind: None,
        title: super::title(info),
        detail: None,
        progress: None,
        // The model's display name, and its variant as the prompt shows it, apart: `GPT 6 Astra · medium`.
        model: info.model.as_ref().map(|model| {
            let key = (model.provider_id.to_string(), model.id.clone());
            let name = names.get(&key).cloned().unwrap_or_else(|| model.id.clone());
            match super::variant(model) {
                Some(variant) => format!("{name} · {variant}"),
                None => name,
            }
        }),
        clock,
        parent: None,
        cost: (cost.is_finite() && cost > 0.0).then(|| crate::plugins::sidebar_context::money(cost)),
        badge,
        tone,
        current,
        below: facts.below,
        working: facts.working,
    }
}

fn script_row(
    job: &JobCodeMode,
    title: String,
    depth: usize,
    fold: Option<bool>,
    attention: Option<Glyph>,
    below: usize,
) -> Row {
    Row {
        key: Some(Key::Job(job.id.clone())),
        depth,
        fold,
        glyph: Some(attention.unwrap_or(Glyph::Working)),
        kind: Some("Script"),
        title,
        detail: None,
        progress: super::popup::job_progress(job.progress.as_ref()),
        model: None,
        clock: Some(job.time.started),
        parent: None,
        cost: None,
        badge: String::new(),
        tone: Tone::Muted,
        current: false,
        below,
        working: true,
    }
}

struct Level<'a, 'b> {
    state: &'b State,
    family: &'b Family<'a>,
    facts: &'b HashMap<&'a str, Facts>,
    session: &'b SessionID,
    viewing: &'b HashSet<&'b str>,
    tree: &'b Tree<'b>,
}

impl<'a> Level<'a, '_> {
    fn fact(&self, info: &SessionInfo) -> Option<Facts> {
        self.facts.get(info.id.as_str()).copied()
    }

    /// Active: what works or asks. Failed: what failed, and the way to it. All: everything. Every view keeps the way
    /// to the viewed session.
    fn shown(&self, info: &SessionInfo) -> bool {
        let Some(facts) = self.fact(info) else { return false };
        self.viewing.contains(info.id.as_str())
            || match self.tree.show {
                Show::Active => facts.active,
                Show::Failed => facts.failed,
                Show::All => true,
            }
    }

    fn unfolds(&self, info: &SessionInfo) -> bool {
        let id = info.id.as_str();
        self.family.children(id).iter().any(|child| self.shown(child))
            || (self.tree.show != Show::Failed && !self.family.scripts(id).is_empty())
    }

    /// Total shown descendants hidden beneath `id`, guarding against `parentID` cycles.
    fn hidden_descendants(&self, id: &'a str) -> usize {
        let mut visited: HashSet<&'a str> = HashSet::from([id]);
        let mut stack: Vec<&'a str> = vec![id];
        let mut count = 0;
        while let Some(current) = stack.pop() {
            for child in self.family.children(current) {
                let child_id = child.id.as_str();
                if visited.insert(child_id) && self.shown(child) {
                    count += 1;
                    stack.push(child_id);
                }
            }
        }
        count
    }
}

enum Entry<'a> {
    Session(&'a SessionInfo, Facts),
    Script {
        job: &'a JobCodeMode,
        shown: Vec<(&'a SessionInfo, Facts)>,
        attention: Option<Glyph>,
        below: usize,
        recent: f64,
    },
}

fn level<'a>(cx: &Level<'a, '_>, parent: &'a str, depth: usize, rows: &mut Vec<Row>, seen: &mut HashSet<&'a str>) {
    if !seen.insert(parent) {
        return;
    }
    let running_scripts = cx.family.scripts(parent);
    let mut bucketed: HashMap<&'a str, Vec<(&'a SessionInfo, Facts)>> = HashMap::new();
    let mut entries: Vec<Entry<'a>> = Vec::new();
    for info in cx.family.children(parent) {
        let Some(facts) = cx.fact(info) else { continue };
        let run = super::marker(info)
            .and_then(|marker| marker.run)
            .and_then(|run| running_scripts.iter().find(|job| job.id == run).map(|job| job.id.as_str()));
        if let Some(job_id) = run {
            bucketed.entry(job_id).or_default().push((info, facts));
        } else if cx.shown(info) {
            entries.push(Entry::Session(info, facts));
        }
    }
    for &job in running_scripts {
        let children = bucketed.remove(job.id.as_str()).unwrap_or_default();
        let failed = children.iter().any(|(_, facts)| facts.failed);
        let viewing = children.iter().any(|(info, _)| cx.viewing.contains(info.id.as_str()));
        let visible = viewing
            || match cx.tree.show {
                Show::Active | Show::All => true,
                Show::Failed => failed,
            };
        if !visible {
            continue;
        }
        let (_, below, recent) = script_summary(children.iter().map(|(_, facts)| *facts), job.time.started);
        let mut shown: Vec<(&'a SessionInfo, Facts)> =
            children.into_iter().filter(|(info, _)| cx.shown(info)).collect();
        let attention = shown.iter().fold(None, |acc, (_, facts)| strongest(acc, facts.attention));
        shown.sort_by_cached_key(|(info, facts)| {
            sort_key(cx.tree.show, info.time.created, facts.active, facts.attention.is_some(), facts.recent)
        });
        entries.push(Entry::Script { job, shown, attention, below, recent });
    }
    entries.sort_by_cached_key(|entry| match entry {
        Entry::Session(info, facts) => {
            sort_key(cx.tree.show, info.time.created, facts.active, facts.attention.is_some(), facts.recent)
        }
        Entry::Script { job, attention, recent, .. } => {
            sort_key(cx.tree.show, job.time.started, true, attention.is_some(), *recent)
        }
    });
    for entry in entries {
        match entry {
            Entry::Session(info, facts) => emit_session(cx, info, facts, depth, rows, seen),
            Entry::Script { job, shown, attention, below, .. } => {
                let key = Key::Job(job.id.clone());
                let fold = (!shown.is_empty()).then(|| !cx.tree.folded.contains(&key));
                let title = super::popup::script_row_title(cx.state, &job.session_id, job);
                let mut row = script_row(job, title, depth, fold, attention, below);
                if fold == Some(false) && attention.is_none() {
                    let hidden: usize = shown.iter().map(|(info, _)| 1 + cx.hidden_descendants(info.id.as_str())).sum();
                    (row.badge, row.tone, row.clock) =
                        (super::agents(if below > 0 { below } else { hidden }), Tone::Muted, None);
                }
                rows.push(row);
                if fold == Some(true) {
                    for (info, facts) in shown {
                        emit_session(cx, info, facts, depth + 1, rows, seen);
                    }
                }
            }
        }
    }
}

fn emit_session<'a>(
    cx: &Level<'a, '_>,
    info: &'a SessionInfo,
    facts: Facts,
    depth: usize,
    rows: &mut Vec<Row>,
    seen: &mut HashSet<&'a str>,
) {
    let id = info.id.as_str();
    let fold = cx.unfolds(info).then(|| !cx.tree.folded.contains(&Key::Session(info.id.clone())));
    let mut row =
        session_row(info, &facts, cx.state.cost(&info.id), depth, fold, info.id == *cx.session, cx.tree.names);
    // A folded branch counts what it hides, unless it asks itself: the agents working in it, else its rows.
    if fold == Some(false) && !facts.glyph.attention() {
        let hidden = match facts.below {
            0 => cx.hidden_descendants(id),
            below => below,
        };
        let scripts = cx.family.scripts(id).len();
        let label = if hidden == 0 && scripts > 0 {
            format!("{scripts} script{}", if scripts == 1 { "" } else { "s" })
        } else {
            super::agents(hidden)
        };
        (row.badge, row.tone, row.clock) = (label, Tone::Muted, None);
    }
    rows.push(row);
    if fold == Some(true) {
        level(cx, id, depth + 1, rows, seen);
    }
}
