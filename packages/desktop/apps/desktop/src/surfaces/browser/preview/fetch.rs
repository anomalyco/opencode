//! Bind preview requests to the owning session and stream replies through the fetch pool.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine as _;
use browser_pane::policy::preview::{
    MAX_ARTIFACT_BYTES, MAX_PREVIEW_FILE_BYTES, RangeSpec, encode_rel_path, is_valid_artifact_id,
    normalize_range_header, parse_content_range, parse_prefixed_path, parse_range, preview_allowed,
    preview_path_valid, root_is_windows, sanitize_response_mime,
};
use browser_pane::{PreviewFetchRequest, PreviewKindTag, PreviewResponder, PreviewSpec};
use opencode_kit::client::PreviewAbort;
use opencode_servers::ServerKey;

use super::PreviewTabBinding;
use crate::App;
use crate::surfaces::browser::preview_pool::PreviewFetchPool;

struct BoundFetch {
    server_id: String,
    server: opencode_kit::client::Server,
    generation: u64,
    alive: Arc<AtomicBool>,
    abort: PreviewAbort,
}

impl BoundFetch {
    fn is_active(&self) -> bool {
        self.alive.load(Ordering::Acquire) && !self.abort.is_aborted()
    }
}

/// Host-side remote workspace preview byte cap (512 MiB floor, honoring any higher policy cap).
const HOST_MAX_PREVIEW_FILE_BYTES: u64 = 512 * 1024 * 1024;

fn reject_head(responder: &PreviewResponder, req_id: u64, status: u16) {
    responder.send_head(req_id, false, status, "application/octet-stream".into(), None, None);
}

fn tab_needs_preview_binding(host: &browser_pane::BrowserHost, tab_id: u64) -> bool {
    host.tab(tab_id).is_some_and(|t| !matches!(t.preview_spec, Some(PreviewSpec::Local { .. })))
}

impl App {
    /// Whether queued preview proxy errors or stale/local/signed-out preview bindings require
    /// `App::pump_preview_fetches` to run.
    pub(crate) fn has_pending_preview_work(&self, b: &super::super::BrowserPane) -> bool {
        b.visibility.cache.preview_errors_pending.load(Ordering::Acquire)
            || b.preview_bindings.iter().any(|(&tab_id, bind)| {
                !tab_needs_preview_binding(&b.host, tab_id)
                    || crate::servers::runtime::live_server_for_key(self, &bind.server_key).is_none()
            })
    }

    pub(crate) fn bind_preview_tab(&mut self, tab_id: u64, sid: Option<&str>) {
        // `reopen_resolved_preview_tab` calls this before updating `preview_spec`, so
        // `PreviewSpec::Local` bindings are pruned in `pump_preview_fetches` instead of
        // skipped here (avoiding dropped bindings on Local -> Remote/Artifact reopens).
        self.revoke_preview_binding(tab_id);
        if let Some((server_key, server)) = self.preview_server_for(sid) {
            self.insert_preview_binding(tab_id, server_key, server);
        }
    }

    /// Binds `tab_id` to explicit `owner` when supplied (never re-inferring from bare `sid`),
    /// revoking any existing binding when `owner` has no live server handle.
    pub(crate) fn bind_preview_tab_for(&mut self, tab_id: u64, owner: Option<&ServerKey>, sid: Option<&str>) {
        let Some(key) = owner else {
            self.bind_preview_tab(tab_id, sid);
            return;
        };
        self.revoke_preview_binding(tab_id);
        if let Some((server_key, server)) = self.preview_server_for_owner(Some(key), sid) {
            self.insert_preview_binding(tab_id, server_key, server);
        }
    }

    fn insert_preview_binding(&mut self, tab_id: u64, server_key: ServerKey, server: opencode_kit::client::Server) {
        self.workspace_panes.browser.next_preview_gen =
            self.workspace_panes.browser.next_preview_gen.wrapping_add(1).max(1);
        let generation = self.workspace_panes.browser.next_preview_gen;
        self.workspace_panes.browser.preview_bindings.insert(
            tab_id,
            PreviewTabBinding {
                server_key,
                server,
                generation,
                alive: Arc::new(AtomicBool::new(true)),
                abort: PreviewAbort::new(),
            },
        );
    }

    pub(crate) fn revoke_preview_binding(&mut self, tab_id: u64) {
        if !rune::Tracked::untracked(&self.workspace_panes.browser)
            .preview_bindings
            .contains_key(&tab_id)
        {
            return;
        }
        if let Some(binding) = self.workspace_panes.browser.preview_bindings.remove(&tab_id) {
            binding.alive.store(false, Ordering::Release);
            binding.abort.abort();
            self.workspace_panes.browser.host.preview_responder().cancel_tab(tab_id);
            PreviewFetchPool::global().revoke_tab(tab_id);
        }
    }

