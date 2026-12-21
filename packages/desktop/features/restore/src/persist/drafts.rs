//! Draft documents: each tab's composer draft as it stands, and the sync of changed ones.

use std::collections::HashMap;

use opencode_kit::servers::{ServerKey, TabKey};
use opencode_runtime::composer_mode::Mode;

use crate::draft_stamp::drafts_stamp;
use crate::state::{ActiveDraftKey, Digest, digest_str};
use crate::{Restore, RestoreHost, doc, draft_doc, parked, undo};

const INDEX_THRESHOLD: usize = 16;

fn is_covered(
    host: &dyn RestoreHost,
    covered: &[(ServerKey, String)],
    index: &mut Option<HashMap<String, Vec<usize>>>,
    server: &ServerKey,
    key: &str,
) -> bool {
    if index.is_none() && covered.len() > INDEX_THRESHOLD {
        let mut map: HashMap<String, Vec<usize>> = HashMap::with_capacity(covered.len());
        for (i, (_, ck)) in covered.iter().enumerate() {
            if let Some(rows) = map.get_mut(ck) {
                rows.push(i);
            } else {
                map.insert(ck.clone(), vec![i]);
            }
        }
        *index = Some(map);
    }
    match index {
        Some(map) => map.get(key).is_some_and(|rows| rows.iter().any(|&i| host.same_peer_key(&covered[i].0, server))),
        None => covered.iter().any(|(cs, ck)| ck == key && host.same_peer_key(cs, server)),
    }
}

fn shown_other_owner<'a>(
    host: &dyn RestoreHost,
    r: &'a Restore,
    shown_server: &ServerKey,
    key: &str,
) -> Option<&'a ServerKey> {
    if key.starts_with("draft_") {
        return None;
    }
    r.draft_owner(key).filter(|owner| !host.same_peer_key(owner, shown_server))
}

fn encode_shown_draft(host: &dyn RestoreHost, k: &str) -> Option<String> {
    let r = host.restore();
    let pending = r.blobs.pending_for(k);
    let unhydrated = r.blobs.unhydrated_for(k);
    if let Some((stash, context, mode)) = host.active_queue_edit_stash(k) {
        let parts = parked::stash_parts(&stash, &context);
        draft_doc::encode(&stash.entry.text, mode == Mode::Shell, parts, &r.blobs, pending, unhydrated)
    } else {
        let parts = parked::composer_parts(host);
        draft_doc::encode(&host.composer().text, host.composer_mode() == Mode::Shell, parts, &r.blobs, pending, unhydrated)
    }
}

