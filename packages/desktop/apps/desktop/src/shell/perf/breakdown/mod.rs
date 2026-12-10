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
//!   off) and `app.office.shared_surfaces` (macOS host Mach IOSurface receiver table) live outside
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
//!   `app.plugins.boot_image` is emitted only when `vm_window == 0 && vm_app == 0` (when no live VM
//!   counted `protos_shared`); and `app.plugins.key_pool` reports the disjoint process-wide `Key`
//!   intern pool.
//! - **Frozen captures:** `app.*` and `native.*` entries are sampled live at export time even when
//!   exporting a frozen capture, whereas `rune.*` procwatch gauges retain their freeze-time values.
//! - **Scope mix:** `app.media.*`, `app.session_view.tls`, `app.session_view.timeline_tls`, `app.storage.cache`,
//!   `native.storage.sqlite`, `app.net_trust`, `app.plugins.vm_app`, `app.plugins.boot_image`,
//!   `app.plugins.key_pool`, `app.model.interners`, `app.model.user_files`, `app.kit.stores`,
//!   `app.i18n`, `app.ui.themes`, and `PickerReads`'s `GLOBAL_INTERN` pool are process-wide (or
//!   UI-thread-wide); `app.plugins.host_tables` combines window and process-wide app-half scripts;
//!   `app.terminal` combines window-owned terminal workspaces with process-wide `persist::CACHE` and
//!   UI-thread-wide `GRID_ROWS`; the remaining `app.*` keys reflect the exporting window (including
//!   its active and parked server halves in `App::checkout`).
//! - **Calling VM:** because `start_export` runs synchronously inside `Diagnostics.PerfExportAsync`,
//!   the calling `perf` plugin window VM is currently borrowed and reports `0` safely via `try_borrow`.
//! - Walks active and parked server halves without swapping or bumping `Tracked` cells,
//!   deduplicating shared `Rc<ServerPeer>`, `Arc`, `Arc<Project>`, `Arc<[u8]>`, `Rc<[Shown]>`,
//!   `rune::ImageId`, and `Rc<Half>` handles (including `app.projects` across active + parked
//!   `ServerData::projects` and `app.inbox` across `SidebarInboxState` + per-server `Branches`).

mod tool_outputs;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use opencode_kit::model::{
    Attachment, Inbox, InboxItem, ModelRef, Notice, NoticeKind, Project, SessionCold, SessionInfo,
};
use rune::Tracked;
use rune::time::Instant;
use rune_psychoscript::Data;

pub(super) use self::tool_outputs::ExportDiagnostics;
use self::tool_outputs::TranscriptAccumulator;
use crate::App;

/// Export-time memory breakdown rows plus separate non-additive diagnostics.
pub(super) struct BreakdownReport {
    pub(super) rows: Vec<(&'static str, u64)>,
    pub(super) diagnostics: ExportDiagnostics,
}

/// Collects disjoint, non-zero `("app.*" | "native.*", bytes)` rows for `CaptureExport::with_memory_breakdown`
/// alongside separate privacy-safe tool-output attribution and cold-pack diagnostics.
pub(super) fn collect(app: &App, now: Instant) -> BreakdownReport {
    let mut out = Vec::with_capacity(54);
    let mut push = |key: &'static str, bytes: usize| {
        if bytes > 0 {
            out.push((key, bytes as u64));
        }
    };

    let mut seen_bytes: HashSet<usize> = HashSet::new();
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
    let picker_catalogs = srv.pickers;

    let media = session_view::images::total_bytes(&mut seen_bytes);
    push("app.media.pixels", media.pixels);
    push("app.media.ref_bytes", media.ref_bytes);
    push("app.media.md_pixels", media.md_pixels);
    push("app.media.md_bytes", media.md_bytes);
    push("app.session_view.tls", session_view::tools::tls_cache_bytes());
    push("app.session_view.timeline_tls", session_view::timeline::tls_cache_bytes());

