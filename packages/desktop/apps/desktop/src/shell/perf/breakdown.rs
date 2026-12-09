//! Privacy-safe, export-time approximate heap byte breakdown (`memory.breakdown` in `rune.perf.v1`).
//!
//! - Runs strictly on demand inside `start_export` (zero per-frame cost; runs on the export click
//!   turn outside exported frames, where `Script::memory()` may scan dirty VMs).
//! - Emits strictly compile-time `&'static str` keys and non-zero byte counts (no paths, URLs,
//!   session IDs, or non-byte counts) so callers can compare `sum(app.* + rune.*)` against `heapLive`.
//! - **Frozen captures:** `app.*` entries are sampled live at export time even when exporting a
//!   frozen capture, whereas `rune.*` procwatch gauges retain their freeze-time values.
//! - **Scope mix:** `app.media.*`, `app.storage.cache`, `app.plugins.vm_app`, and `PickerReads`'s
//!   `GLOBAL_INTERN` pool are process-wide (or UI-thread-wide); the remaining `app.*` keys reflect
//!   the exporting window (including its active and parked server halves in `App::checkout`).
//! - **Calling VM:** because `start_export` runs synchronously inside `Diagnostics.PerfExportAsync`,
//!   the calling `perf` plugin window VM is currently borrowed and reports `0` safely via `try_borrow`.
//! - Walks active and parked server halves without swapping or bumping `Tracked` cells,
//!   deduplicating shared `Rc<ServerPeer>`, `Arc`, `Arc<[u8]>`, `rune::ImageId`, and `Rc<Half>` handles.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use opencode_kit::model::{
    Assistant, Attachment, Compaction, Message, ModelRef, Notice, NoticeKind, Part, SessionInfo,
    TextPhase, Transcript,
};
use rune::Tracked;
use serde_json::Value;

use crate::App;

/// Collects disjoint, non-zero `("app.*", bytes)` rows for `CaptureExport::with_memory_breakdown`.
pub(super) fn collect(app: &App) -> Vec<(&'static str, u64)> {
    let mut out = Vec::with_capacity(24);
    let mut push = |key: &'static str, bytes: usize| {
        if bytes > 0 {
            out.push((key, bytes as u64));
        }
    };

    let mut seen_bytes: HashSet<usize> = HashSet::new();
    let (transcripts, pages, sessions, picker_catalogs) = collect_servers(app, &mut seen_bytes);
    push("app.transcripts", transcripts);
    push("app.pages", pages);
    push("app.sessions", sessions);

    let media = session_view::images::total_bytes(&mut seen_bytes);
    push("app.media.pixels", media.pixels);
    push("app.media.ref_bytes", media.ref_bytes);
    push("app.media.md_pixels", media.md_pixels);
    push("app.media.md_bytes", media.md_bytes);

    let (vm_window, vm_app, plugin_resources) = collect_plugins(app);
    push("app.plugins.vm_window", vm_window);
    push("app.plugins.vm_app", vm_app);
    push("app.plugins.resources", plugin_resources);

    if let Some(files) = app.kernel.slots.try_untracked(&crate::files::FILES) {
        let (docs, images, paths) = files.estimated_bytes();
        push("app.files.docs", docs);
        push("app.files.images", images);
        push("app.files.paths", paths);
    }

    if let Some(review) = app.kernel.slots.try_untracked(&crate::review::REVIEW) {
        push("app.review", review.estimated_bytes());
    }
    // Strictly disjoint wrapper metadata + exclusively owned queued diff-side buffers;
    // `SyntaxSession` lexer arenas and raw-token scratch are reported under `rune.kit.syntax`.
    push("app.code_view.syntax_pool_meta", opencode_code_view::syntax_pool_overhead_bytes());

    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(rpc) = app.kernel.slots.try_untracked(&crate::browser::rpc::BROWSER_RPC) {
            let (captures, diagnostics) = rpc.estimated_bytes();
            push("app.browser.captures", captures);
            push("app.browser.diagnostics", diagnostics);
        }
        if let Ok(hist) = Tracked::untracked(&app.workspace_panes.browser).history.try_borrow()
            && let Some(store) = hist.as_ref()
        {
            push("app.browser.history", store.index_bytes());
        }
    }

    #[cfg(feature = "office")]
    {
        let (docs, bitmaps) = crate::office::memory_bytes();
        push("app.office.docs", docs);
        push("app.office.bitmaps", bitmaps);
    }

    push("app.storage.cache", crate::storage::cache_bytes());
    push("app.turn_diffs", Tracked::untracked(&app.turn_diffs).estimated_bytes());

    let connect_catalogs = picker_catalogs
        .saturating_add(crate::connect::PickerReads::global_interned_bytes())
        .saturating_add(crate::connect::catalogs_estimated_bytes(app));
    push("app.connect.catalogs", connect_catalogs);

    if let Some(prompts) = app.kernel.slots.try_untracked(&crate::prompt_history::PROMPTS) {
        push("app.prompts.history", prompt_history_bytes(prompts));
    }

    out
}

