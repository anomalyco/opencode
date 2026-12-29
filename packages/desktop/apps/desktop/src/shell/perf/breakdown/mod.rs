//! Privacy-safe, export-time approximate heap byte breakdown (`memory.breakdown` in `rune.perf.v1`).
//!
//! - Runs strictly on demand inside `start_export` (zero per-frame cost; runs on the export click
//!   turn outside exported frames, where `Script::allocated_bytes_dedup` walks live VMs).
//! - Emits strictly compile-time `&'static str` keys and non-zero byte counts (no paths, URLs,
//!   session IDs, or non-byte counts) so callers can compare `sum(app.* + rune.*)` against `heapLive`.
//! - **Exclusive transcript partition:** `memory.breakdown` keeps `"app.transcripts"` as the single
//!   parent row (zero child rows added into `memory.breakdown`), while `tool_outputs` populates the
//!   separate top-level `"diagnostics.toolOutputs"` section with an exact exclusive partition,
//!   shared-pointer deduplication counts, cold raw logical bytes, and read-only `cold_pack` timing.
//! - **Off-allocator rows & GPU residency separation:** `native.storage.sqlite` (C `malloc`,
//!   falling back to SQLite's page-cache ceiling up to `2 MiB` when `alloc-sites` memstatus is
//!   off), `app.office.shared_surfaces` (macOS IOSurface table), and `native.terminal.wasm_scratch` live outside
//!   Rust `GlobalAlloc` (`heapLive`) and should be excluded when comparing against `heapLive`
//!   (they reconcile against OS `rss`/`footprint`). Logical GPU resources (`MemoryDomain::GpuLogical`
//!   in `memory.residency`) are strictly separate from both `memory.breakdown` / `heapLive` and
//!   OS `Private WS` / `RssAnon` / `phys_footprint`, and never double-count
//!   `app.office.shared_surfaces`.
//! - **Plugin VM accounting:** `app.plugins.vm_window` and `app.plugins.vm_app` report
//!   `Script::allocated_bytes_dedup().total()` (full VM capacity, unlike `Script::memory()`'s logical
//!   JS quota meter), with shared `BootImage`/`Arc<ProtoMeta>` bytes attributed to the first visited
//!   VM (`vm_window` then `vm_app`), so `vm_window + vm_app` is the exact deduplicated VM total.
//!   `app.plugins.host_tables` reports `Script::host_retained_bytes_dedup()` using the same
//!   deduplication set (minus `app.plugins.completions` so the rows stay disjoint);
//!   `app.plugins.boot_image` reports `rune_psychoscript::boot_image_retained_bytes_dedup` using
//!   the same deduplication set so unshared process-wide `PRELUDE_BASE` / `RUNTIME_CACHE` /
//!   boot-program bytes stay attributed while live VMs run; and `app.plugins.key_pool` reports the
//!   disjoint process-wide `Key` intern pool.
//! - **Frozen captures:** `app.*` and `native.*` entries are sampled live at export time even when
//!   exporting a frozen capture, whereas `rune.*` procwatch gauges retain their freeze-time values.
//! - **Scope mix:** `app.media.*`, `app.session_view.tls`, `app.session_view.timeline_tls`, `app.storage.cache`,
//!   `native.storage.sqlite`, `app.net_trust`, `app.net_trust.pools`, `app.browser.github_pr`, `app.session.meta`, `app.plugins.vm_app`, `app.plugins.boot_image`,
//!   `app.plugins.key_pool`, `app.model.interners`, `app.model.user_files`, `app.kit.stores`,
//!   `app.i18n`, `app.ui.themes`, and `PickerReads`'s `GLOBAL_INTERN` pool are process-wide (or
//!   UI-thread-wide); `app.plugins.host_tables` combines window and process-wide app-half scripts;
//!   `app.terminal` combines window-owned terminal workspaces with process-wide `persist::CACHE` and
//!   UI-thread-wide `GRID_ROWS`; the remaining `app.*` keys reflect the exporting window (including
//!   its active and parked server halves in `App::checkout`).
//! - **Calling VM:** because `start_export` runs synchronously inside `Diagnostics.PerfExportAsync`,
//!   the calling plugin window VM is currently borrowed and its `try_borrow` returns `0`; each VM's
//!   last observed exclusive `allocated_bytes` (excluding `protos_shared` / `host` so shared
//!   `seen_vm_shared` pools are never double-counted) is cached per window/app scope and `vm_id`
//!   so exports report its real exclusive bytes instead of `0 B` without wiping sibling windows.
//! - Walks active and parked server halves without swapping or bumping `Tracked` cells,
//!   deduplicating shared `Rc<ServerPeer>`, `Arc`, `Arc<Project>`, `Arc<[u8]>`, `Rc<[Shown]>`,
//!   `rune::ImageId`, and `Rc<Half>` handles (including `app.projects` across active + parked
//!   `ServerData::projects` and `app.inbox` across `SidebarInboxState` + per-server `Branches`).