    let plugins = collect_plugins(app, &mut seen_bytes);
    push("app.plugins.vm_window", plugins.vm_window);
    push("app.plugins.vm_app", plugins.vm_app);
    push("app.plugins.host_tables", plugins.host_tables);
    push("app.plugins.boot_image", plugins.boot_image);
    push("app.plugins.key_pool", plugins.key_pool);
    push("app.plugins.resources", plugins.resources);
    push("app.plugins.host_caches", plugins.host_caches);
    push("app.plugins.images", plugins.images);
    push("app.plugins.completions", plugins.completions);
    push("app.plugins.dormant", plugins.dormant);

    if let Some(files) = app.kernel.slots.try_untracked(&crate::files::FILES) {
        let (docs, images, paths) = files.estimated_bytes();
        push("app.files.docs", docs);
        push("app.files.images", images);
        push("app.files.paths", paths);
        push("app.files.markdown", crate::files::markdown::estimated_bytes(files));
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
        let browser = Tracked::untracked(&app.workspace_panes.browser);
        push("app.browser.host", browser_pane_bytes(browser));
        if let Ok(hist) = browser.history.try_borrow()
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
        push("app.office.shared_surfaces", crate::office::gpu_lane::host_shared_surface_bytes());
    }

    let (storage_cache, storage_sqlite) = crate::storage::memory_bytes();
    push("app.storage.cache", storage_cache);
    push("native.storage.sqlite", storage_sqlite);
    if let Some(terminal) = app.kernel.slots.try_untracked(&crate::terminal::TERMINAL) {
        push("app.terminal", terminal.estimated_bytes());
    }
    push("app.ui.terminal_fonts", opencode_ui::terminal_font::interned_bytes());
    push("app.ui.themes", opencode_ui::themes::estimated_bytes());
    push("app.i18n", opencode_i18n::estimated_bytes());
    push("app.project_icons", Tracked::untracked(&app.appearance_state.icons).estimated_bytes(&mut seen_bytes));
    push("app.diagrams", Tracked::untracked(&app.timeline_fx.diagram).estimated_bytes());
    push("app.turn_diffs", Tracked::untracked(&app.turn_diffs).estimated_bytes());
    push("app.context_windows", Tracked::untracked(&app.context_windows).estimated_bytes());
    if let Some(find) = app.kernel.slots.try_untracked(&crate::find::FIND) {
        push("app.find", find.estimated_bytes());
    }
    if let Some(nav) = app.kernel.slots.try_untracked(&crate::shell::navigation::NEW_NAV) {
        let nav_bytes = nav.session_cache.try_borrow().map_or(0, |cache| cache.estimated_bytes());
        push("app.navigation", nav_bytes);
    }

    let connect_catalogs = picker_catalogs
        .saturating_add(crate::connect::PickerReads::global_interned_bytes())
        .saturating_add(crate::connect::catalogs_estimated_bytes(app));
    push("app.connect.catalogs", connect_catalogs);

    if let Some(prompts) = app.kernel.slots.try_untracked(&crate::prompt_history::PROMPTS) {
        push("app.prompts.history", prompt_history_bytes(prompts));
    }
    if let Some(viewer) = app.kernel.slots.try_untracked(&crate::diag_viewer::CAPTURE_VIEWER) {
        push("app.diag.capture_viewer", viewer.estimated_bytes());
    }
    push("app.tab_preview.popup_host", crate::view::tab_preview::estimated_bytes(app));

    BreakdownReport { rows: out, diagnostics: srv.diagnostics }
}

/// Collects the exporting window's per-owner CPU/GPU residency snapshot (`memory.residency`),
/// kept strictly separate from `memory.breakdown` (`heapLive`) and OS process memory columns.
pub(super) fn collect_residency(
    app: &App,
    frozen: Option<rune::render::WindowResidency>,
    is_frozen: bool,
) -> Option<rune::render::WindowResidency> {
    super::residency::export_snapshot(app, frozen, is_frozen)
}

struct ServerBreakdown {
    transcripts: usize,
    pages: usize,
    sessions: usize,
    projects: usize,
    parked_branches: usize,
    pickers: usize,
    search: usize,
    inboxes: usize,
    diagnostics: ExportDiagnostics,
}

