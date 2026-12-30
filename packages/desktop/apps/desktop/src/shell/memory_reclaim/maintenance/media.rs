//! Pin visible attachments while trimming media on tab changes and during server sweeps.

use rune::Tracked;
use rustc_hash::FxHashSet;

use super::SweepMode;
use crate::{App, Route};

/// Trims `MediaStore` after `on_tab_closed` forgets the closed tab's pages and transcripts so
/// `prune_orphan_inline` reclaims its inline images immediately and closed-tab `ref_bytes` evict
/// right away (pinning remaining visible tabs via `active_ref_hashes`) rather than waiting for
/// the `24 MiB` active cap.
pub(in super::super) fn trim_media_after_tab_close(s: &mut App, was_shown: bool, dropped_any: bool) {
    if was_shown
        && matches!(&*s.route, Route::Home)
        && Tracked::untracked(&s.composer_ext.attach.store).viewing.is_some()
    {
        s.composer_ext.attach.store.clear_viewing();
    }
    trim_media_after_tab_close_keep_viewing(s, was_shown, dropped_any);
}

/// Deferred-replay body of [`trim_media_after_tab_close`] when any prior lightbox was already
/// dismissed synchronously at close time, leaving any newly opened lightbox intact and pinned.
#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
pub(super) fn trim_media_after_tab_close_keep_viewing(s: &mut App, was_shown: bool, dropped_any: bool) {
    if was_shown && matches!(&*s.route, Route::Home) {
        s.composer_ext.attach.store.rest();
    } else if dropped_any || was_shown {
        s.composer_ext.attach.store.trim_active();
        if dropped_any && Tracked::untracked(&s.composer_ext.attach.store).ref_bytes() > 0 {
            let active_server = crate::servers::runtime::active(s);
            let mut other_shown = crate::windows::other_windows_shown(
                &Tracked::untracked(&s.window).id,
                active_server,
            );
            crate::view::splits::keep(s, active_server, &mut other_shown);
            let active_refs = collect_visible_ref_hashes(s, &other_shown);
            let pinned = &Tracked::untracked(s.composer_ext.attach.queue_tracked()).files;
            Tracked::untracked(&s.composer_ext.attach.store)
                .trim_unpinned_ref_bytes(pinned, &active_refs, false);
        }
    }
}

fn strip_shared_tool_files(
    parts: &mut opencode_kit::model::Parts,
    bg_files: &mut Vec<opencode_kit::model::Attachment>,
) {
    use opencode_kit::model::Part;
    parts.update_each(|_, part| {
        let Part::Tool(tool) = part else { return false };
        if tool.files().is_empty() { return false; }
        // Drop shared (`strong_count > 1`) clones synchronously (refcount decrement only, 0 B freed)
        // so `prune_orphan_inline` sees `strong_count <= own` and offloads the `InlineEntry`
        // (pixels + final `Arc<[u8]>`). Sole-owner (`strong_count == 1`) blobs move to `bg-drop`.
        for f in tool.files() {
            if f.media.is_none() && !f.bytes.is_empty() && std::sync::Arc::strong_count(&f.bytes) == 1 {
                bg_files.push(f.clone());
            }
        }
        tool.set_files(Vec::new());
        true
    });
}

fn prepare_transcripts_for_drop(
    transcripts: &mut Vec<opencode_kit::model::Transcript>,
) -> Vec<opencode_kit::model::Attachment> {
    let mut bg_files = Vec::new();
    for t in &mut *transcripts {
        t.clear_cold();
        for msg in &mut t.messages {
            match msg {
                opencode_kit::model::Message::Assistant(a) => strip_shared_tool_files(&mut a.parts, &mut bg_files),
                opencode_kit::model::Message::Note { step, .. } => strip_shared_tool_files(&mut step.parts, &mut bg_files),
                _ => {}
            }
        }
    }
    transcripts.retain(|t| !t.messages.is_empty());
    bg_files
}

/// Clears cold chunks via `PackEvent::Clear` (unregistering `LIVE_COLD_USERS` before
/// `retain_global_user_messages` runs), drops shared tool-part `Arc` clones so `prune_orphan_inline`
/// immediately reclaims closed-tab inline pixels, and offloads heavy `Transcript` + sole-owner
/// attachment buffers onto the shared `bg-drop` worker.
pub(in super::super) fn drop_transcripts_off_ui(mut transcripts: Vec<opencode_kit::model::Transcript>) {
    let bg_files = prepare_transcripts_for_drop(&mut transcripts);
    if !transcripts.is_empty() || !bg_files.is_empty() {
        opencode_ui::drop_off_ui((transcripts, bg_files));
    }
}

