//! Each session's line comments, kept in the app's database (`opencode.comments`, one row per
//! session, Desktop's `CommentStore` shape: `{ comments: Record<file, LineComment[]> }`), so the
//! comments under a file's lines come back after a restart with their cards in the composer
//! (`restore::draft_doc`). Written behind when a session's list changes, never per keystroke in a
//! comment box; read once after the storage opens, off the UI thread.

use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use opencode_kit::json::lenient::{
    KeyStr, SeqItem, StrictIgnored, StrictLenientI64, StrictLenientStr, StrictLenientU64,
    StrictSeq, strict_map,
};
use opencode_kit::servers::ServerKey;
use opencode_kit::servers::key::SCOPE_SEPARATOR;
use rune_kit::diff::Side;
use serde_json::{Value, json};

use super::{LineComment, LineCommentsHost, Range};

pub const NAMESPACE: &str = "opencode.comments";
pub const KEY_PREFIX: &str = "comments:";
const INDEX_THRESHOLD: usize = 16;

pub fn key(server: &ServerKey, session: &str) -> String {
    let srv = server.as_str();
    let mut out = String::with_capacity(KEY_PREFIX.len() + srv.len() + SCOPE_SEPARATOR.len_utf8() + session.len());
    out.push_str(KEY_PREFIX);
    out.push_str(srv);
    out.push(SCOPE_SEPARATOR);
    out.push_str(session);
    out
}

pub fn legacy_key(session: &str) -> String {
    [KEY_PREFIX, session].concat()
}

/// What's kept of the sessions' comments.
#[derive(Default)]
pub struct Saved {
    /// `(server, session)` pairs whose list changed since they were written.
    dirty: HashSet<(ServerKey, String)>,
    /// Legacy unscoped `comments:<session>` rows claimed by an owning server, pending deletion
    /// once the migrated scoped row flushes.
    legacy_on_disk: HashMap<String, ServerKey>,
    /// Servers permanently forgotten before the initial read landed, preventing resurrection.
    forgotten_servers: Vec<ServerKey>,
    /// `(server, session)` pairs cleared before the initial read landed; loaded rows are dropped
    /// and deleted instead of resurrected.
    cleared_sessions: Vec<(ServerKey, String)>,
    /// `(server, session, id)` comments deleted before the initial read landed; matching loaded
    /// comments are filtered out and storage is updated once the read lands.
    deleted_ids: Vec<(ServerKey, String, String)>,
    phase: Phase,
    /// Monotonic dirty/tombstone count on `wasm32` (retries transient failures on fresh writes).
    #[cfg(target_arch = "wasm32")]
    mutation_seq: u64,
}

#[derive(Default)]
struct LoadedComments {
    scoped: Vec<(ServerKey, String, Vec<LineComment>)>,
    legacy: Vec<(String, Vec<LineComment>)>,
}

type SavedSlot = Arc<Mutex<Option<LoadedComments>>>;

#[derive(Default)]
enum Phase {
    /// Nothing read yet.
    #[default]
    Unread,
    /// The rows are being read on the storage thread.
    Reading(SavedSlot),
    /// The stored lists are in.
    Read,
}

