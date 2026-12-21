//! Pinned tabs, from every server the app keeps live, in one list per window, as OpenCode
//! Desktop keeps them (`shell/tabs/schema.ts`): each tab carries its server, so a window mixes
//! sessions of the app's own server, servers added by address and plugins' servers. The list,
//! the saved titles and the closed tabs live in the window's own rows (`windows::store`,
//! `opencode.window.<id>.dat`'s `tabs`, `tabs.info` and `tabs.closed`), never on a server.
//!
//! A fresh profile's first window reads Desktop's list after its first frame (read-only, in
//! process) so the two show the same tabs; without Desktop it starts with none.

pub mod actions;
// Omit `tab-badges` (and its 57,479 B `STRAY_ICON`) from shipped bundled macOS builds, while
// keeping it registered for unbundled native runs, `stories` (`exports::tab_badges`), and
// instrumented PGO training builds (`pgo-train-macos.sh` runs `--scene tab-badges`).
#[cfg(all(not(target_arch = "wasm32"), any(not(bundle_assets), pgo_generate, feature = "stories")))]
pub mod badges;
pub mod hints;
pub(crate) mod navigation;
pub mod pins;
pub mod recently_closed;
pub mod sections;
pub mod snooze;
pub mod strip_motion;
pub(crate) mod undo_history;

use std::borrow::Cow;
use std::sync::Arc;

use opencode_servers::tabs as doc;
use opencode_kit::servers::{ServerKey, TabKey};

use crate::Route;

/// What a tab holds: a session, or Desktop's "New session" draft (`TabStorage.Draft`), which
/// becomes a session tab in its place when its first prompt goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TabKind {
    Session,
    Draft,
}

/// Immutable identity fields of a [`Tab`], exposed read-only via [`std::ops::Deref`] (with no
/// `DerefMut`) so direct writes to `id`, `kind`, or `server` fail at compile time instead of
/// letting `cached_uid` drift out of sync.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TabIdentity {
    /// A session's id, or a draft's own `draft_…` id.
    pub id: String,
    pub kind: TabKind,
    /// The server its session is on, or where a draft's session will start.
    pub server: ServerKey,
}

#[derive(Clone, Debug)]
pub struct Tab {
    identity: TabIdentity,
    /// The title and directory when the tab was saved, for a session outside the loaded list.
    /// A draft's directory is where its session will start; its title is unused.
    pub title: String,
    pub directory: String,
    /// Precomputed [`Tab::uid`] backing [`Tab::uid_str`] without per-commit `String` allocations.
    cached_uid: Arc<str>,
}

impl std::ops::Deref for Tab {
    type Target = TabIdentity;

    #[inline]
    fn deref(&self) -> &TabIdentity {
        &self.identity
    }
}

impl PartialEq for Tab {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity
            && self.title == other.title
            && self.directory == other.directory
    }
}

impl Eq for Tab {}

impl std::hash::Hash for Tab {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.identity.hash(state);
        self.title.hash(state);
        self.directory.hash(state);
    }
}

fn compute_uid(kind: TabKind, server: &ServerKey, id: &str) -> Arc<str> {
    match kind {
        TabKind::Session if !server.is_sidecar() => Arc::from(format!("{id}~{:08x}", fnv(server.as_str()))),
        TabKind::Session | TabKind::Draft => Arc::from(id),
    }
}

impl Tab {
    /// A tab for session `id` on the server the window works against now.
    pub fn session(id: impl Into<String>, title: impl Into<String>, directory: impl Into<String>) -> Tab {
        Tab::session_on(id, crate::servers::runtime::current(), title, directory)
    }

    /// A tab for session `id` on an explicit `server`.
    pub fn session_on(id: impl Into<String>, server: ServerKey, title: impl Into<String>, directory: impl Into<String>) -> Tab {
        let id = id.into();
        let cached_uid = compute_uid(TabKind::Session, &server, &id);
        Tab {
            identity: TabIdentity { id, kind: TabKind::Session, server },
            title: title.into(),
            directory: directory.into(),
            cached_uid,
        }
    }