fn collect_servers(app: &App, seen_bytes: &mut HashSet<usize>) -> (usize, usize, usize, usize) {
    let mut seen_peers: HashSet<usize> = HashSet::new();
    let mut seen_pickers: HashSet<usize> = HashSet::new();

    if let Some(id) = Tracked::untracked(&app.store).peer_id() {
        seen_peers.insert(id);
    }

    let mut transcripts = transcripts_bytes(Tracked::untracked(&app.transcripts), seen_bytes);
    let mut pages = Tracked::untracked(&app.pages).estimated_bytes();
    let mut sessions = sessions_vec_bytes(Tracked::untracked(&app.sessions));
    let mut pickers = Tracked::untracked(&app.composer_ext.pickers.catalog).estimated_bytes(&mut seen_pickers);

    app.checkout.for_each_parked(|link, parked_pages, parked_pickers| {
        pages = pages.saturating_add(parked_pages.estimated_bytes());
        pickers = pickers.saturating_add(parked_pickers.estimated_bytes(&mut seen_pickers));
        if let Some(id) = link.peer_id()
            && !seen_peers.insert(id)
        {
            return;
        }
        let _ = link.with_home_data(|parked_sessions, parked_transcripts| {
            sessions = sessions.saturating_add(sessions_slice_bytes(parked_sessions));
            transcripts = transcripts.saturating_add(transcripts_bytes(parked_transcripts, seen_bytes));
        });
    });

    (transcripts, pages, sessions, pickers)
}

fn collect_plugins(app: &App) -> (usize, usize, usize) {
    let plugins = Tracked::untracked(&app.plugins);
    let mut seen_halves: HashSet<usize> = HashSet::new();
    let mut vm_window = 0usize;
    let mut resources = 0usize;

    let mut add_half_resources = |half: &Rc<crate::plugin_host::runtime::plugin::Half>| {
        if !seen_halves.insert(Rc::as_ptr(half) as usize) {
            return;
        }
        if let Ok(map) = half.resources.try_borrow() {
            for (k, res) in map.iter() {
                resources = resources.saturating_add(k.capacity());
                // Skip payloads already dropped after JS VM materialization to avoid double-counting
                // bytes now owned by `app.plugins.vm_*`.
                if !res.is_payload_dropped() {
                    resources = resources.saturating_add(res.approx_bytes());
                }
            }
        }
    };

    for plugin in &plugins.list {
        if let Some(script) = plugin.script() {
            vm_window = vm_window.saturating_add(script.memory());
        }
        add_half_resources(&plugin.half);
    }

    let mut vm_app = 0usize;
    let _ = crate::plugin_host::runtime::app_half::each(|half| {
        vm_app = vm_app.saturating_add(half.script.memory());
        add_half_resources(&half.half);
        None::<()>
    });

    (vm_window, vm_app, resources)
}

