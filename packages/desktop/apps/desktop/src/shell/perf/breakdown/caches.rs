//! Export-time heap byte attribution for plugin custom diffs, code-field gutter caches,
//! annotations (`LINE_COMMENTS`, `QUOTE` + `QUOTE_MORE`), inline PDF previews, file-tree scroll
//! TLS maps, and prompt history.
//!
//! Runs strictly on demand inside [`super::collect`] without touching `Tracked` cells, keeping all
//! rows disjoint from off-allocator rows (`native.storage.sqlite`, `app.office.shared_surfaces`)
//! and `memory.residency`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicU32;

use opencode_plugin_runtime::contribs::{Contrib, Contribs};
use serde_json::Value;

use super::{data_bytes, sat_sum, string_set_bytes, table_bytes, vec_bytes};
use crate::App;

/// Appends disjoint, non-zero byte rows for remaining plugin, annotation, Files TLS, and
/// prompt-history static caches.
#[inline(never)]
pub(super) fn collect(app: &App, (custom_diff_bytes, tree_tls_bytes): (usize, usize), push: &mut dyn FnMut(&'static str, usize)) {
    let slots = &app.kernel.slots;
    push("app.session.reply_media", slots.try_untracked(&crate::session::media::INDEX).map_or(0, |s| s.estimated_bytes()));
    push(
        "app.plugins.custom_diffs",
        custom_diff_bytes,
    );
    push(
        "app.plugins.code_field_gutter",
        crate::plugin_host::ui::code_field::estimated_bytes(),
    );
    push(
        "app.plugins.timeline_turns",
        crate::plugin_host::services::timeline::estimated_bytes(app),
    );
    push("app.plugins.sidecar_staged", crate::plugin_host::runtime::sidecar::staged_bundle_bytes());
    push(
        "app.annotations.line_comments",
        slots
            .try_untracked(&crate::line_comments::LINE_COMMENTS)
            .map_or(0, |lc| lc.estimated_bytes()),
    );
    let quote_bytes = slots
        .try_untracked(&crate::quote::QUOTE)
        .map_or(0, |q| q.estimated_bytes())
        .saturating_add(
            slots
                .try_untracked(&crate::quote::QUOTE_MORE)
                .map_or(0, |m| m.estimated_bytes()),
        );
    push("app.annotations.quotes", quote_bytes);
    push(
        "app.files.pdf_previews",
        slots
            .try_untracked(&crate::files::pdf::PDF_PREVIEWS)
            .map_or(0, |p| p.estimated_bytes()),
    );
    #[cfg(not(target_arch = "wasm32"))]
    push(
        "app.files.html_previews",
        slots
            .try_untracked(&crate::surfaces::files::html_preview::HTML_PREVIEWS)
            .map_or(0, |p| p.estimated_bytes()),
    );
    #[cfg(not(target_arch = "wasm32"))]
    push(
        "app.mcp_apps",
        slots
            .try_untracked(&crate::surfaces::mcp_apps::MCP_APPS)
            .map_or(0, |m| m.estimated_bytes()),
    );
    push("app.files.tree_tls", tree_tls_bytes);
    let view_tls = crate::view::sidebar::list_stamp::estimated_bytes()
        .saturating_add(crate::view::tab_strip::cache::estimated_bytes())
        .saturating_add(crate::view::stamps::estimated_bytes());
    push("app.shell.view_tls", view_tls);
    push("app.platform.web_fetch", opencode_platform::web_fetch::estimated_bytes());
    #[cfg(target_os = "windows")]
    push("app.sounds.decoded", crate::sounds::estimated_decoded_bytes());
    push(
        "app.prompts.history",
        slots
            .try_untracked(&crate::prompt_history::PROMPTS)
            .map_or(0, prompt_history_bytes),
    );
}

fn prompt_history_bytes(prompts: &crate::prompt_history::PromptHistory) -> usize {
    let mut total = 0usize;
    prompts.for_each_list(|entries| {
        total = total.saturating_add(
            entries
                .len()
                .saturating_mul(std::mem::size_of::<crate::prompt_history::Entry>()),
        );
        for e in entries {
            total = total
                .saturating_add(e.text.capacity())
                .saturating_add(
                    e.pills
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(std::ops::Range<usize>, String)>()),
                )
                .saturating_add(
                    e.pills
                        .iter()
                        .fold(0usize, |a, (_, id)| a.saturating_add(id.capacity())),
                );
        }
    });
    total
}