impl Saved {
    pub(super) fn estimated_bytes(&self) -> usize {
        use std::mem::size_of;
        let dirty_b = self
            .dirty
            .capacity()
            .saturating_mul(size_of::<(ServerKey, String)>() + 1)
            .saturating_add(self.dirty.iter().fold(0usize, |a, (srv, sid)| {
                a.saturating_add(srv.as_str().len()).saturating_add(sid.capacity())
            }));
        let legacy_b = self
            .legacy_on_disk
            .capacity()
            .saturating_mul(size_of::<(String, ServerKey)>() + 1)
            .saturating_add(self.legacy_on_disk.iter().fold(0usize, |a, (sid, srv)| {
                a.saturating_add(sid.capacity()).saturating_add(srv.as_str().len())
            }));
        let forgotten_b = self
            .forgotten_servers
            .capacity()
            .saturating_mul(size_of::<ServerKey>())
            .saturating_add(self.forgotten_servers.iter().fold(0usize, |a, srv| a.saturating_add(srv.as_str().len())));
        let cleared_b = self
            .cleared_sessions
            .capacity()
            .saturating_mul(size_of::<(ServerKey, String)>())
            .saturating_add(self.cleared_sessions.iter().fold(0usize, |a, (srv, sid)| {
                a.saturating_add(srv.as_str().len()).saturating_add(sid.capacity())
            }));
        let deleted_b = self
            .deleted_ids
            .capacity()
            .saturating_mul(size_of::<(ServerKey, String, String)>())
            .saturating_add(self.deleted_ids.iter().fold(0usize, |a, (srv, sid, id)| {
                a.saturating_add(srv.as_str().len()).saturating_add(sid.capacity()).saturating_add(id.capacity())
            }));
        let phase_b = match &self.phase {
            Phase::Reading(slot) => slot.try_lock().ok().and_then(|g| {
                g.as_ref().map(|loaded| {
                    let scoped_b = loaded
                        .scoped
                        .capacity()
                        .saturating_mul(size_of::<(ServerKey, String, Vec<LineComment>)>())
                        .saturating_add(loaded.scoped.iter().fold(0usize, |a, (srv, sid, list)| {
                            a.saturating_add(srv.as_str().len())
                                .saturating_add(sid.capacity())
                                .saturating_add(list.capacity().saturating_mul(size_of::<LineComment>()))
                        }));
                    let leg_b = loaded
                        .legacy
                        .capacity()
                        .saturating_mul(size_of::<(String, Vec<LineComment>)>())
                        .saturating_add(loaded.legacy.iter().fold(0usize, |a, (sid, list)| {
                            a.saturating_add(sid.capacity())
                                .saturating_add(list.capacity().saturating_mul(size_of::<LineComment>()))
                        }));
                    scoped_b.saturating_add(leg_b)
                })
            }).unwrap_or(0),
            Phase::Unread | Phase::Read => 0,
        };
        dirty_b.saturating_add(legacy_b).saturating_add(forgotten_b).saturating_add(cleared_b).saturating_add(deleted_b).saturating_add(phase_b)
    }