mod caches;
mod stores;
mod tool_outputs;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use opencode_kit::model::{
    Attachment, Inbox, ModelRef, Notice, NoticeKind, Project, SessionCold, SessionInfo,
    SessionRare,
};
use rune::Tracked;
use rune::time::Instant;
use rune_psychoscript::Data;
use rustc_hash::FxHashSet;

pub(super) use self::tool_outputs::{AllocatorDiagnostics, ExportDiagnostics};
use self::tool_outputs::TranscriptAccumulator;
use crate::App;

/// Export-time memory breakdown rows plus separate non-additive diagnostics.
pub(super) struct BreakdownReport {
    pub(super) rows: Vec<(&'static str, u64)>,
    pub(super) diagnostics: ExportDiagnostics,
}

/// Collects disjoint, non-zero `("app.*" | "native.*", bytes)` rows for `CaptureExport::with_memory_breakdown`
/// alongside separate privacy-safe tool-output attribution and cold-pack diagnostics.
pub(super) fn collect(app: &App, now: Instant, has_rune_rewind: bool) -> BreakdownReport {
    let mut out = Vec::with_capacity(64);
    let mut push = |key: &'static str, bytes: usize| {
        if bytes > 0 { out.push((key, bytes as u64)); }
    };

    // StreamMotion leases the encoded source to rune.image.caches, even when
    // a transcript, user attachment or promoted media ref shares that Arc.
    let mut seen_bytes = session_view::images::stream_sources();
    seen_bytes.reserve(4096);
    let slots = &app.kernel.slots;
    let srv = collect_servers(app, now, &mut seen_bytes);
    push("app.transcripts", srv.transcripts);
    push("app.pages", srv.pages);
    push("app.sessions", srv.sessions);
    push("app.projects", srv.projects);
    let inbox_bytes = app
        .sidebar_inbox
        .state_untracked()
        .estimated_bytes(&mut seen_bytes, session_heap_bytes)
        .saturating_add(Tracked::untracked(&app.sidebar_inbox.branches).estimated_bytes(&mut seen_bytes))
        .saturating_add(srv.parked_branches);
    push("app.inbox", inbox_bytes);
    push("app.model.interners", opencode_kit::model::interner_table_bytes());
    push("app.model.user_files", opencode_kit::model::user_files_bytes(&mut seen_bytes));
    push("app.kit.stores", opencode_kit::stores_estimated_bytes());
    push("app.net_trust", net_trust::estimated_bytes());
    push("app.servers.search", srv.search);
    push("app.servers.inboxes", srv.inboxes);
    push("app.servers.stream_backlog", srv.stream_backlog);
    push("app.servers.recent_page", srv.recent_page);
    push("app.servers.runtime_state", srv.runtime_state);
    let picker_catalogs = srv.pickers;

    // Rune already charges the shared decoded mip chains to rune.image.caches.
    // Only deduplicated, non-leased encoded sources belong in additive app rows.
    let media = session_view::images::total_bytes(&mut seen_bytes);
    push("app.media.ref_bytes", media.ref_bytes);
    push("app.media.md_bytes", media.md_bytes);
    push("app.session_view.tls", session_view::tools::tls_cache_bytes());
    push("app.session_view.timeline_tls", session_view::timeline::tls_cache_bytes());

    for (key, bytes) in collect_plugins(app, &mut seen_bytes) {
        push(key, bytes);
    }

    let ws_bytes = crate::files::split::ready_module(app).map(|m| (m.perf_bytes)(app));
    if let Some([docs, images, paths, md, rev, syn, _, _]) = ws_bytes {
        push("app.files.docs", docs);
        push("app.files.images", images);
        push("app.files.paths", paths);
        push("app.files.markdown", md);
        push("app.review", rev);
        push("app.code_view.syntax_pool_meta", syn);
    } else {
        push("app.review", 0);
        push("app.code_view.syntax_pool_meta", 0);
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(rpc) = slots.try_untracked(&crate::browser::rpc::BROWSER_RPC) {
            let (captures, diagnostics) = rpc.estimated_bytes();
            push("app.browser.captures", captures);
            push("app.browser.diagnostics", diagnostics);
        }
        let browser = Tracked::untracked(&app.workspace_panes.browser);
        push("app.browser.host", caches::browser_pane_bytes(browser));
        if let Ok(hist) = browser.history.try_borrow()
            && let Some(store) = hist.as_ref()
        {
            push("app.browser.history", store.index_bytes());
        }
        push("app.browser.github_pr", crate::plugin_host::native::browser::github_pr::estimated_bytes());
    }

    #[cfg(feature = "office")]
    {
        let (docs, bitmaps) = crate::office::memory_bytes();
        push("app.office.docs", docs);
        push("app.office.bitmaps", bitmaps);
        push("app.office.shared_surfaces", crate::office::gpu_lane::host_shared_surface_bytes());
    }