    /// A draft tab whose session will start on the server the window works against now.
    pub fn draft(id: impl Into<String>, directory: impl Into<String>) -> Tab {
        let id = id.into();
        let server = crate::servers::runtime::current();
        let cached_uid = compute_uid(TabKind::Draft, &server, &id);
        Tab {
            identity: TabIdentity { id, kind: TabKind::Draft, server },
            title: String::new(),
            directory: directory.into(),
            cached_uid,
        }
    }

    /// The tab on `server` instead.
    pub fn on(mut self, server: ServerKey) -> Tab {
        self.set_server(server);
        self
    }

    /// Updates `server` in place while keeping the cached [`Tab::uid`] synchronized.
    pub fn set_server(&mut self, server: ServerKey) {
        if self.identity.server != server {
            self.identity.server = server;
            if self.identity.kind == TabKind::Session {
                self.cached_uid = compute_uid(self.identity.kind, &self.identity.server, &self.identity.id);
            }
        }
    }

    /// Consumes the tab and returns its owned `id`.
    #[inline]
    pub fn into_id(self) -> String {
        self.identity.id
    }

    /// Consumes the tab and returns its owned `(server, id)`.
    #[inline]
    pub fn into_server_id(self) -> (ServerKey, String) {
        (self.identity.server, self.identity.id)
    }

    pub fn is_draft(&self) -> bool {
        self.identity.kind == TabKind::Draft
    }

    /// Whether it is this session's tab on `server`, or this draft's.
    pub fn is(&self, server: &ServerKey, id: &str) -> bool {
        self.identity.id == id && (self.is_draft() || self.identity.server == *server)
    }

    /// The page this tab shows.
    pub fn route(&self) -> Route {
        match self.identity.kind {
            TabKind::Session => Route::session(self.identity.server.clone(), self.identity.id.clone()),
            TabKind::Draft => Route::Draft(self.identity.id.clone()),
        }
    }

    /// Borrowed unique tab identifier (`Tab::uid`), cached on the tab for zero-allocation hot paths.
    #[inline]
    pub fn uid_str(&self) -> &str {
        debug_assert!(
            match self.identity.kind {
                TabKind::Session => session_uid_eq(&self.identity.server, &self.identity.id, &self.cached_uid),
                TabKind::Draft => self.identity.id.as_str() == &*self.cached_uid,
            },
            "Tab::cached_uid out of sync with (kind, server, id)",
        );
        &self.cached_uid
    }

    /// What the strips, menus and keys call it: unique among a window's tabs, as Desktop's
    /// `tabKey` is. A draft's id, a session's id on the app's own server, and on another server the
    /// id marked with its server, so a session two keys list (one server added twice) is two tabs.
    pub fn uid(&self) -> String {
        self.uid_str().to_owned()
    }

    /// Zero-allocation equivalent of `self.uid() == key`.
    #[inline]
    pub fn uid_eq(&self, key: &str) -> bool {
        self.uid_str() == key
    }

    /// Its identity in the window's file (`tabKey`).
    pub fn key(&self) -> TabKey {
        match self.kind {
            TabKind::Session => TabKey::session(self.server.clone(), self.id.clone()),
            TabKind::Draft => TabKey::draft(self.id.clone()),
        }
    }

    /// Pure-data descriptor shared with feature crates (`projects`, `session-menu`).
    pub fn summary(&self) -> opencode_runtime::TabSummary {
        opencode_runtime::TabSummary {
            uid: self.uid(),
            id: self.id.clone(),
            directory: self.directory.clone(),
            server: self.server.clone(),
            is_draft: self.is_draft(),
        }
    }

