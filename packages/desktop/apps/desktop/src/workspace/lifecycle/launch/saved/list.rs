//! The session list a launch draws before its server answers: the projects and the newest
//! sessions the app's own server last listed, kept in the app's saved state (the boot record, so
//! the first frame has them with no file read of its own) and put back before the first frame.
//! Home, the sidebar's lists and the tabs' avatars then show what they showed, not placeholder
//! rows or a spinner, for as long as the server takes; its first answer replaces them, and a
//! session it no longer lists goes then.
//!
//! It stands in for a server that is there: one that took the launch's connection
//! (`boot::reached`: the head start's, asked from the top of `main`, has usually been taken by
//! the time the state is read) and hasn't answered. With no server running the window is what
//! it was without the list: Home's setup card, not a list that shows and then gives way to it.
//!
//! OpenCode Desktop keeps no such copy: its window shows a splash until its server is ready
//! (`packages/desktop/src/renderer/startup/machine.ts`), and Home's list shows placeholder rows
//! while it loads (`packages/app/src/home/sessions/load-machine.ts`).
//!
//! What it is not: live. Nothing in it says a session is running (that comes from the server's
//! `session/active`, which a launch always reads), so a session that was streaming when the app
//! quit shows as a plain row until the server says otherwise.
//!
//! Written when the first reads land and as a window hides, closes or quits: never per event.

use std::borrow::Cow;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Mutex, PoisonError};

use opencode_kit::json::lenient::{KeyStr, lenient_arms};
use opencode_kit::model::{BrowserGrant, OptSharedStr, Project, ProjectIcon, SessionInfo};
use rustc_hash::FxHashSet;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, json, value::RawValue};

use crate::App;

/// Desktop's global storage name: what every window shares, all of it in the boot record.
const GLOBAL: &str = "opencode.global.dat";
const KEY: &str = "rune.launch.list";
const VERSION: u64 = 1;
/// Matches Home's visible root session cap (`HOME_SESSION_LIMIT = 64`, `packages/app/src/home/sessions/index.ts`).
const SESSIONS: usize = crate::home_search::HOME_SESSION_LIMIT;
/// A project's icon is kept when it is this small (a data URL of a favicon): a larger one comes
/// back with the server's answer, over the letter avatar.
const ICON_MAX: usize = 4096;

/// The sessions on screen that came from the saved list: they stand until the server's own list
/// lands (`App::apply_first`), which keeps none of them it doesn't name.
#[derive(Debug)]
pub struct SavedList {
    sessions: FxHashSet<String>,
}

impl SavedList {
    /// The server's list is in: the saved one's sessions leave `sessions`, for the list to add
    /// back those it still has.
    pub(crate) fn retire(self, sessions: &mut Vec<SessionInfo>) {
        sessions.retain(|s| !self.sessions.contains(s.id.as_str()));
    }
}

/// Pure-`Send` decoded project entry from `rune.launch.list` held without mutating shared
/// `opencode-kit` VCS/git/meta/sandbox stores until `restore` eligibility checks succeed.
struct DecodedProject {
    id: String,
    dir: String,
    vcs: Option<String>,
    name: Option<String>,
    start: Option<String>,
    sandboxes: Vec<String>,
    active: i64,
    icon: ProjectIcon,
}

/// Pure-`Send` pre-decoded `rune.launch.list` payload staged by `PrewarmedWindowBoot`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct PrewarmedSavedList {
    server_base: String,
    projects: Vec<DecodedProject>,
    sessions: Vec<SessionInfo>,
}

#[cfg(not(target_arch = "wasm32"))]
static PREWARMED_LIST: Mutex<Option<PrewarmedSavedList>> = Mutex::new(None);