/// Synchronous drop variant used on `wasm32` tab hide so hibernated transcripts and attachment
/// buffers free Wasm linear memory immediately before iOS Safari suspends the event loop.
#[cfg(target_arch = "wasm32")]
pub(in super::super) fn drop_transcripts_now(mut transcripts: Vec<opencode_kit::model::Transcript>) {
    let bg_files = prepare_transcripts_for_drop(&mut transcripts);
    drop((transcripts, bg_files));
}

fn record_attachments(
    files: &[opencode_kit::model::Attachment],
    ref_hashes: &mut FxHashSet<String>,
    inline_keys: &mut Option<&mut FxHashSet<(usize, usize)>>,
) {
    for f in files {
        if let Some(hash) = &f.media {
            ref_hashes.insert(hash.clone());
        } else if !f.bytes.is_empty()
            && let Some(keys) = inline_keys.as_mut()
        {
            keys.insert((f.bytes.as_ptr().addr(), f.bytes.len()));
        }
    }
}

fn collect_parts_media(
    parts: &opencode_kit::model::Parts,
    ref_hashes: &mut FxHashSet<String>,
    inline_keys: &mut Option<&mut FxHashSet<(usize, usize)>>,
) {
    for p in parts {
        if let opencode_kit::model::Part::Tool(tool) = p {
            record_attachments(tool.files(), ref_hashes, inline_keys);
        }
    }
}

fn collect_messages_media(
    messages: &[opencode_kit::model::Message],
    ref_hashes: &mut FxHashSet<String>,
    mut inline_keys: Option<&mut FxHashSet<(usize, usize)>>,
) {
    use opencode_kit::model::{Message, has_user_files, user_files};
    let check_user_files = has_user_files();
    for msg in messages {
        match msg {
            Message::User { id, .. } if check_user_files => record_attachments(&user_files(id), ref_hashes, &mut inline_keys),
            Message::Assistant(a) => collect_parts_media(&a.parts, ref_hashes, &mut inline_keys),
            Message::Note { step, .. } => collect_parts_media(&step.parts, ref_hashes, &mut inline_keys),
            _ => {}
        }
    }
}

fn collect_transcript_media(
    t: &opencode_kit::model::Transcript,
    ref_hashes: &mut FxHashSet<String>,
    mut inline_keys: Option<&mut FxHashSet<(usize, usize)>>,
) {
    collect_messages_media(&t.messages, ref_hashes, inline_keys.as_deref_mut());
    if opencode_kit::model::has_user_files() {
        for chunk in t.cold.chunks() {
            for uid in chunk.user_ids() {
                record_attachments(&opencode_kit::model::user_files(uid.as_ref()), ref_hashes, &mut inline_keys);
            }
        }
    }
}

fn collect_inbox_media(
    inbox: &opencode_kit::model::Inbox,
    ref_hashes: &mut FxHashSet<String>,
    mut inline_keys: Option<&mut FxHashSet<(usize, usize)>>,
) {
    for item in &inbox.items {
        record_attachments(&item.files, ref_hashes, &mut inline_keys);
    }
}

/// Immediate cleanup when switching tabs: closes any open lightbox, drains parked peer pixels,
/// and dehydrates departing-tab pixels down to `TAB_SWITCH_PIXEL_BUDGET` while pinning the
/// incoming tab's recent images, inbox items, and composer queue attachments. Skips the O(N)
/// transcript walk whenever the store is already under budget and has no `Fetched::Ready` blobs.
pub(in super::super) fn on_tab_switched(s: &mut App, incoming_session: Option<&str>) {
    // Native keeps the open viewer pinned through the handoff; release the
    // full-resolution handle immediately after trimming the thumbnail cache.
    #[cfg(target_arch = "wasm32")]
    if Tracked::untracked(&s.composer_ext.attach.store).viewing.is_some() {
        s.composer_ext.attach.store.clear_viewing();
    }
    trim_after_tab_switch(s, incoming_session);
    #[cfg(not(target_arch = "wasm32"))]
    if Tracked::untracked(&s.composer_ext.attach.store).viewing.is_some() {
        s.composer_ext.attach.store.clear_viewing();
    }
}