    /// The tab as the window's file keeps it, with what `tabs.info` saves of it.
    pub fn to_doc(&self) -> (doc::Tab, doc::TabInfo) {
        let text = |s: &str| (!s.is_empty()).then(|| s.to_owned());
        match self.kind {
            TabKind::Session => (doc::Tab::Session(doc::SessionTab::new(self.server.clone(), &self.id)), doc::TabInfo { title: text(&self.title), directory: text(&self.directory), prompted: None }),
            TabKind::Draft => (doc::Tab::Draft(doc::DraftTab::new(&self.id, self.server.clone(), &self.directory)), doc::TabInfo::default()),
        }
    }

    pub fn from_doc(tab: &doc::Tab, info: Option<&doc::TabInfo>) -> Tab {
        let field = |f: fn(&doc::TabInfo) -> &Option<String>| info.and_then(|i| f(i).clone()).unwrap_or_default();
        match tab {
            doc::Tab::Session(t) => Tab::session_on(t.session_id.clone(), t.server.clone(), field(|i| &i.title), field(|i| &i.directory)),
            doc::Tab::Draft(d) => {
                let cached_uid = compute_uid(TabKind::Draft, &d.server, &d.draft_id);
                Tab {
                    identity: TabIdentity { id: d.draft_id.clone(), kind: TabKind::Draft, server: d.server.clone() },
                    title: String::new(),
                    directory: d.directory.clone(),
                    cached_uid,
                }
            }
        }
    }
}

/// Session `id` on `server` as tabs and inbox rows name it (`Tab::uid`).
pub fn session_uid(server: &ServerKey, id: &str) -> String {
    if server.is_sidecar() { id.to_owned() } else { format!("{id}~{:08x}", fnv(server.as_str())) }
}

/// Zero-allocation equivalent of `session_uid(server, id) == uid`.
pub fn session_uid_eq(server: &ServerKey, id: &str, uid: &str) -> bool {
    if server.is_sidecar() {
        id == uid
    } else {
        let Some(hex) = uid.strip_prefix(id).and_then(|s| s.strip_prefix('~')) else {
            return false;
        };
        hex.len() == 8
            && hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && u32::from_str_radix(hex, 16) == Ok(fnv(server.as_str()))
    }
}

/// FNV-1a: the same mark for a server on every run (element keys stay put across launches).
fn fnv(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}

/// Single-line title for an unsent draft: the first non-empty line with internal whitespace
/// collapsed to single spaces, or "New session" when blank.
///
/// Matches official `packages/app/src/shell/navigation/source.ts:146` and
/// `packages/app/src/shell/titlebar/inbox.tsx:436` (`draftText(...).split("\n")[0]`), while also
/// splitting on `\r` and Unicode line/paragraph separators so multi-line drafts never wrap inside
/// a fixed-height sidebar row.
pub fn draft_title(raw: Option<&str>) -> String {
    raw.and_then(|text| {
        text.split(opencode_ui::style::is_line_break).find_map(|line| {
            let trimmed = line.trim();
            (!trimmed.is_empty()).then(|| opencode_ui::style::collapse_inline_whitespace(trimmed))
        })
    })
    .unwrap_or_else(|| opencode_i18n::t!("command.session.new").to_owned())
}

/// A tab's label: drafts, sessions still starting and untitled sessions all read "Session", as
/// a missing or timestamped fallback title does (`sessionTabTitle`). Any embedded line breaks or
/// non-space whitespace are collapsed to single spaces so sidebar rows stay single-line.
pub fn tab_title(title: &str) -> String {
    tab_title_cow(title).into_owned()
}

/// Borrowed counterpart to [`tab_title`], returning `Cow::Borrowed` unless embedded non-space
/// whitespace must be collapsed.
pub(crate) fn tab_title_cow(title: &str) -> Cow<'_, str> {
    let trimmed = title.trim();
    let fallback = ["New session - ", "Child session - "].iter().any(|p| trimmed.strip_prefix(p).is_some_and(is_iso_stamp));
    let fallback_title = opencode_i18n::t!("session.tab.session");
    if trimmed.is_empty() || fallback {
        Cow::Borrowed(fallback_title)
    } else {
        opencode_ui::style::single_line_title(trimmed, fallback_title)
    }
}

