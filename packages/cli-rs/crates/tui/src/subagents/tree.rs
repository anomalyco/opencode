//! The `Subagents` tab's rows: the family as one indented tree, folded and filtered, from metadata alone.

use std::collections::HashSet;

use indexmap::IndexMap;

use opencode_api::generated::SessionInfo;
use opencode_store::State;

use super::{Family, Glyph, Names, marker};
use crate::prelude::*;

/// A popup row's identity, which the selection, folds and arming follow across rebuilds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Key {
    Session(SessionID),
    Script {
        parent: SessionID,
        run: String,
    },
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
    /// `Some(open)` when the row has children to fold.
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
    /// Sessions a stop of this row stops: itself, or a script's agents.
    pub stops: Vec<SessionID>,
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
    pub unfolded: &'a HashSet<Key>,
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
    /// Sessions working below it.
    below: usize,
    /// Direct children active themselves or below (`N working`).
    children: usize,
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

/// How many sessions below the family's root work or ask. With none, the popup opens on every row, newest first,
/// rather than on an empty active view.
pub(super) fn active(state: &State, session: &SessionID) -> usize {
    let family = Family::read(state, session);
    let asking = |id: &str| !state.permissions(id).is_empty() || !state.forms(id, None).is_empty();
    family.subtree(family.root).into_iter().filter(|id| family.working(state, id) || asking(id)).count()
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
        let mut found: Vec<(&SessionInfo, &Facts)> =
            members.iter().filter_map(|id| Some((state.session(*id)?, facts.get(*id)?))).collect();
        found.sort_by_cached_key(|(info, facts)| {
            order(info.time.created, facts.active, facts.attention.is_some(), facts.recent)
        });
        for (info, facts) in found {
            let id = info.id.as_str();
            let matched = match query.as_str() {
                "!" => facts.glyph.attention(),
                "✕" | "x" | "failed" => facts.glyph == Glyph::Failed,
                _ => format!("{} {}", super::agent(info), super::title(info)).to_lowercase().contains(&query),
            };
            if matched {
                let parent = info.parent_id.as_ref().and_then(|parent| state.session(parent));
                rows.push(Row {
                    parent: parent.filter(|parent| parent.parent_id.is_some()).map(super::title),
                    ..session_row(info, facts, state.cost(id), 0, None, id == session.as_str(), tree.names)
                });
            }
        }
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
        children: 0,
        recent: info.map_or(0.0, |info| info.time.idle.unwrap_or(info.time.updated)),
    };
    for child in family.children(id) {
        let Some(child) = fill(state, family, child.id.as_str(), facts, seen) else { continue };
        out.below += child.below + usize::from(child.working);
        out.attention = strongest(out.attention, child.attention);
        out.failed |= child.failed;
        out.active |= child.active;
        out.children += usize::from(child.active);
        out.recent = out.recent.max(child.recent);
    }
    out.active |= out.working || out.attention.is_some();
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
    // An ancestor shows the strongest ask in its subtree.
    let shown = facts.attention.unwrap_or(facts.glyph);
    let (badge, tone, clock) = match shown {
        Glyph::Permission if facts.glyph == Glyph::Permission => ("needs permission".to_owned(), Tone::Warning, None),
        Glyph::Question if facts.glyph == Glyph::Question => ("has a question".to_owned(), Tone::Warning, None),
        Glyph::Failed => ("failed".to_owned(), Tone::Error, None),
        _ if facts.children > 0 => (format!("⠋ {} working", facts.children), Tone::Muted, None),
        Glyph::Working => (String::new(), Tone::Muted, Some(super::started(info))),
        Glyph::Idle => ("idle".to_owned(), Tone::Muted, None),
        Glyph::Interrupted => ("stopped".to_owned(), Tone::Muted, None),
        _ => (super::clock(super::worked(info) as f64), Tone::Muted, None),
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
        stops: vec![info.id.clone()],
        below: facts.below,
        working: facts.working,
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
        self.family.children(info.id.as_str()).iter().any(|child| self.shown(child))
    }
}

