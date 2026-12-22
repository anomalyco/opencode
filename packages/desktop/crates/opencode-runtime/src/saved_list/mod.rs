//! Headless codec, project materializer, and retirement handle for `rune.launch.list`.
//!
//! Keeps the pure decode/encode and sandbox-deduplication logic out of `opencode-desktop` so
//! storage I/O, boot-record staging, and `App` mutations stay in the host adapter while the JSON
//! wire format and `opencode-kit` project materialization remain shared and `wasm32`-safe.

mod wire;

use std::collections::{HashSet, hash_map::Entry};
use std::hash::Hasher;

use opencode_kit::model::{BrowserGrant, Project, ProjectIcon, SessionInfo};
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use serde_json::{Map, Value, json};

const VERSION: u64 = 1;
/// A project's icon is kept when it is this small (a data URL of a favicon): a larger one comes
/// back with the server's answer, over the letter avatar.
const ICON_MAX: usize = 4096;

/// The sessions on screen that came from the saved list: they stand until the server's own list
/// lands (`App::apply_first`), which keeps none of them it doesn't name.
#[derive(Debug)]
pub struct SavedList {
    sessions: HashSet<String>,
}

impl SavedList {
    /// Captures the session ids restored from the saved list so [`Self::retire`] can drop any row
    /// the server's first live response omits.
    pub fn from_sessions(sessions: &[SessionInfo]) -> Self {
        Self { sessions: sessions.iter().map(|x| x.id.to_string()).collect() }
    }

    /// The server's list is in: the saved one's sessions leave `sessions`, for the list to add
    /// back those it still has.
    pub fn retire(self, sessions: &mut Vec<SessionInfo>) {
        sessions.retain(|s| !self.sessions.contains(s.id.as_str()));
    }
}

/// Pure-`Send` decoded project entry from `rune.launch.list` held without mutating shared
/// `opencode-kit` VCS/git/meta/sandbox stores until restore eligibility checks succeed.
pub struct DecodedProject {
    pub(crate) id: String,
    pub(crate) dir: String,
    pub(crate) vcs: Option<String>,
    pub(crate) name: Option<String>,
    pub(crate) start: Option<String>,
    pub(crate) sandboxes: Vec<String>,
    pub(crate) active: i64,
    pub(crate) icon: ProjectIcon,
}

/// Pure-`Send` decode of a persisted `rune.launch.list` JSON payload scoped to `server_id` without
/// mutating shared `opencode-kit` VCS/git/meta/sandbox stores.
pub fn decode(raw: &str, server_id: &str) -> Option<(Vec<DecodedProject>, Vec<SessionInfo>)> {
    let saved = wire::parse_saved_list(raw)
        .filter(|p| p.v == Some(VERSION) && p.server.as_deref() == Some(server_id))?;
    let sessions_raw = saved.sessions?;
    let mut sessions = SessionInfo::parse_sessions_bytes(sessions_raw.get().as_bytes()).ok()?;
    if sessions.is_empty() {
        return None;
    }
    let projects = saved
        .projects
        .map_or_else(Vec::new, |raw_projects| wire::parse_projects_stream(raw_projects.get()));
    // A saved row says nothing about who holds the session's browser now.
    sessions.iter_mut().for_each(|x| x.browser = BrowserGrant::Unread);
    Some((projects, sessions))
}

fn folded_path_hash(trimmed: &str) -> u64 {
    let mut hash = FxHasher::default();
    for byte in trimmed.bytes() {
        hash.write_u8(if byte == b'\\' {
            b'/'
        } else {
            byte.to_ascii_lowercase()
        });
    }
    hash.finish()
}

