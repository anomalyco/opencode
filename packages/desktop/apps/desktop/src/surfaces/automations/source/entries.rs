//! Title resolution, cached projection, sorting, filtering, and draft targeting for Automations.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::rc::Rc;

use opencode_kit::model::{AutomationAction, AutomationInfo, AutomationTarget, AutomationTrigger};
use opencode_kit::servers::ServerKey;
use rustc_hash::FxHashMap;
use serde_json::{Map, Value};

use super::super::format::{compare_automations, local_tz_offsets, trigger_label};
use super::{AUTOMATIONS, CmdOffer, ServerState};
use crate::App;

#[derive(Clone, Debug)]
pub struct Entry {
    pub key: String,
    pub server: ServerKey,
    pub project_name: Rc<str>,
    /// The creating session's title, when the app knows it.
    pub creator: Option<String>,
    /// The prompted session's title, when the app knows it.
    pub recipient: Option<String>,
    pub trigger: Rc<str>,
    pub row: AutomationInfo,
    pub(in super::super) name: Rc<str>,
    pub(in super::super) row_key: Rc<str>,
    search: OnceCell<Box<str>>,
    action_body: OnceCell<Rc<str>>,
    pretty_args: OnceCell<Rc<str>>,
    last_output_body: OnceCell<Rc<str>>,
}

impl Entry {
    pub(in super::super) fn action_body(&self) -> Rc<str> {
        Rc::clone(
            self.action_body
                .get_or_init(|| Rc::from(action_body_str(&self.row.action))),
        )
    }

    pub(in super::super) fn pretty_args(&self) -> Option<Rc<str>> {
        let args = code_args(&self.row.action)?;
        Some(Rc::clone(self.pretty_args.get_or_init(|| {
            Rc::from(serde_json::to_string_pretty(args).unwrap_or_else(|_| args.to_string()))
        })))
    }

    pub(in super::super) fn last_output_body(&self) -> Option<Rc<str>> {
        let trimmed = self
            .row
            .last_output
            .as_deref()
            .map(str::trim_end)
            .filter(|o| !o.is_empty())?;
        Some(Rc::clone(
            self.last_output_body.get_or_init(|| Rc::from(trimmed)),
        ))
    }

    fn for_each_search_part(&self, mut push: impl FnMut(&str)) {
        push(&self.row.name);
        push(&self.row.id);
        push(&self.trigger);
        push(&self.project_name);
        push(&self.row.directory);
        if let Some(c) = &self.creator {
            push(c);
        }
        if let Some(r) = &self.recipient {
            push(r);
        }
        if let Some(id) = &self.row.session_id {
            push(id);
        }
        if let Some(id) = row_recipient_id(&self.row.action) {
            push(id);
        }
        if let AutomationTrigger::Event { server, .. } = &self.row.trigger {
            push(server);
        }
        push(action_body_str(&self.row.action));
    }

    fn search_text(&self) -> &str {
        self.search.get_or_init(|| {
            let mut cap = 0usize;
            self.for_each_search_part(|part| {
                if !part.is_empty() {
                    cap = cap.saturating_add(1 + part.len());
                }
            });
            let mut out = String::with_capacity(cap);
            self.for_each_search_part(|part| {
                if part.is_empty() {
                    return;
                }
                out.push(' ');
                if part.is_ascii() {
                    let start = out.len();
                    out.push_str(part);
                    out[start..].make_ascii_lowercase();
                } else {
                    out.push_str(&part.to_lowercase());
                }
            });
            out.into_boxed_str()
        })
    }
}

pub fn entry_key(server: &ServerKey, id: &str) -> String {
    format!("{}\0{id}", server.as_str())
}

#[derive(Clone)]
pub struct Projection {
    pub entries: Rc<[Rc<Entry>]>,
    pub multi_project: bool,
}

thread_local! {
    static EMPTY_ENTRIES: Rc<[Rc<Entry>]> = Vec::new().into();
}

impl Projection {
    fn empty() -> Self {
        Self {
            entries: EMPTY_ENTRIES.with(Rc::clone),
            multi_project: false,
        }
    }
}

#[derive(PartialEq, Eq)]
struct EntriesStamp {
    slot_id: u64,
    rows_version: u64,
    projects: (u64, u64),
    sessions: (u64, u64),
    tabs: (u64, u64),
    locale: usize,
    tz_offsets: (i32, i32, i32),
}

