//! Per-tab element refs for `experimental.browser` v4 (`eN <-> (backendDOMNodeId, cdp_session, frame)`).

use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;
use std::sync::Arc;

const MAX_TAB_REFS: usize = 4_096;
/// Drop empty `HashMap` bucket arrays back to zero when clearing maps that grew past this baseline.
const SHRINK_CAP_THRESHOLD: usize = 256;

fn clear_and_shrink<K: Eq + Hash, V>(map: &mut HashMap<K, V>) {
    map.clear();
    if map.capacity() > SHRINK_CAP_THRESHOLD {
        map.shrink_to(0);
    }
}

fn reserve_to<K: Eq + Hash, V>(map: &mut HashMap<K, V>, target_len: usize) {
    let extra = target_len.saturating_sub(map.len());
    if extra > 0 {
        map.reserve(extra);
    }
}

fn intern_arc_key<V>(map: &HashMap<Arc<str>, V>, raw: &str) -> Arc<str> {
    map.get_key_value(raw).map_or_else(|| Arc::from(raw), |(k, _)| Arc::clone(k))
}

#[derive(Default)]
struct SessionRefs {
    main: HashMap<i64, String>,
    frames: HashMap<Arc<str>, HashMap<i64, String>>,
}

impl SessionRefs {
    fn is_empty(&self) -> bool {
        self.main.is_empty() && self.frames.is_empty()
    }

    fn get(&self, frame: Option<&str>) -> Option<&HashMap<i64, String>> {
        match frame {
            None => (!self.main.is_empty()).then_some(&self.main),
            Some(fid) => self.frames.get(fid),
        }
    }

    fn clear_and_shrink(&mut self) {
        clear_and_shrink(&mut self.main);
        clear_and_shrink(&mut self.frames);
    }

    fn clear_keep_cap(&mut self) {
        self.main.clear();
        self.frames.clear();
    }

    fn retain_refs(&mut self, keep: &HashMap<Arc<str>, (i64, Option<Arc<str>>)>) {
        self.main.retain(|_, r| keep.contains_key(r.as_str()));
        self.frames.retain(|_, map| {
            map.retain(|_, r| keep.contains_key(r.as_str()));
            !map.is_empty()
        });
    }
}

/// Scope-partitioned reverse lookup `(cdp_session, frame) -> (backend_node_id -> ref)` (official
/// `refs.ts:11`, `${sessionID}:${frameID}`): an OOPIF renderer's `backendNodeId`s never collide
/// with the main frame's, a main-frame snapshot never takes over a child frame's refs, and
/// `previous_for` borrows an existing SipHash map in O(1) without cloning ref strings per snapshot.
#[derive(Default)]
pub(in super::super) struct BackendRefIndex {
    top: SessionRefs,
    sessions: HashMap<Arc<str>, SessionRefs>,
}

impl BackendRefIndex {
    fn get(&self, cdp_session: Option<&str>, frame: Option<&str>) -> Option<&HashMap<i64, String>> {
        match cdp_session {
            None => self.top.get(frame),
            Some(sid) => self.sessions.get(sid).and_then(|s| s.get(frame)),
        }
    }

    fn scope_mut(&mut self, cdp_session: Option<&Arc<str>>, frame: Option<&Arc<str>>) -> &mut HashMap<i64, String> {
        let session = match cdp_session {
            None => &mut self.top,
            Some(sid) => self.sessions.entry(Arc::clone(sid)).or_default(),
        };
        match frame {
            None => &mut session.main,
            Some(fid) => session.frames.entry(Arc::clone(fid)).or_default(),
        }
    }

    fn clear_and_shrink(&mut self) {
        self.top.clear_and_shrink();
        clear_and_shrink(&mut self.sessions);
    }

    fn clear_keep_cap(&mut self) {
        self.top.clear_keep_cap();
        self.sessions.clear();
    }

    fn retain_refs(&mut self, keep: &HashMap<Arc<str>, (i64, Option<Arc<str>>)>) {
        self.top.retain_refs(keep);
        self.sessions.retain(|_, session| {
            session.retain_refs(keep);
            !session.is_empty()
        });
    }
}

/// Element ref mappings for one tab. Invalidated whenever the tab's document generation changes.
#[derive(Default)]
pub(in super::super) struct TabRefs {
    pub ref_to_target: HashMap<Arc<str>, (i64, Option<Arc<str>>)>,
    /// The frame each ref's snapshot was taken in, when it named one; the engine checks it.
    pub ref_frames: HashMap<Arc<str>, Arc<str>>,
    pub backend_to_ref: BackendRefIndex,
    pub picked: HashMap<i64, String>,
}