    #[cfg(target_arch = "wasm32")] #[inline] fn bump_mutation(&mut self) { self.mutation_seq = self.mutation_seq.wrapping_add(1); }
    #[cfg(not(target_arch = "wasm32"))] #[inline] fn bump_mutation(&self) {}
    #[cfg(target_arch = "wasm32")] #[inline] pub(super) fn has_dirty(&self) -> bool { !self.dirty.is_empty() }
    #[cfg(target_arch = "wasm32")] #[inline] pub(super) fn is_reading(&self) -> bool { matches!(self.phase, Phase::Reading(_)) }
    #[cfg(target_arch = "wasm32")] #[inline] pub(super) fn mutation_seq(&self) -> u64 { self.mutation_seq }
    #[cfg(target_arch = "wasm32")] #[inline] pub(super) fn has_tombstones(&self) -> bool {
        !self.forgotten_servers.is_empty() || !self.cleared_sessions.is_empty() || !self.deleted_ids.is_empty()
    }

    /// `(server, sid)`'s list changed.
    pub fn touch(&mut self, server: &ServerKey, sid: &str) {
        self.dirty.insert((server.clone(), sid.to_owned()));
        self.bump_mutation();
    }

    pub(super) fn is_dirty(&self, server: &ServerKey, sid: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool {
        self.dirty.iter().any(|(srv, id)| id == sid && same_peer(srv, server))
    }

    pub(super) fn has_legacy_for_server(&self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool {
        self.legacy_on_disk.values().any(|owner| same_peer(owner, server))
    }

    pub(super) fn touch_legacy_for_server(&mut self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) {
        let mut touched = false;
        for (sid, owner) in &self.legacy_on_disk {
            if same_peer(owner, server) {
                self.dirty.insert((owner.clone(), sid.clone()));
                touched = true;
            }
        }
        if touched { self.bump_mutation(); }
    }

    pub(super) fn needs_forget_filter(&self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool {
        !matches!(self.phase, Phase::Read) && !self.forgotten_servers.iter().any(|f| same_peer(f, server))
    }

    pub(super) fn has_deleted_ids(&self) -> bool {
        !self.deleted_ids.is_empty()
    }

    pub(super) fn needs_clear_fence(
        &self,
        server: &ServerKey,
        sid: &str,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) -> bool {
        !matches!(self.phase, Phase::Read)
            && !self.forgotten_servers.iter().any(|f| same_peer(f, server))
            && !self.cleared_sessions.iter().any(|(cs, csid)| csid == sid && same_peer(cs, server))
    }

    pub(super) fn needs_delete_fence(
        &self,
        server: &ServerKey,
        sid: &str,
        id: &str,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) -> bool {
        !matches!(self.phase, Phase::Read)
            && !self.forgotten_servers.iter().any(|f| same_peer(f, server))
            && !self.cleared_sessions.iter().any(|(cs, csid)| csid == sid && same_peer(cs, server))
            && !self.deleted_ids.iter().any(|(ds, dsid, did)| dsid == sid && did == id && same_peer(ds, server))
    }

    pub(super) fn push_cleared_session(&mut self, server: &ServerKey, sid: &str) {
        if !matches!(self.phase, Phase::Read) {
            self.cleared_sessions.push((server.clone(), sid.to_owned()));
            self.bump_mutation();
        }
    }

    pub(super) fn push_deleted_comment(&mut self, server: &ServerKey, sid: &str, id: &str) {
        if !matches!(self.phase, Phase::Read) {
            self.deleted_ids.push((server.clone(), sid.to_owned(), id.to_owned()));
            self.bump_mutation();
        }
    }

    pub(super) fn record_cleared_session(
        &mut self,
        server: &ServerKey,
        sid: &str,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) {
        if matches!(self.phase, Phase::Read)
            || self.forgotten_servers.iter().any(|f| same_peer(f, server))
        {
            return;
        }
        self.deleted_ids.retain(|(ds, dsid, _)| !(dsid == sid && same_peer(ds, server)));
        if !self.cleared_sessions.iter().any(|(cs, csid)| csid == sid && same_peer(cs, server)) {
            self.cleared_sessions.push((server.clone(), sid.to_owned()));
            self.bump_mutation();
        }
    }

    pub(super) fn record_deleted_comment(
        &mut self,
        server: &ServerKey,
        sid: &str,
        id: &str,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) {
        if matches!(self.phase, Phase::Read)
            || self.forgotten_servers.iter().any(|f| same_peer(f, server))
            || self.cleared_sessions.iter().any(|(cs, csid)| csid == sid && same_peer(cs, server))
        {
            return;
        }
        if !self.deleted_ids.iter().any(|(ds, dsid, did)| dsid == sid && did == id && same_peer(ds, server)) {
            self.deleted_ids.push((server.clone(), sid.to_owned(), id.to_owned()));
            self.bump_mutation();
        }
    }

    pub(super) fn unrecord_deleted_comment(
        &mut self,
        server: &ServerKey,
        sid: &str,
        id: &str,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) {
        self.deleted_ids.retain(|(ds, dsid, did)| !(dsid == sid && did == id && same_peer(ds, server)));
    }

    pub(super) fn record_forgotten(&mut self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) {
        if self.needs_forget_filter(server, &same_peer) {
            self.forgotten_servers.push(server.clone());
            self.bump_mutation();
        }
        self.cleared_sessions.retain(|(cs, _)| !same_peer(cs, server));
        self.deleted_ids.retain(|(ds, _, _)| !same_peer(ds, server));
    }
}

fn side(s: Option<Side>) -> Value {
    match s {
        Some(Side::Old) => "deletions".into(),
        Some(Side::New) => "additions".into(),
        None => Value::Null,
    }
}

fn side_of_str(s: &str) -> Option<Side> {
    match s {
        "deletions" => Some(Side::Old),
        "additions" => Some(Side::New),
        _ => None,
    }
}

fn side_of(v: &Value) -> Option<Side> {
    side_of_str(v.as_str()?)
}

pub fn encode(list: &[LineComment]) -> Value {
    let mut by_file: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    for c in list {
        let mut selection = json!({ "start": c.selection.start, "end": c.selection.end });
        if c.selection.side.is_some() {
            selection["side"] = side(c.selection.side);
        }
        if c.selection.end_side.is_some() {
            selection["endSide"] = side(c.selection.end_side);
        }
        by_file.entry(&c.file).or_default().push(json!({
            "id": c.id,
            "file": c.file,
            "selection": selection,
            "comment": c.comment,
            "time": c.time,
        }));
    }
    json!({ "comments": by_file })
}

pub fn decode(v: &Value) -> Vec<LineComment> {
    let mut list: Vec<LineComment> = v["comments"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .flat_map(|l| l.as_array().into_iter().flatten())
        .filter_map(|c| {
            let s = &c["selection"];
            Some(LineComment {
                id: c["id"].as_str()?.to_owned(),
                file: c["file"].as_str()?.to_owned(),
                selection: Range {
                    start: s["start"].as_u64()? as u32,
                    end: s["end"].as_u64()? as u32,
                    side: side_of(&s["side"]),
                    end_side: side_of(&s["endSide"]),
                },
                comment: c["comment"].as_str()?.to_owned(),
                time: c["time"].as_i64().unwrap_or(0),
            })
        })
        .collect();
    list.sort_by_key(|c| c.time);
    list
}

struct WireSelection(Option<Range>);

strict_map!('de, WireSelection, WireSelection(None), |map| {
    let (mut start, mut end, mut side, mut end_side) = (None, None, None, None);
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "start" => start = map.next_value::<StrictLenientU64>()?.0,
            "end" => end = map.next_value::<StrictLenientU64>()?.0,
            "side" => side = map.next_value::<StrictLenientStr<'de>>()?.0.as_deref().and_then(side_of_str),
            "endSide" => end_side = map.next_value::<StrictLenientStr<'de>>()?.0.as_deref().and_then(side_of_str),
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    Ok(WireSelection(start.zip(end).map(|(start, end)| Range {
        start: start as u32,
        end: end as u32,
        side,
        end_side,
    })))
});

struct WireComment(Option<LineComment>);

impl SeqItem for WireComment {
    type Out = LineComment;
    fn into_out(self) -> Option<Self::Out> {
        self.0
    }
}

strict_map!('de, WireComment, WireComment(None), |map| {
    let (mut id, mut file, mut comment) = (None, None, None);
    let mut selection = None;
    let mut time = 0i64;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        match &*k {
            "id" => id = map.next_value::<StrictLenientStr<'de>>()?.0,
            "file" => file = map.next_value::<StrictLenientStr<'de>>()?.0,
            "selection" => selection = map.next_value::<WireSelection>()?.0,
            "comment" => comment = map.next_value::<StrictLenientStr<'de>>()?.0,
            "time" => time = map.next_value::<StrictLenientI64>()?.0.unwrap_or(0),
            _ => {
                map.next_value::<StrictIgnored>()?;
            }
        }
    }
    let (Some(id), Some(file), Some(selection), Some(comment)) = (id, file, selection, comment) else {
        return Ok(WireComment(None));
    };
    Ok(WireComment(Some(LineComment {
        id: id.into_owned(),
        file: file.into_owned(),
        selection,
        comment: comment.into_owned(),
        time,
    })))
});

