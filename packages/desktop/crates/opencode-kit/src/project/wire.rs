//! Single-pass streaming lenient JSON byte decoders for `/api/worktree`, `/api/project`,
//! `/api/location`, `/api/session/active`, `/api/vcs/branch`, and `/api/vcs`.
//!
//! Uses [`crate::json::lenient::StrictIgnored`] and `StrictLenient*` so unread fields drain
//! without allocating a `serde_json::Value` DOM while preserving strict RFC 8259 syntax,
//! duplicate-key last-wins semantics, and lone-surrogate sanitization identically to
//! [`crate::json::from_slice`].

use std::marker::PhantomData;

use rustc_hash::FxHashSet;
use serde::de::{self, Deserialize, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

use super::{LocationInfo, LocationVcsInfo, ProjectMeta, VcsHeadInfo};
use crate::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientStr, StrictLenientString, lenient_arms, strict_drain_map,
    strict_drain_seq,
};
use crate::model::{OptSharedStr, Project, ProjectIcon};

/// Decoded `/api/project` row carrying sidecar store metadata before batched commit in
/// [`super::commit_projects`].
pub struct WireProject {
    pub(super) project: Project,
    pub(super) has_vcs: bool,
    pub(super) is_git: bool,
    pub(super) meta: ProjectMeta,
    pub(super) sandboxes: Vec<String>,
}

macro_rules! strict_map {
    ($lt:lifetime, $ty:ty, $default:expr, |$map:ident| $body:block) => {
        impl<$lt> Deserialize<$lt> for $ty {
            fn deserialize<D: Deserializer<$lt>>(d: D) -> Result<Self, D::Error> {
                struct V;
                impl<$lt> Visitor<$lt> for V {
                    lenient_arms!($ty, $default);
                    fn visit_seq<A: SeqAccess<$lt>>(self, seq: A) -> Result<$ty, A::Error> {
                        strict_drain_seq(seq)?;
                        Ok($default)
                    }
                    fn visit_map<A: MapAccess<$lt>>(self, mut $map: A) -> Result<$ty, A::Error> $body
                }
                d.deserialize_any(V)
            }
        }
    };
}

trait SeqItem: Sized {
    type Out;
    fn into_out(self) -> Option<Self::Out>;
}

struct StrictSeq<I: SeqItem>(Option<Vec<I::Out>>, PhantomData<fn() -> I>);

impl<'de, I: SeqItem + Deserialize<'de>> Deserialize<'de> for StrictSeq<I> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<I>(PhantomData<fn() -> I>);
        impl<'de, I: SeqItem + Deserialize<'de>> Visitor<'de> for V<I> {
            lenient_arms!(StrictSeq<I>, StrictSeq(None, PhantomData));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<StrictSeq<I>, A::Error> {
                strict_drain_map(map)?;
                Ok(StrictSeq(None, PhantomData))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<StrictSeq<I>, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<I>()? {
                    if let Some(v) = item.into_out() {
                        out.push(v);
                    }
                }
                Ok(StrictSeq(Some(out), PhantomData))
            }
        }
        d.deserialize_any(V::<I>(PhantomData))
    }
}

/// Decodes either a top-level JSON array (`[...]`) or an object envelope (`{"data": [...]}`).
struct DataList<I: SeqItem>(Vec<I::Out>, PhantomData<fn() -> I>);

impl<'de, I: SeqItem + Deserialize<'de>> Deserialize<'de> for DataList<I> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<I>(PhantomData<fn() -> I>);
        impl<'de, I: SeqItem + Deserialize<'de>> Visitor<'de> for V<I> {
            lenient_arms!(DataList<I>, DataList(Vec::new(), PhantomData));
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<DataList<I>, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<I>()? {
                    if let Some(v) = item.into_out() {
                        out.push(v);
                    }
                }
                Ok(DataList(out, PhantomData))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<DataList<I>, A::Error> {
                let mut out = Vec::new();
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    if &*k == "data" {
                        out = map.next_value::<StrictSeq<I>>()?.0.unwrap_or_default();
                    } else {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
                Ok(DataList(out, PhantomData))
            }
        }
        d.deserialize_any(V::<I>(PhantomData))
    }
}

struct StrictStringItem(Option<String>);