impl TabRefs {
    pub fn clear_on_nav(&mut self) {
        clear_and_shrink(&mut self.ref_to_target);
        clear_and_shrink(&mut self.ref_frames);
        self.backend_to_ref.clear_and_shrink();
        clear_and_shrink(&mut self.picked);
    }

    pub fn previous_for(&self, cdp_session: Option<&str>, frame: Option<&str>) -> Option<&HashMap<i64, String>> {
        self.backend_to_ref.get(cdp_session, frame)
    }

    /// Merges newly assigned refs from a snapshot without wiping other frames' refs (matching
    /// official `chromium.ts`, which clears `refs` only on document navigation or close).
    pub fn update_from_snapshot(&mut self, refs: BTreeMap<String, i64>, cdp_session: Option<String>, frame: Option<String>) {
        let cdp_ref = cdp_session.as_deref();
        let frame_ref = frame.as_deref();
        if self.ref_to_target.len().saturating_add(refs.len()) > MAX_TAB_REFS {
            self.ref_to_target
                .retain(|k, (_, s)| s.as_deref() != cdp_ref || self.ref_frames.get(k).map(Arc::as_ref) != frame_ref);
            self.ref_frames.retain(|k, _| self.ref_to_target.contains_key(k));
            self.backend_to_ref.retain_refs(&self.ref_to_target);
        }
        if self.ref_to_target.len().saturating_add(refs.len()) > MAX_TAB_REFS {
            if refs.len() <= SHRINK_CAP_THRESHOLD {
                clear_and_shrink(&mut self.ref_to_target);
                clear_and_shrink(&mut self.ref_frames);
                self.backend_to_ref.clear_and_shrink();
            } else {
                self.ref_to_target.clear();
                self.ref_frames.clear();
                self.backend_to_ref.clear_keep_cap();
            }
        }
        if refs.is_empty() {
            return;
        }
        let cdp_arc = cdp_ref.map(|sid| intern_arc_key(&self.backend_to_ref.sessions, sid));
        let frame_arc = frame_ref.map(|fid| match cdp_ref {
            None => intern_arc_key(&self.backend_to_ref.top.frames, fid),
            Some(sid) => self
                .backend_to_ref
                .sessions
                .get(sid)
                .map_or_else(|| Arc::from(fid), |s| intern_arc_key(&s.frames, fid)),
        });
        let scope_map = self.backend_to_ref.scope_mut(cdp_arc.as_ref(), frame_arc.as_ref());
        let new_in_scope = refs.len().saturating_sub(scope_map.len());
        reserve_to(scope_map, refs.len());
        reserve_to(&mut self.ref_to_target, self.ref_to_target.len().saturating_add(new_in_scope));
        if frame_arc.is_some() {
            reserve_to(&mut self.ref_frames, self.ref_frames.len().saturating_add(new_in_scope));
        }
        for (k, id) in refs {
            let mut key_arc: Option<Arc<str>> = None;
            match self.ref_to_target.get_mut(k.as_str()) {
                Some(entry) => {
                    entry.0 = id;
                    if entry.1.as_deref() != cdp_ref {
                        entry.1 = cdp_arc.clone();
                    }
                }
                None => {
                    let shared = Arc::<str>::from(k.as_str());
                    if frame_arc.is_some() {
                        key_arc = Some(Arc::clone(&shared));
                    }
                    self.ref_to_target.insert(shared, (id, cdp_arc.clone()));
                }
            }
            match &frame_arc {
                Some(f) => {
                    if let Some(existing) = self.ref_frames.get_mut(k.as_str()) {
                        if *existing != *f {
                            *existing = Arc::clone(f);
                        }
                    } else {
                        let shared = key_arc
                            .unwrap_or_else(|| intern_arc_key(&self.ref_to_target, k.as_str()));
                        self.ref_frames.insert(shared, Arc::clone(f));
                    }
                }
                None => {
                    self.ref_frames.remove(k.as_str());
                }
            }
            scope_map.insert(id, k);
        }
    }

    pub fn frame_of(&self, raw: &str) -> Option<String> {
        let norm = opencode_kit::browser_rpc::normalize_ref(raw)?;
        self.ref_frames.get(norm.as_str()).map(Arc::as_ref).map(str::to_owned)
    }

    pub fn resolve(&self, raw: &str) -> Option<(i64, Option<String>)> {
        let norm = opencode_kit::browser_rpc::normalize_ref(raw)?;
        let (id, sid) = self.ref_to_target.get(norm.as_str())?;
        Some((*id, sid.as_deref().map(str::to_owned)))
    }
}
