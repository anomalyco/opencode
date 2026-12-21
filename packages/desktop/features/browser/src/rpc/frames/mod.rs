//! Per-tab frame tree, out-of-process iframe (OOPIF), extension exclusion, and main-world
//! `contextId` tracking for `experimental.browser` v4 (`chromium.ts:524, 990-1060, 2031-2085`).

mod ingest;

use std::collections::{BTreeMap, HashMap};

use browser_pane::policy::{extension_origin, extension_page_refusal};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Value, json};

pub const MAX_TRACKED_FRAMES: usize = 256;

#[derive(Default)]
pub(super) struct FrameEventEffects {
    /// Newly attached non-extension OOPIF `sessionId`s to bootstrap (`Page`/`Runtime`/`Target`).
    pub enable_sessions: Vec<String>,
    /// Newly detected extension OOPIF `sessionId`s to immediately detach via `Target.detachFromTarget`.
    pub detach_sessions: Vec<String>,
    /// True when the top-level main frame navigated or reloaded (signals a generation bump).
    pub main_navigated: bool,
}

pub(super) enum EvalTargetError {
    DocumentChanged(Box<str>),
    Failed(Box<str>),
}

impl EvalTargetError {
    #[cold]
    #[inline(never)]
    fn document_changed(msg: impl Into<Box<str>>) -> Self {
        Self::DocumentChanged(msg.into())
    }

    #[cold]
    #[inline(never)]
    fn failed(msg: impl Into<Box<str>>) -> Self {
        Self::Failed(msg.into())
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<EvalTargetError>() == 24);

#[derive(Default)]
pub(super) struct TabFrameState {
    pub main_frame_id: Option<String>,
    /// Last observed `loaderId` of the top-level main frame so same-URL reloads bump `generation`
    /// even when `#274` drops `Page.*` events while extensions are active.
    pub main_loader_id: Option<String>,
    pub frame_urls: BTreeMap<String, String>,
    pub frame_parents: FxHashMap<String, String>,
    pub frame_names: FxHashMap<String, String>,
    /// Flattened CDP `sessionId` for each out-of-process iframe (`frame_id -> session_id`).
    pub frame_sessions: HashMap<String, String>,
    /// Extension iframe targets (`session_id -> frame_id`), excluded from agent access.
    pub extension_sessions: FxHashMap<String, String>,
    /// Frame IDs showing extension documents (or descending from an extension frame).
    pub extension_frames: FxHashSet<String>,
    /// Default main-world execution context per frame (`frame_id -> (context_id, session_id)`).
    pub main_contexts: FxHashMap<String, (i64, Option<String>)>,
    /// Targets (`None` = top-level, `Some(sid)` = OOPIF) whose current live frame set exceeded
    /// [`MAX_TRACKED_FRAMES`]; recomputed on every `ingest_frame_tree` rebuild so navigating away
    /// from a 257-frame page recovers cleanly instead of permanently bricking the tab.
    overflow_targets: FxHashSet<Option<String>>,
    /// Fail-closed flag (`!overflow_targets.is_empty()` or live overflow during event ingestion).
    pub frame_cap_exceeded: bool,
    /// Top-level `Runtime.executionContextsCleared` and main-frame `Page.frameNavigated` events seen:
    /// a back/forward waits for the commit's own events (`exec::nav`), each of which bumps the
    /// tab's generation when it lands.
    pub main_contexts_cleared: u64,
    pub main_frame_navigations: u64,
    /// Main-frame `Page.navigatedWithinDocument` events seen: a same-document back/forward's own
    /// commit, which bumps nothing but the address.
    pub main_same_document_navigations: u64,
}

impl TabFrameState {
    fn record_frame_url(&mut self, fid: &str, url: &str, target: Option<&str>) -> bool {
        if let Some(existing) = self.frame_urls.get_mut(fid) {
            // Never overwrite a committed URL with Chromium's empty `""` cross-process stub
            // from an ancestor target's `Page.getFrameTree` (real blank frames report `"about:blank"`).
            if !url.is_empty() || existing.is_empty() {
                *existing = url.to_owned();
            }
            return true;
        }
        if self.frame_urls.len() >= MAX_TRACKED_FRAMES {
            self.overflow_targets.insert(target.map(str::to_owned));
            self.frame_cap_exceeded = true;
            return false;
        }
        self.frame_urls.insert(fid.to_owned(), url.to_owned());
        true
    }

    /// Nearest ancestor CDP `sessionId` owning `frame_id` (`None` = top-level target), matching
    /// official `sessionFor` (`packages/gui-plugins/src/browser/chromium.ts`).
    pub fn session_for(&self, frame_id: &str) -> Option<String> {
        let mut cur = Some(frame_id);
        for _ in 0..=self.frame_parents.len() {
            let id = cur?;
            if let Some(sid) = self.frame_sessions.get(id) {
                return Some(sid.clone());
            }
            cur = self.frame_parents.get(id).map(String::as_str);
        }
        None
    }

    /// Returns `(child_frame_id, parent_frame_id, parent_cdp_session)` from `start_frame` up to
    /// the top-level document for mapping iframe-local rects to page coordinates (`chromium.ts`).
    pub fn ancestor_owners(&self, start_frame: Option<&str>) -> Vec<(String, String, Option<String>)> {
        let Some(mut cur) = start_frame.map(str::to_owned) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for _ in 0..self.frame_parents.len().min(MAX_TRACKED_FRAMES) {
            let Some(parent) = self.frame_parents.get(&cur).cloned() else {
                break;
            };
            let parent_session = self.session_for(&parent);
            out.push((cur, parent.clone(), parent_session));
            cur = parent;
        }
        out
    }