/// `2026-07-11T09:20:00.000Z`, as JavaScript's `toISOString` writes it.
fn is_iso_stamp(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 24
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'.',
            23 => *c == b'Z',
            _ => c.is_ascii_digit(),
        })
}

/// A fresh draft id, unique as a session id is (Desktop uses a UUID).
pub fn draft_id() -> String {
    let id = opencode_kit::client::session_id();
    format!("draft_{}", id.strip_prefix("ses_").unwrap_or(&id))
}

/// How many closed tabs Desktop keeps for reopening (`CLOSED_TAB_LIMIT`).
pub const CLOSED_LIMIT: usize = 100;

/// The side tab section a tab was in when closed, so ⇧⌘T puts it back in its section (even
/// recreating a 1-tab section that dissolved when its last tab closed).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ClosedGroup {
    pub id: String,
    pub name: String,
    pub member_index: usize,
    pub collapsed: bool,
}

/// A closed session tab and the place it had (`TabStorage.ClosedTab`). `prompted`: its session
/// had a prompt, so "Recently closed" lists it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ClosedTab {
    pub tab: Tab,
    pub index: usize,
    pub prompted: bool,
    pub group: Option<ClosedGroup>,
}

/// Closed tabs, oldest first, as Desktop's `tabs.closed`: a session appears once, at its latest
/// close, keyed by its server and id (`shell/tabs/closed.ts`). Beyond Desktop, which disposes a
/// closed draft with its words, a draft tab closed with something in it is kept too, with when it
/// closed (`DRAFT_DAYS`), and ⇧⌘T reopens it whole; `Recently closed` lists sessions only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Closed(Vec<ClosedTab>, Vec<(String, i64)>);

/// How long a closed draft stays reopenable.
pub const DRAFT_DAYS: i64 = 7;

impl Closed {
    pub fn push(&mut self, entry: ClosedTab) {
        self.0.retain(|e| !e.tab.is(&entry.tab.server, &entry.tab.id));
        self.0.push(entry);
        let over = self.0.len().saturating_sub(CLOSED_LIMIT);
        self.0.drain(..over);
        let kept: Vec<&str> = self.0.iter().filter(|e| e.tab.is_draft()).map(|e| e.tab.id.as_str()).collect();
        self.1.retain(|(id, _)| kept.contains(&id.as_str()));
    }

    /// A draft tab closed at `at_ms` with something in it: reopenable.
    pub fn push_draft(&mut self, entry: ClosedTab, at_ms: i64) {
        let id = entry.tab.id.clone();
        self.push(entry);
        self.1.retain(|(d, _)| *d != id);
        self.1.push((id, at_ms));
    }