fn collect_servers(app: &App, now: Instant, seen_bytes: &mut HashSet<usize>) -> ServerBreakdown {
    let mut seen_peers: HashSet<usize> = HashSet::new();
    let mut seen_pickers: HashSet<usize> = HashSet::new();

    if let Some(id) = Tracked::untracked(&app.store).peer_id() {
        seen_peers.insert(id);
    }

    let cold_flags = &Tracked::untracked(&app.launch).cold_transcripts;
    let cold_flags_bytes = cold_flags
        .capacity()
        .saturating_mul(size_of::<String>() + size_of::<bool>() + 1)
        .saturating_add(cold_flags.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())));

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
    let mut sessions = sessions_vec_bytes(Tracked::untracked(&app.sessions), seen_bytes);
    let mut projects = projects_vec_bytes(Tracked::untracked(&app.projects));
    let mut parked_branches = 0usize;
    let mut pickers =
        Tracked::untracked(&app.composer_ext.pickers.catalog).estimated_bytes(&mut seen_pickers);
    let mut search = app.session_search.estimated_bytes();
    let mut inboxes = inboxes_bytes(Tracked::untracked(&app.inboxes), seen_bytes);

    app.checkout.for_each_parked(|link, parked_pages, parked_pickers, branches| {
        pickers = pickers.saturating_add(parked_pickers.estimated_bytes(&mut seen_pickers));
        parked_branches = parked_branches.saturating_add(branches.estimated_bytes(seen_bytes));
        let peer_unique = link.peer_id().is_none_or(|id| seen_peers.insert(id));
        if peer_unique {
            let _ = link.with_home_data(
                |parked_projects, parked_sessions, parked_transcripts, parked_inboxes, parked_search| {
                    projects = projects.saturating_add(projects_slice_bytes(parked_projects));
                    sessions =
                        sessions.saturating_add(sessions_slice_bytes(parked_sessions, seen_bytes));
                    transcript_acc.walk_parked_transcripts(parked_transcripts, seen_bytes);
                    inboxes = inboxes.saturating_add(inboxes_bytes(parked_inboxes, seen_bytes));
                    search = search.saturating_add(parked_search.estimated_bytes());
                },
            );
        }
        pages = pages.saturating_add(pages_bytes(parked_pages, &mut transcript_acc, seen_bytes));
    });

    let (transcripts, diagnostics) = transcript_acc.finish(timing);
    ServerBreakdown { transcripts, pages, sessions, projects, parked_branches, pickers, search, inboxes, diagnostics }
}

fn pages_bytes(
    pages: &crate::session_pages::State,
    transcript_acc: &mut TranscriptAccumulator,
    seen_bytes: &mut HashSet<usize>,
) -> usize {
    let mut total = pages
        .estimated_bytes()
        .saturating_add(pages.bridge_overhead_bytes());
    for msg in pages.bridge_messages() {
        total = total.saturating_add(transcript_acc.bridge_message_bytes(msg, seen_bytes));
    }
    total
}

struct PluginBreakdown {
    vm_window: usize,
    vm_app: usize,
    host_tables: usize,
    boot_image: usize,
    key_pool: usize,
    resources: usize,
    host_caches: usize,
    images: usize,
    completions: usize,
    dormant: usize,
}