/// Pure-`Send` decode of `rune.launch.list` ahead of `App::new_window` with zero global/shared
/// side effects until [`restore`] confirms eligibility.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn prewarm(server_base: &str) -> Option<PrewarmedSavedList> {
    if !super::super::boot::reached() {
        return None;
    }
    let (projects, sessions) = decode_saved_list(server_base)?;
    Some(PrewarmedSavedList { server_base: server_base.to_owned(), projects, sessions })
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn stage_prewarmed(list: PrewarmedSavedList) {
    let mut guard = PREWARMED_LIST.lock().unwrap_or_else(PoisonError::into_inner);
    *guard = Some(list);
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn clear_prewarmed() {
    let mut guard = PREWARMED_LIST.lock().unwrap_or_else(PoisonError::into_inner);
    *guard = None;
}

#[cfg(not(target_arch = "wasm32"))]
fn take_prewarmed(server_base: &str) -> Option<(Vec<DecodedProject>, Vec<SessionInfo>)> {
    let mut guard = PREWARMED_LIST.lock().unwrap_or_else(PoisonError::into_inner);
    if guard.as_ref().is_some_and(|p| p.server_base == server_base) {
        guard.take().map(|p| (p.projects, p.sessions))
    } else {
        None
    }
}

fn decode_saved_list(server_base: &str) -> Option<(Vec<DecodedProject>, Vec<SessionInfo>)> {
    let (storage_key, server_id) = super::scope(server_base, KEY);
    let raw = crate::storage::text(GLOBAL, &storage_key)?;
    let saved = parse_saved_list(&raw)
        .filter(|p| p.v == Some(VERSION) && p.server.as_deref() == Some(server_id.as_str()))?;
    let sessions_raw = saved.sessions?;
    let mut sessions = SessionInfo::parse_sessions_bytes(sessions_raw.get().as_bytes()).ok()?;
    if sessions.is_empty() {
        return None;
    }
    let projects = saved
        .projects
        .map_or_else(Vec::new, |raw_projects| parse_projects_stream(raw_projects.get()));
    // A saved row says nothing about who holds the session's browser now.
    sessions.iter_mut().for_each(|x| x.browser = BrowserGrant::Unread);
    Some((projects, sessions))
}

/// Applies decoded project entries into `opencode-kit`'s scoped VCS/git/meta/sandbox stores and
/// builds [`Project`] values. Called only after [`restore`] passes every eligibility guard.
fn materialize_projects(decoded: Vec<DecodedProject>) -> Vec<Project> {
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
            let dir_trimmed = opencode_kit::path::trim(&project.directory);
            let mut deduped: Vec<String> = Vec::with_capacity(sandboxes.len());
            for s in sandboxes {
                let st = opencode_kit::path::trim(&s);
                if !opencode_kit::path::same(st, dir_trimmed)
                    && !deduped
                        .iter()
                        .any(|x| opencode_kit::path::same(opencode_kit::path::trim(x), st))
                {
                    deduped.push(s);
                }
            }
            if !deduped.is_empty() {
                opencode_kit::model::set_project_sandboxes(&project.id, deduped);
            }
        }
        out.push(project);
    }
    out
}

/// Before the first frame of a window whose server answers after it, or as soon after as the
/// server has taken the launch's connection: the saved list. True when it was put back.
pub(crate) fn restore(s: &mut App) -> bool {
    if !s.persists() || !crate::servers::runtime::active(s).is_sidecar() || !s.sessions.is_empty() || s.launch.saved_list.is_some() || !super::super::boot::reached() {
        return false;
    }
    let crate::Source::Live { server, .. } = &*s.source else { return false };
    let server_base = server.base.clone();
    #[cfg(not(target_arch = "wasm32"))]
    let decoded = take_prewarmed(&server_base).or_else(|| decode_saved_list(&server_base));
    #[cfg(target_arch = "wasm32")]
    let decoded = decode_saved_list(&server_base);
    let Some((raw_projects, sessions)) = decoded else {
        return false;
    };
    let projects = materialize_projects(raw_projects);
    rune::marks::mark("state.list");
    let ids = sessions.iter().map(|x| x.id.to_string()).collect();
    *s.projects = projects;
    s.sessions_listed(sessions);
    let used = crate::tabs::load_projects(&server_base).unwrap_or_default();
    s.init_used_projects(Some(used));
    s.sort_projects();
    s.launch.saved_list = Some(SavedList { sessions: ids });
    true
}
/// Zero-allocation strict JSON drain rejecting lone surrogates and out-of-range numbers.
struct StrictIgnored;

impl<'de> Deserialize<'de> for StrictIgnored {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(StrictIgnored, StrictIgnored);
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(StrictIgnored)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
                Ok(StrictIgnored)
            }
        }
        d.deserialize_any(V)
    }
}