    /// Every entry, oldest first, drafts included.
    pub fn entries(&self) -> impl Iterator<Item = &ClosedTab> + '_ {
        self.0.iter()
    }

    /// The closed drafts as the window keeps them (`rune.closedDrafts`): id, server, folder, place, when.
    pub fn drafts_json(&self) -> serde_json::Value {
        self.1.iter().filter_map(|(id, at)| {
            let e = self.0.iter().find(|e| e.tab.is_draft() && e.tab.id == *id)?;
            Some(serde_json::json!({ "draftID": id, "server": e.tab.server.as_str(), "directory": e.tab.directory, "index": e.index, "closedAt": at }))
        }).collect()
    }

    /// Takes back the closed drafts kept as `drafts_json` writes them, dropping those closed more
    /// than `DRAFT_DAYS` before `now_ms`; the ids of those dropped, whose words go.
    pub fn take_drafts_json(&mut self, v: &serde_json::Value, now_ms: i64) -> Vec<String> {
        let mut expired = Vec::new();
        for d in v.as_array().into_iter().flatten() {
            let (Some(id), Some(at)) = (d["draftID"].as_str(), d["closedAt"].as_i64()) else { continue };
            if now_ms - at > DRAFT_DAYS * 24 * 3600 * 1000 {
                expired.push(id.to_owned());
                continue;
            }
            let mut tab = Tab::draft(id, d["directory"].as_str().unwrap_or_default());
            if let Some(srv) = d["server"].as_str().filter(|s| !s.is_empty()) {
                tab.set_server(ServerKey::new(srv));
            }
            let entry = ClosedTab { tab, index: d["index"].as_u64().unwrap_or(0) as usize, prompted: false, group: None };
            self.push_draft(entry, at);
        }
        expired
    }

    /// Takes the newest closed tab that isn't open again (or `target`'s), dropping stale ones
    /// passed on the way (`takeClosedTab`).
    pub fn take(&mut self, open: &[Tab], target: Option<&str>) -> Option<ClosedTab> {
        self.take_skip(open, target, |_| false)
    }

    /// `take`, skipping entries matched by `skip` (e.g. tabs on hidden servers) while leaving
    /// skipped entries in place so unhiding restores them (`packages/app/src/shell/tabs/closed.ts`,
    /// `opencode#67520`).
    pub fn take_skip(&mut self, open: &[Tab], target: Option<&str>, skip: impl Fn(&ClosedTab) -> bool) -> Option<ClosedTab> {
        let taken = self.take_entry(open, target, skip)?;
        self.1.retain(|(id, _)| *id != taken.tab.id);
        Some(taken)
    }

    /// Takes the closed session tab for `(server, id)` if it isn't open again.
    pub fn take_on(&mut self, open: &[Tab], server: &ServerKey, id: &str) -> Option<ClosedTab> {
        let at = self.0.iter().rposition(|e| e.tab.kind == TabKind::Session && e.tab.is(server, id))?;
        let is_open = open.iter().any(|t| t.kind == TabKind::Session && t.is(server, id));
        (!is_open).then(|| self.0.remove(at))
    }

    fn take_entry(&mut self, open: &[Tab], target: Option<&str>, skip: impl Fn(&ClosedTab) -> bool) -> Option<ClosedTab> {
        let is_open = |e: &ClosedTab| open.iter().any(|t| t.kind == e.tab.kind && t.is(&e.tab.server, &e.tab.id));
        if let Some(key) = target {
            if let Some(at) = self.0.iter().rposition(|e| e.tab.uid_eq(key)) {
                return (!skip(&self.0[at]) && !is_open(&self.0[at])).then(|| self.0.remove(at));
            }
            let mut matched = self.0.iter().enumerate().filter(|(_, e)| e.tab.id == key);
            let (at, entry) = matched.next()?;
            let blocked = matched.next().is_some() || skip(entry) || is_open(entry);
            return (!blocked).then(|| self.0.remove(at));
        }
        let mut i = self.0.len();
        while i > 0 {
            i -= 1;
            if is_open(&self.0[i]) {
                self.0.remove(i);
                continue;
            }
            if skip(&self.0[i]) {
                continue;
            }
            return Some(self.0.remove(i));
        }
        None
    }

    /// Newest first, without tabs open again (`listClosedTabs`).
    pub fn list<'a>(&'a self, open: &'a [Tab]) -> impl Iterator<Item = &'a ClosedTab> + 'a {
        self.0.iter().rev().filter(|e| !e.tab.is_draft()).filter(|e| !open.iter().any(|t| t.kind == TabKind::Session && t.is(&e.tab.server, &e.tab.id)))
    }

    /// Sessions of `server` that are gone for good leave the list (`removeClosedTabs`).
    pub fn remove_on(&mut self, server: &ServerKey, gone: impl Fn(&str) -> bool) {
        self.0.retain(|e| e.tab.server != *server || !gone(&e.tab.id));
    }

    /// Sessions of the server the window works against now that are gone for good leave the
    /// list (`removeClosedTabs`).
    pub fn remove(&mut self, gone: impl Fn(&str) -> bool) {
        self.remove_on(&crate::servers::runtime::current(), gone);
    }

    /// `tabs.closed`, as the window's file keeps it.
    pub fn to_doc(&self) -> Vec<doc::ClosedTab> {
        self.0
            .iter()
            .filter(|e| !e.tab.is_draft())
            .map(|e| {
                let (_, mut info) = e.tab.to_doc();
                info.prompted = e.prompted.then_some(true);
                doc::ClosedTab { tab: doc::SessionTab::new(e.tab.server.clone(), &e.tab.id), index: e.index as u64, info: (!info.is_empty()).then_some(info) }
            })
            .collect()
    }

    pub fn from_doc(list: &[doc::ClosedTab]) -> Closed {
        let mut closed = Closed::default();
        for c in list {
            let tab = Tab::from_doc(&doc::Tab::Session(c.tab.clone()), c.info.as_ref());
            closed.push(ClosedTab { tab, index: c.index as usize, prompted: c.info.as_ref().and_then(|i| i.prompted).unwrap_or(false), group: None });
        }
        closed
    }
}