fn transcripts_bytes(map: &HashMap<String, Transcript>, seen_bytes: &mut HashSet<usize>) -> usize {
    let bucket = size_of::<String>() + size_of::<Transcript>() + 1;
    let mut total = map.capacity().saturating_mul(bucket);
    for (k, t) in map {
        total = total
            .saturating_add(k.capacity())
            .saturating_add(t.session.capacity())
            .saturating_add(t.messages.capacity().saturating_mul(size_of::<Message>()));
        for msg in &t.messages {
            total = total.saturating_add(message_heap_bytes(msg, seen_bytes));
        }
    }
    total
}

fn message_heap_bytes(msg: &Message, seen_bytes: &mut HashSet<usize>) -> usize {
    match msg {
        Message::User { id, text } => id.capacity().saturating_add(text.capacity()),
        Message::Assistant(a) => assistant_heap_bytes(a, seen_bytes),
        Message::Note { id, text, step, .. } => id
            .capacity()
            .saturating_add(text.capacity())
            .saturating_add(size_of::<Assistant>())
            .saturating_add(assistant_heap_bytes(step, seen_bytes)),
        Message::Compaction(c) => compaction_heap_bytes(c),
        Message::Notice(n) => notice_heap_bytes(n),
    }
}

fn assistant_heap_bytes(a: &Assistant, seen_bytes: &mut HashSet<usize>) -> usize {
    let mut total = a
        .id
        .capacity()
        .saturating_add(a.error.as_ref().map_or(0, String::capacity))
        .saturating_add(a.agent.as_ref().map_or(0, String::capacity))
        .saturating_add(a.model.as_ref().map_or(0, model_ref_bytes))
        .saturating_add(a.text_phases.capacity().saturating_mul(size_of::<(usize, TextPhase)>()))
        .saturating_add(a.changed.capacity().saturating_mul(size_of::<String>()))
        .saturating_add(a.parts.len().saturating_mul(size_of::<Part>() + size_of::<u64>()));
    if let Some(f) = &a.failure {
        total = total
            .saturating_add(f.kind.capacity())
            .saturating_add(f.message.capacity())
            .saturating_add(f.body.as_ref().map_or(0, String::capacity));
    }
    if let Some(r) = &a.retry {
        total = total.saturating_add(r.message.capacity());
    }
    for path in &a.changed {
        total = total.saturating_add(path.capacity());
    }
    for part in &a.parts {
        total = total.saturating_add(match part {
            Part::Text { text } | Part::Reasoning { text, .. } => text.capacity(),
            Part::Tool { id, name, title, files, payload, .. } => id
                .capacity()
                .saturating_add(name.capacity())
                .saturating_add(title.capacity())
                .saturating_add(files.capacity().saturating_mul(size_of::<Attachment>()))
                .saturating_add(
                    files
                        .iter()
                        .fold(0usize, |acc, f| acc.saturating_add(attachment_heap_bytes(f, seen_bytes))),
                )
                .saturating_add(payload.retained_bytes()),
        });
    }
    total
}

fn attachment_heap_bytes(att: &Attachment, seen_bytes: &mut HashSet<usize>) -> usize {
    let raw = if !att.bytes.is_empty() && seen_bytes.insert(Arc::as_ptr(&att.bytes).cast::<()>() as usize) {
        att.bytes.len()
    } else {
        0
    };
    att.mime
        .capacity()
        .saturating_add(att.name.capacity())
        .saturating_add(raw)
        .saturating_add(att.media.as_ref().map_or(0, String::capacity))
}

fn compaction_heap_bytes(c: &Compaction) -> usize {
    c.id.capacity()
        .saturating_add(c.summary.capacity())
        .saturating_add(c.error.as_ref().map_or(0, |(k, m)| k.capacity().saturating_add(m.capacity())))
}