impl SeqItem for StrictStringItem {
    type Out = String;
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}

impl<'de> Deserialize<'de> for StrictStringItem {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Self(StrictLenientString::deserialize(d)?.0))
    }
}

/// Matches `int_of(v: &Value)`: `v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).unwrap_or(0)`.
struct StrictLossyI64(i64);

impl<'de> Deserialize<'de> for StrictLossyI64 {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StrictLossyI64;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(StrictLossyI64(0))
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(StrictLossyI64(0))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(StrictLossyI64(0))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(StrictLossyI64(v))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(StrictLossyI64(i64::try_from(v).unwrap_or(v as f64 as i64)))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                Ok(StrictLossyI64(v as i64))
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(StrictLossyI64(0))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(StrictLossyI64(0))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok(StrictLossyI64(0))
            }
        }
        d.deserialize_any(V)
    }
}

// ---------------------------------------------------------------------------------------------
// `/api/worktree` — single-pass `(directories, managed)` decoder

struct WorktreeItem {
    directory: Option<String>,
    managed: bool,
}

strict_map!(
    'de,
    WorktreeItem,
    WorktreeItem { directory: None, managed: false },
    |map| {
        let mut directory = None;
        let mut managed = false;
        while let Some(k) = map.next_key::<KeyStr<'de>>()? {
            match &*k {
                "directory" => directory = map.next_value::<StrictLenientString>()?.0,
                "strategy" => managed = map.next_value::<StrictLenientStr<'de>>()?.0.is_some(),
                _ => {
                    map.next_value::<StrictIgnored>()?;
                }
            }
        }
        Ok(WorktreeItem { directory, managed })
    }
);

fn read_worktree_seq<'de, A: SeqAccess<'de>>(
    mut seq: A,
    root_trimmed: &str,
) -> Result<(Vec<String>, Vec<String>), A::Error> {
    let mut dirs: Vec<String> = Vec::new();
    let mut managed: Vec<String> = Vec::new();
    while let Some(item) = seq.next_element::<WorktreeItem>()? {
        let Some(dir) = item.directory else { continue };
        let dt = crate::path::trim(&dir);
        if crate::path::same(dt, root_trimmed) {
            continue;
        }
        let add_dir = !dirs
            .iter()
            .any(|x| crate::path::same(crate::path::trim(x), dt));
        let add_managed = item.managed
            && !managed
                .iter()
                .any(|x| crate::path::same(crate::path::trim(x), dt));
        match (add_dir, add_managed) {
            (true, true) => {
                managed.push(dir.clone());
                dirs.push(dir);
            }
            (true, false) => dirs.push(dir),
            (false, true) => managed.push(dir),
            (false, false) => {}
        }
    }
    Ok((dirs, managed))
}

struct WorktreeSeqSeed<'a>(&'a str);

impl<'de> DeserializeSeed<'de> for WorktreeSeqSeed<'_> {
    type Value = (Vec<String>, Vec<String>);
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V<'a>(&'a str);
        impl<'de> Visitor<'de> for V<'_> {
            lenient_arms!((Vec<String>, Vec<String>), (Vec::new(), Vec::new()));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok((Vec::new(), Vec::new()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                read_worktree_seq(seq, self.0)
            }
        }
        d.deserialize_any(V(self.0))
    }
}

struct WorktreeRootSeed<'a>(&'a str);

impl<'de> DeserializeSeed<'de> for WorktreeRootSeed<'_> {
    type Value = (Vec<String>, Vec<String>);
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V<'a>(&'a str);
        impl<'de> Visitor<'de> for V<'_> {
            lenient_arms!((Vec<String>, Vec<String>), (Vec::new(), Vec::new()));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                read_worktree_seq(seq, self.0)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut pair = (Vec::new(), Vec::new());
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    if &*k == "data" {
                        pair = map.next_value_seed(WorktreeSeqSeed(self.0))?;
                    } else {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
                Ok(pair)
            }
        }
        d.deserialize_any(V(self.0))
    }
}