pub struct EntriesCache {
    stamp: EntriesStamp,
    active_server: ServerKey,
    projection: Projection,
}

fn action_body_str(action: &AutomationAction) -> &str {
    match action {
        AutomationAction::Prompt { prompt, .. } => prompt,
        AutomationAction::Code { code, .. } => code,
        AutomationAction::Shell { command } => command,
    }
}

fn code_args(action: &AutomationAction) -> Option<&Value> {
    match action {
        AutomationAction::Code { args, .. } => args.as_ref(),
        AutomationAction::Prompt { .. } | AutomationAction::Shell { .. } => None,
    }
}

fn event_args(trigger: &AutomationTrigger) -> Option<&Map<String, Value>> {
    match trigger {
        AutomationTrigger::Event { args, .. } => args.as_ref(),
        AutomationTrigger::At { .. }
        | AutomationTrigger::Every { .. }
        | AutomationTrigger::Cron { .. } => None,
    }
}

/// Key-order-sensitive equality for `serde_json::Map` under `preserve_order`.
fn json_map_eq_ordered(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|((ka, va), (kb, vb))| ka == kb && json_eq_ordered(va, vb))
}

/// Key-order-sensitive equality for `serde_json::Value` under `preserve_order`
/// (`Value::eq` ignores object key order, which would retain stale pretty-printed JSON).
fn json_eq_ordered(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => json_map_eq_ordered(a, b),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(va, vb)| json_eq_ordered(va, vb))
        }
        _ => a == b,
    }
}

fn json_opt_eq_ordered(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => json_eq_ordered(a, b),
        (None, None) => true,
        _ => false,
    }
}

fn json_map_opt_eq_ordered(a: Option<&Map<String, Value>>, b: Option<&Map<String, Value>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => json_map_eq_ordered(a, b),
        (None, None) => true,
        _ => false,
    }
}

fn row_recipient_id(action: &AutomationAction) -> Option<&str> {
    match action {
        AutomationAction::Prompt {
            to: AutomationTarget::Session(id),
            ..
        } => Some(id),
        _ => None,
    }
}

fn resolve_title<'a>(
    s: &'a App,
    session_titles: Option<&FxHashMap<&'a str, &'a str>>,
    tab_titles: &FxHashMap<(&'a str, &'a str), &'a str>,
    srv_key: &'a ServerKey,
    on_active: bool,
    id: &'a str,
) -> Option<&'a str> {
    if on_active {
        let found = match session_titles {
            Some(map) => map.get(id).copied(),
            None => s.session_untracked(id).map(|info| &*info.title),
        };
        if let Some(title) = found
            && !title.trim().is_empty()
        {
            return Some(title);
        }
    }
    tab_titles.get(&(srv_key.as_str(), id)).copied()
}

fn project_lookup_key<'a>(id: &'a str, directory: &'a str) -> (&'a str, &'a str) {
    if id == "global" {
        ("global", directory)
    } else {
        (id, "")
    }
}

fn reuse_cell(same: bool, prev: Option<&OnceCell<Rc<str>>>) -> OnceCell<Rc<str>> {
    if same && let Some(cached) = prev.and_then(OnceCell::get) {
        OnceCell::from(Rc::clone(cached))
    } else {
        OnceCell::new()
    }
}

fn build_entry(
    srv_key: &ServerKey,
    row: &AutomationInfo,
    project_name: Rc<str>,
    creator: Option<String>,
    recipient: Option<String>,
    prev: Option<&Entry>,
) -> Entry {
    let name = match prev {
        Some(old) if old.row.name == row.name => Rc::clone(&old.name),
        _ => Rc::from(row.name.as_str()),
    };
    let row_key = match prev {
        Some(old) if old.row.id == row.id => Rc::clone(&old.row_key),
        _ => Rc::from(["auto-row-", row.id.as_str()].concat()),
    };
    let action_body = reuse_cell(
        prev.is_some_and(|old| action_body_str(&old.row.action) == action_body_str(&row.action)),
        prev.map(|old| &old.action_body),
    );
    let pretty_args = reuse_cell(
        prev.is_some_and(|old| {
            json_opt_eq_ordered(code_args(&old.row.action), code_args(&row.action))
        }),
        prev.map(|old| &old.pretty_args),
    );
    let last_output_body = reuse_cell(
        prev.is_some_and(|old| old.row.last_output == row.last_output),
        prev.map(|old| &old.last_output_body),
    );
    Entry {
        key: entry_key(srv_key, &row.id),
        server: srv_key.clone(),
        project_name,
        creator,
        recipient,
        trigger: Rc::from(trigger_label(row)),
        row: row.clone(),
        name,
        row_key,
        search: OnceCell::new(),
        action_body,
        pretty_args,
        last_output_body,
    }
}

