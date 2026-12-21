//! CDP event and frame-tree ingestion into a tab's [`TabFrameState`].

use browser_pane::policy::extension_origin;
use rustc_hash::FxHashSet;
use serde_json::Value;

use super::{FrameEventEffects, TabFrameState};

impl TabFrameState {
    /// Ingests one CDP event for this tab and returns required driver effects.
    pub fn ingest_cdp_event(
        &mut self,
        method: &str,
        params: &Value,
        session_id: Option<&str>,
    ) -> FrameEventEffects {
        let mut eff = FrameEventEffects::default();
        match method {
            // The engine took this frame out of the agent's reach (no URL is sent): drop it, its
            // descendants, its session and its contexts from this routing cache.
            "Rune.frameExcluded" => {
                if let Some(fid) = params.get("frameId").and_then(Value::as_str) {
                    let mut drop_ids = vec![fid.to_owned()];
                    let mut i = 0;
                    while i < drop_ids.len() {
                        let parent = drop_ids[i].clone();
                        for (child, p) in &self.frame_parents {
                            if p == &parent && !drop_ids.contains(child) {
                                drop_ids.push(child.clone());
                            }
                        }
                        i += 1;
                    }
                    for id in drop_ids {
                        self.extension_frames.insert(id.clone());
                        self.frame_urls.remove(&id);
                        self.frame_parents.remove(&id);
                        self.frame_names.remove(&id);
                        self.main_contexts.remove(&id);
                        if let Some(sid) = self.frame_sessions.remove(&id) {
                            self.extension_sessions.insert(sid.clone(), id);
                            self.main_contexts.retain(|_, (_, s)| s.as_deref() != Some(sid.as_str()));
                        }
                    }
                    if let Some(sid) = params.get("sessionId").and_then(Value::as_str) {
                        self.extension_sessions.insert(sid.to_owned(), fid.to_owned());
                        self.frame_sessions.retain(|_, s| s != sid);
                        self.main_contexts.retain(|_, (_, s)| s.as_deref() != Some(sid));
                    }
                }
            }
            "Target.attachedToTarget" => {
                let Some(info) = params.get("targetInfo") else { return eff };
                if info.get("type").and_then(Value::as_str) != Some("iframe") {
                    return eff;
                }
                let Some(child_sid) = params.get("sessionId").and_then(Value::as_str) else {
                    return eff;
                };
                let Some(frame_id) = info.get("targetId").and_then(Value::as_str) else {
                    return eff;
                };
                let url = info.get("url").and_then(Value::as_str).unwrap_or("");
                let parent_id = info
                    .get("parentFrameId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| {
                        session_id.and_then(|psid| {
                            self.frame_sessions
                                .iter()
                                .find(|(_, s)| s.as_str() == psid)
                                .map(|(fid, _)| fid.clone())
                        })
                    })
                    .or_else(|| self.main_frame_id.clone());

                let parent_is_ext = session_id.is_some_and(|ps| self.extension_sessions.contains_key(ps))
                    || parent_id.as_deref().is_some_and(|p| self.extension_frames.contains(p));
                if extension_origin(url) || parent_is_ext {
                    self.extension_sessions.insert(child_sid.to_owned(), frame_id.to_owned());
                    self.extension_frames.insert(frame_id.to_owned());
                    self.frame_sessions.remove(frame_id);
                    self.main_contexts.remove(frame_id);
                    if !url.is_empty() {
                        self.record_frame_url(frame_id, url, Some(child_sid));
                    }
                    eff.detach_sessions.push(child_sid.to_owned());
                    return eff;
                }
                if self.record_frame_url(frame_id, url, Some(child_sid)) {
                    if let Some(pid) = parent_id {
                        self.frame_parents.insert(frame_id.to_owned(), pid);
                    }
                    self.frame_sessions.insert(frame_id.to_owned(), child_sid.to_owned());
                }
                eff.enable_sessions.push(child_sid.to_owned());
            }
            "Target.targetInfoChanged" => {
                if let Some(info) = params.get("targetInfo")
                    && info.get("type").and_then(Value::as_str) == Some("iframe")
                    && let Some(fid) = info.get("targetId").and_then(Value::as_str)
                {
                    let url = info.get("url").and_then(Value::as_str).unwrap_or("");
                    let owner = self.frame_sessions.get(fid).cloned();
                    if !url.is_empty() {
                        self.record_frame_url(fid, url, owner.as_deref());
                    }
                    if extension_origin(url) {
                        self.extension_frames.insert(fid.to_owned());
                        self.main_contexts.remove(fid);
                        // Move sessionId into `extension_sessions` AND detach so child frames
                        // spawned inside this extension OOPIF cannot fall back to `main_frame_id`.
                        if let Some(sid) = self.frame_sessions.remove(fid) {
                            self.extension_sessions.insert(sid.clone(), fid.to_owned());
                            eff.detach_sessions.push(sid);
                        }
                    }
                }
            }
            "Target.detachedFromTarget" => {
                if let Some(sid) = params.get("sessionId").and_then(Value::as_str) {
                    self.extension_sessions.remove(sid);
                    let gone_frames: Vec<String> = self
                        .frame_sessions
                        .iter()
                        .filter(|(_, s)| s.as_str() == sid)
                        .map(|(fid, _)| fid.clone())
                        .collect();
                    for fid in gone_frames {
                        self.frame_sessions.remove(&fid);
                        self.frame_urls.remove(&fid);
                        self.frame_parents.remove(&fid);
                        self.frame_names.remove(&fid);
                        self.main_contexts.remove(&fid);
                        self.extension_frames.remove(&fid);
                    }
                    self.main_contexts.retain(|_, (_, s)| s.as_deref() != Some(sid));
                    self.overflow_targets.remove(&Some(sid.to_owned()));
                    self.frame_cap_exceeded = !self.overflow_targets.is_empty();
                }
            }
            "Page.frameNavigated" => {
                if let Some(frame) = params.get("frame")
                    && let Some(fid) = frame.get("id").and_then(Value::as_str)
                {
                    let url = frame.get("url").and_then(Value::as_str).unwrap_or("");
                    let parent = frame.get("parentId").and_then(Value::as_str);
                    let name = frame.get("name").and_then(Value::as_str).unwrap_or("");
                    if parent.is_none() && session_id.is_none() {
                        eff.main_navigated = true;
                        self.main_frame_navigations += 1;
                        self.overflow_targets.remove(&None);
                        self.frame_cap_exceeded = !self.overflow_targets.is_empty();
                        self.main_frame_id = Some(fid.to_owned());
                        self.main_loader_id = frame
                            .get("loaderId")
                            .and_then(Value::as_str)
                            .filter(|l| !l.is_empty())
                            .map(str::to_owned);
                        self.frame_urls.retain(|k, _| k == fid || self.frame_sessions.contains_key(k));
                        self.frame_parents.retain(|k, _| self.frame_sessions.contains_key(k));
                        self.frame_names.retain(|k, _| k == fid || self.frame_sessions.contains_key(k));
                    }
                    if self.record_frame_url(fid, url, session_id) {
                        if let Some(p) = parent {
                            self.frame_parents.insert(fid.to_owned(), p.to_owned());
                        }
                        if !name.is_empty() {
                            self.frame_names.insert(fid.to_owned(), name.to_owned());
                        }
                    }
                    let is_ext = extension_origin(url)
                        || session_id.is_some_and(|s| self.extension_sessions.contains_key(s))
                        || parent.is_some_and(|p| self.extension_frames.contains(p));
                    if is_ext {
                        self.extension_frames.insert(fid.to_owned());
                        self.main_contexts.remove(fid);
                        if let Some(sid) = self.frame_sessions.remove(fid) {
                            self.extension_sessions.insert(sid.clone(), fid.to_owned());
                            eff.detach_sessions.push(sid);
                        }
                    } else {
                        self.extension_frames.remove(fid);
                    }
                }
            }
            "Page.navigatedWithinDocument" => {
                if let (Some(fid), Some(url)) = (
                    params.get("frameId").and_then(Value::as_str),
                    params.get("url").and_then(Value::as_str),
                ) {
                    if session_id.is_none() && self.main_frame_id.as_deref() == Some(fid) {
                        self.main_same_document_navigations += 1;
                    }
                    self.record_frame_url(fid, url, session_id);
                }
            }
            "Page.frameDetached" => {
                // Ignore `"swap"` detachments: Chromium emits `reason: "swap"` on the parent
                // session when an iframe transitions into an out-of-process target (OOPIF).
                if params.get("reason").and_then(Value::as_str) == Some("swap") {
                    return eff;
                }
                if let Some(fid) = params.get("frameId").and_then(Value::as_str) {
                    if session_id.is_none() && self.frame_sessions.contains_key(fid) {
                        return eff;
                    }
                    self.frame_urls.remove(fid);
                    self.frame_parents.remove(fid);
                    self.frame_names.remove(fid);
                    self.frame_sessions.remove(fid);
                    self.main_contexts.remove(fid);
                    self.extension_frames.remove(fid);
                }
            }
            "Runtime.executionContextCreated" => {
                if session_id.is_some_and(|s| self.extension_sessions.contains_key(s)) {
                    return eff;
                }
                if let Some(ctx) = params.get("context")
                    && let Some(cid) = ctx.get("id").and_then(Value::as_i64)
                    && let Some(aux) = ctx.get("auxData")
                    && aux.get("isDefault").and_then(Value::as_bool) == Some(true)
                    && aux.get("type").and_then(Value::as_str).unwrap_or("default") == "default"
                    && let Some(fid) = aux.get("frameId").and_then(Value::as_str)
                    && !self.extension_frames.contains(fid)
                {
                    let origin = ctx.get("origin").and_then(Value::as_str).unwrap_or("");
                    if extension_origin(origin) {
                        self.extension_frames.insert(fid.to_owned());
                        self.main_contexts.remove(fid);
                        if let Some(sid) = self.frame_sessions.remove(fid) {
                            self.extension_sessions.insert(sid.clone(), fid.to_owned());
                            eff.detach_sessions.push(sid);
                        }
                    } else {
                        self.main_contexts
                            .insert(fid.to_owned(), (cid, session_id.map(str::to_owned)));
                    }
                }
            }
            "Runtime.executionContextDestroyed" => {
                if let Some(cid) = params.get("executionContextId").and_then(Value::as_i64) {
                    self.main_contexts
                        .retain(|_, (id, sid)| !(*id == cid && sid.as_deref() == session_id));
                }
            }
            "Runtime.executionContextsCleared" => {
                if session_id.is_none() {
                    self.main_contexts_cleared += 1;
                }
                if session_id.is_none() && self.main_frame_id.is_some() {
                    eff.main_navigated = true;
                    self.main_loader_id = None;
                }
                self.main_contexts.retain(|_, (_, sid)| sid.as_deref() != session_id);
            }
            _ => {}
        }
        eff
    }

    /// Drops a cached OOPIF session the engine refused to verify, removing its frames and
    /// contexts from this routing cache so later refreshes and operations fail closed.
    pub fn prune_session(&mut self, session_id: &str) {
        let gone_frames: Vec<String> = {
            let mut ids: FxHashSet<&str> = self
                .frame_sessions
                .iter()
                .filter(|(_, sid)| sid.as_str() == session_id)
                .map(|(fid, _)| fid.as_str())
                .collect();
            ids.extend(
                self.frame_urls
                    .keys()
                    .filter(|fid| self.session_for(fid).as_deref() == Some(session_id))
                    .map(String::as_str),
            );
            ids.into_iter().map(str::to_owned).collect()
        };
        for fid in gone_frames {
            self.frame_urls.remove(&fid);
            self.frame_parents.remove(&fid);
            self.frame_names.remove(&fid);
            self.frame_sessions.remove(&fid);
            self.main_contexts.remove(&fid);
        }
        self.main_contexts.retain(|_, (_, sid)| sid.as_deref() != Some(session_id));
        self.overflow_targets.remove(&Some(session_id.to_owned()));
        self.frame_cap_exceeded = !self.overflow_targets.is_empty();
    }

    /// Rebuilds the tracked frame set for `session_id` (`None` = top-level in-process frames,
    /// `Some(sid)` = OOPIF `sid`'s frames) from a live `Page.getFrameTree` reply: prunes removed
    /// frames, recomputes `frame_cap_exceeded` from the current live tree (preventing permanent
    /// bricking or stale denied-URL poisoning when `#274` drops `Page.*` events), and returns
    /// `true` when the top-level main frame's `loaderId` changed (same-URL reload).
    pub fn ingest_frame_tree(&mut self, tree: &Value, session_id: Option<&str>) -> bool {
        let Some(root) = tree.get("frameTree") else { return false };
        let mut walked: Vec<(String, String, Option<String>, String, Option<String>, bool)> = Vec::new();
        collect_frame_tree(root, None, false, &mut walked);
        if walked.is_empty() {
            return false;
        }
        let mut main_reloaded = false;
        if session_id.is_none() {
            let (root_fid, _, _, _, root_loader, _) = &walked[0];
            if let Some(next_loader) = root_loader.as_deref().filter(|l| !l.is_empty()) {
                if self.main_loader_id.as_deref().is_some_and(|prev| prev != next_loader) {
                    main_reloaded = true;
                }
                self.main_loader_id = Some(next_loader.to_owned());
            }
            self.main_frame_id = Some(root_fid.clone());
        }

        // Prune frames owned by `session_id` that disappeared from the live tree while preserving
        // frames belonging to other CDP sessions (OOPIFs when `session_id == None`, or top-level
        // and sibling OOPIFs when `session_id == Some(sid)`).
        let live_ids: FxHashSet<&str> = walked.iter().map(|(fid, ..)| fid.as_str()).collect();
        let stale: Vec<String> = self
            .frame_urls
            .keys()
            .filter(|fid| {
                let owned = match session_id {
                    None => !self.frame_sessions.contains_key(*fid),
                    Some(sid) => self.frame_sessions.get(*fid).map(String::as_str) == Some(sid),
                };
                owned && !live_ids.contains(fid.as_str())
            })
            .cloned()
            .collect();
        for fid in stale {
            self.frame_urls.remove(&fid);
            self.frame_parents.remove(&fid);
            self.frame_names.remove(&fid);
            self.frame_sessions.remove(&fid);
            self.main_contexts.remove(&fid);
            self.extension_frames.remove(&fid);
        }

        let target_key = session_id.map(str::to_owned);
        self.overflow_targets.remove(&target_key);
        let mut target_overflowed = false;
        for (fid, url, pid, name, _, walked_ext) in walked {
            // Skip OOPIF stubs inside the top-level tree whose session is already owned by a child
            // OOPIF target, except preserve parent/name links and never clobber committed URLs.
            let owned_by_other_oopif = session_id.is_none() && self.frame_sessions.contains_key(&fid);
            let is_ext = walked_ext || self.extension_frames.contains(&fid);
            if !self.record_frame_url(&fid, &url, session_id) {
                target_overflowed = true;
            } else {
                if let Some(p) = pid {
                    self.frame_parents.insert(fid.clone(), p);
                }
                if !name.is_empty() {
                    self.frame_names.insert(fid.clone(), name);
                }
                if !is_ext
                    && !owned_by_other_oopif
                    && let Some(sid) = session_id
                {
                    self.frame_sessions.insert(fid.clone(), sid.to_owned());
                }
            }
            if is_ext {
                self.extension_frames.insert(fid.clone());
                self.frame_sessions.remove(&fid);
                self.main_contexts.remove(&fid);
            }
        }
        if target_overflowed {
            self.overflow_targets.insert(target_key);
        }
        self.frame_cap_exceeded = !self.overflow_targets.is_empty();
        main_reloaded
    }
}

fn collect_frame_tree(
    node: &Value,
    parent: Option<&str>,
    parent_ext: bool,
    out: &mut Vec<(String, String, Option<String>, String, Option<String>, bool)>,
) {
    let Some(frame) = node.get("frame") else { return };
    let Some(fid) = frame.get("id").and_then(Value::as_str) else { return };
    let url = frame.get("url").and_then(Value::as_str).unwrap_or("");
    let name = frame.get("name").and_then(Value::as_str).unwrap_or("");
    let loader = frame.get("loaderId").and_then(Value::as_str).map(str::to_owned);
    let pid = parent
        .or_else(|| frame.get("parentId").and_then(Value::as_str))
        .map(str::to_owned);
    let is_ext = parent_ext || extension_origin(url);
    out.push((fid.to_owned(), url.to_owned(), pid, name.to_owned(), loader, is_ext));
    if let Some(children) = node.get("childFrames").and_then(Value::as_array) {
        for child in children {
            collect_frame_tree(child, Some(fid), is_ext, out);
        }
    }
}