/// Deduplicates `sandboxes` against `directory` and earlier entries while preserving exact
/// `opencode_kit::path::same` semantics and first-occurrence order in expected `O(S)` time.
///
/// Buckets by separator- and ASCII-case-folded hash (matching `project_worktrees` and
/// `opencode_kit::path::Directories`, without `Directories`'s extra whitespace `.trim()`) and
/// confirms candidates with `path::same`, so POSIX case sensitivity, literal backslashes, and
/// mixed-separator UNC edge cases (e.g. `//host` vs `/\host`) remain exact.
fn dedup_sandboxes(mut sandboxes: Vec<String>, directory: &str) -> Vec<String> {
    enum Bucket {
        One(usize),
        Many(Vec<usize>),
    }
    let dir_trimmed = opencode_kit::path::trim(directory);
    if sandboxes.len() <= 1 {
        sandboxes.retain(|s| !opencode_kit::path::same(opencode_kit::path::trim(s), dir_trimmed));
        return sandboxes;
    }
    let mut deduped: Vec<String> = Vec::with_capacity(sandboxes.len());
    let mut seen: FxHashMap<u64, Bucket> =
        FxHashMap::with_capacity_and_hasher(sandboxes.len(), Default::default());
    for s in sandboxes {
        let st = opencode_kit::path::trim(&s);
        if opencode_kit::path::same(st, dir_trimmed) {
            continue;
        }
        match seen.entry(folded_path_hash(st)) {
            Entry::Vacant(slot) => {
                slot.insert(Bucket::One(deduped.len()));
                deduped.push(s);
            }
            Entry::Occupied(mut slot) => {
                let duplicate = match slot.get() {
                    Bucket::One(i) => {
                        opencode_kit::path::same(opencode_kit::path::trim(&deduped[*i]), st)
                    }
                    Bucket::Many(indices) => indices.iter().any(|&i| {
                        opencode_kit::path::same(opencode_kit::path::trim(&deduped[i]), st)
                    }),
                };
                if duplicate {
                    continue;
                }
                let idx = deduped.len();
                let promoted = match slot.get_mut() {
                    Bucket::One(first) => Some(vec![*first, idx]),
                    Bucket::Many(indices) => {
                        indices.push(idx);
                        None
                    }
                };
                if let Some(indices) = promoted {
                    *slot.get_mut() = Bucket::Many(indices);
                }
                deduped.push(s);
            }
        }
    }
    deduped
}

/// Applies decoded project entries into `opencode-kit`'s scoped VCS/git/meta/sandbox stores and
/// builds [`Project`] values. Called only after the host's restore passes every eligibility guard.
pub fn materialize_projects(decoded: Vec<DecodedProject>) -> Vec<Project> {
    let mut out = Vec::with_capacity(decoded.len());
    for item in decoded {
        let DecodedProject { id, dir, vcs, name, start, sandboxes, active, icon } = item;
        let project = if id.is_empty() {
            let has_vcs = vcs.as_deref().is_some_and(|v| !v.is_empty());
            opencode_kit::project::record_directory_vcs(&dir, has_vcs);
            let fallback = Some(opencode_kit::path::basename(&dir))
                .filter(|n| !n.is_empty())
                .unwrap_or(&dir);
            let name = name
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .unwrap_or(fallback)
                .to_owned();
            Project { id, name, directory: dir, active, icon }
        } else {
            // Sync `opencode-kit`'s private per-project VCS/git/meta stores through
            // `parse_project` using only the minimal identity fields (skipping `icon`,
            // `time`, and `sandboxes` DOM trees).
            let mut minimal = Map::with_capacity(5);
            minimal.insert("worktree".into(), Value::String(dir));
            minimal.insert("id".into(), Value::String(id));
            if let Some(vcs) = vcs.filter(|v| !v.is_empty()) {
                minimal.insert("vcs".into(), Value::String(vcs));
            }
            if let Some(name) = name.filter(|n| !n.trim().is_empty()) {
                minimal.insert("name".into(), Value::String(name));
            }
            if let Some(start) = start.filter(|s| !s.is_empty()) {
                let mut commands = Map::with_capacity(1);
                commands.insert("start".into(), Value::String(start));
                minimal.insert("commands".into(), Value::Object(commands));
            }
            let Some(mut project) = opencode_kit::model::parse_project(&Value::Object(minimal)) else {
                continue;
            };
            project.active = active;
            project.icon = icon;
            project
        };
        if !sandboxes.is_empty() {
            let deduped = dedup_sandboxes(sandboxes, &project.directory);
            if !deduped.is_empty() {
                opencode_kit::model::set_project_sandboxes(&project.id, deduped);
            }
        }
        out.push(project);
    }
    out
}