/// The title of session `id` on `server`, when the app knows it: from the server the window works
/// against, or from an open tab.
pub fn session_title(s: &App, server: &ServerKey, id: &str) -> Option<String> {
    if server == crate::servers::runtime::active(s)
        && let Some(info) = s.session(id)
        && !info.title.trim().is_empty()
    {
        return Some(info.title.to_string());
    }
    s.tabs
        .iter()
        .find(|t| !t.is_draft() && t.server == *server && t.id == id && !t.title.trim().is_empty())
        .map(|t| t.title.clone())
}

pub fn projection(s: &App) -> Projection {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    let active_srv = crate::servers::runtime::active(s);
    let total_rows: usize = st.servers.values().map(|srv| srv.rows.len()).sum();
    if total_rows == 0 {
        st.clear_entries_cache();
        return Projection::empty();
    }

    let projects = &*s.projects;
    // `sessions_structural_version` below keys the cache without subscribing `automations-panel`
    // to raw `.cost` ticks; `sync_selection` touches `AUTOMATIONS` when a structural session update
    // changes any projected entry while the screen is open.
    let sessions = rune::Tracked::untracked(&s.sessions);
    let tabs = &*s.tabs;
    let stamp = EntriesStamp {
        slot_id: s.kernel.slots.cell_id(&AUTOMATIONS),
        rows_version: st.rows_version,
        projects: (
            rune::Tracked::id(&s.projects),
            rune::Tracked::version(&s.projects),
        ),
        sessions: crate::session_cost::sessions_structural_version(s),
        tabs: (rune::Tracked::id(&s.tabs), rune::Tracked::version(&s.tabs)),
        locale: opencode_i18n::I18N.locale(),
        tz_offsets: local_tz_offsets(*s.now_ms),
    };
    if let Ok(cache) = st.entries_cache.try_borrow()
        && let Some(hit) = cache.as_ref()
        && hit.stamp == stamp
        && hit.active_server == *active_srv
    {
        return hit.projection.clone();
    }

    let prev = st
        .entries_cache
        .try_borrow_mut()
        .ok()
        .and_then(|mut c| c.take());
    let prev_same_format = prev
        .as_ref()
        .is_some_and(|p| p.stamp.locale == stamp.locale && p.stamp.tz_offsets == stamp.tz_offsets);
    let mut prev_by_key: FxHashMap<(&str, &str), &Rc<Entry>> = FxHashMap::default();
    if let Some(p) = &prev
        && !p.projection.entries.is_empty()
    {
        prev_by_key.reserve(p.projection.entries.len());
        for entry in &*p.projection.entries {
            prev_by_key.insert((entry.server.as_str(), entry.row.id.as_str()), entry);
        }
    }

    let has_active_rows = st
        .servers
        .get(active_srv)
        .is_some_and(|srv| !srv.rows.is_empty());
    let mut active_session_refs = 0usize;
    let mut has_session_refs = false;
    for (srv_key, srv) in &st.servers {
        let on_active = srv_key == active_srv;
        for row in &srv.rows {
            let refs = usize::from(row.session_id.is_some())
                + usize::from(row_recipient_id(&row.action).is_some());
            if refs > 0 {
                has_session_refs = true;
                if on_active {
                    active_session_refs += refs;
                }
            }
        }
    }

    let mut project_names: FxHashMap<(&str, &str), &str> = FxHashMap::default();
    if has_active_rows && !projects.is_empty() {
        project_names.reserve(projects.len());
        for p in projects {
            project_names
                .entry(project_lookup_key(&p.id, &p.directory))
                .or_insert(p.name.as_str());
        }
    }

    let mut session_titles: Option<FxHashMap<&str, &str>> = None;
    if active_session_refs > 1
        && !sessions.is_empty()
        && sessions.len() < crate::session_catalog::THRESHOLD
    {
        let mut map: FxHashMap<&str, &str> = FxHashMap::default();
        map.reserve(sessions.len());
        for info in sessions {
            map.entry(info.id.as_str()).or_insert(&info.title);
        }
        session_titles = Some(map);
    }

    let mut tab_titles: FxHashMap<(&str, &str), &str> = FxHashMap::default();
    if has_session_refs && !tabs.is_empty() {
        tab_titles.reserve(tabs.len());
        for t in tabs {
            if !t.is_draft() && !t.title.trim().is_empty() {
                tab_titles
                    .entry((t.server.as_str(), t.id.as_str()))
                    .or_insert(t.title.as_str());
            }
        }
    }

    let mut out = Vec::with_capacity(total_rows);
    for (srv_key, srv) in &st.servers {
        let on_active = srv_key == active_srv;
        for row in &srv.rows {
            let project_str = if on_active {
                project_names
                    .get(&project_lookup_key(&row.project_id, &row.directory))
                    .copied()
            } else {
                None
            }
            // An unknown project's ID is a hash; its folder name reads better
            // (packages/app/src/automations/model.ts:projectName).
            .unwrap_or_else(|| {
                row.directory
                    .rsplit(['/', '\\'])
                    .find(|seg| !seg.is_empty())
                    .unwrap_or(row.directory.as_str())
            });
            let creator_str = row.session_id.as_deref().and_then(|id| {
                resolve_title(s, session_titles.as_ref(), &tab_titles, srv_key, on_active, id)
            });
            let recipient_str = row_recipient_id(&row.action).and_then(|id| {
                resolve_title(s, session_titles.as_ref(), &tab_titles, srv_key, on_active, id)
            });

            let prev_entry = prev_by_key
                .get(&(srv_key.as_str(), row.id.as_str()))
                .copied();
            if prev_same_format
                && let Some(old) = prev_entry
                && old.row == *row
                && json_opt_eq_ordered(code_args(&old.row.action), code_args(&row.action))
                && json_map_opt_eq_ordered(event_args(&old.row.trigger), event_args(&row.trigger))
                && &*old.project_name == project_str
                && old.creator.as_deref() == creator_str
                && old.recipient.as_deref() == recipient_str
            {
                out.push(Rc::clone(old));
                continue;
            }
            let project_name = match prev_entry {
                Some(old) if &*old.project_name == project_str => Rc::clone(&old.project_name),
                _ => Rc::from(project_str),
            };
            out.push(Rc::new(build_entry(
                srv_key,
                row,
                project_name,
                creator_str.map(str::to_owned),
                recipient_str.map(str::to_owned),
                prev_entry.map(Rc::as_ref),
            )));
        }
    }
    out.sort_by(|a, b| compare_automations(&a.row, &b.row));
    let entries: Rc<[Rc<Entry>]> = Rc::from(out);
    let multi_project = multi_project(&entries);
    let projection = Projection {
        entries,
        multi_project,
    };
    if let Ok(mut cache) = st.entries_cache.try_borrow_mut() {
        *cache = Some(EntriesCache {
            stamp,
            active_server: active_srv.clone(),
            projection: projection.clone(),
        });
    }
    projection
}