    let (storage_cache, storage_sqlite) = crate::storage::memory_bytes();
    push("app.storage.cache", storage_cache);
    push("native.storage.sqlite", storage_sqlite);
    push("app.terminal", crate::terminal::split::estimated_bytes(app));
    #[cfg(target_arch = "wasm32")]
    push("native.terminal.wasm_scratch", crate::terminal::split::guest_scratch_bytes(app));
    push("app.ui.terminal_fonts", opencode_ui::terminal_font::interned_bytes());
    push("app.ui.themes", opencode_ui::themes::estimated_bytes());
    push("app.i18n", opencode_i18n::estimated_bytes());
    push("app.project_icons", Tracked::untracked(&app.appearance_state.icons).estimated_bytes(&mut seen_bytes));
    push("app.diagrams", Tracked::untracked(&app.timeline_fx.diagram).estimated_bytes());
    push("app.turn_diffs", Tracked::untracked(&app.turn_diffs).estimated_bytes());
    push("app.context_windows", Tracked::untracked(&app.context_windows).estimated_bytes_dedup(&mut seen_bytes));
    push("app.find", slots.try_untracked(&crate::find::FIND).map_or(0, |f| f.estimated_bytes()));
    if let Some(nav) = slots.try_untracked(&crate::shell::navigation::NEW_NAV) {
        push("app.navigation", nav.estimated_bytes(&mut seen_bytes));
    }

    let connect_catalogs = picker_catalogs
        .saturating_add(crate::connect::PickerReads::global_interned_bytes())
        .saturating_add(crate::connect::catalogs_estimated_bytes(app));
    push("app.connect.catalogs", connect_catalogs);

    #[cfg(not(target_arch = "wasm32"))]
    push("app.diag.capture_viewer", slots.try_untracked(&crate::diag_viewer::CAPTURE_VIEWER).map_or(0, |v| v.estimated_bytes()));
    push("app.tab_preview.popup_host", crate::view::tab_preview::estimated_bytes(app));
    caches::collect(app, ws_bytes.map_or((0, 0), |b| (b[6], b[7])), &mut push);
    stores::collect(app, has_rune_rewind, &mut seen_bytes, &mut push);

    BreakdownReport { rows: out, diagnostics: srv.diagnostics }
}

/// Collects the exporting window's per-owner CPU/GPU residency snapshot (`memory.residency`),
/// kept strictly separate from `memory.breakdown` (`heapLive`) and OS process memory columns.
pub(super) use super::residency::export_snapshot as collect_residency;

struct ServerBreakdown {
    transcripts: usize,
    pages: usize,
    sessions: usize,
    projects: usize,
    parked_branches: usize,
    pickers: usize,
    search: usize,
    inboxes: usize,
    stream_backlog: usize,
    recent_page: usize,
    runtime_state: usize,
    diagnostics: ExportDiagnostics,
}

fn collect_servers(app: &App, now: Instant, seen_bytes: &mut HashSet<usize>) -> ServerBreakdown {
    let active_link = Tracked::untracked(&app.store);
    let mut seen_peers: FxHashSet<usize> = active_link.peer_id().into_iter().collect();
    let mut seen_pickers: HashSet<usize> = HashSet::new();

    let cold_flags_bytes = string_map_bytes(&Tracked::untracked(&app.launch).cold_transcripts);

    let inspector = app.cold_pack_inspector();
    let timing = inspector.timing(now);
    let mut transcript_acc = TranscriptAccumulator::default();
    transcript_acc.add_overhead(app.transcript_edits.estimated_bytes());
    transcript_acc.walk_active_transcripts(
        Tracked::untracked(&app.transcripts),
        &inspector,
        now,
        seen_bytes,
    );

    let mut pages =
        pages_bytes(Tracked::untracked(&app.pages), &mut transcript_acc, seen_bytes)
            .saturating_add(cold_flags_bytes);
    let live_sessions = Tracked::untracked(&app.sessions);
    let mut sessions = sessions_bytes(live_sessions, live_sessions.capacity(), seen_bytes);
    let live_projects = Tracked::untracked(&app.projects);
    let mut projects = projects_bytes(live_projects, live_projects.capacity(), seen_bytes);
    let mut parked_branches = 0usize;
    let mut pickers =
        Tracked::untracked(&app.composer_ext.pickers.catalog).estimated_bytes(&mut seen_pickers);
    let mut search = app.session_search.estimated_bytes();
    let mut inboxes = inboxes_bytes(Tracked::untracked(&app.inboxes), seen_bytes);
    let mut stream_backlog = active_link
        .stream_backlog_bytes(seen_bytes)
        .saturating_add(crate::incoming::backlog_bytes(app, seen_bytes));
    let mut recent_page = Tracked::untracked(&app.recent_page).estimated_bytes(seen_bytes);
    let live_pending = Tracked::untracked(&app.pending);
    let mut runtime_state = caches::server_runtime_state_bytes(
        Tracked::untracked(&app.running),
        Tracked::untracked(&app.stops),
        Tracked::untracked(&app.requests),
        (live_pending.as_slice(), live_pending.capacity()),
        Tracked::untracked(&app.unsent),
        seen_bytes,
    );

    app.checkout.for_each_parked(|link, parked_pages, parked_pickers, branches| {
        pickers = pickers.saturating_add(parked_pickers.estimated_bytes(&mut seen_pickers));
        parked_branches = parked_branches.saturating_add(branches.estimated_bytes(seen_bytes));
        let peer_unique = link.peer_id().is_none_or(|id| seen_peers.insert(id));
        if peer_unique {
            stream_backlog = stream_backlog.saturating_add(link.stream_backlog_bytes(seen_bytes));
            let (p_proj_cap, p_sess_cap) = link.parked_vec_capacities().unwrap_or((0, 0));
            let _ = link.with_home_data(
                |parked_projects, parked_sessions, parked_transcripts, parked_inboxes, parked_search| {
                    let proj_slots = p_proj_cap.max(parked_projects.len());
                    let sess_slots = p_sess_cap.max(parked_sessions.len());
                    projects = projects.saturating_add(projects_bytes(parked_projects, proj_slots, seen_bytes));
                    sessions = sessions.saturating_add(sessions_bytes(parked_sessions, sess_slots, seen_bytes));
                    transcript_acc.walk_parked_transcripts(parked_transcripts, seen_bytes);
                    inboxes = inboxes.saturating_add(inboxes_bytes(parked_inboxes, seen_bytes));
                    search = search.saturating_add(parked_search.estimated_bytes());
                },
            );
            let _ = link.with_breakdown_extra(|p_recent, p_edits, p_run, p_stops, p_req, p_pend, p_unsent| {
                transcript_acc.add_overhead(p_edits.estimated_bytes());
                recent_page = recent_page.saturating_add(p_recent.estimated_bytes(seen_bytes));
                runtime_state = runtime_state.saturating_add(caches::server_runtime_state_bytes(p_run, p_stops, p_req, p_pend, p_unsent, seen_bytes));
            });
        }
        pages = pages.saturating_add(pages_bytes(parked_pages, &mut transcript_acc, seen_bytes));
    });

    let (transcripts, diagnostics) = transcript_acc.finish(timing);
    ServerBreakdown {
        transcripts, pages, sessions, projects, parked_branches, pickers, search, inboxes,
        stream_backlog, recent_page, runtime_state, diagnostics,
    }
}