/// Decodes `(directories, managed)` from `GET /api/worktree?projectID=…` in one zero-DOM pass,
/// excluding `root` and deduplicating paths identically to [`super::parse_worktrees`] and
/// [`super::parse_managed_worktrees`].
pub fn parse_worktrees_pair_bytes(
    bytes: &[u8],
    root: &str,
) -> Result<(Vec<String>, Vec<String>), String> {
    let root_trimmed = crate::path::trim(root);
    crate::json::parse_utf8_with(bytes, |text| {
        let mut de = serde_json::Deserializer::from_str(text);
        let out = WorktreeRootSeed(root_trimmed).deserialize(&mut de)?;
        de.end()?;
        Ok(out)
    })
    .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------------------------
// `/api/project`

#[derive(Default)]
struct WireCommands {
    start: String,
}

strict_map!('de, WireCommands, WireCommands::default(), |map| {
    let mut start = String::new();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "start" {
            start = map.next_value::<StrictLenientString>()?.0.unwrap_or_default();
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(WireCommands { start })
});

#[derive(Default)]
struct WireProjectTime {
    active: i64,
    updated: i64,
}

strict_map!('de, WireProjectTime, WireProjectTime::default(), |map| {
    let mut out = WireProjectTime::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "active" => out.active = map.next_value::<StrictLossyI64>()?.0,
            "updated" => out.updated = map.next_value::<StrictLossyI64>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(out)
});

#[derive(Default)]
struct WireProjectIcon(ProjectIcon);

strict_map!('de, WireProjectIcon, WireProjectIcon::default(), |map| {
    let mut icon = ProjectIcon::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "url" => {
                icon.url = OptSharedStr::new(
                    map.next_value::<StrictLenientStr<'de>>()?.0.as_deref().unwrap_or(""),
                );
            }
            "override" => {
                icon.override_url = OptSharedStr::new(
                    map.next_value::<StrictLenientStr<'de>>()?.0.as_deref().unwrap_or(""),
                );
            }
            "color" => {
                icon.color = OptSharedStr::new(
                    map.next_value::<StrictLenientStr<'de>>()?.0.as_deref().unwrap_or(""),
                );
            }
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(WireProjectIcon(icon))
});

struct WireProjectItem(Option<WireProject>);

impl SeqItem for WireProjectItem {
    type Out = WireProject;
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}

strict_map!('de, WireProjectItem, WireProjectItem(None), |map| {
    let mut canonical: Option<String> = None;
    let mut worktree: Option<String> = None;
    let mut vcs: Option<String> = None;
    let mut id = String::new();
    let mut raw_name: Option<String> = None;
    let mut start = String::new();
    let mut raw_sandboxes: Option<Vec<String>> = None;
    let mut time = WireProjectTime::default();
    let mut icon = ProjectIcon::default();

    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "canonical" => canonical = map.next_value::<StrictLenientString>()?.0,
            "worktree" => worktree = map.next_value::<StrictLenientString>()?.0,
            "vcs" => vcs = map.next_value::<StrictLenientString>()?.0,
            "id" => id = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "name" => raw_name = map.next_value::<StrictLenientString>()?.0,
            "commands" => start = map.next_value::<WireCommands>()?.start,
            "sandboxes" => raw_sandboxes = map.next_value::<StrictSeq<StrictStringItem>>()?.0,
            "time" => time = map.next_value::<WireProjectTime>()?,
            "icon" => icon = map.next_value::<WireProjectIcon>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }

    let dir = canonical.or(worktree).unwrap_or_default();
    if dir.is_empty() {
        return Ok(WireProjectItem(None));
    }
    let has_vcs = vcs.as_deref().is_some_and(|v| !v.is_empty());
    let is_git = vcs.as_deref() == Some("git");
    let trimmed_name = raw_name.as_deref().map_or("", str::trim);
    let meta = ProjectMeta { name: trimmed_name.to_owned(), start };
    let fallback = Some(crate::path::basename(&dir)).filter(|n| !n.is_empty()).unwrap_or(&dir);
    let name = if trimmed_name.is_empty() { fallback } else { trimmed_name }.to_owned();

    let mut sandboxes: Vec<String> = Vec::new();
    if let Some(items) = raw_sandboxes {
        let dir_trimmed = crate::path::trim(&dir);
        for s in items {
            if s.is_empty() {
                continue;
            }
            let st = crate::path::trim(&s);
            if !crate::path::same(st, dir_trimmed)
                && !sandboxes.iter().any(|x| crate::path::same(crate::path::trim(x), st))
            {
                sandboxes.push(s);
            }
        }
    }

    let active = if time.active > 0 { time.active } else { time.updated };
    let project = Project { id, name, directory: dir, active, icon };
    Ok(WireProjectItem(Some(WireProject { project, has_vcs, is_git, meta, sandboxes })))
});