struct StrictLenientU64(Option<u64>);

impl<'de> Deserialize<'de> for StrictLenientU64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StrictLenientU64;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictLenientU64(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictLenientU64(None)) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(StrictLenientU64(None)) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(StrictLenientU64(Some(v))) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(StrictLenientU64(u64::try_from(v).ok())) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(StrictLenientU64(None)) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(StrictLenientU64(None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(StrictLenientU64(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
                Ok(StrictLenientU64(None))
            }
        }
        d.deserialize_any(V)
    }
}

struct StrictLenientI64(i64);

impl<'de> Deserialize<'de> for StrictLenientI64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StrictLenientI64;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictLenientI64(0)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictLenientI64(0)) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(StrictLenientI64(0)) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(StrictLenientI64(v)) }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(StrictLenientI64(i64::try_from(v).unwrap_or_else(|_| (v as f64) as i64))) }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> { Ok(StrictLenientI64(v as i64)) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(StrictLenientI64(0)) }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(StrictLenientI64(0))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
                Ok(StrictLenientI64(0))
            }
        }
        d.deserialize_any(V)
    }
}

struct StrictLenientStr<'de>(Option<Cow<'de, str>>);

impl<'de> Deserialize<'de> for StrictLenientStr<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StrictLenientStr<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("any JSON") }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictLenientStr(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(StrictLenientStr(None)) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(StrictLenientStr(None)) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(StrictLenientStr(None)) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(StrictLenientStr(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(StrictLenientStr(None)) }
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> { Ok(StrictLenientStr(Some(Cow::Borrowed(v)))) }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> { Ok(StrictLenientStr(Some(Cow::Owned(v.to_owned())))) }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> { Ok(StrictLenientStr(Some(Cow::Owned(v)))) }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(StrictLenientStr(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
                Ok(StrictLenientStr(None))
            }
        }
        d.deserialize_any(V)
    }
}

impl StrictLenientStr<'_> {
    fn into_string(self) -> Option<String> {
        self.0.map(Cow::into_owned)
    }
}
struct SavedListPayload<'de> {
    v: Option<u64>,
    server: Option<Cow<'de, str>>,
    projects: Option<&'de RawValue>,
    sessions: Option<&'de RawValue>,
}