/// Each draft's document under its tab's key (`draft:<id>`, or the session's server and
/// route): its text, its mode when it is shell, and the rest of it (`draft_doc`), so a draft
/// comes back as it was left, empty or not. A draft with nothing in it has none.
pub(super) fn drafts_now(host: &dyn RestoreHost) -> HashMap<String, String> {
    let r = host.restore();
    let mut modes: HashMap<String, Mode> = HashMap::new();
    for k in r.drafts.keys().chain(r.parked.keys()).chain(r.blobs_pending()) {
        modes.entry(k.clone()).or_insert(Mode::Normal);
    }
    for (k, mode) in host.parked_composer_modes() {
        modes.insert(k, mode);
    }
    let shown = r.shown.as_deref();
    let active_server = host.active_server();
    let shown_server = r.shown_server().unwrap_or(&active_server);
    let mut covered: Vec<(ServerKey, String)> = Vec::new();
    let mut out: HashMap<String, String> = modes
        .into_iter()
        .filter_map(|(k, mode)| {
            let is_shown = shown == Some(k.as_str());
            let explicit_other = if is_shown {
                // Keep a same-ID parked record when `RESTORE` records a different owning server.
                Some(shown_other_owner(host, r, shown_server, &k)?.clone())
            } else {
                None
            };
            let text = r.drafts.get(&k).map_or(std::borrow::Cow::Borrowed(""), crate::DraftText::as_cow);
            let owner = if let Some(other) = explicit_other {
                other
            } else if !k.starts_with("draft_")
                && let Some(recorded) = r.draft_owner(&k)
            {
                recorded.clone()
            } else {
                parked::owner_server_for_draft(host, &k)
            };
            let merged = parked::merged_inactive_parked(host, &owner, &k);
            let parts = merged.as_ref().or_else(|| r.parked.get(&k)).map(draft_doc::Parts::of);
            // When `is_shown`, `r.blobs` belongs to the live shown server; the other server's
            // parked stubs already reside in `r.parked` as `ParkedFile::Dehydrated`.
            let (pending, unhydrated) = if is_shown {
                (None, None)
            } else {
                (r.blobs.pending_for(&k), r.blobs.unhydrated_for(&k))
            };
            let v = draft_doc::encode(&text, mode == Mode::Shell, parts, &r.blobs, pending, unhydrated)?;
            covered.push((owner.clone(), k.clone()));
            Some((tab_key_for_server(owner, &k).encode(), v))
        })
        .collect();
    let mut queued = Vec::new();
    host.parked_queue_drafts(&mut queued);
    let mut covered_by_key: Option<HashMap<String, Vec<usize>>> = None;
    for (server, k, text, mode, mut parked) in queued {
        if (shown == Some(k.as_str()) && host.same_peer_key(&server, shown_server))
            || is_covered(host, &covered, &mut covered_by_key, &server, &k)
        {
            continue;
        }
        if let Some(extra) = parked::parked_attachments_only(host.window_id(), &server, &k) {
            parked.paths.extend(extra.paths);
            parked.files.extend(extra.files);
        }
        if let Some(v) = draft_doc::encode(
            &text,
            mode == Mode::Shell,
            Some(draft_doc::Parts::of(&parked)),
            &r.blobs,
            None,
            None,
        ) {
            let encoded = tab_key_for_server(server.clone(), &k).encode();
            if let Some(map) = &mut covered_by_key {
                if let Some(rows) = map.get_mut(&k) {
                    rows.push(covered.len());
                } else {
                    map.insert(k.clone(), vec![covered.len()]);
                }
            }
            covered.push((server, k));
            out.entry(encoded).or_insert(v);
        }
    }
    for (server, k) in parked::parked_attachment_keys(host.window_id()) {
        if (shown == Some(k.as_str()) && host.same_peer_key(&server, shown_server))
            || is_covered(host, &covered, &mut covered_by_key, &server, &k)
        {
            continue;
        }
        let Some(p) = parked::parked_attachments_only(host.window_id(), &server, &k) else {
            continue;
        };
        if let Some(v) = draft_doc::encode("", false, Some(draft_doc::Parts::of(&p)), &r.blobs, None, None) {
            out.insert(tab_key_for_server(server, &k).encode(), v);
        }
    }
    if let Some(k) = shown && let Some(v) = encode_shown_draft(host, k) {
        out.insert(tab_key_for_server(shown_server.clone(), k).encode(), v);
    }
    out
}

/// Every draft's document as it stands, by tab key: what a closed window keeps (`windows::reopen`).
pub fn draft_documents(host: &dyn RestoreHost) -> HashMap<String, String> { drafts_now(host) }

/// The document draft `key`'s words are kept in (none in a window without an id, which keeps
/// no drafts): the outbox clears it in the same transaction as the prompt's first row.
pub fn draft_document_of(host: &dyn RestoreHost, key: &str) -> Option<String> {
    let id = host.window_id();
    if id.is_empty() {
        return None;
    }
    let tab = if host.restore().shown.as_deref() == Some(key) {
        tab_key_for_server(host.active_server(), key)
    } else {
        draft_tab_key(host, key)
    };
    Some(opencode_storage::draft_document(id, &tab.encode()))
}

/// The tab key draft `key` is kept under: a draft tab's, or its session's on its server.
pub fn draft_tab_key(host: &dyn RestoreHost, key: &str) -> TabKey {
    if let Some(tk) = host.tab_key_by_id(key) { return tk; }
    if key.starts_with("draft_") { return TabKey::draft(key); }
    TabKey::session(parked::owner_server_for_draft(host, key), key)
}

fn tab_key_for_server(server: opencode_kit::servers::ServerKey, key: &str) -> TabKey {
    if key.starts_with("draft_") { TabKey::draft(key) } else { TabKey::session(server, key) }
}