    /// Drains `EngineMsg::PreviewFetch` items and schedules authenticated streaming readers on the
    /// bounded `PreviewFetchPool` using strictly the tab's bound owning session `Server`.
    pub(crate) fn pump_preview_fetches(&mut self) -> bool {
        let mut changed = false;
        // Swap before draining all queued messages so any concurrent `send` + `Release` store
        // either lands in this drain or leaves the flag set for the next poll.
        let errs: Vec<(u64, u64, String)> = if rune::Tracked::untracked(&self.workspace_panes.browser)
            .visibility
            .cache
            .preview_errors_pending
            .swap(false, Ordering::AcqRel)
        {
            rune::Tracked::untracked(&self.workspace_panes.browser)
                .preview_errors
                .as_ref()
                .map(|(_, rx)| std::iter::from_fn(|| rx.try_recv().ok()).collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        for (tab_id, generation, code) in errs {
            let gen_ok = self
                .workspace_panes
                .browser
                .preview_bindings
                .get(&tab_id)
                .is_some_and(|b| b.generation == generation);
            if gen_ok {
                self.workspace_panes.browser.host.set_tab_load_error(tab_id, Some(code));
                changed = true;
            }
        }
        // Revoke bindings (and immediately close sockets) for closed tabs, local previews, or signed-out servers.
        let dead_tabs: Vec<u64> = self
            .workspace_panes
            .browser
            .preview_bindings
            .iter()
            .filter_map(|(&tab_id, b)| {
                let live_tab = tab_needs_preview_binding(&self.workspace_panes.browser.host, tab_id);
                let live_srv = crate::servers::runtime::live_server_for_key(self, &b.server_key).is_some();
                (!(live_tab && live_srv)).then_some(tab_id)
            })
            .collect();
        for tab_id in dead_tabs {
            self.revoke_preview_binding(tab_id);
        }
        if !self.workspace_panes.browser.host.has_preview_fetches() {
            return changed;
        }
        let err_tx = self
            .workspace_panes
            .browser
            .preview_errors
            .get_or_insert_with(std::sync::mpsc::channel)
            .0
            .clone();
        let err_pending = Arc::clone(
            &rune::Tracked::untracked(&self.workspace_panes.browser)
                .visibility
                .cache
                .preview_errors_pending,
        );
        let fetches = self.workspace_panes.browser.host.drain_preview_fetches();
        let responder = self.workspace_panes.browser.host.preview_responder();
        let waker = (*self.waker).clone();
        for req in fetches {
            let spec = self
                .workspace_panes
                .browser
                .host
                .tab(req.tab_id)
                .and_then(|t| t.preview_spec.clone());
            let bound = self
                .workspace_panes
                .browser
                .preview_bindings
                .get(&req.tab_id)
                .filter(|b| b.alive.load(Ordering::Acquire))
                .map(|b| BoundFetch {
                    server_id: b.server_key.as_str().to_owned(),
                    server: b.server.clone(),
                    generation: b.generation,
                    alive: Arc::clone(&b.alive),
                    abort: b.abort.clone(),
                });
            dispatch_preview_fetch(
                req,
                spec,
                bound,
                responder.clone(),
                err_tx.clone(),
                Arc::clone(&err_pending),
                waker.clone(),
            );
        }
        true
    }
}

fn dispatch_preview_fetch(
    req: PreviewFetchRequest,
    spec: Option<PreviewSpec>,
    bound: Option<BoundFetch>,
    responder: PreviewResponder,
    err_tx: std::sync::mpsc::Sender<(u64, u64, String)>,
    err_pending: Arc<AtomicBool>,
    waker: Option<rune::Waker>,
) {
    let responder = responder.for_generation(req.engine_gen);
    let method_ok = req.method.eq_ignore_ascii_case("GET") || req.method.eq_ignore_ascii_case("HEAD");
    if !method_ok {
        return reject_head(&responder, req.req_id, 405);
    }
    let Some(bound) = bound else {
        return reject_head(&responder, req.req_id, 403);
    };
    let (route, max_bytes, prefer_server_mime, mime_hint, is_artifact_entry, is_artifact) =
        match (req.kind, spec) {
            (PreviewKindTag::Remote, Some(PreviewSpec::Remote { root, document, scope, .. })) => {
                let is_win = root_is_windows(&root);
                // `PreviewFetch.path` arrives per-segment percent-encoded from the engine (#281);
                // decode ONCE to validate and re-encode ONCE so paths are never double-encoded.
                let Some(decoded_rel) = parse_prefixed_path(&req.path, "", is_win)
                    .filter(|rel| preview_path_valid(rel, is_win) && preview_allowed(&root, &document, rel, rel == &document, None))
                else {
                    return reject_head(&responder, req.req_id, 403);
                };
                // A click on a report outside the workspace authorizes that file alone.
                // Never forward sibling requests to the server, even in a shared temp folder.
                if scope == browser_pane::protocol::RemoteScope::Document && decoded_rel != document {
                    return reject_head(&responder, req.req_id, 403);
                }
                let encoded = encode_rel_path(&decoded_rel);
                let query = opencode_kit::integration::location_query(Some(&root));
                (
                    ["/api/fs/read/", encoded.as_str(), query.as_str()].concat(),
                    MAX_PREVIEW_FILE_BYTES.max(HOST_MAX_PREVIEW_FILE_BYTES),
                    false,
                    decoded_rel,
                    false,
                    false,
                )
            }
            (PreviewKindTag::Artifact, Some(PreviewSpec::Artifact { artifact_id, path: entry_path })) => {
                let expected_prefix = ["/api/experimental/artifacts/", artifact_id.as_str(), "/view/"].concat();
                let Some(tail) = is_valid_artifact_id(&artifact_id)
                    .then(|| req.path.strip_prefix(&expected_prefix))
                    .flatten()
                    .filter(|t| !t.contains(['?', '#', '\\']))
                else {
                    return reject_head(&responder, req.req_id, 403);
                };
                let rebuilt_tail = if tail.is_empty() {
                    String::new()
                } else {
                    let Some(decoded_tail) = parse_prefixed_path(tail, "", true) else {
                        return reject_head(&responder, req.req_id, 403);
                    };
                    encode_rel_path(&decoded_tail)
                };
                let encoded_entry = if entry_path.is_empty() { String::new() } else { encode_rel_path(&entry_path) };
                // No location: the server reads the artifact from the project that created it.
                (
                    [expected_prefix.as_str(), rebuilt_tail.as_str()].concat(),
                    MAX_ARTIFACT_BYTES,
                    true,
                    rebuilt_tail.clone(),
                    rebuilt_tail == encoded_entry,
                    true,
                )
            }
            _ => return reject_head(&responder, req.req_id, 403),
        };

    let range = (!is_artifact).then(|| normalize_range_header(req.range.as_deref())).flatten();
    let method = if req.method.eq_ignore_ascii_case("HEAD") { "HEAD" } else { "GET" };
    let (req_id, tab_id) = (req.req_id, req.tab_id);
    let (responder_cancel, responder_panic, responder_full) = (responder.clone(), responder.clone(), responder.clone());
    let spawned = PreviewFetchPool::global().try_spawn(
        tab_id,
        bound.server_id.clone(),
        Arc::clone(&bound.alive),
        bound.abort.clone(),
        move || reject_head(&responder_cancel, req_id, 403),
        move || reject_head(&responder_panic, req_id, 500),
        move || {
            let req_abort = PreviewAbort::new();
            let req_abort_cancel = req_abort.clone();
            responder.on_cancel(req_id, move || req_abort_cancel.abort());
            if !bound.is_active() || req_abort.is_aborted() {
                req_abort.abort();
                return reject_head(&responder, req_id, 403);
            }
            let (mut head_sent, mut accepted, mut is_416) = (false, false, false);
            let ok = bound.server.preview_stream(
                method,
                &route,
                range.as_deref(),
                max_bytes,
                &req_abort,
                |head| {
                    head_sent = true;
                    if !bound.is_active() || req_abort.is_aborted() {
                        reject_head(&responder, req_id, 403);
                        return false;
                    }
                    if is_artifact_entry && head.status == 404 {
                        err_tx.send((tab_id, bound.generation, "browser.artifact.missing".into())).ok();
                        err_pending.store(true, Ordering::Release);
                        if let Some(w) = &waker { w(); }
                    }
                    let (valid_status, effective_len) = if is_artifact || range.is_none() {
                        (head.status == 200, head.content_length)
                    } else {
                        match head.status {
                            200 => (head.content_length.is_some(), head.content_length),
                            416 => (true, head.content_length),
                            206 => match parse_content_range(head.content_range.as_deref()) {
                                Some((start, end, total)) => {
                                    let slice_len = end - start + 1;
                                    let ok = total <= max_bytes
                                        && slice_len <= max_bytes
                                        && matches!(
                                            parse_range(range.as_deref(), total),
                                            RangeSpec::Partial { start: ws, end: we, .. }
                                                if start == ws
                                                    && end <= we
                                                    && head.content_length.is_none_or(|cl| cl == slice_len)
                                        );
                                    (ok, head.content_length.or(Some(slice_len)))
                                }
                                None => (false, head.content_length),
                            },
                            _ => (false, head.content_length),
                        }
                    };
                    let over_cap = effective_len.is_some_and(|n| n > max_bytes);
                    let head_ok = valid_status && !over_cap;
                    is_416 = head_ok && head.status == 416;
                    let mime = sanitize_response_mime(&head.content_type, &mime_hint, prefer_server_mime);
                    let sent = responder.send_head(req_id, head_ok, head.status, mime, effective_len, head.content_range.clone());
                    accepted = sent && head_ok && !is_416;
                    accepted
                },
                |chunk| {
                    if !bound.is_active() || req_abort.is_aborted() {
                        return false;
                    }
                    let b64 = base64::engine::general_purpose::STANDARD.encode(chunk);
                    responder.send_chunk(req_id, chunk.len(), b64, &bound.alive)
                },
            );
            if !head_sent {
                reject_head(&responder, req_id, 502);
            } else if is_416 {
                responder.send_end(req_id, true);
            } else if accepted {
                responder.send_end(req_id, ok && bound.is_active() && !req_abort.is_aborted());
            } else {
                responder.finish_request(req_id);
            }
        },
    );
    if !spawned {
        reject_head(&responder_full, req_id, 429);
    }
}
