//! Pure tab-strip placement, preview replacement, move, close, and `Recently closed` stack
//! (`packages/app/src/shell/state/session-tabs.ts`, `runtime/plugin/closed-tabs.ts`).

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use serde_json::{Value, json};

use crate::{SESSION_PANES, SessionPane};

pub const CLOSED_TABS_LIMIT: usize = 30;

/// Canonical stored tab key `"{plugin}:{id}"`.
pub fn panel_key(plugin: &str, id: &str) -> String {
    format!("{plugin}:{id}")
}

/// Splits `"{plugin}:{id}"` into `(plugin, id)`.
pub fn split_panel_key(key: &str) -> Option<(&str, &str)> {
    key.split_once(':')
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionTabs {
    pub active: Option<String>,
    pub all: Vec<String>,
    pub panes: HashMap<String, SessionPane>,
    pub selected: HashMap<SessionPane, String>,
}

impl SessionTabs {
    /// Shared empty tab state for read-only lookups when a session has no stored tabs.
    #[inline]
    pub fn empty() -> &'static Self {
        static EMPTY: OnceLock<SessionTabs> = OnceLock::new();
        EMPTY.get_or_init(Self::default)
    }

    pub fn to_json(&self) -> Value {
        // Key-sorted so JSON output stays deterministic across launches under `serde_json`'s
        // `preserve_order` (matching `SideState::to_json_where` and `hash_session_side_entry`).
        let mut pane_entries: Vec<(&str, SessionPane)> =
            self.panes.iter().map(|(k, &p)| (k.as_str(), p)).collect();
        pane_entries.sort_unstable_by_key(|&(k, _)| k);
        let panes: serde_json::Map<String, Value> = pane_entries
            .into_iter()
            .map(|(k, p)| (k.to_owned(), Value::String(p.name().into())))
            .collect();
        let selected: serde_json::Map<String, Value> = SESSION_PANES
            .into_iter()
            .filter_map(|p| self.selected.get(&p).map(|k| (p.name().into(), Value::String(k.clone()))))
            .collect();
        json!({
            "active": self.active,
            "all": self.all,
            "panes": panes,
            "selected": selected,
        })
    }

    pub fn from_json(v: &Value) -> Self {
        let active = v["active"].as_str().map(str::to_owned);
        let all = v["all"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect();
        let panes = v["panes"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, val)| Some((k.clone(), SessionPane::parse(val.as_str()?)?)))
            .collect();
        let selected = v["selected"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(p, val)| Some((SessionPane::parse(p)?, val.as_str()?.to_owned())))
            .collect();
        let mut out = Self { active, all, panes, selected };
        rebalance_split_pane(&mut out);
        out
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionTabState {
    pub tabs: SessionTabs,
    pub preview: Option<String>,
}

impl SessionTabState {
    pub fn to_json(&self) -> Value {
        json!({
            "tabs": self.tabs.to_json(),
            "preview": self.preview,
        })
    }

    pub fn from_json(v: &Value) -> Self {
        Self {
            tabs: SessionTabs::from_json(&v["tabs"]),
            preview: v["preview"].as_str().map(str::to_owned),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClosedSideTab {
    pub key: String,
    pub title: String,
    pub icon_name: Option<String>,
    pub file: Option<String>,
    pub detail: Option<String>,
    pub data: Option<String>,
    pub closed_ms: i64,
}

impl ClosedSideTab {
    pub fn to_json(&self) -> Value {
        json!({
            "key": self.key,
            "title": self.title,
            "iconName": self.icon_name,
            "file": self.file,
            "detail": self.detail,
            "data": self.data,
            "closedMs": self.closed_ms,
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            key: v["key"].as_str()?.to_owned(),
            title: v["title"].as_str()?.to_owned(),
            icon_name: v["iconName"].as_str().map(str::to_owned),
            file: v["file"].as_str().map(str::to_owned),
            detail: v["detail"].as_str().map(str::to_owned),
            data: v["data"].as_str().map(str::to_owned),
            closed_ms: v["closedMs"].as_i64().unwrap_or(0),
        })
    }
}

pub fn session_tab_pane(tabs: &SessionTabs, tab: &str) -> SessionPane {
    tabs.panes.get(tab).copied().unwrap_or(SessionPane::Side)
}

pub fn pane_tabs(tabs: &SessionTabs, pane: SessionPane) -> Vec<&str> {
    tabs.all
        .iter()
        .map(String::as_str)
        .filter(|t| session_tab_pane(tabs, t) == pane)
        .collect()
}

pub fn session_pane_tab(tabs: &SessionTabs, pane: SessionPane) -> Option<&str> {
    if let Some(active) = tabs.active.as_deref()
        && session_tab_pane(tabs, active) == pane
    {
        return Some(active);
    }
    tabs.selected.get(&pane).map(String::as_str)
}

/// Promotes `SessionPane::Split` tabs to `SessionPane::Side` whenever `Side` holds no tabs,
/// keeping a single right-hand pane normalized on `Side`.
pub fn rebalance_split_pane(tabs: &mut SessionTabs) -> bool {
    if tabs.all.iter().any(|t| session_tab_pane(tabs, t) == SessionPane::Side) {
        return false;
    }
    let mut changed = false;
    tabs.panes.retain(|_, pane| {
        if *pane == SessionPane::Split {
            changed = true;
            false
        } else {
            true
        }
    });
    let side_sel_valid = tabs
        .selected
        .get(&SessionPane::Side)
        .is_some_and(|k| session_tab_pane(tabs, k) == SessionPane::Side && tabs.all.iter().any(|t| t == k));
    if let Some(split_sel) = tabs.selected.remove(&SessionPane::Split) {
        if !side_sel_valid {
            if session_tab_pane(tabs, &split_sel) == SessionPane::Side && tabs.all.iter().any(|t| t == &split_sel) {
                tabs.selected.insert(SessionPane::Side, split_sel);
            } else {
                tabs.selected.remove(&SessionPane::Side);
            }
        }
        changed = true;
    } else if !side_sel_valid && tabs.selected.remove(&SessionPane::Side).is_some() {
        changed = true;
    }
    changed
}

pub fn place_session_tabs(
    previous: &SessionTabs,
    next: SessionTabs,
    target: Option<SessionPane>,
) -> SessionTabs {
    let use_next_panes = !next.panes.is_empty();
    place_session_tabs_inner(previous, next, target, use_next_panes)
}

fn place_session_tabs_inner(
    previous: &SessionTabs,
    next: SessionTabs,
    target: Option<SessionPane>,
    use_next_panes: bool,
) -> SessionTabs {
    let kept_set: Option<HashSet<&str>> = (previous.all.len() > 16)
        .then(|| previous.all.iter().map(String::as_str).collect());
    let is_kept = |tab: &str| {
        kept_set.as_ref().map_or_else(|| previous.all.iter().any(|k| k == tab), |s| s.contains(tab))
    };

    let placed = |tab: &str, index: usize| -> SessionPane {
        if is_kept(tab) {
            return if use_next_panes {
                session_tab_pane(&next, tab)
            } else {
                session_tab_pane(previous, tab)
            };
        }
        if let Some(t) = target {
            return t;
        }
        if let Some(replaced) = previous.all.get(index)
            && !next.all.contains(replaced)
        {
            return session_tab_pane(previous, replaced);
        }
        if let Some((plugin, _)) = split_panel_key(tab)
            && let Some(sibling) = previous
                .all
                .iter()
                .rev()
                .find(|k| k.strip_prefix(plugin).is_some_and(|rest| rest.starts_with(':')))
        {
            return session_tab_pane(previous, sibling);
        }
        SessionPane::Side
    };

    let mut panes = HashMap::new();
    for (idx, tab) in next.all.iter().enumerate() {
        let pane = placed(tab, idx);
        if pane != SessionPane::Side {
            panes.insert(tab.clone(), pane);
        }
    }

    let mut out = SessionTabs {
        all: next.all,
        active: next.active,
        panes,
        selected: HashMap::new(),
    };
    let promoted = rebalance_split_pane(&mut out);
    let active_pane = out.active.as_deref().map(|a| session_tab_pane(&out, a));

    let selected = {
        let next_set: Option<HashSet<&str>> = (out.all.len() > 16)
            .then(|| out.all.iter().map(String::as_str).collect());
        let in_next = |tab: &str| {
            next_set.as_ref().map_or_else(|| out.all.iter().any(|k| k == tab), |s| s.contains(tab))
        };
        let mut selected = HashMap::new();
        for pane in SESSION_PANES {
            if Some(pane) == active_pane {
                if let Some(act) = &out.active {
                    selected.insert(pane, act.clone());
                }
                continue;
            }
            let first_member = || {
                out.all
                    .iter()
                    .map(String::as_str)
                    .find(|&t| session_tab_pane(&out, t) == pane)
            };
            let prev_shown = session_pane_tab(previous, pane);
            let prev_shown = if pane == SessionPane::Side
                && promoted
                && prev_shown.is_none_or(|k| !in_next(k) || session_tab_pane(&out, k) != SessionPane::Side)
            {
                session_pane_tab(previous, SessionPane::Split).or(prev_shown)
            } else {
                prev_shown
            };
            let Some(shown) = prev_shown else {
                if pane != SessionPane::Side
                    && let Some(first) = first_member()
                {
                    selected.insert(pane, first.to_owned());
                }
                continue;
            };
            let shown_in_next = in_next(shown);
            if (shown_in_next && session_tab_pane(&out, shown) == pane)
                || (pane == SessionPane::Side && !is_kept(shown) && !shown_in_next)
            {
                selected.insert(pane, shown.to_owned());
                continue;
            }
            let neighbour = previous
                .all
                .iter()
                .position(|t| t == shown && session_tab_pane(previous, t) == pane)
                .or_else(|| previous.all.iter().position(|t| session_tab_pane(previous, t) == pane))
                .and_then(|pos| {
                    previous.all[..pos]
                        .iter()
                        .rev()
                        .chain(&previous.all[pos + 1..])
                        .map(String::as_str)
                        .find(|&t| {
                            session_tab_pane(previous, t) == pane
                                && session_tab_pane(&out, t) == pane
                                && in_next(t)
                        })
                });
            if let Some(fb) = neighbour.or_else(first_member) {
                selected.insert(pane, fb.to_owned());
            }
        }
        selected
    };
    out.selected = selected;
    out
}

pub fn move_session_tab(
    current: &SessionTabs,
    tab: &str,
    pane: SessionPane,
    before: Option<&str>,
) -> SessionTabs {
    let mut rest: Vec<String> = current.all.iter().filter(|k| k.as_str() != tab).cloned().collect();
    let members: Vec<&str> = rest
        .iter()
        .map(String::as_str)
        .filter(|k| session_tab_pane(current, k) == pane)
        .collect();
    let anchor = before.and_then(|b| {
        if members.contains(&b) {
            Some(b)
        } else {
            members.first().copied()
        }
    });
    let pos = if let Some(a) = anchor {
        rest.iter().position(|k| k == a).unwrap_or(rest.len())
    } else if let Some(last) = members.last().copied() {
        rest.iter().position(|k| k == last).map_or(rest.len(), |i| i + 1)
    } else {
        rest.len()
    };
    rest.insert(pos, tab.to_owned());
    let mut panes: HashMap<String, SessionPane> = current
        .panes
        .iter()
        .filter(|(k, _)| k.as_str() != tab)
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    if pane != SessionPane::Side {
        panes.insert(tab.to_owned(), pane);
    }
    place_session_tabs_inner(
        current,
        SessionTabs {
            all: rest,
            active: Some(tab.to_owned()),
            panes,
            selected: HashMap::new(),
        },
        Some(pane),
        true,
    )
}

fn preview_slot<'a>(current: &'a SessionTabState, launchers: &HashSet<String>) -> Option<&'a str> {
    if let Some(act) = current.tabs.active.as_deref()
        && launchers.contains(act)
    {
        return Some(act);
    }
    current
        .preview
        .as_deref()
        .or_else(|| current.tabs.all.iter().map(String::as_str).find(|t| launchers.contains(*t)))
}

pub fn open_session_tab(
    current: &SessionTabState,
    tab: &str,
    launchers: &HashSet<String>,
    first: bool,
    target: Option<SessionPane>,
) -> SessionTabState {
    open_session_tab_at(current, tab, launchers, first, None, target)
}

/// Opens and selects `tab`, placing a new tab directly after `after` when present (`UP-118`).
pub fn open_session_tab_after(
    current: &SessionTabState,
    tab: &str,
    launchers: &HashSet<String>,
    after: Option<&str>,
    target: Option<SessionPane>,
) -> SessionTabState {
    open_session_tab_at(current, tab, launchers, false, after, target)
}

/// Inserts `tab` without selecting it or touching preview: directly after `after` when present,
/// else at the end (`session-tabs.ts` `appendSessionTab`, UP-118).
pub fn append_session_tab(current: &SessionTabs, tab: &str, after: Option<&str>) -> SessionTabs {
    if current.all.iter().any(|k| k == tab) {
        return current.clone();
    }
    let pos = after
        .and_then(|a| current.all.iter().position(|k| k == a))
        .map_or(current.all.len(), |i| i + 1);
    let mut all = current.all.clone();
    all.insert(pos, tab.to_owned());
    let target = after
        .filter(|a| current.all.iter().any(|k| k == *a))
        .map(|a| session_tab_pane(current, a));
    place_session_tabs(
        current,
        SessionTabs { all, active: current.active.clone(), ..Default::default() },
        target,
    )
}

fn open_session_tab_at(
    current: &SessionTabState,
    tab: &str,
    launchers: &HashSet<String>,
    first: bool,
    after: Option<&str>,
    target: Option<SessionPane>,
) -> SessionTabState {
    let preview = preview_slot(current, launchers).map(str::to_owned);
    if first {
        let mut all = vec![tab.to_owned()];
        all.extend(current.tabs.all.iter().filter(|k| k.as_str() != tab).cloned());
        let next = place_session_tabs(
            &current.tabs,
            SessionTabs { all, active: Some(tab.to_owned()), ..Default::default() },
            target,
        );
        return SessionTabState { tabs: next, preview };
    }

    let preview_idx = preview
        .as_deref()
        .and_then(|p| current.tabs.all.iter().position(|k| k == p));
    let existing_idx = current.tabs.all.iter().position(|k| k == tab);

    let all = if existing_idx.is_some() {
        if preview_idx.is_none() || preview.as_deref() == Some(tab) {
            current.tabs.all.clone()
        } else {
            current
                .tabs
                .all
                .iter()
                .filter(|k| Some(k.as_str()) != preview.as_deref())
                .cloned()
                .collect()
        }
    } else if let Some(anchor) = after
        && let Some(ai) = current.tabs.all.iter().position(|k| k == anchor)
    {
        let mut v = current.tabs.all.clone();
        v.insert(ai + 1, tab.to_owned());
        v
    } else if let Some(pi) = preview_idx {
        current
            .tabs
            .all
            .iter()
            .enumerate()
            .map(|(i, k)| if i == pi { tab.to_owned() } else { k.clone() })
            .collect()
    } else {
        let mut v = current.tabs.all.clone();
        v.push(tab.to_owned());
        v
    };

    let next = place_session_tabs(
        &current.tabs,
        SessionTabs { all, active: Some(tab.to_owned()), ..Default::default() },
        target,
    );
    SessionTabState { tabs: next, preview: None }
}

pub fn preview_session_tab(
    current: &SessionTabState,
    tab: &str,
    launchers: &HashSet<String>,
    target: Option<SessionPane>,
) -> SessionTabState {
    let preview = preview_slot(current, launchers).map(str::to_owned);
    let preview_idx = preview
        .as_deref()
        .and_then(|p| current.tabs.all.iter().position(|k| k == p));
    let existing_idx = current.tabs.all.iter().position(|k| k == tab);

    let (all, next_preview) = if existing_idx.is_some() {
        if preview_idx.is_none() || preview.as_deref() == Some(tab) {
            (
                current.tabs.all.clone(),
                if preview.as_deref() == Some(tab) { Some(tab.to_owned()) } else { None },
            )
        } else {
            (
                current
                    .tabs
                    .all
                    .iter()
                    .filter(|k| Some(k.as_str()) != preview.as_deref())
                    .cloned()
                    .collect(),
                None,
            )
        }
    } else if let Some(pi) = preview_idx {
        (
            current
                .tabs
                .all
                .iter()
                .enumerate()
                .map(|(i, k)| if i == pi { tab.to_owned() } else { k.clone() })
                .collect(),
            Some(tab.to_owned()),
        )
    } else {
        let mut v = current.tabs.all.clone();
        v.push(tab.to_owned());
        (v, Some(tab.to_owned()))
    };

    let next = place_session_tabs(
        &current.tabs,
        SessionTabs { all, active: Some(tab.to_owned()), ..Default::default() },
        target,
    );
    SessionTabState { tabs: next, preview: next_preview }
}

pub fn close_session_tab(current: &SessionTabState, tab: &str) -> SessionTabState {
    let all: Vec<String> = current.tabs.all.iter().filter(|k| k.as_str() != tab).cloned().collect();
    let preview = current.preview.clone().filter(|p| p != tab);

    if current.tabs.active.as_deref() != Some(tab) {
        let next = place_session_tabs(
            &current.tabs,
            SessionTabs { all, active: current.tabs.active.clone(), ..Default::default() },
            None,
        );
        return SessionTabState { tabs: next, preview };
    }

    let pane = session_tab_pane(&current.tabs, tab);
    let members = pane_tabs(&current.tabs, pane);
    let idx = members.iter().position(|t| *t == tab).unwrap_or(0);
    let same_pane_next = idx
        .checked_sub(1)
        .and_then(|i| members.get(i).copied())
        .or_else(|| members.get(idx + 1).copied());
    let other_pane_next = SESSION_PANES
        .into_iter()
        .filter(|p| *p != pane)
        .filter_map(|p| session_pane_tab(&current.tabs, p))
        .find(|t| all.iter().any(|k| k == t));
    let active = same_pane_next
        .or(other_pane_next)
        .map(str::to_owned)
        .or_else(|| all.first().cloned());

    let next = place_session_tabs(
        &current.tabs,
        SessionTabs { all, active, ..Default::default() },
        None,
    );
    SessionTabState { tabs: next, preview }
}

pub fn push_closed_tab(list: &mut Vec<ClosedSideTab>, entry: ClosedSideTab) {
    match list.iter().position(|x| x.key == entry.key) {
        // Closed again: replace it in place and move it first with one shift of its prefix.
        Some(at) => {
            if list[at + 1..].iter().any(|x| x.key == entry.key) {
                let mut seen = false;
                list.retain(|x| x.key != entry.key || !std::mem::replace(&mut seen, true));
            }
            list[at] = entry;
            list[..=at].rotate_right(1);
        }
        // New: drop what falls off the end first, so the list never grows past the limit.
        None => {
            list.truncate(CLOSED_TABS_LIMIT.saturating_sub(1));
            list.insert(0, entry);
        }
    }
    list.truncate(CLOSED_TABS_LIMIT);
}

pub fn take_closed_tab(list: &mut Vec<ClosedSideTab>, key: Option<&str>) -> Option<ClosedSideTab> {
    let pos = match key {
        None => (!list.is_empty()).then_some(0),
        Some(k) => list.iter().position(|x| x.key == k),
    }?;
    Some(list.remove(pos))
}
