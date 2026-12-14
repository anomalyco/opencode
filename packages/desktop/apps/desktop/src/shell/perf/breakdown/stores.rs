//! Export-time heap byte attribution for desktop stores, HTTP/TLS pools, and rewind recording
//! (`app.diag.rewind`, `app.restore`, `app.catalog`, `app.switcher`, `app.mentions`,
//! `app.search`, `app.add_menu`, `app.subagents.shells`, `app.todos.plan_cache`, `app.panels.side`,
//! `app.panels.root_cache`, `app.browser.rpc_reconcile_scratch`, `app.net_trust.pools`,
//! `app.servers.http_agents`, `app.servers.snaps`, `app.session.flags`, `app.session.meta`,
//! `app.timeline.fx`, `app.timeline.agent_rows`, `app.session.menus_and_toasts`,
//! `app.ui.keymap_and_popups`, and `app.composer.attachments`).
//!
//! - Runs strictly on demand inside [`super::collect`] without touching `Tracked` cells.
//! - Reuses the parent `seen_bytes` pointer set so shared `Arc<str>` / `Arc<ModelRef>` /
//!   `Arc<[u8]>` / `Arc<OnceLock<...>>` handles never double-count against `app.sessions`,
//!   `app.projects`, `app.inbox`, `app.model.user_files`, `app.media.ref_bytes`,
//!   `app.net_trust`, `app.diagrams`, or `app.transcripts`.
//! - Emits `"app.diag.rewind"` only when the capture's own `memory_breakdown()` does not already
//!   report a positive `"rune.runtime.rewind"` gauge, keeping live and frozen exports consistent
//!   and preventing double-counting once upstream Rune adds a native rewind gauge.

use std::collections::HashSet;

use rune::Tracked;

use super::{
    attachment_heap_bytes, sat_sum, session_heap_bytes, string_set_bytes, table_bytes, vec_bytes,
};
use crate::App;

