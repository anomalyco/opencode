//! The `Subagents` tab's rows: the family as one indented tree, folded and filtered, from metadata alone.

use std::collections::HashSet;

use opencode_api::generated::SessionInfo;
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

fn level<'a>(cx: &Level<'a, '_>, parent: &'a str, depth: usize, rows: &mut Vec<Row>, seen: &mut HashSet<&'a str>) {
    if !seen.insert(parent) {
        return;
    }
    let mut children: Vec<(&'a SessionInfo, Facts)> = cx
        .family
        .children(parent)
        .iter()
        .filter(|info| cx.shown(info))
        .filter_map(|info| Some((*info, cx.fact(info)?)))
        .collect();
    children.sort_by_cached_key(|(info, facts)| match cx.tree.show {
        // Newest first.
        Show::Failed => (false, false, -(facts.recent as i64)),
        _ => order(info.time.created, facts.active, facts.attention.is_some(), facts.recent),
    });
    for (info, facts) in children {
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
            (row.badge, row.tone, row.clock) = (super::agents(hidden), Tone::Muted, None);
        }
        rows.push(row);
        if fold == Some(true) {
            level(cx, id, depth + 1, rows, seen);
        }
    }
}