fn pages_bytes(
    pages: &crate::session_pages::State,
    transcript_acc: &mut TranscriptAccumulator,
    seen_bytes: &mut HashSet<usize>,
) -> usize {
    let base = pages
        .estimated_bytes(seen_bytes, tool_outputs::message_heap_bytes)
        .saturating_add(pages.bridge_overhead_bytes());
    pages
        .bridge_messages()
        .fold(base, |acc, msg| acc.saturating_add(transcript_acc.bridge_message_bytes(msg, seen_bytes)))
}

thread_local! {
    /// Last observed exclusive VM bytes (`heap_chunks + heap_payload + protos_owned + atoms +
    /// vm_tables`, excluding shared pools) per `(window_id, vm_id)` so re-entrant `start_export`
    /// calls from a borrowed window VM report real exclusive bytes without double-counting
    /// `seen_vm_shared` or wiping sibling windows' caches.
    static LAST_WINDOW_VM_ALLOCATED: RefCell<HashMap<String, HashMap<u64, usize>>> =
        RefCell::new(HashMap::new());
    /// Process-wide equivalent for `app_half` VMs keyed by `vm_id`.
    static LAST_APP_VM_ALLOCATED: RefCell<HashMap<u64, usize>> = RefCell::new(HashMap::new());
}

#[inline]
fn vm_exclusive_bytes(alloc: rune_psychoscript::AllocatedBytes) -> usize {
    alloc
        .heap_chunks
        .saturating_add(alloc.heap_payload)
        .saturating_add(alloc.protos_owned)
        .saturating_add(alloc.atoms)
        .saturating_add(alloc.vm_tables)
}

fn shrink_vm_cache<K: Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>) {
    let target = map.len().saturating_add(8);
    if map.capacity() > map.len().saturating_mul(2).saturating_add(16) {
        map.shrink_to(target);
    }
}