/// The app-wide keys (Desktop's `opencode.global.dat`).
const GLOBAL: &str = "opencode.global.dat";

/// The saved UI zoom (1.0 is 100%), Desktop's global `zoom`.
pub fn load_zoom() -> Option<f32> {
    let raw = crate::storage::text(GLOBAL, "zoom")?;
    parse_zoom_str(&raw)
}

pub fn save_zoom(zoom: f32) {
    crate::storage::set_json(GLOBAL, "zoom", &serde_json::json!(f64::from((zoom * 100.0).round()) / 100.0));
}

/// Saved project membership for `server` (an address) from Desktop's `opencode.global.dat / server`:
/// `server.usedProjectIDs` and migrated V1 `server.projects[scope][].worktree`.
pub fn load_projects(server: &str) -> crate::projects::SavedProjects {
    let Some(raw) = crate::storage::text(GLOBAL, "server") else {
        return crate::projects::SavedProjects::default();
    };
    let primary = scope(server);
    let legacy_fallback = (primary == opencode_kit::servers::ServerScope::LOCAL)
        .then(|| opencode_kit::servers::key::normalize_server_url(server))
        .flatten()
        .filter(|fb| fb.as_str() != primary.as_str());
    parse_saved_projects(&raw, &primary, None, legacy_fallback.as_deref())
}

/// Saved project membership for `key` (`ServerScope.fromServerKey`, `runtime/server/scope.ts:25-30`),
/// falling back to `server_base` for legacy address-keyed entries (`usedProjectIDs` for non-sidecar
/// keys, and `server.projects` for both sidecar and non-sidecar keys).
pub fn load_projects_for_key(key: &ServerKey, server_base: &str) -> crate::projects::SavedProjects {
    let Some(raw) = crate::storage::text(GLOBAL, "server") else {
        return crate::projects::SavedProjects::default();
    };
    let primary = key.scope();
    let used_fallback = (!key.is_sidecar())
        .then(|| ServerKey::new(server_base).scope())
        .filter(|fb| fb.as_str() != opencode_kit::servers::ServerScope::LOCAL && *fb != primary);
    let legacy_fallback = used_fallback
        .as_ref()
        .map(|fb| fb.as_str().to_owned())
        .or_else(|| {
            key.is_sidecar()
                .then(|| opencode_kit::servers::key::normalize_server_url(server_base))
                .flatten()
                .filter(|fb| fb.as_str() != primary.as_str())
        });
    parse_saved_projects(
        &raw,
        primary.as_str(),
        used_fallback.as_ref().map(opencode_kit::servers::ServerScope::as_str),
        legacy_fallback.as_deref(),
    )
}