/// Streams the top-level `rune.launch.list` object without building an outer `serde_json::Value`
/// DOM, borrowing `"projects"` and `"sessions"` raw slices directly from the boot-packet `Arc<str>`.
fn parse_saved_list(raw: &str) -> Option<SavedListPayload<'_>> {
    struct V;
    impl<'de> Visitor<'de> for V {
        lenient_arms!(Option<SavedListPayload<'de>>, None);
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<StrictIgnored>()?.is_some() {}
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut v = None;
            let mut server = None;
            let mut projects = None;
            let mut sessions = None;
            while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                match &*key {
                    "v" => v = map.next_value::<StrictLenientU64>()?.0,
                    "server" => server = map.next_value::<StrictLenientStr<'de>>()?.0,
                    "projects" => projects = Some(map.next_value::<&'de RawValue>()?),
                    "sessions" => sessions = Some(map.next_value::<&'de RawValue>()?),
                    _ => {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
            }
            Ok(Some(SavedListPayload { v, server, projects, sessions }))
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    let payload = de.deserialize_any(V).ok()??;
    de.end().ok()?;
    Some(payload)
}

/// Streams a saved `"projects"` array (or `{"data":[...]}`) directly into pure [`DecodedProject`]
/// entries without building `Value` DOM trees or mutating global stores.
fn parse_projects_stream(raw: &str) -> Vec<DecodedProject> {
    #[derive(Default)]
    struct WireTime {
        active: i64,
        updated: i64,
    }
    impl<'de> Deserialize<'de> for WireTime {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                lenient_arms!(WireTime, WireTime::default());
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                    while seq.next_element::<StrictIgnored>()?.is_some() {}
                    Ok(WireTime::default())
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut out = WireTime::default();
                    while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                        match &*key {
                            "active" => out.active = map.next_value::<StrictLenientI64>()?.0,
                            "updated" => out.updated = map.next_value::<StrictLenientI64>()?.0,
                            _ => {
                                map.next_value::<StrictIgnored>()?;
                            }
                        }
                    }
                    Ok(out)
                }
            }
            d.deserialize_any(V)
        }
    }

    struct WireIcon(ProjectIcon);
    impl<'de> Deserialize<'de> for WireIcon {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                lenient_arms!(WireIcon, WireIcon(ProjectIcon::default()));
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                    while seq.next_element::<StrictIgnored>()?.is_some() {}
                    Ok(WireIcon(ProjectIcon::default()))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut url = OptSharedStr::default();
                    let mut override_url = OptSharedStr::default();
                    let mut color = OptSharedStr::default();
                    while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                        match &*key {
                            "url" => {
                                url = map
                                    .next_value::<StrictLenientStr<'de>>()?
                                    .0
                                    .as_deref()
                                    .map_or_else(OptSharedStr::default, OptSharedStr::new);
                            }
                            "override" => {
                                override_url = map
                                    .next_value::<StrictLenientStr<'de>>()?
                                    .0
                                    .as_deref()
                                    .map_or_else(OptSharedStr::default, OptSharedStr::new);
                            }
                            "color" => {
                                color = map
                                    .next_value::<StrictLenientStr<'de>>()?
                                    .0
                                    .as_deref()
                                    .map_or_else(OptSharedStr::default, OptSharedStr::new);
                            }
                            _ => {
                                map.next_value::<StrictIgnored>()?;
                            }
                        }
                    }
                    Ok(WireIcon(ProjectIcon { url, override_url, color }))
                }
            }
            d.deserialize_any(V)
        }
    }

    struct WireCommands(Option<String>);
    impl<'de> Deserialize<'de> for WireCommands {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                lenient_arms!(WireCommands, WireCommands(None));
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                    while seq.next_element::<StrictIgnored>()?.is_some() {}
                    Ok(WireCommands(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut start = None;
                    while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                        if &*key == "start" {
                            start = map.next_value::<StrictLenientStr<'de>>()?.into_string();
                        } else {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                    Ok(WireCommands(start))
                }
            }
            d.deserialize_any(V)
        }
    }

    struct WireSandboxes(Vec<String>);
    impl<'de> Deserialize<'de> for WireSandboxes {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                lenient_arms!(WireSandboxes, WireSandboxes(Vec::new()));
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
                    Ok(WireSandboxes(Vec::new()))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                    let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                    while let Some(s) = seq.next_element::<StrictLenientStr<'de>>()? {
                        if let Some(s) = s.into_string().filter(|s| !s.is_empty()) {
                            out.push(s);
                        }
                    }
                    Ok(WireSandboxes(out))
                }
            }
            d.deserialize_any(V)
        }
    }

    struct WireProject(Option<DecodedProject>);
    impl<'de> Deserialize<'de> for WireProject {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                lenient_arms!(WireProject, WireProject(None));
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                    while seq.next_element::<StrictIgnored>()?.is_some() {}
                    Ok(WireProject(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut id = None;
                    let mut canonical = None;
                    let mut worktree = None;
                    let mut vcs = None;
                    let mut name = None;
                    let mut start = None;
                    let mut sandboxes = Vec::new();
                    let mut time = WireTime::default();
                    let mut icon = ProjectIcon::default();
                    while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                        match &*key {
                            "id" => id = map.next_value::<StrictLenientStr<'de>>()?.into_string(),
                            "canonical" => canonical = map.next_value::<StrictLenientStr<'de>>()?.into_string(),
                            "worktree" => worktree = map.next_value::<StrictLenientStr<'de>>()?.into_string(),
                            "vcs" => vcs = map.next_value::<StrictLenientStr<'de>>()?.into_string(),
                            "name" => name = map.next_value::<StrictLenientStr<'de>>()?.into_string(),
                            "commands" => start = map.next_value::<WireCommands>()?.0,
                            "sandboxes" => sandboxes = map.next_value::<WireSandboxes>()?.0,
                            "time" => time = map.next_value::<WireTime>()?,
                            "icon" => icon = map.next_value::<WireIcon>()?.0,
                            _ => {
                                map.next_value::<StrictIgnored>()?;
                            }
                        }
                    }
                    let dir = canonical.or(worktree).unwrap_or_default();
                    if dir.is_empty() {
                        return Ok(WireProject(None));
                    }
                    let id = id.unwrap_or_default();
                    let active = if time.active > 0 { time.active } else { time.updated };
                    Ok(WireProject(Some(DecodedProject {
                        id,
                        dir,
                        vcs,
                        name,
                        start,
                        sandboxes,
                        active,
                        icon,
                    })))
                }
            }
            d.deserialize_any(V)
        }
    }

    fn decode_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<Vec<DecodedProject>, A::Error> {
        let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(WireProject(item)) = seq.next_element::<WireProject>()? {
            if let Some(project) = item {
                out.push(project);
            }
        }
        Ok(out)
    }

    struct ProjectSeq(Vec<DecodedProject>);
    impl<'de> Deserialize<'de> for ProjectSeq {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct SeqV;
            impl<'de> Visitor<'de> for SeqV {
                lenient_arms!(ProjectSeq, ProjectSeq(Vec::new()));
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    Ok(ProjectSeq(decode_seq(seq)?))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
                    Ok(ProjectSeq(Vec::new()))
                }
            }
            d.deserialize_any(SeqV)
        }
    }

    struct RootV;
    impl<'de> Visitor<'de> for RootV {
        lenient_arms!(Vec<DecodedProject>, Vec::new());
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            decode_seq(seq)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                if &*key == "data" {
                    out = map.next_value::<ProjectSeq>()?.0;
                } else {
                    map.next_value::<StrictIgnored>()?;
                }
            }
            Ok(out)
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    match de.deserialize_any(RootV) {
        Ok(projects) if de.end().is_ok() => projects,
        _ => Vec::new(),
    }
}
/// Keeps what the app's own server lists now, for the next launch. Only a list the server gave:
/// a window still showing the saved one writes nothing.
pub(crate) fn save(s: &App) {
    let own = crate::servers::runtime::active(s);
    if !s.persists() || !own.is_sidecar() || s.launch.saved_list.is_some() || !matches!(s.launch.phase(own.as_str()), Some(super::super::Phase::Connected)) {
        return;
    }
    let crate::Source::Live { server, .. } = &*s.source else { return };
    let tabs: FxHashSet<&str> = s.tabs.iter().filter(|t| !t.is_draft()).map(|t| t.id.as_str()).collect();
    let mut roots: Vec<&SessionInfo> = s.sessions.iter().filter(|x| x.parent.is_none() && !x.is_archived()).collect();
    // Only which roots are the newest `SESSIONS` matters (the list keeps the server's order), so
    // an O(N) partition replaces the sort. The id breaks ties, so the set is the one a sort picks.
    if roots.len() > SESSIONS {
        roots.select_nth_unstable_by_key(SESSIONS, |x| (std::cmp::Reverse(s.recent_page.time(x)), &x.id));
        roots.truncate(SESSIONS);
    }
    let newest: FxHashSet<&str> = roots.iter().map(|x| x.id.as_str()).collect();
    // In the list's own order, so a launch sorts what the server sorted.
    let sessions: Vec<Value> = s.sessions.iter().filter(|x| newest.contains(x.id.as_str()) || tabs.contains(x.id.as_str())).map(session_json).collect();
    if sessions.is_empty() {
        return;
    }
    let projects: Vec<Value> = s.projects.iter().map(project_json).collect();
    let (storage_key, server_id) = super::scope(&server.base, KEY);
    let value = json!({ "v": VERSION, "server": server_id.as_str(), "projects": projects, "sessions": sessions });
    // An unchanged list writes nothing (`storage::set`).
    crate::storage::set_json(GLOBAL, &storage_key, &value);
}

/// Evicts the consumed `rune.launch.list` boot row from storage RAM once post-boot reads
/// complete, keeping its persisted SQLite/`localStorage` copy intact for the next launch.
pub(crate) fn evict(server_base: &str) {
    let (storage_key, _) = super::scope(server_base, KEY);
    crate::storage::with_storage(move |st| {
        let _ = st.evict_cold_state(GLOBAL, &storage_key);
    });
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