/// Appends disjoint, non-zero byte rows for unattributed desktop stores, HTTP/TLS pools, and
/// rewind recording.
pub(super) fn collect(
    app: &App,
    has_rune_rewind: bool,
    seen_bytes: &mut HashSet<usize>,
    push: &mut impl FnMut(&'static str, usize),
) {
    if !has_rune_rewind {
        push("app.diag.rewind", Tracked::untracked(&app.diag.glitch).estimated_bytes());
    }
    if let Some(restore) = app.kernel.slots.try_untracked(&crate::restore::RESTORE) {
        push("app.restore", restore.estimated_bytes_dedup(seen_bytes));
    }
    if let Some(catalog) = app.kernel.slots.try_untracked(&crate::session_catalog::CATALOG) {
        push("app.catalog", catalog.estimated_bytes());
    }
    if let Some(switcher) = app.kernel.slots.try_untracked(&crate::switcher::SWITCHER) {
        push("app.switcher", switcher.estimated_bytes(seen_bytes, session_heap_bytes));
    }
    push("app.mentions", crate::mentions::estimated_bytes(app, seen_bytes, session_heap_bytes));
    let search = crate::home_search::estimated_bytes(app, seen_bytes, session_heap_bytes)
        .saturating_add(crate::fulltext::estimated_bytes(app, seen_bytes, session_heap_bytes));
    push("app.search", search);
    if let Some(add_menu) = app.kernel.slots.try_untracked(&crate::add_menu::ADD_MENU) {
        push("app.add_menu", add_menu.estimated_bytes());
    }
    if let Some(shells) = app.kernel.slots.try_untracked(&crate::subagents::SHELLS) {
        push("app.subagents.shells", shells.heap_bytes());
    }
    push("app.todos.plan_cache", crate::todos::plan_cache_bytes());
    if let Some(side) = app.kernel.slots.try_untracked(&crate::panels::SIDE) {
        push("app.panels.side", side_panel_bytes(side));
    }
    if let Some(root_cache) = app.kernel.slots.try_untracked(&crate::panels::PANEL_ROOT_CACHE) {
        push("app.panels.root_cache", root_cache.retained_bytes());
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(rpc) = app.kernel.slots.try_untracked(&crate::browser::rpc::BROWSER_RPC) {
        push("app.browser.rpc_reconcile_scratch", rpc.reconcile_scratch_bytes());
    }
    push("app.net_trust.pools", net_trust::estimated_pool_bytes());
    push("app.servers.http_agents", server_http_agents_bytes(app, seen_bytes));
    push("app.servers.sse_reactor", opencode_kit::client::sse_reactor_estimated_bytes());
    push("app.servers.snaps", checkout_snaps_bytes(app, seen_bytes));
    #[cfg(not(target_arch = "wasm32"))]
    push(
        "app.browser.session_links",
        crate::plugin_host::native::browser::session_links::estimated_bytes(),
    );
    if let Some(flags) = app.kernel.slots.try_untracked(&crate::session::meta::flags::FLAGS) {
        push("app.session.flags", flags.estimated_bytes());
    }
    push("app.session.meta", session_meta_bytes(app));
    push("app.timeline.fx", timeline_fx_bytes(app));
    push("app.composer.attachments", composer_attachments_bytes(app, seen_bytes));
    push("app.composer.pickers_state", app.composer_ext.pickers.state_estimated_bytes());
    let (media_overhead, projects_state) = half_and_projects_state_bytes(app, seen_bytes);
    push("app.media.overhead", media_overhead);
    push("app.workspace.projects_state", projects_state);
    push("app.mcp.hub", mcp_hub_bytes(app, seen_bytes));
    push("app.shell.kernel_and_tabs", kernel_and_tabs_bytes(app, seen_bytes));
    push("app.timeline.agent_rows", super::caches::agent_rows_bytes(app));
    push("app.session.menus_and_toasts", super::caches::menus_and_toasts_bytes(app, seen_bytes));
    push("app.ui.keymap_and_popups", super::caches::keymap_and_popups_bytes(app));
}

fn string_slice_bytes(items: &[String], cap: usize) -> usize {
    cap.saturating_mul(size_of::<String>()).saturating_add(sat_sum(items.iter().map(String::capacity)))
}

/// Estimates disjoint heap bytes for active + parked `Half::{media, used, closed, new_worktree}`
/// and window-scoped `App::project_state` (`ProjectsInner`), without touching `Tracked` cells.
fn half_and_projects_state_bytes(app: &App, seen_bytes: &mut HashSet<usize>) -> (usize, usize) {
    let mut media_overhead = Tracked::untracked(&app.composer_ext.attach.store).overhead_bytes(seen_bytes);
    let active_used = Tracked::untracked(&app.project_state.used);
    let active_closed = Tracked::untracked(&app.project_state.closed);
    let mut projects_state = string_slice_bytes(active_used.as_slice(), active_used.capacity())
        .saturating_add(string_slice_bytes(active_closed.as_slice(), active_closed.capacity()))
        .saturating_add(
            app.kernel
                .slots
                .try_untracked(&crate::new_worktree::NEW_WORKTREE)
                .map_or(0, crate::new_worktree::NewWorktree::estimated_bytes),
        );
    app.checkout.for_each_parked_extras(|media, (used, used_cap), (closed, closed_cap), nw| {
        media_overhead = media_overhead.saturating_add(media.overhead_bytes(seen_bytes));
        projects_state = projects_state
            .saturating_add(string_slice_bytes(used, used_cap))
            .saturating_add(string_slice_bytes(closed, closed_cap))
            .saturating_add(nw.estimated_bytes());
    });
    let inner = app.project_state.state_untracked();
    projects_state = projects_state
        .saturating_add(string_set_bytes(&inner.organize_expanded))
        .saturating_add(
            inner
                .organize_order
                .len()
                .saturating_mul(size_of::<(String, Vec<String>)>().saturating_mul(2)),
        )
        .saturating_add(sat_sum(
            inner
                .organize_order
                .iter()
                .map(|(k, v)| k.capacity().saturating_add(string_slice_bytes(v.as_slice(), v.capacity()))),
        ))
        .saturating_add(
            inner
                .customize
                .collapsed
                .len()
                .saturating_mul(size_of::<(String, bool)>().saturating_mul(2)),
        )
        .saturating_add(sat_sum(inner.customize.collapsed.keys().map(String::capacity)))
        .saturating_add(vec_bytes(&inner.customize.filters.status))
        .saturating_add(string_slice_bytes(&inner.customize.filters.server, inner.customize.filters.server.capacity()))
        .saturating_add(string_slice_bytes(&inner.customize.filters.project, inner.customize.filters.project.capacity()))
        .saturating_add(table_bytes::<String, usize>(inner.customize.limits.capacity()))
        .saturating_add(sat_sum(inner.customize.limits.keys().map(String::capacity)))
        .saturating_add(string_slice_bytes(&inner.recent.pins, inner.recent.pins.capacity()));
    match &inner.import.state {
        crate::projects::import::State::Idle => {}
        crate::projects::import::State::Picking { target, .. }
        | crate::projects::import::State::Importing { target, .. } => {
            projects_state = projects_state.saturating_add(target.directory.capacity());
        }
    }
    (media_overhead, projects_state)
}

fn server_http_agents_bytes(app: &App, seen_bytes: &mut HashSet<usize>) -> usize {
    let mut total = 0usize;
    for listed in crate::servers::runtime::listed() {
        total = total.saturating_add(listed.server.estimated_agent_bytes(seen_bytes));
    }
    if let Some(own) = crate::servers::runtime::own_server() {
        total = total.saturating_add(own.estimated_agent_bytes(seen_bytes));
    }
    if let crate::Source::Live { server, .. } = Tracked::untracked(&app.source) {
        total = total.saturating_add(server.estimated_agent_bytes(seen_bytes));
    }
    total
}

/// Estimates heap bytes owned by `CheckoutState::snaps` directly from the underlying map without
/// subscribing reactive `Tracked` cells, deduplicating shared `Project` strings against `seen_bytes`.
fn checkout_snaps_bytes(app: &App, seen_bytes: &mut HashSet<usize>) -> usize {
    app.checkout.snaps_estimated_bytes(seen_bytes)
}

/// Estimates heap bytes owned by `viewed::REPORTS` / `VIEWED_BUMPS` plus active and parked `RequestReads`.
fn session_meta_bytes(app: &App) -> usize {
    crate::session_viewed::estimated_bytes()
        .saturating_add(Tracked::untracked(&app.request_reads).estimated_bytes())
        .saturating_add(app.checkout.parked_request_reads_bytes())
}

/// Estimates heap bytes owned by `app.timeline_fx` (excluding `app.timeline_fx.diagram`, already
/// reported under `"app.diagrams"`) plus `CODE_WRAP`: `Disclosures`, `Ends` (including `Recall`
/// and `Marks::{rows, sticky}`), `Working`, `LineReveal`, and `CodeWrapState`.
fn timeline_fx_bytes(app: &App) -> usize {
    let disc_bytes = Tracked::untracked(&app.timeline_fx.expanded).estimated_bytes();
    let ends_bytes = Tracked::untracked(&app.timeline_fx.ends).estimated_bytes();
    let working_bytes = Tracked::untracked(&app.timeline_fx.working).estimated_bytes();
    let line_reveal_bytes = Tracked::untracked(&app.timeline_fx.line_hold).estimated_bytes();
    let code_wrap_bytes = app
        .kernel
        .slots
        .try_untracked(&crate::app::CODE_WRAP)
        .map_or(0, |cw| cw.estimated_bytes());
    disc_bytes
        .saturating_add(ends_bytes)
        .saturating_add(working_bytes)
        .saturating_add(line_reveal_bytes)
        .saturating_add(code_wrap_bytes)
}
/// Estimates heap bytes owned by the composer attachment queue and plugin attachment registry,
/// excluding `attach.store` (`MediaStore`, already reported under `app.media.*`) and deduplicating
/// inline `Arc<[u8]>` blobs against `seen_bytes`.
fn composer_attachments_bytes(app: &App, seen_bytes: &mut HashSet<usize>) -> usize {
    let queue = Tracked::untracked(app.composer_ext.attach.queue_tracked());
    let mut total = vec_bytes(&queue.files)
        .saturating_add(sat_sum(
            queue.files.iter().map(|att| attachment_heap_bytes(att, seen_bytes)),
        ))
        .saturating_add(vec_bytes(&queue.paths))
        .saturating_add(vec_bytes(&queue.context))
        .saturating_add(vec_bytes(&queue.echoes));
    for p in &queue.paths {
        total = total
            .saturating_add(p.name.capacity())
            .saturating_add(p.mime.capacity())
            .saturating_add(p.path.capacity())
            .saturating_add(vec_bytes(&p.mentions))
            .saturating_add(sat_sum(p.mentions.iter().map(|m| m.text.capacity())));
    }
    for c in &queue.context {
        total = total.saturating_add(c.path.capacity());
    }
    if let crate::attachments::uploads::Uploads::Uploading(list) = &queue.uploads {
        total = total.saturating_add(vec_bytes(list));
        for u in list {
            total = total
                .saturating_add(u.id.capacity())
                .saturating_add(u.name.capacity())
                .saturating_add(u.mime.capacity());
        }
    }
    for (s, id, text) in &queue.echoes {
        total = total
            .saturating_add(s.capacity())
            .saturating_add(id.capacity())
            .saturating_add(text.capacity());
    }
    if let Some(store) = app
        .kernel
        .slots
        .try_untracked(&crate::plugin_host::services::composer_state::COMPOSER_ATTACHMENTS)
    {
        total = total
            .saturating_add(table_bytes::<String, (String, u64)>(store.id_to_entry.capacity()))
            .saturating_add(sat_sum(
                store
                    .id_to_entry
                    .iter()
                    .map(|(id, (owner, _))| id.capacity().saturating_add(owner.capacity())),
            ));
        if let Ok(added) = store.in_flight_added.try_borrow() {
            total = total
                .saturating_add(table_bytes::<String, String>(added.capacity()))
                .saturating_add(sat_sum(
                    added.iter().map(|(k, v)| k.capacity().saturating_add(v.capacity())),
                ));
        }
        if let Ok(removed) = store.in_flight_removed.try_borrow() {
            total = total
                .saturating_add(table_bytes::<(String, String), ()>(removed.capacity()))
                .saturating_add(sat_sum(
                    removed.iter().map(|(p, id)| p.capacity().saturating_add(id.capacity())),
                ));
        }
    }
    total
}

/// Estimates heap bytes retained by the shared `rune_mcp` tool catalog (`Arc<[McpTool]>`,
/// deduplicated against `seen_bytes`) and the window's `MCP` dialog/server-status cache.
fn add_mcp_dir<'a>(
    mcp: &crate::mcp::Mcp,
    dir: &'a str,
    seen_dirs: &mut HashSet<&'a str>,
    total: &mut usize,
) {
    use opencode_kit::integration::{McpServer, McpStatus};
    if !seen_dirs.insert(dir) {
        return;
    }
    let Some(list) = mcp.servers(dir) else {
        return;
    };
    *total = total
        .saturating_add(dir.len())
        .saturating_add(list.len().saturating_mul(size_of::<McpServer>()));
    for s in list {
        let status_bytes = match &s.status {
            McpStatus::Failed(msg) | McpStatus::NeedsAuth(msg) => msg.capacity(),
            McpStatus::Connected | McpStatus::Pending | McpStatus::Disabled => 0,
        };
        *total = total
            .saturating_add(s.name.capacity())
            .saturating_add(opt_cap(s.integration.as_ref()))
            .saturating_add(status_bytes);
    }
}

fn mcp_hub_bytes(app: &App, seen_bytes: &mut HashSet<usize>) -> usize {
    use opencode_kit::client_mcp::McpTool;

    let mut total = 0usize;
    let catalog = crate::rune_mcp::tools::catalog();
    if !catalog.is_empty() && seen_bytes.insert(std::sync::Arc::as_ptr(&catalog).cast::<()>().addr()) {
        total = total.saturating_add(catalog.len().saturating_mul(size_of::<McpTool>()));
        for tool in catalog.iter() {
            total = total
                .saturating_add(tool.name.capacity())
                .saturating_add(tool.description.capacity())
                .saturating_add(super::caches::json_value_bytes(&tool.input_schema));
        }
    }
    if let Some(mcp) = app.kernel.slots.try_untracked(&crate::mcp::MCP) {
        if let Some(open) = &mcp.open {
            total = total
                .saturating_add(open.dir.capacity())
                .saturating_add(open.search.text.capacity())
                .saturating_add(opt_cap(open.active.as_ref()))
                .saturating_add(match &open.detail {
                    crate::mcp::Detail::Closed => 0,
                    crate::mcp::Detail::Opening { name, .. } => name.capacity(),
                    crate::mcp::Detail::Open { name, error, copied, .. } => name
                        .capacity()
                        .saturating_add(error.capacity())
                        .saturating_add(opt_cap(copied.as_ref())),
                });
        }
        if let Some(sign_in) = &mcp.sign_in {
            total = total
                .saturating_add(sign_in.name().len())
                .saturating_add(sign_in.attempt().len());
        }
        let mut seen_dirs: HashSet<&str> = HashSet::new();
        add_mcp_dir(mcp, "", &mut seen_dirs, &mut total);
        if let Some(open) = &mcp.open {
            add_mcp_dir(mcp, &open.dir, &mut seen_dirs, &mut total);
        }
        for proj in Tracked::untracked(&app.projects) {
            add_mcp_dir(mcp, &proj.directory, &mut seen_dirs, &mut total);
        }
        for sess in Tracked::untracked(&app.sessions) {
            add_mcp_dir(mcp, sess.directory.as_str(), &mut seen_dirs, &mut total);
        }
    }
    total
}

/// Estimates disjoint heap bytes retained by `app.services.session_states`, `app.tabs`,
/// `app.location`, and `app.kernel` (table/registry overhead only, excluding slot payloads).
fn kernel_and_tabs_bytes(app: &App, seen_bytes: &mut HashSet<usize>) -> usize {
    let tabs = Tracked::untracked(&app.tabs);
    let mut tabs_bytes = vec_bytes(tabs);
    for tab in tabs {
        tabs_bytes = tabs_bytes
            .saturating_add(tab.id.capacity())
            .saturating_add(tab.title.capacity())
            .saturating_add(tab.directory.capacity());
        if !tab.server.0.is_empty()
            && seen_bytes.insert(std::sync::Arc::as_ptr(&tab.server.0).cast::<()>().addr())
        {
            tabs_bytes = tabs_bytes.saturating_add(tab.server.0.len());
        }
        let uid = tab.uid_str();
        if !uid.is_empty() && seen_bytes.insert(uid.as_ptr().addr()) {
            tabs_bytes = tabs_bytes.saturating_add(uid.len());
        }
    }
    Tracked::untracked(&app.services.session_states)
        .estimated_bytes()
        .saturating_add(tabs_bytes)
        .saturating_add(Tracked::untracked(&app.location).estimated_bytes(seen_bytes))
        .saturating_add(app.kernel.estimated_bytes(seen_bytes))
}

fn opt_cap(s: Option<&String>) -> usize {
    s.map_or(0, String::capacity)
}

fn compact_drag_bytes(drag: &crate::panels::width::CompactDrag) -> usize {
    use crate::panels::width::CompactDrag;
    match drag {
        CompactDrag::Idle => 0,
        CompactDrag::Armed { session_id, panel_key } | CompactDrag::Promoted { session_id, panel_key } => {
            session_id.capacity().saturating_add(panel_key.capacity())
        }
    }
}

fn side_panel_bytes(side: &crate::panels::SideState) -> usize {
    use crate::panels::{EmptySpan, SessionPane, SessionSideState, SideMenu};
    let mut total = table_bytes::<String, SessionSideState>(side.sessions.capacity())
        .saturating_add(vec_bytes(&side.closed_order))
        .saturating_add(sat_sum(side.closed_order.iter().map(String::capacity)))
        .saturating_add(string_set_bytes(&side.shared_mounted))
        .saturating_add(vec_bytes(&side.adding))
        .saturating_add(table_bytes::<SessionPane, String>(side.chosen_new_tab.capacity()))
        .saturating_add(sat_sum(side.chosen_new_tab.values().map(String::capacity)))
        .saturating_add(table_bytes::<(String, String), ()>(side.compact.active.capacity()))
        .saturating_add(sat_sum(side.compact.active.iter().map(|(s, k)| s.capacity().saturating_add(k.capacity()))))
        .saturating_add(compact_drag_bytes(&side.compact.bottom_drag))
        .saturating_add(compact_drag_bytes(&side.compact.chat_drag));
    if let EmptySpan::Within { session } = &side.empty_span {
        total = total.saturating_add(session.capacity());
    }
    if let SideMenu::Tab { key, .. } = &side.menu {
        total = total.saturating_add(key.capacity());
    }
    for e in &side.adding {
        total = total
            .saturating_add(e.id.capacity())
            .saturating_add(e.session_id.capacity())
            .saturating_add(opt_cap(e.over.as_ref()));
    }
    for (sid, st) in &side.sessions {
        let tabs = &st.tab_state.tabs;
        total = total
            .saturating_add(sid.capacity())
            .saturating_add(opt_cap(st.tab_state.preview.as_ref()))
            .saturating_add(opt_cap(tabs.active.as_ref()))
            .saturating_add(vec_bytes(&tabs.all))
            .saturating_add(sat_sum(tabs.all.iter().map(String::capacity)))
            .saturating_add(table_bytes::<String, SessionPane>(tabs.panes.capacity()))
            .saturating_add(sat_sum(tabs.panes.keys().map(String::capacity)))
            .saturating_add(table_bytes::<SessionPane, String>(tabs.selected.capacity()))
            .saturating_add(sat_sum(tabs.selected.values().map(String::capacity)))
            .saturating_add(vec_bytes(&st.closed));
        for c in &st.closed {
            total = total
                .saturating_add(c.key.capacity())
                .saturating_add(c.title.capacity())
                .saturating_add(opt_cap(c.icon_name.as_ref()))
                .saturating_add(opt_cap(c.file.as_ref()))
                .saturating_add(opt_cap(c.detail.as_ref()))
                .saturating_add(opt_cap(c.data.as_ref()));
        }
    }
    total
}