pub fn entries(s: &App) -> Rc<[Rc<Entry>]> {
    projection(s).entries
}

/// Refreshes the cached projection and reconciles `selected` while Automations is open.
/// When `check_sessions` is true and any projected entry changed without moving `selected`,
/// touches `AUTOMATIONS` so `automations-panel` rebuilds despite reading `s.sessions` untracked.
pub(super) fn sync_selection(s: &mut App, check_sessions: bool) -> bool {
    let prev = check_sessions
        .then(|| {
            s.kernel
                .slots
                .untracked(&AUTOMATIONS)
                .entries_cache
                .try_borrow()
                .ok()
                .and_then(|c| c.as_ref().map(|hit| Rc::clone(&hit.projection.entries)))
        })
        .flatten();
    let all = projection(s).entries;
    let filtered = filtered_entries(s, &all);
    let want_sel = selected_entry(s, &filtered).map(|e| e.key.as_str());
    if s.kernel.slots.untracked(&AUTOMATIONS).selected.as_deref() != want_sel {
        s.kernel.slots.get_mut(&AUTOMATIONS).selected = want_sel.map(str::to_owned);
        return true;
    }
    if prev.is_some_and(|old| {
        !Rc::ptr_eq(&old, &all)
            && (old.len() != all.len()
                || old.iter().zip(all.iter()).any(|(a, b)| !Rc::ptr_eq(a, b)))
    }) {
        s.kernel.slots.touch(&AUTOMATIONS);
        return true;
    }
    false
}