/// Bounded recursive heap byte estimator for `serde_json::Value` trees.
pub(super) fn json_value_bytes(root: &Value) -> usize {
    if matches!(root, Value::Null | Value::Bool(_) | Value::Number(_)) {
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
            Value::String(s) => total = total.saturating_add(s.capacity()),
            Value::Array(items) => {
                total = total.saturating_add(items.capacity().saturating_mul(size_of::<Value>()));
                stack.extend(items.iter().take(room));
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

fn contrib_vec_bytes<S>(list: &Vec<Contrib<S>>) -> usize {
    let base = list.capacity().saturating_mul(size_of::<Contrib<S>>());
    list.iter().fold(base, |acc, c| {
        acc.saturating_add(
            c.fns
                .len()
                .saturating_mul(size_of::<(&'static str, rune_psychoscript::JsFn)>().saturating_mul(2)),
        )
    })
}

fn contribs_bytes(c: &Contribs) -> usize {
    contrib_vec_bytes(&c.commands)
        .saturating_add(contrib_vec_bytes(&c.panels))
        .saturating_add(contrib_vec_bytes(&c.settings))
        .saturating_add(contrib_vec_bytes(&c.settings_pages))
        .saturating_add(contrib_vec_bytes(&c.menu_items))
        .saturating_add(contrib_vec_bytes(&c.menubar_items))
        .saturating_add(contrib_vec_bytes(&c.link_handlers))
        .saturating_add(contrib_vec_bytes(&c.titlebar_items))
        .saturating_add(contrib_vec_bytes(&c.composer_pills))
        .saturating_add(contrib_vec_bytes(&c.code_blocks))
        .saturating_add(contrib_vec_bytes(&c.code_block_actions))
        .saturating_add(contrib_vec_bytes(&c.slots))
        .saturating_add(contrib_vec_bytes(&c.themes))
        .saturating_add(contrib_vec_bytes(&c.file_viewers))
        .saturating_add(contrib_vec_bytes(&c.server_sources))
        .saturating_add(contrib_vec_bytes(&c.dialogs))
        .saturating_add(contrib_vec_bytes(&c.popovers))
        .saturating_add(contrib_vec_bytes(&c.mcp_tools))
        .saturating_add(contrib_vec_bytes(&c.windows))
}

/// Returns `(half_tables, half_events)` bytes for one unique plugin `Half`, disjoint from
/// `app.plugins.resources` key/payload bytes and `app.plugins.host_caches`.
pub(super) fn half_tables_bytes(
    half: &crate::plugin_host::runtime::plugin::Half,
    seen_bytes: &mut HashSet<usize>,
) -> (usize, usize) {
    let mut tables = 0usize;
    let mut events = 0usize;
    if let Ok(map) = half.resources.try_borrow() {
        tables = tables.saturating_add(table_bytes::<String, opencode_plugin_runtime::js::Resource>(
            map.capacity(),
        ));
    }
    if let Ok(signals) = half.signals.try_borrow() {
        tables = tables.saturating_add(table_bytes::<
            u64,
            rustc_hash::FxHashMap<String, rune_psychoscript::JsVal>,
        >(signals.capacity()));
        for vm_signals in signals.values() {
            tables = tables.saturating_add(table_bytes::<String, rune_psychoscript::JsVal>(
                vm_signals.capacity(),
            ));
            for name in vm_signals.keys() {
                tables = tables.saturating_add(name.capacity());
            }
        }
    }
    if let Ok(defaults) = half.store_defaults.try_borrow() {
        tables = tables.saturating_add(table_bytes::<
            u64,
            HashMap<String, rune_psychoscript::Data>,
        >(defaults.capacity()));
        for vm_defaults in defaults.values() {
            tables = tables.saturating_add(table_bytes::<String, rune_psychoscript::Data>(
                vm_defaults.capacity(),
            ));
            for (name, val) in vm_defaults {
                tables = tables
                    .saturating_add(name.capacity())
                    .saturating_add(data_bytes(val));
            }
        }
    }
    if let Ok(fire) = half.fire.try_borrow() {
        tables = tables.saturating_add(table_bytes::<u64, rune_psychoscript::JsFn>(fire.capacity()));
    }
    if let Ok(in_flight) = half.in_flight_async.try_borrow() {
        tables = tables
            .saturating_add(table_bytes::<u64, Arc<AtomicU32>>(in_flight.capacity()))
            .saturating_add(in_flight.len().saturating_mul(size_of::<AtomicU32>()));
    }
    if let Ok(prov) = half.provenance.try_borrow()
        && let Some(s) = prov.as_ref()
    {
        tables = tables.saturating_add(s.capacity());
    }
    if let Ok(opts) = half.options.try_borrow() {
        let arc: &Arc<Value> = &opts;
        if seen_bytes.insert(Arc::as_ptr(arc).addr()) {
            tables = tables
                .saturating_add(size_of::<Value>())
                .saturating_add(json_value_bytes(arc.as_ref()));
        }
    }
    if let Ok(contribs) = half.contribs.try_borrow() {
        tables = tables.saturating_add(contribs_bytes(&contribs));
    }
    if let Ok(made) = half.made.try_borrow()
        && let Some((_, c)) = made.as_ref()
    {
        tables = tables.saturating_add(contribs_bytes(c));
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(held) = half.held.try_borrow() {
        tables = tables.saturating_add(vec_bytes(&held));
    }
    if let Ok(ev) = half.events.try_borrow() {
        events = events.saturating_add(vec_bytes(&ev));
        for (_, prefix, filter, _) in ev.iter() {
            events = events
                .saturating_add(prefix.capacity())
                .saturating_add(filter.as_ref().map_or(0, String::capacity));
        }
    }
    (tables, events)
}

/// Estimates heap bytes for window-level `PluginHost` editors, pending requests, in-flight MCP
/// calls, open dialog payload, titlebar focus, and Go usage annotations.
pub(super) fn plugin_editors_and_events_bytes(plugins: &crate::plugin_host::PluginHost) -> usize {
    let mut total = plugins.titlebar_focus.as_ref().map_or(0, String::capacity);
    if let Ok(editors) = plugins.editors.try_borrow() {
        total = total.saturating_add(editors.estimated_bytes());
    }
    if let Ok(reqs) = plugins.pending_requests.try_borrow() {
        total = total.saturating_add(vec_bytes(&reqs));
    }
    if let Ok(calls) = plugins.mcp_calls.try_borrow() {
        total = total.saturating_add(table_bytes::<
            u64,
            (opencode_kit::client_mcp::McpCall, rune::time::Instant),
        >(calls.capacity()));
        for (call, _) in calls.values() {
            total = total
                .saturating_add(call.directory.capacity())
                .saturating_add(call.name.capacity())
                .saturating_add(call.session_id.as_ref().map_or(0, String::capacity))
                .saturating_add(json_value_bytes(&call.arguments));
        }
    }
    if let Some(dialog) = &plugins.dialog {
        total = total
            .saturating_add(dialog.id.capacity())
            .saturating_add(data_bytes(&dialog.data));
    }
    total = total.saturating_add(
        plugins
            .go_usage
            .len()
            .saturating_mul(size_of::<(String, (u64, opencode_pickers::GoUsage))>().saturating_mul(2)),
    );
    for pid in plugins.go_usage.keys() {
        total = total.saturating_add(pid.capacity());
    }
    total
}

fn pending_heap_bytes(p: &opencode_kit::model::Pending) -> usize {
    use opencode_kit::model::{Pending, PermissionInput};
    match p {
        Pending::Permission { id, session, action, resources, message, input, .. } => id
            .capacity()
            .saturating_add(session.capacity())
            .saturating_add(action.capacity())
            .saturating_add(vec_bytes(resources))
            .saturating_add(sat_sum(resources.iter().map(String::capacity)))
            .saturating_add(message.capacity())
            .saturating_add(input.as_deref().map_or(0, |input| {
                std::mem::size_of_val(input) + match input {
                    PermissionInput::Arguments(args) => vec_bytes(args)
                        + sat_sum(args.iter().map(|(key, val)| key.capacity() + val.capacity())),
                    PermissionInput::Publish { title, provider, destination, visibility } =>
                        title.capacity() + provider.capacity() + destination.capacity() + visibility.capacity(),
                }
            })),
        Pending::Form { id, session, directory, title, fields, kind } => {
            let mut total = id
                .capacity()
                .saturating_add(session.capacity())
                .saturating_add(directory.as_ref().map_or(0, String::capacity))
                .saturating_add(title.capacity())
                .saturating_add(vec_bytes(fields))
                .saturating_add(kind.as_ref().map_or(0, String::capacity));
            for f in fields {
                total = total
                    .saturating_add(f.key.capacity())
                    .saturating_add(f.title.capacity())
                    .saturating_add(f.description.capacity())
                    .saturating_add(vec_bytes(&f.options));
                for o in &f.options {
                    total = total
                        .saturating_add(o.value.capacity())
                        .saturating_add(o.label.capacity())
                        .saturating_add(o.description.capacity());
                }
            }
            total
        }
    }
}

/// Estimates heap bytes owned by one server's auxiliary runtime stores (`running`, `stops`,
/// `requests`, `pending`, and durable `unsent` outbox), deduplicating shared attachment buffers.
pub(super) fn server_runtime_state_bytes(
    running: &HashSet<String>,
    stops: &crate::stop::Stops,
    requests: &HashSet<(String, String)>,
    pending: (&[opencode_kit::model::Pending], usize),
    unsent: &crate::send_failed::Log,
    seen_bytes: &mut HashSet<usize>,
) -> usize {
    let (pending_slice, pending_cap) = pending;
    string_set_bytes(running)
        .saturating_add(stops.estimated_bytes())
        .saturating_add(table_bytes::<(String, String), ()>(requests.capacity()))
        .saturating_add(sat_sum(requests.iter().map(|(a, b)| a.capacity().saturating_add(b.capacity()))))
        .saturating_add(pending_cap.saturating_mul(size_of::<opencode_kit::model::Pending>()))
        .saturating_add(sat_sum(pending_slice.iter().map(pending_heap_bytes)))
        .saturating_add(unsent.estimated_bytes(seen_bytes))
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn browser_pane_bytes(browser: &crate::browser::BrowserPane) -> usize {
    let mut total = browser
        .host
        .estimated_bytes()
        .saturating_add(table_bytes::<(opencode_kit::servers::ServerKey, String), Vec<u64>>(browser.session_tabs.capacity()).saturating_add(sat_sum(browser.session_tabs.keys().map(|(_, id)| id.capacity()))))
        .saturating_add(table_bytes::<u64, crate::browser::PendingDevtools>(browser.devtools.capacity()))
        .saturating_add(table_bytes::<u64, crate::browser::preview::PreviewTabBinding>(
            browser.preview_bindings.capacity(),
        ))
        .saturating_add(table_bytes::<u64, String>(browser.proxy_wake_tried.capacity()))
        .saturating_add(table_bytes::<u64, ()>(browser.unseen_tabs.capacity()))
        .saturating_add(table_bytes::<u64, ()>(browser.closing_tabs.capacity()))
        .saturating_add(table_bytes::<u64, ()>(browser.page_opened_tabs.capacity()))
        .saturating_add(sat_sum(browser.session_tabs.values().map(vec_bytes)))
        .saturating_add(sat_sum(browser.proxy_wake_tried.values().map(String::capacity)));
    if let Ok(ps) = browser.panel_surfaces.try_borrow() {
        total = total.saturating_add(table_bytes::<(String, String), Vec<u64>>(ps.capacity()));
        for ((sid, key), ids) in ps.iter() {
            total = total
                .saturating_add(sid.capacity())
                .saturating_add(key.capacity())
                .saturating_add(ids.capacity().saturating_mul(size_of::<u64>()));
        }
    }
    total
}

/// Estimates heap bytes owned by live subagent row tracking (`AGENT_ROWS`) and per-server
/// subagent failure sets (`SUBAGENT_FAILURES`), disjoint from `app.subagents.shells`.
pub(super) fn agent_rows_bytes(app: &App) -> usize {
    let slots = &app.kernel.slots;
    slots
        .try_untracked(&crate::agent_rows::AGENT_ROWS)
        .map_or(0, |a| a.estimated_bytes())
        .saturating_add(
            slots
                .try_untracked(&crate::subagents::SUBAGENT_FAILURES)
                .map_or(0, |f| f.estimated_bytes()),
        )
}

fn desktop_toast_action_bytes(
    action: &crate::status_toast::DesktopToastAction,
    seen_bytes: &mut HashSet<usize>,
) -> usize {
    use crate::status_toast::DesktopToastAction;
    match action {
        DesktopToastAction::UndoRewind(u) => u.session.capacity(),
        DesktopToastAction::OpenPluginSettings(id) => id.capacity(),
        #[cfg(not(target_arch = "wasm32"))]
        DesktopToastAction::CopyFile(path) => path.as_os_str().len(),
        DesktopToastAction::Plugin(btn) => {
            let plugin_bytes = if !btn.plugin.is_empty()
                && seen_bytes.insert(std::rc::Rc::as_ptr(&btn.plugin).cast::<()>().addr())
            {
                btn.plugin.len()
            } else {
                0
            };
            btn.label
                .capacity()
                .saturating_add(plugin_bytes)
                .saturating_add(btn.url.as_ref().map_or(0, String::capacity))
        }
        DesktopToastAction::Undo
        | DesktopToastAction::Tip(_)
        | DesktopToastAction::Native(_)
        | DesktopToastAction::Updater(_) => 0,
        #[cfg(not(target_arch = "wasm32"))]
        DesktopToastAction::RestartLocalServer => 0,
    }
}

fn status_toast_bytes(
    toast: &crate::status_toast::StatusToast,
    seen_bytes: &mut HashSet<usize>,
) -> usize {
    use opencode_ui::toast::{Entry, Shown, ToastAction};
    let entries = toast.stack.entries();
    let mut total = std::mem::size_of_val(entries);
    for slot in entries {
        total = total.saturating_add(slot.key.capacity());
        let Shown::Status(entry) = &slot.options else {
            continue;
        };
        total = total
            .saturating_add(size_of::<Entry<crate::status_toast::DesktopToastAction>>())
            .saturating_add(entry.title.capacity())
            .saturating_add(entry.description.as_ref().map_or(0, String::capacity))
            .saturating_add(entry.quote.as_ref().map_or(0, String::capacity))
            .saturating_add(entry.next.as_ref().map_or(0, String::capacity))
            .saturating_add(vec_bytes(&entry.buttons));
        if let Some(action) = &entry.action {
            let act_bytes = match action {
                ToastAction::CopyDetails(s) => s.capacity(),
                ToastAction::Reveal(label, path) => {
                    label.capacity().saturating_add(path.as_os_str().len())
                }
                ToastAction::Custom(custom) => desktop_toast_action_bytes(custom, seen_bytes),
            };
            total = total.saturating_add(act_bytes);
        }
        for btn in &entry.buttons {
            total = total
                .saturating_add(btn.label.capacity())
                .saturating_add(desktop_toast_action_bytes(&btn.action, seen_bytes));
        }
    }
    total
}

/// Estimates heap bytes owned by session menus/preferences/unread (`MENUS`), status toasts
/// (`app.toast`), navigation/message history (`app.nav`, `MESSAGE_NAV`, `JUMP`), fork/rewind
/// draft stashes (`FORK`, `REWIND`), and the question/permission dock (`QUESTION`).
/// (`turn_errors` retry countdown state lives in `app.timeline_fx.working`, already counted under
/// `app.timeline.fx`.)
pub(super) fn menus_and_toasts_bytes(app: &App, seen_bytes: &mut HashSet<usize>) -> usize {
    let slots = &app.kernel.slots;
    slots
        .try_untracked(&crate::session_menu::MENUS)
        .map_or(0, |m| m.estimated_bytes(seen_bytes, super::session_heap_bytes))
        .saturating_add(crate::session_menu::unread::estimated_bytes())
        .saturating_add(crate::session_menu::preferences::estimated_bytes())
        .saturating_add(status_toast_bytes(rune::Tracked::untracked(&app.toast), seen_bytes))
        .saturating_add(rune::Tracked::untracked(&app.nav).estimated_bytes(seen_bytes))
        .saturating_add(
            slots
                .try_untracked(&crate::message_nav::MESSAGE_NAV)
                .map_or(0, |n| n.estimated_bytes()),
        )
        .saturating_add(
            slots
                .try_untracked(&crate::message_nav::JUMP)
                .map_or(0, |j| j.estimated_bytes(seen_bytes)),
        )
        .saturating_add(
            slots
                .try_untracked(&crate::fork::FORK)
                .map_or(0, |f| f.estimated_bytes(seen_bytes)),
        )
        .saturating_add(
            slots
                .try_untracked(&crate::rewind::REWIND)
                .map_or(0, |r| r.estimated_bytes(seen_bytes)),
        )
        .saturating_add(
            slots
                .try_untracked(&crate::question::QUESTION)
                .map_or(0, |q| q.estimated_bytes()),
        )
}

/// Estimates heap bytes owned by shortcut overrides (`keymap::overrides`), popup menu state
/// (`app.popup`), native menubar handle registry (`menubar`), onboarding tips cache (`TIPS`),
/// and deep-link delivery/lookup queues (`app.services.deep_links`, `deep_links::LOOKUPS`).
pub(super) fn keymap_and_popups_bytes(app: &App) -> usize {
    let slots = &app.kernel.slots;
    crate::keymap::overrides::estimated_bytes()
        .saturating_add(size_of::<crate::popup::Popup>())
        .saturating_add(rune::Tracked::untracked(&app.popup).estimated_bytes())
        .saturating_add(crate::menubar::estimated_bytes())
        .saturating_add(crate::tips::estimated_bytes(app))
        .saturating_add(rune::Tracked::untracked(&app.services.deep_links).estimated_bytes())
        .saturating_add(
            slots
                .try_untracked(&crate::deep_links::LOOKUPS)
                .map_or(0, |l| l.estimated_bytes()),
        )
}

#[cfg(test)]
mod tests {
    use super::prompt_history_bytes;
    use crate::prompt_history::{Entry, PromptHistory};

    #[test]
    fn prompt_history_byte_accounting_covers_every_session_bucket() {
        let mut prompts = PromptHistory::load(false);
        prompts.add(Some("ses_a"), Entry { text: "alpha".to_owned(), pills: Vec::new() }, false);
        prompts.add(Some("ses_b"), Entry { text: "beta".to_owned(), pills: Vec::new() }, false);
        assert!(prompt_history_bytes(&prompts) > 0);
    }
}
