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
use std::fmt;

use opencode_kit::model::{BrowserGrant, Project, SessionInfo};
use rustc_hash::FxHashSet;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, json, value::RawValue};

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

/// Before the first frame of a window whose server answers after it, or as soon after as the
/// server has taken the launch's connection: the saved list. True when it was put back.
pub(crate) fn restore(s: &mut App) -> bool {
    if !s.persists() || !crate::servers::runtime::active(s).is_sidecar() || !s.sessions.is_empty() || s.launch.saved_list.is_some() || !super::super::boot::reached() {
        return false;
    }
    let crate::Source::Live { server, .. } = &*s.source else { return false };
    let server_base = server.base.clone();
    let (storage_key, server_id) = super::scope(&server_base, KEY);
    let Some(raw) = crate::storage::text(GLOBAL, &storage_key) else {
        return false;
    };
    let Some(saved) = parse_saved_list(&raw)
        .filter(|p| p.v == Some(VERSION) && p.server.as_deref() == Some(server_id.as_str()))
    else {
        return false;
    };
    let Some(sessions_raw) = saved.sessions else {
        return false;
    };
    let Ok(mut sessions) = SessionInfo::parse_sessions_bytes(sessions_raw.get().as_bytes()) else {
        return false;
    };
    if sessions.is_empty() {
        return false;
    }
    let projects = saved
        .projects
        .map_or_else(Vec::new, |raw_projects| parse_projects_stream(raw_projects.get()));
    // A saved row says nothing about who holds the session's browser now.
    sessions.iter_mut().for_each(|x| x.browser = BrowserGrant::Unread);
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

fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

macro_rules! lenient_arms {
    ($ty:ty, $default:expr) => {
        type Value = $ty;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("any JSON value")
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<$ty, E> { Ok($default) }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<$ty, E> { Ok($default) }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<$ty, E> { Ok($default) }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<$ty, E> { Ok($default) }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<$ty, E> { Ok($default) }
        fn visit_none<E: de::Error>(self) -> Result<$ty, E> { Ok($default) }
        fn visit_unit<E: de::Error>(self) -> Result<$ty, E> { Ok($default) }
    };
}

struct KeyStr<'de>(Cow<'de, str>);

impl<'de> de::Deserialize<'de> for KeyStr<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = KeyStr<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object key")
            }
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(KeyStr(Cow::Borrowed(v)))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(KeyStr(Cow::Owned(v.to_owned())))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(KeyStr(Cow::Owned(v)))
            }
        }
        d.deserialize_str(V)
    }
}

struct LenientU64(Option<u64>);

impl<'de> de::Deserialize<'de> for LenientU64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = LenientU64;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(LenientU64(Some(v))) }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(LenientU64(u64::try_from(v).ok())) }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(LenientU64(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(LenientU64(None)) }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(LenientU64(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientU64(None)) }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientU64(None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(LenientU64(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(LenientU64(None))
            }
        }
        d.deserialize_any(V)
    }
}

struct LenientStr<'de>(Option<Cow<'de, str>>);

impl<'de> de::Deserialize<'de> for LenientStr<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = LenientStr<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(LenientStr(Some(Cow::Borrowed(v))))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(LenientStr(Some(Cow::Owned(v.to_owned()))))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(LenientStr(Some(Cow::Owned(v))))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(LenientStr(None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(LenientStr(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(LenientStr(None))
            }
        }
        d.deserialize_any(V)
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
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut v = None;
            let mut server = None;
            let mut projects = None;
            let mut sessions = None;
            while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                match &*key {
                    "v" => v = map.next_value::<LenientU64>()?.0,
                    "server" => server = map.next_value::<LenientStr<'de>>()?.0,
                    "projects" => projects = Some(map.next_value::<&'de RawValue>()?),
                    "sessions" => sessions = Some(map.next_value::<&'de RawValue>()?),
                    _ => {
                        map.next_value::<IgnoredAny>()?;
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

/// Streams a saved `"projects"` array (or `{"data":[...]}`) one element at a time through
/// `opencode_kit::model::parse_project` so per-project metadata, VCS, and sandbox stores populate
/// identically while keeping peak DOM allocation to a single project entry.
fn parse_projects_stream(raw: &str) -> Vec<Project> {
    fn decode_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<Vec<Project>, A::Error> {
        let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(item) = seq.next_element::<Value>()? {
            if let Some(project) = opencode_kit::model::parse_project(&item) {
                out.push(project);
            }
        }
        Ok(out)
    }

    struct ProjectSeq(Vec<Project>);
    impl<'de> de::Deserialize<'de> for ProjectSeq {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct SeqV;
            impl<'de> Visitor<'de> for SeqV {
                lenient_arms!(ProjectSeq, ProjectSeq(Vec::new()));
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    Ok(ProjectSeq(decode_seq(seq)?))
                }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                    drain_map(map)?;
                    Ok(ProjectSeq(Vec::new()))
                }
            }
            d.deserialize_any(SeqV)
        }
    }

    struct RootV;
    impl<'de> Visitor<'de> for RootV {
        lenient_arms!(Vec<Project>, Vec::new());
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            decode_seq(seq)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                if &*key == "data" {
                    out = map.next_value::<ProjectSeq>()?.0;
                } else {
                    map.next_value::<IgnoredAny>()?;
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