    /// Whether `session_id` still owns frames as a tracked non-extension OOPIF session.
    pub fn is_oopif_session_active(&self, session_id: &str) -> bool {
        !self.extension_sessions.contains_key(session_id)
            && self.frame_sessions.values().any(|s| s == session_id)
    }

    /// Returns unique active non-extension OOPIF CDP `sessionId`s tracked on this tab.
    pub fn oopif_sessions(&self) -> Vec<String> {
        let mut seen = FxHashSet::default();
        let mut out = Vec::new();
        for sid in self.frame_sessions.values() {
            if !self.extension_sessions.contains_key(sid) && seen.insert(sid.as_str()) {
                out.push(sid.clone());
            }
        }
        out
    }

    /// Returns all known document URLs in this tab (main document + all in-process & OOPIF
    /// subframes, including `about:blank`), sorted and deduplicated. Fails closed when the tab
    /// overflowed [`MAX_TRACKED_FRAMES`] so a 257th iframe cannot evade server authorization.
    pub fn source_urls(&self, main_url: &str) -> Result<Vec<String>, String> {
        if self.frame_cap_exceeded {
            return Err(frame_cap_exceeded_error());
        }
        let mut urls: Vec<String> = Vec::with_capacity(self.frame_urls.len() + 1);
        if !main_url.is_empty() {
            urls.push(main_url.to_owned());
        }
        for url in self.frame_urls.values() {
            if !url.is_empty() {
                urls.push(url.clone());
            }
        }
        urls.sort_unstable();
        urls.dedup();
        Ok(urls)
    }

    /// Resolves an optional `frameID` into `(pinned_context_id, cdp_session_id)`.
    /// When `require_pinned` is `true` (`engine_agent_tools`), fails closed with
    /// [`EvalTargetError::DocumentChanged`] whenever the main-world `contextId` is not known
    /// (never silently falling back to an unpinned `Runtime.evaluate`).
    pub fn resolve_eval_target(
        &self,
        frame_id: Option<&str>,
        require_pinned: bool,
    ) -> Result<(Option<i64>, Option<String>), EvalTargetError> {
        let target_fid = match frame_id {
            Some(fid) => {
                if self.extension_frames.contains(fid) {
                    let url = self
                        .frame_urls
                        .get(fid)
                        .map(String::as_str)
                        .unwrap_or("chrome-extension://");
                    return Err(EvalTargetError::failed(extension_page_refusal(url)));
                }
                if !self.frame_urls.contains_key(fid) && self.main_frame_id.as_deref() != Some(fid) {
                    return Err(EvalTargetError::failed(
                        "Frame ID was not found in this tab. Call browser.frames({tabID}) and pass a current frameID.",
                    ));
                }
                fid
            }
            None => match self.main_frame_id.as_deref() {
                Some(mid) => mid,
                None if require_pinned => {
                    return Err(EvalTargetError::document_changed(
                        "Main frame execution context is unavailable yet. Retry after the document settles.",
                    ));
                }
                None => return Ok((None, None)),
            },
        };
        if let Some((cid, sid)) = self.main_contexts.get(target_fid) {
            return Ok((Some(*cid), sid.clone()));
        }
        if require_pinned {
            return Err(EvalTargetError::document_changed(
                "Frame execution context is unavailable or navigated. Refresh state and retry.",
            ));
        }
        if frame_id.is_some() {
            return Err(EvalTargetError::failed(
                "Frame context is unavailable on this browser engine. Call browser.frames({tabID}) or omit frameID.",
            ));
        }
        Ok((None, None))
    }

    /// Returns the agent-visible frame list (main frame + in-process children + cross-site OOPIFs),
    /// excluding extension frames and their descendants.
    pub fn agent_frames(&self, main_url: &str) -> Vec<Value> {
        let mut out = Vec::new();
        let main_id = self.main_frame_id.as_deref();
        if let Some(mid) = main_id
            && !self.extension_frames.contains(mid)
        {
            out.push(json!({
                "id": mid,
                "url": main_url,
                "name": self.frame_names.get(mid).map(String::as_str).unwrap_or(""),
            }));
        }
        for (fid, url) in &self.frame_urls {
            if Some(fid.as_str()) == main_id || self.extension_frames.contains(fid) {
                continue;
            }
            if extension_origin(url) {
                continue;
            }
            let parent = self.frame_parents.get(fid).cloned().or_else(|| main_id.map(str::to_owned));
            let mut obj = json!({
                "id": fid,
                "url": url,
                "name": self.frame_names.get(fid).map(String::as_str).unwrap_or(""),
            });
            if let Some(pid) = parent {
                obj["parentID"] = json!(pid);
            }
            out.push(obj);
        }
        out
    }
}

/// Builds the fail-closed frame-cap error off the hot `source_urls` path.
#[cold]
#[inline(never)]
fn frame_cap_exceeded_error() -> String {
    format!("Tab exceeded {MAX_TRACKED_FRAMES} tracked frames; cannot verify authorization targets safely.")
}