/// Encodes the sessions to persist in `rune.launch.list`: the newest `session_limit` unarchived
/// roots (partitioned by `session_time`, with id breaking ties) plus every session id in
/// `open_tabs`, preserving `sessions`'s own order.
pub fn encode_sessions<'a>(
    sessions: &[SessionInfo],
    open_tabs: impl IntoIterator<Item = &'a str>,
    session_limit: usize,
    mut session_time: impl FnMut(&SessionInfo) -> i64,
) -> Vec<Value> {
    let tabs: FxHashSet<&str> = open_tabs.into_iter().collect();
    let mut roots: Vec<&SessionInfo> =
        sessions.iter().filter(|x| x.parent.is_none() && !x.is_archived()).collect();
    // Only which roots are the newest `session_limit` matters (the list keeps the server's order),
    // so an O(N) partition replaces the sort. The id breaks ties, so the set is the one a sort
    // picks.
    if roots.len() > session_limit {
        roots.select_nth_unstable_by_key(session_limit, |x| {
            (std::cmp::Reverse(session_time(x)), &x.id)
        });
        roots.truncate(session_limit);
    }
    let newest: FxHashSet<&str> = roots.iter().map(|x| x.id.as_str()).collect();
    // In the list's own order, so a launch sorts what the server sorted.
    sessions
        .iter()
        .filter(|x| newest.contains(x.id.as_str()) || tabs.contains(x.id.as_str()))
        .map(session_json)
        .collect()
}

/// Wraps encoded `sessions` and serialized `projects` in the versioned `rune.launch.list` envelope
/// scoped to `server_id`.
pub fn encode_payload(server_id: &str, projects: &[Project], sessions: Vec<Value>) -> Value {
    let projects: Vec<Value> = projects.iter().map(project_json).collect();
    json!({ "v": VERSION, "server": server_id, "projects": projects, "sessions": sessions })
}

/// A session as the server lists it (`opencode_kit::model::parse_session` reads it back).
fn session_json(x: &SessionInfo) -> Value {
    let mut time = json!({ "created": x.created, "updated": x.updated });
    for (key, at) in [("idle", x.idle), ("viewed", x.viewed), ("busy", x.busy), ("archived", x.archived())] {
        if let Some(at) = at.get() {
            time[key] = at.into();
        }
    }
    let (model_id, model_provider, model_variant) = x
        .model
        .as_deref()
        .map_or(("", "", ""), |m| (m.id.as_str(), m.provider.as_str(), m.variant.as_str()));
    let mut v = json!({
        "id": x.id,
        "projectID": x.project,
        "title": x.title,
        "location": { "directory": x.directory },
        "time": time,
        "model": { "id": model_id, "providerID": model_provider, "variant": model_variant },
        "cost": x.cost,
        "agent": x.agent,
    });
    if let Some(parent) = x.parent.as_deref() {
        v["parentID"] = parent.into();
    }
    if let Some(outcome) = x.outcome_str() {
        v["outcome"] = outcome.into();
    }
    if let Some(message) = x.revert() {
        v["revert"] = json!({ "messageID": message });
    }
    if let Some(src) = x.fork_source() {
        v["fork"] = json!({ "sessionID": src });
    }
    v
}

/// A project as the server lists it (`opencode_kit::project::parse_project` reads it back, with
/// what it keeps beside the list: its version control, sandboxes, name and start command).
fn project_json(p: &Project) -> Value {
    let meta = opencode_kit::model::project_meta(&p.id);
    let small = |url: &str| if url.len() <= ICON_MAX { url } else { "" }.to_owned();
    let mut v = json!({
        "id": p.id,
        "worktree": p.directory,
        "time": { "active": p.active },
        "icon": { "url": small(&p.icon.url), "override": small(&p.icon.override_url), "color": p.icon.color },
        "sandboxes": opencode_kit::model::project_sandboxes(&p.id),
        "commands": { "start": meta.start },
    });
    if !meta.name.is_empty() {
        v["name"] = meta.name.into();
    }
    // `git`, or any other the server named: the list says only whether there is one.
    if opencode_kit::model::project_git(&p.id) {
        v["vcs"] = "git".into();
    } else if opencode_kit::project::directory_vcs(&p.directory) == Some(true) {
        v["vcs"] = "other".into();
    }
    v
}