struct WireComments(Vec<LineComment>);

strict_map!('de, WireComments, WireComments(Vec::new()), |map| {
    let mut buckets: Vec<Vec<LineComment>> = Vec::new();
    let mut seen: HashMap<Cow<'de, str>, usize> = HashMap::new();
    while let Some(KeyStr(file)) = map.next_key::<KeyStr<'de>>()? {
        let items = map.next_value::<StrictSeq<WireComment>>()?.0;
        match seen.entry(file) {
            Entry::Occupied(entry) => buckets[*entry.get()] = items,
            Entry::Vacant(entry) => {
                entry.insert(buckets.len());
                buckets.push(items);
            }
        }
    }
    drop(seen);
    let list = if buckets.len() <= 1 {
        buckets.pop().unwrap_or_default()
    } else {
        let mut out = Vec::with_capacity(buckets.iter().map(Vec::len).sum());
        for items in buckets {
            out.extend(items);
        }
        out
    };
    Ok(WireComments(list))
});

struct WireRoot(Vec<LineComment>);

strict_map!('de, WireRoot, WireRoot(Vec::new()), |map| {
    let mut list = Vec::new();
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "comments" {
            list = map.next_value::<WireComments>()?.0;
        } else {
            map.next_value::<StrictIgnored>()?;
        }
    }
    Ok(WireRoot(list))
});