/// Streams `GET /api/project` JSON bytes directly into [`WireProject`] rows without building a
/// `serde_json::Value` DOM. Pass the result to [`super::commit_projects`] inside the target
/// server's [`super::with_project_scope`] to update sidecar stores in one batched pass.
pub fn parse_projects_wire_bytes(bytes: &[u8]) -> Result<Vec<WireProject>, String> {
    crate::json::from_slice::<DataList<WireProjectItem>>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------------------------
// `/api/location`

#[derive(Default)]
struct WireLocationProject {
    id: Option<String>,
    directory: Option<String>,
    canonical: Option<String>,
    vcs: Option<String>,
}

strict_map!('de, WireLocationProject, WireLocationProject::default(), |map| {
    let mut out = WireLocationProject::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "id" => out.id = map.next_value::<StrictLenientString>()?.0,
            "directory" => out.directory = map.next_value::<StrictLenientString>()?.0,
            "canonical" => out.canonical = map.next_value::<StrictLenientString>()?.0,
            "vcs" => out.vcs = map.next_value::<StrictLenientString>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(out)
});

#[derive(Default)]
struct WireLocationPayload {
    directory: String,
    project: WireLocationProject,
}

strict_map!('de, WireLocationPayload, WireLocationPayload::default(), |map| {
    let mut out = WireLocationPayload::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "directory" => out.directory = map.next_value::<StrictLenientString>()?.0.unwrap_or_default(),
            "project" => out.project = map.next_value::<WireLocationProject>()?,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(out)
});

#[derive(Default)]
struct WireLocationRoot(WireLocationPayload);

strict_map!('de, WireLocationRoot, WireLocationRoot::default(), |map| {
    let mut has_data = false;
    let mut data = WireLocationPayload::default();
    let mut flat = WireLocationPayload::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "data" => {
                has_data = true;
                data = map.next_value::<WireLocationPayload>()?;
            }
            "directory" => {
                flat.directory = map.next_value::<StrictLenientString>()?.0.unwrap_or_default();
            }
            "project" => {
                flat.project = map.next_value::<WireLocationProject>()?;
            }
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(WireLocationRoot(if has_data { data } else { flat }))
});

/// Streams `GET /api/location` JSON bytes directly into [`LocationInfo`] without building a
/// `serde_json::Value` DOM.
pub fn parse_location_bytes(bytes: &[u8]) -> Result<Option<LocationInfo>, String> {
    let payload = crate::json::from_slice::<WireLocationRoot>(bytes)
        .map_err(|e| e.to_string())?
        .0;
    let directory = payload.directory;
    let project_directory = payload.project.directory.unwrap_or_default();
    if directory.is_empty() && project_directory.is_empty() {
        return Ok(None);
    }
    let canonical = {
        let c = payload.project.canonical.unwrap_or_default();
        if c.is_empty() {
            if project_directory.is_empty() {
                directory.clone()
            } else {
                project_directory.clone()
            }
        } else {
            c
        }
    };
    Ok(Some(LocationInfo {
        directory: if directory.is_empty() {
            project_directory.clone()
        } else {
            directory
        },
        project_id: payload.project.id.unwrap_or_default(),
        project_directory: if project_directory.is_empty() {
            canonical.clone()
        } else {
            project_directory
        },
        canonical,
    }))
}

/// Streams `GET /api/location` JSON bytes directly into [`LocationVcsInfo`] (`project.{id,canonical,vcs}`)
/// without building a `serde_json::Value` DOM.
pub fn parse_location_vcs_bytes(bytes: &[u8]) -> Result<LocationVcsInfo, String> {
    let p = crate::json::from_slice::<WireLocationRoot>(bytes)
        .map_err(|e| e.to_string())?
        .0
        .project;
    Ok(LocationVcsInfo {
        id: p.id,
        canonical: p.canonical,
        vcs: p.vcs,
    })
}