fn collect_plugins(app: &App, seen_bytes: &mut HashSet<usize>) -> PluginBreakdown {
    use crate::plugin_host::cx::{Answer, Dep};
    use crate::plugin_host::ui::panel_cache::{AnswerEntry, AnswerKey, Listed, ListedKey, ListedKeyRef};
    use opencode_plugin_spec::PanelTab;

    let plugins = Tracked::untracked(&app.plugins);
    let mut seen_halves: HashSet<usize> = HashSet::new();
    let mut seen_tabs: HashSet<usize> = HashSet::new();
    let mut vm_window = 0usize;
    let mut completions = 0usize;
    let mut resources = 0usize;
    let mut host_caches = 0usize;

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
            host_caches = host_caches.saturating_add(
                reads.capacity().saturating_mul(size_of::<String>() + size_of::<Vec<Dep>>() + 1),
            );
            for (k, deps) in reads.iter() {
                host_caches = host_caches.saturating_add(k.capacity()).saturating_add(deps_bytes(deps));
            }
        }
        if let Ok(empty) = half.empty.try_borrow() {
            host_caches = host_caches.saturating_add(string_set_bytes(&empty));
        }
        if let Ok(failed) = half.failed.try_borrow() {
            host_caches = host_caches.saturating_add(string_set_bytes(&failed));
        }
        if let Ok(seen) = half.seen.try_borrow() {
            host_caches = host_caches
                .saturating_add(seen.capacity().saturating_mul(size_of::<String>() + size_of::<u64>() + 1))
                .saturating_add(seen.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())));
        }
    };

    // One shared dedup set across all window and app VMs so shared `BootImage`, `Arc<ProtoMeta>`,
    // compiled modules, runtime host globals, and script host tables are counted once.
    let mut seen_vm_shared: HashSet<usize> = HashSet::new();
    let mut host_tables = 0usize;

    for plugin in &plugins.list {
        if let Some(script) = plugin.script() {
            vm_window = vm_window.saturating_add(script.allocated_bytes_dedup(&mut seen_vm_shared).total());
            let comp = script.completion_usage().bytes;
            host_tables = host_tables
                .saturating_add(script.host_retained_bytes_dedup(&mut seen_vm_shared).saturating_sub(comp));
            completions = completions.saturating_add(comp);
        }
        add_half(&plugin.half);
    }

    let mut vm_app = 0usize;
    let _ = crate::plugin_host::runtime::app_half::each(|half| {
        vm_app = vm_app.saturating_add(half.script.allocated_bytes_dedup(&mut seen_vm_shared).total());
        let comp = half.script.completion_usage().bytes;
        host_tables = host_tables
            .saturating_add(half.script.host_retained_bytes_dedup(&mut seen_vm_shared).saturating_sub(comp));
        completions = completions.saturating_add(comp);
        add_half(&half.half);
        None::<()>
    });

    let boot_image = if vm_window == 0 && vm_app == 0 && host_tables == 0 {
        rune_psychoscript::boot_image_retained_bytes()
    } else {
        0
    };
    let key_pool = rune_psychoscript::key_pool_retained_bytes();

    if let Ok(listed) = plugins.panel_listed.try_borrow() {
        host_caches = host_caches.saturating_add(
            listed.capacity().saturating_mul(size_of::<ListedKey>() + size_of::<Listed>() + 1),
        );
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
        host_caches = host_caches.saturating_add(
            answers.capacity().saturating_mul(size_of::<AnswerKey>() + size_of::<AnswerEntry>() + 1),
        );
        for (k, (_, val, deps)) in answers.iter() {
            host_caches = host_caches
                .saturating_add(k.key().len())
                .saturating_add(val.as_ref().map_or(0, data_bytes))
                .saturating_add(deps_bytes(deps));
        }
    }
    if let Ok(cmds) = plugins.command_answers.try_borrow() {
        host_caches = host_caches
            .saturating_add(cmds.capacity().saturating_mul(size_of::<String>() + size_of::<Answer>() + 1))
            .saturating_add(cmds.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())));
    }
    if let Ok(tb) = plugins.titlebar_answers.try_borrow() {
        host_caches = host_caches.saturating_add(
            tb.capacity().saturating_mul(size_of::<(&'static str, crate::plugin_host::ui::slots::CachedView<opencode_plugin_spec::TitlebarItemView>)>()),
        );
        for (_, entry) in tb.iter() {
            host_caches = host_caches.saturating_add(deps_bytes(&entry.deps));
        }
    }
    if let Ok(pills) = plugins.pill_answers.try_borrow() {
        host_caches = host_caches.saturating_add(
            pills.capacity().saturating_mul(size_of::<((&'static str, String), crate::plugin_host::ui::slots::CachedView<opencode_plugin_spec::ComposerPillView>)>()),
        );
        for ((_, sid), entry) in pills.iter() {
            host_caches = host_caches.saturating_add(sid.capacity()).saturating_add(deps_bytes(&entry.deps));
        }
    }
    if let Ok(usage) = plugins.last_usage.try_borrow() {
        host_caches = host_caches
            .saturating_add(usage.capacity().saturating_mul(size_of::<String>() + size_of::<crate::plugin_host::services::CachedUsage>() + 1))
            .saturating_add(usage.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())));
    }
    if let Ok(drag) = plugins.panel_drag_sizes.try_borrow() {
        host_caches = host_caches
            .saturating_add(drag.capacity().saturating_mul(size_of::<String>() + size_of::<(i64, i64)>() + 1))
            .saturating_add(drag.keys().fold(0usize, |a, k| a.saturating_add(k.capacity())));
    }
    for (pid, (_, badges)) in &plugins.model_badges {
        host_caches = host_caches
            .saturating_add(pid.capacity())
            .saturating_add(badges.capacity().saturating_mul(size_of::<String>() + size_of::<(String, bool, Option<f64>)>() + 1));
        for (mk, (label, _, _)) in badges {
            host_caches = host_caches.saturating_add(mk.capacity()).saturating_add(label.capacity());
        }
    }
    if let Ok(sweep) = plugins.session_sweep.try_borrow() {
        host_caches = host_caches.saturating_add(sweep.estimated_bytes(seen_bytes));
    }
    host_caches = host_caches.saturating_add(crate::plugin_host::ui::code_node::estimated_bytes());
    let mut plugin_images = 0usize;
    if let Ok(images) = plugins.shared.images.try_borrow() {
        host_caches = host_caches.saturating_add(images.estimated_bytes(seen_bytes));
        plugin_images = images.decoded_pixel_bytes();
    }

    let dormant = plugins.dormant.estimated_bytes();
    PluginBreakdown {
        vm_window,
        vm_app,
        host_tables,
        boot_image,
        key_pool,
        resources,
        host_caches,
        images: plugin_images,
        completions,
        dormant,
    }
}

fn inboxes_bytes(map: &HashMap<String, Inbox>, seen_bytes: &mut HashSet<usize>) -> usize {
    let bucket = size_of::<String>() + size_of::<Inbox>() + 1;
    let mut total = map.capacity().saturating_mul(bucket);
    for (k, inbox) in map {
        total = total
            .saturating_add(k.capacity())
            .saturating_add(inbox.compaction.as_ref().map_or(0, String::capacity))
            .saturating_add(inbox.items.capacity().saturating_mul(size_of::<InboxItem>()));
        for item in &inbox.items {
            total = total
                .saturating_add(item.id.capacity())
                .saturating_add(item.text.capacity())
                .saturating_add(item.files.capacity().saturating_mul(size_of::<Attachment>()))
                .saturating_add(
                    item.files
                        .iter()
                        .fold(0usize, |acc, f| acc.saturating_add(attachment_heap_bytes(f, seen_bytes))),
                );
        }
        for n in inbox.waiting_notices() {
            total = total
                .saturating_add(size_of::<Notice>())
                .saturating_add(notice_heap_bytes(n, seen_bytes));
        }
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
        NoticeKind::Job { id, description, body, .. } => id
            .capacity()
            .saturating_add(description.capacity())
            .saturating_add(body.as_deref().map_or(0, str::len)),
        NoticeKind::Text(s) => s.capacity(),
        NoticeKind::Restart | NoticeKind::Idle => 0,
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

fn projects_vec_bytes(projects: &Vec<Project>) -> usize {
    let base = projects.capacity().saturating_mul(size_of::<Project>());
    projects.iter().fold(base, |acc, p| acc.saturating_add(crate::inbox_model::project_heap_bytes(p)))
}

fn projects_slice_bytes(projects: &[Project]) -> usize {
    let base = projects.len().saturating_mul(size_of::<Project>());
    projects.iter().fold(base, |acc, p| acc.saturating_add(crate::inbox_model::project_heap_bytes(p)))
}

fn sessions_vec_bytes(sessions: &Vec<SessionInfo>, seen_bytes: &mut HashSet<usize>) -> usize {
    let base = sessions.capacity().saturating_mul(size_of::<SessionInfo>());
    sessions.iter().fold(base, |acc, s| acc.saturating_add(session_heap_bytes(s, seen_bytes)))
}

fn sessions_slice_bytes(sessions: &[SessionInfo], seen_bytes: &mut HashSet<usize>) -> usize {
    let base = sessions.len().saturating_mul(size_of::<SessionInfo>());
    sessions.iter().fold(base, |acc, s| acc.saturating_add(session_heap_bytes(s, seen_bytes)))
}

fn session_heap_bytes(s: &SessionInfo, seen_bytes: &mut HashSet<usize>) -> usize {
    let cold_bytes = s.cold().map_or(0, |c| {
        size_of::<SessionCold>()
            .saturating_add(c.revert.as_deref().map_or(0, str::len))
            .saturating_add(c.custom_outcome.as_deref().map_or(0, str::len))
    });
    s.id.heap_bytes(seen_bytes)
        .saturating_add(s.parent.as_deref().map_or(0, str::len))
        .saturating_add(s.project.heap_bytes(seen_bytes))
        .saturating_add(s.title.len())
        .saturating_add(s.directory.heap_bytes(seen_bytes))
        .saturating_add(s.model.as_ref().map_or(0, |m| model_ref_arc_bytes(m, seen_bytes)))
        .saturating_add(s.agent.heap_bytes(seen_bytes))
        .saturating_add(cold_bytes)
        .saturating_add(s.metadata.heap_bytes(seen_bytes))
}

fn string_set_bytes(set: &HashSet<String>) -> usize {
    set.capacity()
        .saturating_mul(size_of::<String>() + 1)
        .saturating_add(set.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())))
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
            | Dep::DiffTotals(s)
            | Dep::DiffTree(s)
            | Dep::DiffMeta(s)
            | Dep::NarrowReview(s)
            | Dep::Files(s)
            | Dep::FilesTree(s)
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
            | Dep::CustomDiff(_) => 0,
        };
        acc.saturating_add(extra)
    })
}