/// Returns the `app.plugins.*` rows in their stable export order.
fn collect_plugins(app: &App, seen_bytes: &mut HashSet<usize>) -> [(&'static str, usize); 15] {
    use crate::plugin_host::ui::panel_cache::{AnswerEntry, AnswerKey, Listed, ListedKey, ListedKeyRef};
    use opencode_plugin_spec::PanelTab;

    let plugins = Tracked::untracked(&app.plugins);
    let mut seen_halves: FxHashSet<usize> = FxHashSet::with_capacity_and_hasher(plugins.list.len(), Default::default());
    let mut seen_tabs: FxHashSet<usize> = FxHashSet::with_capacity_and_hasher(64, Default::default());
    let mut vm_window = 0usize;
    let mut completions = 0usize;
    let mut resources = 0usize;
    let mut host_caches = 0usize;
    let mut half_tables = 0usize;
    let mut half_events = 0usize;

    let mut add_half = |half: &Rc<crate::plugin_host::runtime::plugin::Half>| {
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
        if let Ok(reads) = half.reads.try_borrow() {
            host_caches = host_caches
                .saturating_add(string_map_bytes(&reads))
                .saturating_add(sat_sum(reads.values().map(deps_bytes)));
        }
        if let Ok(empty) = half.empty.try_borrow() {
            host_caches = host_caches.saturating_add(string_set_bytes(&empty));
        }
        if let Ok(failed) = half.failed.try_borrow() {
            host_caches = host_caches.saturating_add(string_set_bytes(&failed));
        }
        if let Ok(seen) = half.seen.try_borrow() {
            host_caches = host_caches.saturating_add(string_map_bytes(&seen));
        }
        let (ht, he) = caches::half_tables_bytes(half, seen_bytes);
        half_tables = half_tables.saturating_add(ht);
        half_events = half_events.saturating_add(he);
    };

    // One shared dedup set across all window and app VMs so shared `BootImage`, `Arc<ProtoMeta>`,
    // compiled modules, runtime host globals, and script host tables are counted once.
    let mut seen_vm_shared: HashSet<usize> = HashSet::with_capacity(128);
    let window_id = Tracked::untracked(&app.window).id.as_str();
    let mut live_win_vms: Vec<u64> = Vec::with_capacity(plugins.list.len());
    let mut live_app_vms: Vec<u64> = Vec::new();
    let mut host_tables = 0usize;

    let eng = crate::plugin_host::runtime::engine::ready(app);
    let mut script_bytes = |script: &dyn crate::plugin_host::LiveVm, is_window: bool| {
        let vm_id = script.vm_id();
        if let Some(id) = vm_id {
            if is_window { live_win_vms.push(id); } else { live_app_vms.push(id); }
        }
        let (alloc, host_ret, comp) = eng.map_or_else(Default::default, |e| (e.breakdown_vm_bytes)(script, &mut seen_vm_shared));
        let live = alloc.total();
        let vm = if live > 0 {
            if let Some(id) = vm_id {
                let exclusive = vm_exclusive_bytes(alloc);
                if is_window {
                    LAST_WINDOW_VM_ALLOCATED.with(|c| {
                        let mut outer = c.borrow_mut();
                        if !outer.contains_key(window_id) && outer.len() >= 32 {
                            outer.clear();
                        }
                        outer.entry(window_id.to_owned()).or_default().insert(id, exclusive);
                    });
                } else {
                    LAST_APP_VM_ALLOCATED.with(|c| { c.borrow_mut().insert(id, exclusive); });
                }
            }
            live
        } else if let Some(id) = vm_id {
            if is_window {
                LAST_WINDOW_VM_ALLOCATED.with(|c| {
                    c.borrow().get(window_id).and_then(|m| m.get(&id)).copied().unwrap_or(0)
                })
            } else {
                LAST_APP_VM_ALLOCATED.with(|c| c.borrow().get(&id).copied().unwrap_or(0))
            }
        } else {
            0
        };
        host_tables = host_tables.saturating_add(host_ret.saturating_sub(comp));
        completions = completions.saturating_add(comp);
        vm
    };
    for plugin in &plugins.list {
        if let Some(script) = plugin.script() {
            vm_window = vm_window.saturating_add(script_bytes(script, true));
        }
        add_half(&plugin.half);
    }

    let mut vm_app = 0usize;
    let _ = crate::plugin_host::runtime::app_half::each(|half| {
        vm_app = vm_app.saturating_add(script_bytes(&*half.script, false));
        add_half(&half.half);
        None::<()>
    });
    LAST_WINDOW_VM_ALLOCATED.with(|c| {
        let mut outer = c.borrow_mut();
        let drop_window = if let Some(inner) = outer.get_mut(window_id) {
            inner.retain(|id, _| live_win_vms.contains(id));
            if inner.is_empty() {
                true
            } else {
                shrink_vm_cache(inner);
                false
            }
        } else {
            false
        };
        if drop_window {
            outer.remove(window_id);
        }
        shrink_vm_cache(&mut outer);
    });
    LAST_APP_VM_ALLOCATED.with(|c| {
        let mut map = c.borrow_mut();
        map.retain(|id, _| live_app_vms.contains(id));
        shrink_vm_cache(&mut map);
    });

    let boot_image = eng.map_or(0, |e| (e.boot_image_bytes)(&mut seen_vm_shared));
    let compiled_chunks = eng.map_or(0, |e| (e.compiled_chunks_bytes)(&mut seen_vm_shared));

    if let Ok(listed) = plugins.panel_listed.try_borrow() {
        host_caches = host_caches.saturating_add(table_bytes::<ListedKey, Listed>(listed.capacity()));
        for (k, v) in listed.iter() {
            let (p, pan, sid) = k.parts();
            host_caches = host_caches
                .saturating_add(p.len())
                .saturating_add(pan.len())
                .saturating_add(sid.len())
                .saturating_add(deps_bytes(&v.reads));
            if !v.tabs.is_empty() && seen_tabs.insert(Rc::as_ptr(&v.tabs).cast::<()>() as usize) {
                host_caches = host_caches.saturating_add(v.tabs.len().saturating_mul(size_of::<PanelTab>()));
                for t in v.tabs.iter() {
                    host_caches = host_caches
                        .saturating_add(t.instance.capacity())
                        .saturating_add(t.title.capacity())
                        .saturating_add(t.file.as_ref().map_or(0, String::capacity))
                        .saturating_add(t.icon.as_ref().map_or(0, String::capacity));
                }
            }
        }
    }
    if let Ok(answers) = plugins.panel_answers.try_borrow() {
        host_caches = host_caches.saturating_add(table_bytes::<AnswerKey, AnswerEntry>(answers.capacity()));
        for (k, (_, val, deps)) in answers.iter() {
            host_caches = host_caches
                .saturating_add(k.key().len())
                .saturating_add(val.as_ref().map_or(0, data_bytes))
                .saturating_add(deps_bytes(deps));
        }
    }
    if let Ok(cmds) = plugins.command_answers.try_borrow() {
        host_caches = host_caches.saturating_add(string_map_bytes(&cmds));
    }
    if let Ok(tb) = plugins.titlebar_answers.try_borrow() {
        host_caches = host_caches
            .saturating_add(vec_bytes(&tb))
            .saturating_add(sat_sum(tb.iter().map(|(_, entry)| deps_bytes(&entry.deps))));
    }
    if let Ok(pills) = plugins.pill_answers.try_borrow() {
        host_caches = host_caches.saturating_add(vec_bytes(&pills));
        for ((_, sid), entry) in pills.iter() {
            host_caches = host_caches.saturating_add(sid.capacity()).saturating_add(deps_bytes(&entry.deps));
        }
    }
    if let Ok(usage) = plugins.last_usage.try_borrow() {
        host_caches = host_caches.saturating_add(string_map_bytes(&usage));
    }
    if let Ok(drag) = plugins.panel_drag_sizes.try_borrow() {
        host_caches = host_caches.saturating_add(string_map_bytes(&drag));
    }
    for (pid, (_, badges)) in &plugins.model_badges {
        let labels = sat_sum(badges.values().map(|(label, _, _)| label.capacity()));
        let badge_bytes = string_map_bytes(badges).saturating_add(labels);
        host_caches = host_caches.saturating_add(pid.capacity()).saturating_add(badge_bytes);
    }
    if let Ok(sweep) = plugins.session_sweep.try_borrow() {
        host_caches = host_caches.saturating_add(sweep.estimated_bytes(seen_bytes));
    }
    host_caches = host_caches
        .saturating_add(crate::plugin_host::ui::code_node::estimated_bytes())
        .saturating_add(crate::plugin_host::services::shaders::estimated_bytes(app))
        .saturating_add(crate::plugin_host::services::session::owners::estimated_bytes(app))
        .saturating_add(crate::plugin_host::services::mentions::estimated_bytes(app))
        .saturating_add(crate::plugin_host::native::tree::estimated_bytes(app))
        .saturating_add(crate::plugin_host::native::sidebar::estimated_bytes(app))
        .saturating_add(crate::plugin_host::native::terminal::estimated_bytes())
        .saturating_add(crate::plugin_host::runtime::boot::watch::estimated_bytes(app))
        .saturating_add(opencode_plugin_runtime::contracts::registries_estimated_bytes(seen_bytes, data_bytes));
    let mut plugin_images = 0usize;
    if let Ok(images) = plugins.shared.images.try_borrow() {
        host_caches = host_caches.saturating_add(images.estimated_bytes(seen_bytes));
        plugin_images = images.decoded_pixel_bytes();
    }

    let editors_and_events = caches::plugin_editors_and_events_bytes(plugins).saturating_add(half_events);

    [
        ("app.plugins.vm_window", vm_window),
        ("app.plugins.vm_app", vm_app),
        ("app.plugins.host_tables", host_tables),
        ("app.plugins.boot_image", boot_image),
        ("app.plugins.key_pool", eng.map_or(0, |e| (e.key_pool_bytes)())),
        ("app.plugins.resources", resources),
        ("app.plugins.host_caches", host_caches),
        ("app.plugins.images", plugin_images),
        ("app.plugins.completions", completions),
        ("app.plugins.dormant", plugins.dormant.estimated_bytes()),
        ("app.plugins.console", opencode_plugin_runtime::console::estimated_bytes()),
        ("app.plugins.compiled_chunks", compiled_chunks),
        ("app.plugins.icon_pool", opencode_plugin_runtime::icons::estimated_bytes()),
        ("app.plugins.editors_and_events", editors_and_events),
        ("app.plugins.half_tables", half_tables),
    ]
}

fn inboxes_bytes(map: &HashMap<String, Inbox>, seen_bytes: &mut HashSet<usize>) -> usize {
    let mut total = table_bytes::<String, Inbox>(map.capacity());
    for (k, inbox) in map {
        total = total
            .saturating_add(k.capacity())
            .saturating_add(inbox.compaction.as_ref().map_or(0, String::capacity))
            .saturating_add(inbox.revision_bytes())
            .saturating_add(vec_bytes(&inbox.items));
        for item in &inbox.items {
            total = total
                .saturating_add(item.id.capacity())
                .saturating_add(item.text.capacity())
                .saturating_add(vec_bytes(&item.files))
                .saturating_add(sat_sum(item.files.iter().map(|f| attachment_heap_bytes(f, seen_bytes))));
        }
        let notices = inbox.waiting_notices().map(|n| size_of::<Notice>().saturating_add(notice_heap_bytes(n, seen_bytes)));
        total = total.saturating_add(sat_sum(notices));
    }
    total
}

pub(super) fn attachment_heap_bytes(att: &Attachment, seen_bytes: &mut HashSet<usize>) -> usize {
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

fn notice_heap_bytes(n: &Notice, seen_bytes: &mut HashSet<usize>) -> usize {
    let body = match &n.kind {
        NoticeKind::Agent { agent, previous } => {
            agent.capacity().saturating_add(previous.as_ref().map_or(0, String::capacity))
        }
        NoticeKind::Model { model, previous } => model_ref_arc_bytes(model, seen_bytes)
            .saturating_add(previous.as_ref().map_or(0, |p| model_ref_arc_bytes(p, seen_bytes))),
        NoticeKind::Moved { directory, previous } => {
            directory.capacity().saturating_add(previous.as_ref().map_or(0, String::capacity))
        }
        NoticeKind::Instructions { sources } => vec_bytes(sources).saturating_add(sat_sum(sources.iter().map(String::capacity))),
        NoticeKind::Finished(f) => f.heap_bytes(),
        NoticeKind::Job { id, description, body, .. } => id
            .capacity()
            .saturating_add(description.capacity())
            .saturating_add(body.as_deref().map_or(0, str::len)),
        NoticeKind::Text(s) => s.capacity(),
        NoticeKind::External(input) if !seen_bytes.insert(Arc::as_ptr(input) as usize) => 0,
        NoticeKind::External(input) => input.retained_bytes()
            + input.loaded_image().map_or(0, |a| attachment_heap_bytes(a, seen_bytes)),
        NoticeKind::Restart => 0,
        NoticeKind::Idle(pair) => pair.as_deref().map_or(0, |pair| std::mem::size_of_val(pair).saturating_add(pair.0.kind.capacity()).saturating_add(pair.0.message.capacity()).saturating_add(pair.0.body.as_ref().map_or(0, String::capacity))),
    };
    n.id.capacity().saturating_add(body)
}

fn model_ref_bytes(m: &ModelRef) -> usize {
    m.id.capacity().saturating_add(m.provider.capacity()).saturating_add(m.variant.capacity())
}

fn model_ref_arc_bytes(m: &Arc<ModelRef>, seen_bytes: &mut HashSet<usize>) -> usize {
    if seen_bytes.insert(Arc::as_ptr(m) as usize) {
        size_of::<ModelRef>().saturating_add(model_ref_bytes(m))
    } else {
        0
    }
}

/// `slots` is the owned `Vec` capacity, or the length for a borrowed parked slice.
fn projects_bytes(projects: &[Project], slots: usize, seen_bytes: &mut HashSet<usize>) -> usize {
    let base = slots.saturating_mul(size_of::<Project>());
    projects.iter().fold(base, |acc, p| acc.saturating_add(crate::inbox_model::project_heap_bytes(p, seen_bytes)))
}

/// `slots` is the owned `Vec` capacity, or the length for a borrowed parked slice.
fn sessions_bytes(sessions: &[SessionInfo], slots: usize, seen_bytes: &mut HashSet<usize>) -> usize {
    let base = slots.saturating_mul(size_of::<SessionInfo>());
    sessions.iter().fold(base, |acc, s| acc.saturating_add(session_heap_bytes(s, seen_bytes)))
}

fn session_heap_bytes(s: &SessionInfo, seen_bytes: &mut HashSet<usize>) -> usize {
    let cold_bytes = s.cold().map_or(0, |c| {
        let rare_bytes = c.rare.as_deref().map_or(0, |r| {
            size_of::<SessionRare>()
                .saturating_add(r.revert.as_deref().map_or(0, str::len))
                .saturating_add(r.custom_outcome.as_deref().map_or(0, str::len))
                .saturating_add(r.fork_source.heap_bytes(seen_bytes))
        });
        size_of::<SessionCold>().saturating_add(rare_bytes)
    });
    s.id.heap_bytes(seen_bytes)
        .saturating_add(s.parent.heap_bytes(seen_bytes))
        .saturating_add(s.project.heap_bytes(seen_bytes))
        .saturating_add(s.title.len())
        .saturating_add(s.directory.heap_bytes(seen_bytes))
        .saturating_add(s.model.as_ref().map_or(0, |m| model_ref_arc_bytes(m, seen_bytes)))
        .saturating_add(s.agent.heap_bytes(seen_bytes))
        .saturating_add(cold_bytes)
}

pub(super) fn sat_sum(bytes: impl Iterator<Item = usize>) -> usize {
    bytes.fold(0, usize::saturating_add)
}

/// Approximate heap allocation of a `hashbrown` table with `cap` usable entries
/// (`buckets = ceil(cap * 8 / 7)` power-of-two slots of `(K, V)` + 1 control byte + 16 B SIMD tail).
#[inline]
pub(super) fn table_bytes<K, V>(cap: usize) -> usize {
    if cap == 0 { return 0; }
    let raw = cap.saturating_mul(8).saturating_add(6).saturating_div(7).max(4);
    raw.checked_next_power_of_two().unwrap_or(raw).saturating_mul(size_of::<(K, V)>().saturating_add(1)).saturating_add(16)
}

/// Table bytes plus owned key capacity for a `String`-keyed map.
pub(super) fn string_map_bytes<V, S>(map: &HashMap<String, V, S>) -> usize {
    table_bytes::<String, V>(map.capacity()).saturating_add(sat_sum(map.keys().map(String::capacity)))
}

pub(super) fn string_set_bytes(set: &HashSet<String>) -> usize {
    table_bytes::<String, ()>(set.capacity()).saturating_add(sat_sum(set.iter().map(String::capacity)))
}

pub(super) fn vec_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(size_of::<T>())
}

fn deps_bytes(deps: &Vec<crate::plugin_host::cx::Dep>) -> usize {
    use crate::plugin_host::cx::Dep;
    deps.iter().fold(deps.capacity().saturating_mul(size_of::<Dep>()), |acc, d| {
        let extra = match d {
            Dep::Session(s)
            | Dep::StoredPanels(s)
            | Dep::SplitPane(s)
            | Dep::Tooltip(s)
            | Dep::Contract(s)
            | Dep::Dev(s)
            | Dep::Diff(s)
            | Dep::DiffView(s)
            | Dep::DiffTotals(s)
            | Dep::DiffTree(s)
            | Dep::DiffMeta(s)
            | Dep::NarrowReview(s)
            | Dep::Files(s)
            | Dep::FilesTree(s) | Dep::FilesTreeView(s)
            | Dep::Terminals(s)
            | Dep::TerminalScreen(s)
            | Dep::TimelineTurns(s)
            | Dep::Comments(s)
            | Dep::Resource(_, s)
            | Dep::Popover(_, s)
            | Dep::Dialog(_, s)
            | Dep::Panel(_, s)
            | Dep::LayoutScroll(_, s)
            | Dep::Embed(_, s)
            | Dep::AuxWindow(_, s)
            | Dep::Video(_, s) => s.capacity(),
            Dep::Model(a, b) | Dep::FilesMissing(a, b) | Dep::FilesDoc(a, b) => {
                a.capacity().saturating_add(b.capacity())
            }
            Dep::Routed
            | Dep::Sessions
            | Dep::Models
            | Dep::Store(_, _)
            | Dep::MemoryStore(_, _)
            | Dep::Editor(_, _)
            | Dep::Flyout(_)
            | Dep::AnyDialog
            | Dep::SideWidth
            | Dep::Narrow
            | Dep::Locale
            | Dep::ReducedMotion
            | Dep::HostWindowCount
            | Dep::Server
            | Dep::Servers
            | Dep::Console
            | Dep::Perf
            | Dep::DiffMode
            | Dep::Sidebar
            | Dep::Plugin(_)
            | Dep::Office(_)
            | Dep::Updater
            | Dep::Browser
            | Dep::EmbedEngine
            | Dep::AuxWindows(_)
            | Dep::Image(_, _)
            | Dep::VideoHandle(_, _)
            | Dep::VideoControls(_, _)
            | Dep::Composer
            | Dep::ComposerText
            | Dep::Tabs
            | Dep::PeerSessions(_)
            | Dep::AllSessions
            | Dep::TimelineActive
            | Dep::ComposerFocus
            | Dep::CustomDiff(_) | Dep::Route | Dep::Shaders | Dep::ComposerAgent | Dep::ComposerSelection | Dep::ComposerEmpty => 0,
            Dep::Registry(id) => id.capacity(),
        };
        acc.saturating_add(extra)
    })
}

pub(super) fn data_bytes(root: &Data) -> usize {
    if matches!(root, Data::Nil | Data::Bool(_) | Data::Integer(_) | Data::Number(_)) {
        return 0;
    }
    const MAX_NODES: usize = 16_384;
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
            Data::String(s) => total = total.saturating_add(s.capacity()),
            Data::Bytes(b) => total = total.saturating_add(b.capacity()),
            Data::List(items) => {
                total = total.saturating_add(items.capacity().saturating_mul(size_of::<Data>()));
                stack.extend(items.iter().take(room));
            }
            Data::Map(map) => {
                total = total.saturating_add(map.len().saturating_mul(size_of::<(String, Data)>()));
                for (k, val) in map.iter().take(room) {
                    total = total.saturating_add(k.capacity());
                    stack.push(val);
                }
            }
            Data::Nil | Data::Bool(_) | Data::Integer(_) | Data::Number(_) => {}
        }
    }
    total
}