// ---------------------------------------------------------------------------------------------
// `/api/session/active`

fn push_unique_key(keys: &mut Vec<String>, seen: &mut Option<FxHashSet<String>>, k: KeyStr<'_>) {
    if let Some(set) = seen.as_mut() {
        if !set.contains(&*k) {
            let owned = k.0.into_owned();
            set.insert(owned.clone());
            keys.push(owned);
        }
        return;
    }
    if keys.iter().any(|existing| existing.as_str() == &*k) {
        return;
    }
    let owned = k.0.into_owned();
    keys.push(owned);
    if keys.len() == 16 {
        *seen = Some(keys.iter().cloned().collect());
    }
}

struct StrictObjectKeys(Vec<String>);

strict_map!('de, StrictObjectKeys, StrictObjectKeys(Vec::new()), |map| {
    let mut keys = Vec::new();
    let mut seen = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        map.next_value::<StrictIgnored>()?;
        push_unique_key(&mut keys, &mut seen, k);
    }
    Ok(StrictObjectKeys(keys))
});

struct ActiveSessionsRoot(Vec<String>);

strict_map!('de, ActiveSessionsRoot, ActiveSessionsRoot(Vec::new()), |map| {
    let mut has_data = false;
    let mut data_keys = Vec::new();
    let mut flat_keys = Vec::new();
    let mut flat_seen = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "data" {
            has_data = true;
            data_keys = map.next_value::<StrictObjectKeys>()?.0;
        } else {
            map.next_value::<StrictIgnored>()?;
            if !has_data {
                push_unique_key(&mut flat_keys, &mut flat_seen, k);
            }
        }
    }
    Ok(ActiveSessionsRoot(if has_data { data_keys } else { flat_keys }))
});

/// Streams `GET /api/session/active` JSON bytes to extract active session ID keys while draining
/// nested status objects via [`StrictIgnored`].
pub fn parse_active_session_ids_bytes(bytes: &[u8]) -> Result<Vec<String>, String> {
    crate::json::from_slice::<ActiveSessionsRoot>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------------------------
// `/api/vcs/branch`

/// Streams `GET /api/vcs/branch` JSON bytes directly into branch names (`[...]` or `{"data": [...]}`).
pub fn parse_branches_bytes(bytes: &[u8]) -> Result<Vec<String>, String> {
    crate::json::from_slice::<DataList<StrictStringItem>>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------------------------
// `/api/vcs`

#[derive(Default)]
struct WireVcsBranch {
    current: Option<String>,
    default: Option<String>,
}

strict_map!('de, WireVcsBranch, WireVcsBranch::default(), |map| {
    let mut out = WireVcsBranch::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "current" => out.current = map.next_value::<StrictLenientString>()?.0,
            "default" => out.default = map.next_value::<StrictLenientString>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(out)
});

#[derive(Default)]
struct WireVcsFields {
    branch: WireVcsBranch,
    provider: Option<String>,
}

strict_map!('de, WireVcsFields, WireVcsFields::default(), |map| {
    let mut out = WireVcsFields::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "branch" => out.branch = map.next_value::<WireVcsBranch>()?,
            "provider" => out.provider = map.next_value::<StrictLenientString>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(out)
});

#[derive(Default)]
struct WireVcsRoot(VcsHeadInfo);

strict_map!('de, WireVcsRoot, WireVcsRoot::default(), |map| {
    let mut data = WireVcsFields::default();
    let mut flat = WireVcsFields::default();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "data" => data = map.next_value::<WireVcsFields>()?,
            "branch" => flat.branch = map.next_value::<WireVcsBranch>()?,
            "provider" => flat.provider = map.next_value::<StrictLenientString>()?.0,
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(WireVcsRoot(VcsHeadInfo {
        branch_current: data.branch.current.or(flat.branch.current),
        branch_default: data.branch.default.or(flat.branch.default),
        provider: data.provider.or(flat.provider),
    }))
});

pub(super) fn parse_vcs_head_bytes(bytes: &[u8]) -> Result<VcsHeadInfo, String> {
    crate::json::from_slice::<WireVcsRoot>(bytes)
        .map(|r| r.0)
        .map_err(|e| e.to_string())
}