fn data_bytes(root: &Data) -> usize {
    if matches!(root, Data::Nil | Data::Bool(_) | Data::Integer(_) | Data::Number(_)) {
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
            Data::String(s) => total = total.saturating_add(s.capacity()),
            Data::Bytes(b) => total = total.saturating_add(b.capacity()),
            Data::List(items) => {
                total = total.saturating_add(items.capacity().saturating_mul(size_of::<Data>()));
                for item in items.iter().take(room) {
                    stack.push(item);
                }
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

#[cfg(not(target_arch = "wasm32"))]
fn browser_pane_bytes(browser: &crate::browser::BrowserPane) -> usize {
    let mut total = browser.host.estimated_bytes();
    total = total
        .saturating_add(
            browser
                .session_tabs
                .capacity()
                .saturating_mul(size_of::<String>() + size_of::<Vec<u64>>() + 1),
        )
        .saturating_add(
            browser
                .devtools
                .capacity()
                .saturating_mul(size_of::<u64>() + size_of::<crate::browser::PendingDevtools>() + 1),
        )
        .saturating_add(
            browser
                .preview_bindings
                .capacity()
                .saturating_mul(size_of::<u64>() + size_of::<crate::browser::preview::PreviewTabBinding>() + 1),
        )
        .saturating_add(
            browser
                .proxy_wake_tried
                .capacity()
                .saturating_mul(size_of::<u64>() + size_of::<String>() + 1),
        )
        .saturating_add(browser.unseen_tabs.capacity().saturating_mul(size_of::<u64>() + 1))
        .saturating_add(browser.closing_tabs.capacity().saturating_mul(size_of::<u64>() + 1))
        .saturating_add(browser.page_opened_tabs.capacity().saturating_mul(size_of::<u64>() + 1));
    for (sid, ids) in &browser.session_tabs {
        total = total
            .saturating_add(sid.capacity())
            .saturating_add(ids.capacity().saturating_mul(size_of::<u64>()));
    }
    for s in browser.proxy_wake_tried.values() {
        total = total.saturating_add(s.capacity());
    }
    if let Ok(ps) = browser.panel_surfaces.try_borrow() {
        total = total.saturating_add(
            ps.capacity().saturating_mul(size_of::<(String, String)>() + size_of::<Vec<u64>>() + 1),
        );
        for ((sid, key), ids) in ps.iter() {
            total = total
                .saturating_add(sid.capacity())
                .saturating_add(key.capacity())
                .saturating_add(ids.capacity().saturating_mul(size_of::<u64>()));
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