fn notice_heap_bytes(n: &Notice) -> usize {
    let body = match &n.kind {
        NoticeKind::Agent { agent, previous } => {
            agent.capacity().saturating_add(previous.as_ref().map_or(0, String::capacity))
        }
        NoticeKind::Model { model, previous } => {
            model_ref_bytes(model).saturating_add(previous.as_ref().map_or(0, model_ref_bytes))
        }
        NoticeKind::Moved { directory, previous } => {
            directory.capacity().saturating_add(previous.as_ref().map_or(0, String::capacity))
        }
        NoticeKind::Instructions { sources } => sources
            .iter()
            .fold(sources.capacity().saturating_mul(size_of::<String>()), |a, s| a.saturating_add(s.capacity())),
        NoticeKind::Finished(f) => f
            .agent
            .as_ref()
            .map_or(0, String::capacity)
            .saturating_add(f.data.as_ref().map_or(0, String::capacity))
            .saturating_add(f.shell.as_ref().map_or(0, String::capacity))
            .saturating_add(f.child.as_ref().map_or(0, String::capacity)),
        NoticeKind::Job { id, description, .. } => id.capacity().saturating_add(description.capacity()),
        NoticeKind::Text(s) => s.capacity(),
        NoticeKind::Restart | NoticeKind::Idle => 0,
    };
    n.id.capacity().saturating_add(body)
}

fn model_ref_bytes(m: &ModelRef) -> usize {
    m.id.capacity().saturating_add(m.provider.capacity()).saturating_add(m.variant.capacity())
}

fn sessions_vec_bytes(sessions: &Vec<SessionInfo>) -> usize {
    let base = sessions.capacity().saturating_mul(size_of::<SessionInfo>());
    sessions.iter().fold(base, |acc, s| acc.saturating_add(session_heap_bytes(s)))
}

fn sessions_slice_bytes(sessions: &[SessionInfo]) -> usize {
    let base = sessions.len().saturating_mul(size_of::<SessionInfo>());
    sessions.iter().fold(base, |acc, s| acc.saturating_add(session_heap_bytes(s)))
}

fn session_heap_bytes(s: &SessionInfo) -> usize {
    s.id.capacity()
        .saturating_add(s.parent.as_ref().map_or(0, String::capacity))
        .saturating_add(s.project.capacity())
        .saturating_add(s.title.capacity())
        .saturating_add(s.directory.capacity())
        .saturating_add(model_ref_bytes(&s.model))
        .saturating_add(s.agent.capacity())
        .saturating_add(s.outcome.as_ref().map_or(0, String::capacity))
        .saturating_add(s.revert.as_ref().map_or(0, String::capacity))
        .saturating_add(if s.metadata.is_empty() { 0 } else { size_of::<Value>() })
        .saturating_add(json_value_bytes(&s.metadata))
}

fn json_value_bytes(root: &Value) -> usize {
    if matches!(root, Value::Null | Value::Bool(_) | Value::Number(_)) {
        return 0;
    }
    const MAX_NODES: usize = 256;
    let mut total = 0usize;
    let mut visited = 0usize;
    let mut stack = vec![root];
    while let Some(v) = stack.pop() {
        visited += 1;
        if visited > MAX_NODES {
            break;
        }
        let room = MAX_NODES.saturating_sub(visited.saturating_add(stack.len()));
        match v {
            Value::String(s) => total = total.saturating_add(s.capacity()),
            Value::Array(items) => {
                total = total.saturating_add(items.capacity().saturating_mul(size_of::<Value>()));
                for item in items.iter().take(room) {
                    stack.push(item);
                }
            }
            Value::Object(map) => {
                total = total.saturating_add(map.len().saturating_mul(size_of::<(String, Value)>()));
                for (k, val) in map.iter().take(room) {
                    total = total.saturating_add(k.capacity());
                    stack.push(val);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
    total
}

fn prompt_history_bytes(prompts: &crate::prompt_history::PromptHistory) -> usize {
    let mut total = 0usize;
    for shell in [false, true] {
        let entries = prompts.entries(shell);
        total = total.saturating_add(entries.len().saturating_mul(size_of::<crate::prompt_history::Entry>()));
        for e in entries {
            total = total
                .saturating_add(e.text.capacity())
                .saturating_add(e.pills.capacity().saturating_mul(size_of::<(std::ops::Range<usize>, String)>()))
                .saturating_add(e.pills.iter().fold(0usize, |a, (_, id)| a.saturating_add(id.capacity())));
        }
    }
    total
}