fn clear_persisted_draft(host: &mut dyn RestoreHost, tab: &TabKey) {
    doc::save_window_draft(host, tab, None);
    undo::forget_undo(host, tab);
}

/// Retire the consumed attachments of secondary draft `key` on `server` in
/// `host`. `remaining` holds any paths the command did not consume. Save this
/// document with the editor's receipt even if a different draft is now shown.
pub fn finish_secondary(host: &mut dyn RestoreHost, server: ServerKey, key: String, remaining: crate::Parked) {
    parked::replace_secondary(host, server.clone(), key.clone(), remaining);
    if !host.persists() { return; }
    let r = host.restore();
    let parts = r.parked.get(&key).map(draft_doc::Parts::of);
    let value = draft_doc::encode("", false, parts, &r.blobs, None, None);
    let tab = TabKey::session(server, key);
    // A subsequent identical attachment selection must be saved again.
    r.drafts_stamp.set(None);
    if let Some(draft) = value {
        r.written.borrow_mut().drafts.insert(tab.encode(), digest_str(&draft));
        doc::save_window_draft(host, &tab, Some(draft));
    } else {
        r.written.borrow_mut().drafts.remove(&tab.encode());
        clear_persisted_draft(host, &tab);
    }
    host.with_storage(Box::new(opencode_storage::Storage::checkpoint_drafts));
}

pub(super) fn sync_all_drafts(host: &mut dyn RestoreHost) {
    let drafts = drafts_now(host);
    let gone: Vec<String> = host.restore().written.borrow().drafts.keys().filter(|k| !drafts.contains_key(*k)).cloned().collect();
    for key in gone {
        host.restore().written.borrow_mut().drafts.remove(&key);
        if let Some(tab) = TabKey::parse(&key) { clear_persisted_draft(host, &tab); }
    }
    for (key, draft) in drafts {
        let digest = digest_str(&draft);
        if host.restore().written.borrow().drafts.get(&key) != Some(&digest) {
            if let Some(tab) = TabKey::parse(&key) { doc::save_window_draft(host, &tab, Some(draft)); }
            host.restore().written.borrow_mut().drafts.insert(key, digest);
        }
    }
}

/// Immediately journals active draft edits using the cached `(shown, TabKey, encoded_key)` while
/// `(tabs, route, checkout)` and `shown` stay unchanged, avoiding O(tabs) scans and key formatting
/// on every keystroke.
pub(super) fn sync_active_draft(host: &mut dyn RestoreHost, key_ver: (u64, u64, u64)) {
    sync_active_draft_for(host, key_ver, None);
}

enum ActiveDraftAction {
    Save { tab: TabKey, encoded: String, draft: String, digest: Digest },
    Clear { tab: TabKey, encoded: String },
}

fn check_active_draft(
    host: &dyn RestoreHost,
    shown_key: &str,
    tab: &TabKey,
    encoded: &str,
) -> Option<ActiveDraftAction> {
    let r = host.restore();
    match encode_shown_draft(host, shown_key) {
        Some(draft) => {
            let digest = digest_str(&draft);
            (r.written.borrow().drafts.get(encoded) != Some(&digest)).then(|| ActiveDraftAction::Save {
                tab: tab.clone(),
                encoded: encoded.to_owned(),
                draft,
                digest,
            })
        }
        None => r
            .written
            .borrow()
            .drafts
            .contains_key(encoded)
            .then(|| ActiveDraftAction::Clear {
                tab: tab.clone(),
                encoded: encoded.to_owned(),
            }),
    }
}