// Reserved sentinel honored by `serde_json::Value` when the workspace's `raw_value` feature is
// enabled (at any nesting depth, including ignored/unknown objects; mirrors
// `opencode-storage/src/native/search/index.rs`). Every byte of the token is printable ASCII with
// no short JSON escape, so any key spelling it either contains the literal token or a `\u00XX`
// escape; fall back to `Value` so those rare rows keep exact parity without changing shared
// `StrictIgnored`.
const RAW_VALUE_TOKEN: &str = "$serde_json::private::RawValue";

#[cold]
#[inline(never)]
fn decode_str_value_cold(raw: &str) -> Option<Vec<LineComment>> {
    serde_json::from_str::<Value>(raw).ok().map(|v| decode(&v))
}

/// Streams a persisted `opencode.comments` JSON string directly into sorted [`LineComment`]s
/// without allocating a `serde_json::Value` DOM, preserving `serde_json::from_str::<Value>` +
/// [`decode`] semantics (strict RFC 8259 whitespace and trailing-token checks, lone-surrogate and
/// number-overflow rejection via `StrictIgnored`, wrong-type skipping, `preserve_order`
/// last-key-wins replacement on duplicate keys, and cold `Value` fallback for the reserved
/// `raw_value` sentinel key).
fn decode_str(raw: &str) -> Option<Vec<LineComment>> {
    if raw.contains(RAW_VALUE_TOKEN) || raw.contains("\\u00") {
        return decode_str_value_cold(raw);
    }
    let mut list = serde_json::from_str::<WireRoot>(raw).ok()?.0;
    list.sort_by_key(|c| c.time);
    Some(list)
}

/// Every poll of a window that keeps state: the stored lists are read once, and lists that
/// changed are written. True when stored comments came in.
fn merge_loaded(target: &mut Vec<LineComment>, loaded: Vec<LineComment>) {
    // Comments written meanwhile keep their place after the stored ones.
    let mut fresh = std::mem::replace(target, loaded);
    if !fresh.is_empty() && target.len() > INDEX_THRESHOLD {
        let seen: HashSet<&str> = target.iter().map(|x| x.id.as_str()).collect();
        fresh.retain(|c| !seen.contains(c.id.as_str()));
    } else {
        fresh.retain(|c| !target.iter().any(|x| x.id == c.id));
    }
    target.extend(fresh);
}

fn is_cleared_session(
    host: &dyn LineCommentsHost,
    cleared: &[(ServerKey, String)],
    index: Option<&HashMap<&str, Vec<&ServerKey>>>,
    server: &ServerKey,
    sid: &str,
) -> bool {
    match index {
        Some(map) => map.get(sid).is_some_and(|servers| servers.iter().any(|&cs| host.same_peer_key(cs, server))),
        None => cleared.iter().any(|(cs, csid)| csid == sid && host.same_peer_key(cs, server)),
    }
}

fn is_deleted_comment(
    host: &dyn LineCommentsHost,
    deleted: &[(ServerKey, String, String)],
    index: Option<&HashMap<(&str, &str), Vec<&ServerKey>>>,
    server: &ServerKey,
    sid: &str,
    id: &str,
) -> bool {
    match index {
        Some(map) => map.get(&(sid, id)).is_some_and(|servers| servers.iter().any(|&ds| host.same_peer_key(ds, server))),
        None => deleted.iter().any(|(ds, dsid, did)| dsid == sid && did == id && host.same_peer_key(ds, server)),
    }
}