pub fn filtered_entries<'a>(s: &App, all: &'a [Rc<Entry>]) -> Vec<&'a Rc<Entry>> {
    let raw = s.kernel.slots.get(&AUTOMATIONS).query.text.trim();
    if raw.is_empty() {
        return all.iter().collect();
    }
    let needle: Cow<'_, str> = if raw.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
        Cow::Borrowed(raw)
    } else if raw.is_ascii() {
        Cow::Owned(raw.to_ascii_lowercase())
    } else {
        Cow::Owned(raw.to_lowercase())
    };
    all.iter()
        .filter(|e| e.search_text().contains(&*needle))
        .collect()
}

pub fn selected_entry<'a>(s: &App, filtered: &[&'a Rc<Entry>]) -> Option<&'a Rc<Entry>> {
    let sel = s.kernel.slots.get(&AUTOMATIONS).selected.as_deref();
    sel.and_then(|k| filtered.iter().copied().find(|e| e.key == k))
        .or_else(|| filtered.first().copied())
}

pub fn multi_project(all: &[Rc<Entry>]) -> bool {
    all.first()
        .is_some_and(|first| all[1..].iter().any(|e| e.project_name != first.project_name))
}

pub(super) fn return_tab_dir(s: &App, server: &ServerKey) -> Option<String> {
    let uid = s.gestures.home_return_tab.as_deref()?;
    let tab = s.tab(uid).filter(|t| crate::servers::runtime::same_peer_key(&t.server, server))?;
    let dir = if !tab.is_draft()
        && crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s))
    {
        s.session(&tab.id)
            .map(|i| i.directory.as_str())
            .filter(|d| !d.is_empty())
            .unwrap_or(tab.directory.as_str())
    } else {
        tab.directory.as_str()
    };
    (!dir.is_empty()).then(|| dir.to_owned())
}

fn default_draft_dir(s: &App, server: &ServerKey) -> Option<String> {
    if let Some(dir) = return_tab_dir(s, server) {
        return Some(dir);
    }
    if server == crate::servers::runtime::active(s) {
        if let Some(dir) = s
            .last_used_project()
            .map(|p| p.directory.as_str())
            .filter(|d| !d.is_empty())
        {
            return Some(dir.to_owned());
        }
        if let Some(dir) = crate::start_location::server_directory(s).filter(|d| !d.is_empty()) {
            return Some(dir.to_owned());
        }
        return (!s.default_dir.is_empty()).then(|| (*s.default_dir).clone());
    }
    s.tabs
        .iter()
        .find(|t| t.server == *server && !t.directory.is_empty())
        .map(|t| t.directory.clone())
}

pub fn draft_target(s: &App, selected: Option<&Entry>) -> Option<(ServerKey, String)> {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    if let Some(entry) = selected {
        let srv = st.servers.get(&entry.server)?;
        let offered = srv.commands.get(&entry.row.directory) == Some(&CmdOffer::Offered)
            || srv.commands.get("") == Some(&CmdOffer::Offered);
        return offered.then(|| (entry.server.clone(), entry.row.directory.clone()));
    }
    let active = crate::servers::runtime::active(s);
    let pick = |key: &ServerKey, srv: &ServerState| -> Option<String> {
        if let Some((d, _)) = srv
            .commands
            .iter()
            .find(|(d, c)| !d.is_empty() && **c == CmdOffer::Offered)
        {
            return Some(d.clone());
        }
        if srv.commands.get("") == Some(&CmdOffer::Offered) {
            return default_draft_dir(s, key);
        }
        None
    };
    if let Some(dir) = st.servers.get(active).and_then(|srv| pick(active, srv)) {
        return Some((active.clone(), dir));
    }
    st.servers
        .iter()
        .find_map(|(k, srv)| pick(k, srv).map(|d| (k.clone(), d)))
}