fn sync_active_draft_for(
    host: &mut dyn RestoreHost,
    key_ver: (u64, u64, u64),
    server_override: Option<&opencode_kit::servers::ServerKey>,
) {
    let action = if let Some(srv) = server_override {
        let Some(k) = host.restore().shown.as_deref() else { return };
        let tab = tab_key_for_server(srv.clone(), k);
        let encoded = tab.encode();
        check_active_draft(host, k, &tab, &encoded)
    } else {
        let hit = {
            let r = host.restore();
            let Some(k) = r.shown.as_deref() else { return };
            r.active_draft_key.borrow().as_ref().is_some_and(|c| c.ver == key_ver && c.shown == k)
        };
        if !hit {
            let Some(k) = host.restore().shown.clone() else { return };
            let tab = tab_key_for_server(host.active_server(), &k);
            let encoded = tab.encode();
            *host.restore().active_draft_key.borrow_mut() = Some(ActiveDraftKey { ver: key_ver, shown: k, tab, encoded });
        }
        let r = host.restore();
        let cache = r.active_draft_key.borrow();
        let Some(entry) = cache.as_ref() else { return };
        check_active_draft(host, entry.shown.as_str(), &entry.tab, entry.encoded.as_str())
    };
    match action {
        Some(ActiveDraftAction::Save { tab, encoded, draft, digest }) => {
            doc::save_window_draft(host, &tab, Some(draft));
            let r = host.restore();
            r.written.borrow_mut().drafts.insert(encoded, digest);
            r.drafts_stamp.set(None);
        }
        Some(ActiveDraftAction::Clear { tab, encoded }) => {
            let r = host.restore();
            r.written.borrow_mut().drafts.remove(&encoded);
            r.drafts_stamp.set(None);
            clear_persisted_draft(host, &tab);
        }
        None => {}
    }
}

/// Immediately flushes any pending debounced active-composer draft before a route switch
/// (`show_draft` / `park_shown_draft`) swaps the composer out, guaranteeing 0 ms draft loss.
pub fn flush_pending_active_draft(host: &mut dyn RestoreHost) {
    if !host.restore().draft_debounce.get().is_pending() {
        return;
    }
    let server = host.restore().pending_draft_server.borrow_mut().take();
    host.restore().reset_draft_debounce();
    if !host.persists() {
        return;
    }
    let Some(v) = host.restore_versions() else { return };
    sync_active_draft_for(host, (v.tabs, v.route, v.checkout), server.as_ref());
    let after = host.restore_versions().unwrap_or(v);
    let r = host.restore();
    if let Some(mut prev) = r.versions.get() {
        (prev.composer, prev.attach, prev.quote, prev.add_menu) =
            (after.composer, after.attach, after.quote, after.add_menu);
        r.versions.set(Some(prev));
    }
}

/// Prepares the shown draft right before submit hand-off (`hand_off_doc`):
/// - If active-composer draft journaling is still debounced, returns `Some((doc_key, draft_json))`
///   so storage journals the latest text before `hand_off_doc` captures its revision.
/// - Always removes `encoded` from `written.drafts` (and clears `drafts_stamp`) because
///   `hand_off_doc` immediately deletes the SQLite row, so re-pasting or re-typing an identical
///   draft after submit still writes it back instead of hitting a stale digest.
pub fn prepare_shown_draft_for_handoff(host: &dyn RestoreHost) -> Option<(String, String)> {
    let r = host.restore();
    let was_pending = r.draft_debounce.get().is_pending();
    r.reset_draft_debounce();
    let window_id = host.window_id();
    if window_id.is_empty() {
        return None;
    }
    let k = r.shown.as_deref()?;
    let tab = tab_key_for_server(host.active_server(), k);
    let encoded = tab.encode();
    let to_journal = if was_pending {
        encode_shown_draft(host, k).and_then(|draft| {
            let digest = digest_str(&draft);
            (r.written.borrow().drafts.get(&encoded) != Some(&digest))
                .then(|| (opencode_storage::draft_document(window_id, &encoded), draft))
        })
    } else {
        None
    };
    r.written.borrow_mut().drafts.remove(&encoded);
    r.drafts_stamp.set(None);
    to_journal
}

pub(super) fn sync_all_drafts_stamped(host: &mut dyn RestoreHost, force: bool) {
    let bypass_stamp = host.has_parked_queue_drafts() || {
        let r = host.restore();
        let active = host.active_server();
        let shown_server = r.shown_server().unwrap_or(&active);
        r.shown.as_deref().is_some_and(|k| shown_other_owner(host, r, shown_server, k).is_some())
    };
    let stamp = (!bypass_stamp).then(|| drafts_stamp(host)).flatten();
    if force || stamp.is_none() || host.restore().drafts_stamp.get() != stamp {
        sync_all_drafts(host);
        host.restore().drafts_stamp.set(stamp);
    }
}