#[cfg(target_arch = "wasm32")]
mod ops {
    use opencode_kit::servers::ServerKey;
    use crate::line_comments::{LineComment, LineComments, LineCommentsHost, SessionComments, saved::Saved};
    pub(super) type Core = crate::line_comments::saved_bridge::SavedCoreOps;
    #[inline] pub(super) fn resolve(h: &dyn LineCommentsHost, c: Core, s: &ServerKey) -> ServerKey { (c.resolve_bucket)(h, s) }
    #[inline] pub(super) fn has_comments(lc: &LineComments, c: Core, b: &ServerKey, sid: &str) -> bool { (c.session_has_comments)(lc, b, sid) }
    #[inline] pub(super) fn ensure(lc: &mut LineComments, c: Core, b: ServerKey, sid: String) -> &mut SessionComments { (c.ensure_session)(&mut lc.by_server, b, sid) }
    #[inline] pub(super) fn touch(sv: &mut Saved, c: Core, b: &ServerKey, sid: &str) { (c.touch_saved)(sv, b, sid) }
    #[inline] pub(super) fn list<'a>(lc: &'a LineComments, h: &dyn LineCommentsHost, c: Core, s: &ServerKey, sid: &str) -> Option<&'a [LineComment]> { (c.session_list)(lc, h, s, sid) }
}
#[cfg(not(target_arch = "wasm32"))]
mod ops {
    use opencode_kit::servers::ServerKey;
    use crate::line_comments::{LineComment, LineComments, LineCommentsHost, SessionComments, resolve_bucket, saved::Saved};
    pub(super) type Core = ();
    #[inline] pub(super) fn resolve(h: &dyn LineCommentsHost, _: (), s: &ServerKey) -> ServerKey { resolve_bucket(h, s) }
    #[inline] pub(super) fn has_comments(lc: &LineComments, _: (), b: &ServerKey, sid: &str) -> bool { lc.by_server.get(b).and_then(|m| m.get(sid)).is_some_and(|s| !s.list().is_empty()) }
    #[inline] pub(super) fn ensure(lc: &mut LineComments, _: (), b: ServerKey, sid: String) -> &mut SessionComments { lc.by_server.entry(b).or_default().entry(sid).or_default() }
    #[inline] pub(super) fn touch(sv: &mut Saved, _: (), b: &ServerKey, sid: &str) { sv.touch(b, sid) }
    #[inline] pub(super) fn list<'a>(lc: &'a LineComments, h: &dyn LineCommentsHost, _: (), s: &ServerKey, sid: &str) -> Option<&'a [LineComment]> { lc.session_matching(s, sid, |a, b| h.same_peer_key(a, b)).map(SessionComments::list).filter(|l| !l.is_empty()) }
}

/// Reads persisted comment rows once after storage opens and flushes dirty sessions.
pub fn poll(host: &mut dyn LineCommentsHost) -> bool {
    #[cfg(target_arch = "wasm32")] { super::saved_bridge::poll(host) }
    #[cfg(not(target_arch = "wasm32"))] { poll_with(host, ()) }
}

#[cfg(target_arch = "wasm32")]
#[inline(never)]
pub(super) fn poll_impl(host: &mut dyn LineCommentsHost, core: super::saved_bridge::SavedCoreOps) -> bool {
    poll_with(host, core)
}