/// Deferred-replay body of [`on_tab_switched`] when the departing lightbox was already dismissed
/// synchronously on `wasm32`, leaving any newly opened lightbox intact and pinned.
#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
pub(super) fn trim_after_tab_switch(s: &App, incoming_session: Option<&str>) {
    let store = Tracked::untracked(&s.composer_ext.attach.store);
    let pinned = &Tracked::untracked(s.composer_ext.attach.queue_tracked()).files;
    if let Some(sid) = incoming_session && store.needs_tab_switch_pins() {
        let mut ref_hashes = FxHashSet::default();
        let mut inline_keys = FxHashSet::default();
        if let Some(t) = Tracked::untracked(&s.transcripts).get(sid) {
            // Match transcript_ready's opening window. Older inline bytes live on their
            // attachments; demoted refs stay encoded or refetch on scroll-back.
            #[cfg(not(target_arch = "wasm32"))]
            {
                let start = t.messages.len().saturating_sub(session_view::images::LATEST);
                collect_messages_media(&t.messages[start..], &mut ref_hashes, Some(&mut inline_keys));
            }
            #[cfg(target_arch = "wasm32")]
            collect_transcript_media(t, &mut ref_hashes, Some(&mut inline_keys));
        }
        if let Some(inbox) = Tracked::untracked(&s.inboxes).get(sid) {
            collect_inbox_media(inbox, &mut ref_hashes, Some(&mut inline_keys));
        }
        store.trim_on_tab_switch(
            pinned,
            (!ref_hashes.is_empty()).then_some(&ref_hashes),
            (!inline_keys.is_empty()).then_some(&inline_keys),
        );
    } else {
        store.trim_on_tab_switch(
            pinned,
            None::<&FxHashSet<String>>,
            None::<&FxHashSet<(usize, usize)>>,
        );
    }
}

pub(super) fn collect_visible_ref_hashes(s: &App, other_shown: &[String]) -> FxHashSet<String> {
    let mut out = FxHashSet::default();
    let active_server = crate::servers::runtime::active(s);
    let transcripts = Tracked::untracked(&s.transcripts);
    let inboxes = Tracked::untracked(&s.inboxes);
    let mut add = |sid: &str| {
        if let Some(t) = transcripts.get(sid) { collect_transcript_media(t, &mut out, None); }
        if let Some(inbox) = inboxes.get(sid) { collect_inbox_media(inbox, &mut out, None); }
    };
    if let Route::Session { server, id } = Tracked::untracked(&s.route) && server == active_server {
        add(id);
    }
    if let Some(o) = Tracked::untracked(&s.opening) {
        add(&o.id);
        if let Route::Session { server, id } = &o.from && server == active_server {
            add(id);
        }
    }
    for sid in other_shown {
        add(sid);
    }
    out
}

/// Applies the appropriate `MediaStore` trim policy for one server during `sweep_current_server`.
pub(in super::super) fn sweep_media_store(
    s: &mut App,
    mode: SweepMode,
    is_initial: bool,
    has_surface: bool,
    other_shown: &[String],
) {
    #[cfg(target_arch = "wasm32")]
    if mode.is_hidden_rest() {
        if is_initial && has_surface {
            let active_refs = collect_visible_ref_hashes(s, other_shown);
            let pinned = &Tracked::untracked(s.composer_ext.attach.queue_tracked()).files;
            Tracked::untracked(&s.composer_ext.attach.store).rest_hidden(pinned, &active_refs, true);
        } else {
            Tracked::untracked(&s.composer_ext.attach.store).rest_hidden(&[], &FxHashSet::default(), false);
        }
        return;
    }
    if !has_surface {
        s.composer_ext.attach.store.rest_pixels();
    } else if mode == SweepMode::FullRest || (mode == SweepMode::Maintenance && !is_initial) {
        s.composer_ext.attach.store.rest();
    } else if mode == SweepMode::Maintenance {
        let active_refs = collect_visible_ref_hashes(s, other_shown);
        let pinned = &Tracked::untracked(s.composer_ext.attach.queue_tracked()).files;
        // Markdown uses mounted source tokens rather than attachment hashes: a
        // memoized row can stay visible for many frames without another lookup.
        s.composer_ext.attach.store.trim_maintenance(pinned, &active_refs);
    } else {
        s.composer_ext.attach.store.trim_active();
        if Tracked::untracked(&s.composer_ext.attach.store).exceeds_active_ref_ceiling() {
            let active_refs = collect_visible_ref_hashes(s, other_shown);
            let pinned = &Tracked::untracked(s.composer_ext.attach.queue_tracked()).files;
            Tracked::untracked(&s.composer_ext.attach.store).trim_active_ref_bytes(pinned, &active_refs);
        }
    }
}