fn parse_zoom_str(raw: &str) -> Option<f32> {
    serde_json::from_str::<opencode_kit::json::lenient::StrictLenientF64>(raw)
        .ok()?
        .0
        .map(|v| v as f32)
}

fn parse_saved_projects(
    raw: &str,
    primary: &str,
    used_fallback: Option<&str>,
    legacy_fallback: Option<&str>,
) -> crate::projects::SavedProjects {
    use opencode_kit::json::lenient::{
        KeyStr, StrictIgnored, StrictLenientString, strict_drain_map, strict_drain_seq,
    };
    use serde::de::{
        Deserialize, DeserializeOwned, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor,
    };

    trait OptStringList: DeserializeOwned {
        fn into_opt_vec(self) -> Option<Vec<String>>;
    }

    struct StrictStringArray(Option<Vec<String>>);
    impl<'de> Deserialize<'de> for StrictStringArray {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                opencode_kit::json::lenient::lenient_arms!(StrictStringArray, StrictStringArray(None));
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                    strict_drain_map(map)?;
                    Ok(StrictStringArray(None))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                    let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                    while let Some(StrictLenientString(s)) = seq.next_element::<StrictLenientString>()? {
                        if let Some(s) = s {
                            out.push(s);
                        }
                    }
                    Ok(StrictStringArray(Some(out)))
                }
            }
            d.deserialize_any(V)
        }
    }
    impl OptStringList for StrictStringArray {
        fn into_opt_vec(self) -> Option<Vec<String>> {
            self.0
        }
    }

    struct StrictWorktreeEntry(Option<String>);
    impl<'de> Deserialize<'de> for StrictWorktreeEntry {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                opencode_kit::json::lenient::lenient_arms!(StrictWorktreeEntry, StrictWorktreeEntry(None));
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    strict_drain_seq(seq)?;
                    Ok(StrictWorktreeEntry(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut worktree = None;
                    while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                        if &*key == "worktree" {
                            worktree = map.next_value::<StrictLenientString>()?.0.filter(|s| !s.is_empty());
                        } else {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                    Ok(StrictWorktreeEntry(worktree))
                }
            }
            d.deserialize_any(V)
        }
    }

    struct StrictWorktreeArray(Option<Vec<String>>);
    impl<'de> Deserialize<'de> for StrictWorktreeArray {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                opencode_kit::json::lenient::lenient_arms!(StrictWorktreeArray, StrictWorktreeArray(None));
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                    strict_drain_map(map)?;
                    Ok(StrictWorktreeArray(None))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                    let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                    while let Some(StrictWorktreeEntry(w)) = seq.next_element::<StrictWorktreeEntry>()? {
                        if let Some(w) = w {
                            out.push(w);
                        }
                    }
                    Ok(StrictWorktreeArray(Some(out)))
                }
            }
            d.deserialize_any(V)
        }
    }
    impl OptStringList for StrictWorktreeArray {
        fn into_opt_vec(self) -> Option<Vec<String>> {
            self.0
        }
    }

    struct ScopedListSeed<'a, T> {
        primary: &'a str,
        fallback: Option<&'a str>,
        fallback_on_empty: bool,
        _marker: std::marker::PhantomData<fn() -> T>,
    }

    impl<'de, T: OptStringList> DeserializeSeed<'de> for ScopedListSeed<'_, T> {
        type Value = Option<Vec<String>>;
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            struct V<'a, T> {
                primary: &'a str,
                fallback: Option<&'a str>,
                fallback_on_empty: bool,
                _marker: std::marker::PhantomData<fn() -> T>,
            }
            impl<'de, T: OptStringList> Visitor<'de> for V<'_, T> {
                opencode_kit::json::lenient::lenient_arms!(Option<Vec<String>>, None);
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    strict_drain_seq(seq)?;
                    Ok(None)
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut primary_val: Option<Option<Vec<String>>> = None;
                    let mut fallback_val: Option<Option<Vec<String>>> = None;
                    while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                        if &*key == self.primary {
                            primary_val = Some(map.next_value::<T>()?.into_opt_vec());
                        } else if self.fallback == Some(&*key) {
                            fallback_val = Some(map.next_value::<T>()?.into_opt_vec());
                        } else {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                    if self.fallback_on_empty {
                        Ok(primary_val
                            .flatten()
                            .filter(|v| !v.is_empty())
                            .or_else(|| fallback_val.flatten()))
                    } else {
                        Ok(primary_val.or(fallback_val).flatten())
                    }
                }
            }
            d.deserialize_any(V::<T> {
                primary: self.primary,
                fallback: self.fallback,
                fallback_on_empty: self.fallback_on_empty,
                _marker: std::marker::PhantomData,
            })
        }
    }

    struct RootV<'a> {
        primary: &'a str,
        used_fallback: Option<&'a str>,
        legacy_fallback: Option<&'a str>,
    }

    impl<'de> Visitor<'de> for RootV<'_> {
        opencode_kit::json::lenient::lenient_arms!(
            crate::projects::SavedProjects,
            crate::projects::SavedProjects::default()
        );
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            strict_drain_seq(seq)?;
            Ok(crate::projects::SavedProjects::default())
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut used_ids = None;
            let mut legacy_worktrees = Vec::new();
            while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                if &*key == "usedProjectIDs" {
                    used_ids = map.next_value_seed(ScopedListSeed::<StrictStringArray> {
                        primary: self.primary,
                        fallback: self.used_fallback,
                        fallback_on_empty: false,
                        _marker: std::marker::PhantomData,
                    })?;
                } else if &*key == "projects" {
                    legacy_worktrees = map
                        .next_value_seed(ScopedListSeed::<StrictWorktreeArray> {
                            primary: self.primary,
                            fallback: self.legacy_fallback,
                            fallback_on_empty: true,
                            _marker: std::marker::PhantomData,
                        })?
                        .unwrap_or_default();
                } else {
                    map.next_value::<StrictIgnored>()?;
                }
            }
            Ok(crate::projects::SavedProjects { used_ids, legacy_worktrees })
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    match de.deserialize_any(RootV { primary, used_fallback, legacy_fallback }) {
        Ok(saved) if de.end().is_ok() => saved,
        _ => crate::projects::SavedProjects::default(),
    }
}
/// The scope Desktop keys a server's projects by (`ServerKey::scope`): the app's own server's
/// is `local`.
fn scope(server: &str) -> String {
    let key = if crate::servers::runtime::own_server().is_some_and(|s| s.base == server) || server == opencode_kit::client::DEFAULT_SERVER { ServerKey::sidecar() } else { ServerKey::new(server) };
    key.scope().to_string()
}

/// Desktop's tabs for its own sidecar server (the local `:4096` service) from the window it
/// wrote last, read once into a fresh profile's first window after the first frame. Read-only
/// and in process (`opencode_storage::native::seed`): the newest of Desktop's databases (its
/// production, Beta and Dev builds). Always returns `None` on `wasm32`.
#[cfg_attr(target_arch = "wasm32", inline)]
pub fn from_beta() -> Option<Vec<Tab>> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (tabs, info) = opencode_storage::desktop_recent_tabs(&crate::dirs::official())?;
        // Desktop's rows are already in the mixed-server shape; its own sidecar's tabs are this app's.
        let beta = opencode_servers::migration::window::from_beta(&tabs, &info);
        let list = beta.tabs.iter().flatten().filter(|t| matches!(t, doc::Tab::Session(s) if s.server.is_sidecar())).map(|t| Tab::from_doc(t, beta.info(&t.key()))).collect();
        Some(list)
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}