enum Item<'a> {
    Session(&'a SessionInfo),
    Script { run: String, members: Vec<&'a SessionInfo> },
}

impl<'a> Item<'a> {
    fn members(&self) -> &[&'a SessionInfo] {
        match self {
            Item::Session(info) => std::slice::from_ref(info),
            Item::Script { members, .. } => members,
        }
    }
}

fn level<'a>(cx: &Level<'a, '_>, parent: &'a str, depth: usize, rows: &mut Vec<Row>, seen: &mut HashSet<&'a str>) {
    if !seen.insert(parent) {
        return;
    }
    // Code Mode children of one run fold under one script row. Workers and older children name no run and stay rows of
    // their own, so unrelated scripts never merge or stop together.
    let mut items: Vec<Item<'a>> = Vec::new();
    // In the order the runs first appear, so runs started at once keep their places between rebuilds.
    let mut runs: IndexMap<String, Vec<&'a SessionInfo>> = IndexMap::new();
    for child in cx.family.children(parent) {
        match marker(child).and_then(|marker| marker.run) {
            Some(run) => runs.entry(run).or_default().push(child),
            None => items.push(Item::Session(child)),
        }
    }
    for (run, members) in runs {
        match members.as_slice() {
            [single] => items.push(Item::Session(single)),
            _ => items.push(Item::Script { run, members }),
        }
    }
    // A script's members sort as the level's items do, so an asking worker in a large batch leads it.
    let rank = |members: &[&SessionInfo]| {
        let facts: Vec<Facts> = members.iter().filter_map(|info| cx.fact(info)).collect();
        let recent = facts.iter().map(|facts| facts.recent).fold(0.0, f64::max);
        if cx.tree.show == Show::Failed {
            // Newest first.
            return (false, false, -(recent as i64));
        }
        let created = members.iter().map(|info| info.time.created).fold(f64::MAX, f64::min);
        let asking = facts.iter().any(|facts| facts.attention.is_some());
        order(created, facts.iter().any(|facts| facts.active), asking, recent)
    };
    items.sort_by_cached_key(|item| rank(item.members()));
    let session = |info: &'a SessionInfo, depth: usize, rows: &mut Vec<Row>, seen: &mut HashSet<&'a str>| {
        let Some(facts) = cx.fact(info) else { return };
        let key = Key::Session(info.id.clone());
        let fold = cx.unfolds(info).then(|| !cx.tree.folded.contains(&key));
        rows.push(session_row(
            info,
            &facts,
            cx.state.cost(&info.id),
            depth,
            fold,
            info.id == *cx.session,
            cx.tree.names,
        ));
        if fold == Some(true) {
            level(cx, info.id.as_str(), depth + 1, rows, seen);
        }
    };
    for item in items {
        match item {
            Item::Session(info) => {
                if cx.shown(info) {
                    session(info, depth, rows, seen);
                }
            }
            Item::Script { run, mut members } => {
                if !members.iter().any(|info| cx.shown(info)) {
                    continue;
                }
                let key = Key::Script { parent: SessionID(parent.to_owned()), run };
                let inside = members.iter().any(|info| cx.viewing.contains(info.id.as_str()));
                let open = (inside || cx.tree.unfolded.contains(&key) || cx.tree.show == Show::Failed)
                    && !cx.tree.folded.contains(&key);
                let facts: Vec<Facts> = members.iter().filter_map(|info| cx.fact(info)).collect();
                let active = facts.iter().filter(|facts| facts.active).count();
                let failed = facts.iter().filter(|facts| facts.failed).count();
                let attention = facts.iter().fold(None, |found, facts| strongest(found, facts.attention));
                let glyph = attention.unwrap_or(match (active, failed) {
                    (1.., _) => Glyph::Working,
                    (0, 1..) => Glyph::Failed,
                    _ => Glyph::Done,
                });
                let (badge, tone) = match glyph {
                    Glyph::Permission => ("needs permission".to_owned(), Tone::Warning),
                    Glyph::Question => ("has a question".to_owned(), Tone::Warning),
                    Glyph::Working => (format!("⠋ {active}/{}", members.len()), Tone::Muted),
                    Glyph::Failed => (format!("{failed} failed"), Tone::Error),
                    _ => (format!("{} agents", members.len()), Tone::Muted),
                };
                let noun = if members.len() == 1 { "agent" } else { "agents" };
                let marked =
                    if failed > 0 && glyph != Glyph::Failed { format!(" ({failed} ✕)") } else { String::new() };
                rows.push(Row {
                    key: Some(key),
                    depth,
                    fold: Some(open),
                    glyph: Some(glyph),
                    title: format!("</> Script · {} {noun}{marked}", members.len()),
                    badge,
                    tone,
                    stops: members.iter().map(|info| info.id.clone()).collect(),
                    below: facts.iter().map(|facts| facts.below).sum(),
                    working: facts.iter().any(|facts| facts.working),
                    ..Row::default()
                });
                if open {
                    members.sort_by_cached_key(|info| (rank(std::slice::from_ref(info)), info.id.as_str()));
                    for info in members.into_iter().filter(|info| cx.shown(info)) {
                        session(info, depth + 1, rows, seen);
                    }
                }
            }
        }
    }
}