fn poll_with(host: &mut dyn LineCommentsHost, core: ops::Core) -> bool {
    let mut landed = false;
    enum Action {
        None,
        StartRead,
        Land(LoadedComments),
    }
    let action = match &host.line_comments_untracked().saved.phase {
        Phase::Unread if host.storage_ready() => Action::StartRead,
        Phase::Reading(slot) => {
            let landed = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            match landed {
                Some(loaded) => Action::Land(loaded),
                None => Action::None,
            }
        }
        _ => Action::None,
    };
    match action {
        Action::StartRead => {
            let slot: SavedSlot = Arc::default();
            let (out, wake) = (Arc::clone(&slot), host.waker());
            host.load_saved_comments(
                NAMESPACE,
                Box::new(move |rows| {
                    let mut loaded = LoadedComments::default();
                    for (k, v) in rows {
                        let Some(rest) = k.strip_prefix(KEY_PREFIX) else { continue };
                        let parsed = match rest.split_once(SCOPE_SEPARATOR) {
                            Some((server, session)) if !server.is_empty() && !session.is_empty() => {
                                Some((Some(ServerKey::new(server)), session.to_owned()))
                            }
                            Some(_) => None,
                            None if !rest.is_empty() => Some((None, rest.to_owned())),
                            None => None,
                        };
                        let Some((server, session)) = parsed else { continue };
                        let Some(list) = decode_str(&v) else { continue };
                        match server {
                            Some(srv) => loaded.scoped.push((srv, session, list)),
                            None => loaded.legacy.push((session, list)),
                        }
                    }
                    *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(loaded);
                    if let Some(w) = wake {
                        w();
                    }
                }),
            );
            host.line_comments_mut().saved.phase = Phase::Reading(slot);
        }
        Action::Land(loaded) => {
            let mut delete_keys = Vec::new();
            let (forgotten, cleared, deleted) = {
                let saved = &mut host.line_comments_mut().saved;
                (
                    std::mem::take(&mut saved.forgotten_servers),
                    std::mem::take(&mut saved.cleared_sessions),
                    std::mem::take(&mut saved.deleted_ids),
                )
            };
            let has_rows = !loaded.scoped.is_empty() || (forgotten.is_empty() && !loaded.legacy.is_empty());
            let cleared_by_sid: Option<HashMap<&str, Vec<&ServerKey>>> =
                (has_rows && cleared.len() > INDEX_THRESHOLD).then(|| {
                    let mut map: HashMap<&str, Vec<&ServerKey>> = HashMap::new();
                    for (cs, csid) in &cleared {
                        map.entry(csid.as_str()).or_default().push(cs);
                    }
                    map
                });
            let deleted_by_key: Option<HashMap<(&str, &str), Vec<&ServerKey>>> =
                (has_rows && deleted.len() > INDEX_THRESHOLD).then(|| {
                    let mut map: HashMap<(&str, &str), Vec<&ServerKey>> = HashMap::new();
                    for (ds, dsid, did) in &deleted {
                        map.entry((dsid.as_str(), did.as_str())).or_default().push(ds);
                    }
                    map
                });
            for (server, sid, mut list) in loaded.scoped {
                let is_forgotten = forgotten.iter().any(|f| host.same_peer_key(f, &server));
                let is_cleared = !is_forgotten
                    && is_cleared_session(host, &cleared, cleared_by_sid.as_ref(), &server, &sid);
                if is_forgotten || is_cleared {
                    delete_keys.push(key(&server, &sid));
                    let norm = host.normalize_peer_key(&server);
                    if norm != server {
                        delete_keys.push(key(&norm, &sid));
                    }
                    if is_cleared {
                        let bucket = ops::resolve(host, core, &server);
                        let lc = host.line_comments_mut();
                        if ops::has_comments(lc, core, &bucket, &sid) { ops::touch(&mut lc.saved, core, &bucket, &sid); }
                    }
                    continue;
                }
                let before_len = list.len();
                if !deleted.is_empty() {
                    let ro: &dyn LineCommentsHost = &*host;
                    list.retain(|c| !is_deleted_comment(ro, &deleted, deleted_by_key.as_ref(), &server, &sid, &c.id));
                }
                let filtered = list.len() != before_len;
                if list.is_empty() {
                    if filtered {
                        delete_keys.push(key(&server, &sid));
                        let norm = host.normalize_peer_key(&server);
                        if norm != server {
                            delete_keys.push(key(&norm, &sid));
                        }
                        let bucket = ops::resolve(host, core, &server);
                        let lc = host.line_comments_mut();
                        if ops::has_comments(lc, core, &bucket, &sid) { ops::touch(&mut lc.saved, core, &bucket, &sid); }
                    }
                    continue;
                }
                let bucket = ops::resolve(host, core, &server);
                let lc = host.line_comments_mut();
                ops::ensure(lc, core, bucket.clone(), sid.clone()).mutate_list(|target| merge_loaded(target, list));
                if bucket != server {
                    ops::touch(&mut lc.saved, core, &bucket, &sid);
                    delete_keys.push(key(&server, &sid));
                } else if filtered {
                    ops::touch(&mut lc.saved, core, &bucket, &sid);
                }
            }
            // Server removal drops tabs before `forget_server_state` runs; if any server was
            // permanently removed while this boot read was in flight, leave legacy unscoped rows
            // untouched rather than misassigning a removed server's row to a surviving server.
            if forgotten.is_empty() {
                for (sid, mut list) in loaded.legacy {
                    let Some(server) = host.legacy_comment_server(&sid) else {
                        continue;
                    };
                    if is_cleared_session(host, &cleared, cleared_by_sid.as_ref(), &server, &sid) {
                        list.clear();
                    } else if !deleted.is_empty() {
                        let ro: &dyn LineCommentsHost = &*host;
                        list.retain(|c| !is_deleted_comment(ro, &deleted, deleted_by_key.as_ref(), &server, &sid, &c.id));
                    }
                    let bucket = ops::resolve(host, core, &server);
                    let lc = host.line_comments_mut();
                    if !list.is_empty() {
                        let session = ops::ensure(lc, core, bucket.clone(), sid.clone());
                        session.mutate_list(|target| {
                            let mut seen: Option<HashSet<String>> = None;
                            for c in list {
                                if seen.is_none() && target.len() > INDEX_THRESHOLD {
                                    seen = Some(target.iter().map(|x| x.id.clone()).collect());
                                }
                                let is_new = match &mut seen {
                                    Some(set) => set.insert(c.id.clone()),
                                    None => !target.iter().any(|x| x.id == c.id),
                                };
                                if is_new {
                                    target.push(c);
                                }
                            }
                            target.sort_by_key(|c| c.time);
                        });
                    }
                    lc.saved.legacy_on_disk.insert(sid.clone(), bucket.clone());
                    ops::touch(&mut lc.saved, core, &bucket, &sid);
                }
            }
            host.line_comments_mut().saved.phase = Phase::Read;
            for dk in delete_keys {
                host.delete_saved_comments(NAMESPACE, &dk);
            }
            landed = true;
        }
        Action::None => {}
    }
    // Written only once the stored ones are in, so a write never drops what's on disk.
    let should_flush = {
        let lc = host.line_comments_untracked();
        matches!(lc.saved.phase, Phase::Read) && !lc.saved.dirty.is_empty()
    };
    if should_flush {
        let dirty: Vec<(ServerKey, String)> =
            std::mem::take(&mut host.line_comments_mut().saved.dirty).into_iter().collect();
        let mut writes: Vec<(ServerKey, String, Option<Value>)> = Vec::with_capacity(dirty.len());
        {
            let ro: &dyn LineCommentsHost = &*host;
            let lc = ro.line_comments_untracked();
            for (srv, sid) in dirty {
                let payload = ops::list(lc, ro, core, &srv, &sid).map(encode);
                writes.push((srv, sid, payload));
            }
        }
        for (srv, sid, payload) in writes {
            let norm = host.normalize_peer_key(&srv);
            let storage_key = key(&norm, &sid);
            match payload {
                Some(val) => host.save_comments_json(NAMESPACE, &storage_key, &val),
                None => {
                    host.delete_saved_comments(NAMESPACE, &storage_key);
                    if srv != norm {
                        host.delete_saved_comments(NAMESPACE, &key(&srv, &sid));
                    }
                }
            }
            let drop_legacy = host
                .line_comments_untracked()
                .saved
                .legacy_on_disk
                .get(&sid)
                .is_some_and(|owner| host.same_peer_key(owner, &srv));
            if drop_legacy {
                let removed = {
                    let lc = host.line_comments_mut();
                    let r = lc.saved.legacy_on_disk.remove(&sid).is_some();
                    if r && lc.saved.legacy_on_disk.is_empty() && lc.saved.legacy_on_disk.capacity() > 0 {
                        lc.saved.legacy_on_disk.shrink_to_fit();
                    }
                    r
                };
                if removed {
                    host.delete_saved_comments(NAMESPACE, &legacy_key(&sid));
                }
            }
        }
    }
    landed
}
