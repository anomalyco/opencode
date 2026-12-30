use std::cell::RefCell;

use opencode_kernel::AppFeedback;
use opencode_plugin_runtime::js::{Completer, Data, map};
use rune::Tx;

use super::panels::{
    append_panel_in_background, finish_instant, resolved_session_pane, show_pane_action,
    validated_panel_key,
};
use super::{close_dialog_overlay, close_popover, step_flyout};
use crate::App;
use crate::plugin_host::cx::Request;
use crate::plugin_host::{OpenDialog, Overlay, project_request, services};

fn open_draft_with_prompt(
    app: &mut App,
    switch_to: Option<&opencode_kit::servers::ServerKey>,
    directory: String,
    prompt: String,
    tx: &mut Tx,
) {
    tx.instant();
    app.close_settings();
    if let Some(key) = switch_to {
        crate::servers::runtime::switch(app, key);
    }
    if !directory.is_empty() {
        *app.default_dir = directory;
    }
    app.new_draft_tab(tx);
    app.composer.replace_text(prompt);
    tx.settle();
}

fn finish_once(done: &RefCell<Option<Completer>>, data: Data) {
    let taken = done.borrow_mut().take();
    if let Some(done) = taken {
        done.complete(data);
    }
}

fn path_data(p: impl AsRef<std::path::Path>) -> Data {
    Data::String(p.as_ref().to_string_lossy().into_owned())
}

pub(super) fn apply(app: &mut App, plugin: &std::rc::Rc<str>, request: Request, tx: &mut Tx) {
    match request {
        Request::OpenPanel { panel, session, instance, pane, background, mode, instant } => {
            let Some(sid) = session.or_else(|| app.active_session_id().map(str::to_owned)) else { return };
            let Some(key) = validated_panel_key(app, plugin, &panel, instance.as_deref()) else { return };
            if !app.side_tab_on_active_server(&key) {
                return;
            }
            let root = app.panel_root(&sid).to_owned();
            let is_foreground = app.panel_session_id() == Some(root.as_str());
            let quiet = background || !is_foreground;
            let target_pane = pane.map(resolved_session_pane);
            let run_open = |app: &mut App| {
                use opencode_plugin_spec::OpenPanelMode as M;
                let open_it = |app: &mut App| match mode.unwrap_or_default() {
                    M::Select => crate::panels::show_side_tab(app, &sid, &key, target_pane),
                    m if background => append_panel_in_background(app, &sid, &key, target_pane, m == M::Preview),
                    M::Append => crate::panels::show_side_tab(app, &sid, &key, target_pane),
                    m @ (M::Preview | M::Open) => {
                        crate::panels::open_side_tab_for_session(app, &sid, &key, target_pane, m == M::Preview, false);
                    }
                };
                if quiet { crate::panels::keeping_keyboard(app, open_it); } else { open_it(app); }
            };
            if is_foreground {
                show_pane_action(app, tx, instant, run_open);
                if instant {
                    crate::panels::hydrate_reopened_split_review(app);
                }
            } else {
                run_open(app);
                if instant {
                    tx.instant();
                }
            }
            if key == crate::files::data::OPEN_TAB_KEY {
                crate::plugin_host::native::files::on_open_picker(app, &root, quiet);
            }
        }
        Request::TogglePanel { panel, session, instance, pane, instant } => {
            let Some(sid) = session.or_else(|| app.active_session_id().map(str::to_owned)) else { return };
            let Some(key) = validated_panel_key(app, plugin, &panel, instance.as_deref()) else { return };
            if !app.side_tab_on_active_server(&key) {
                return;
            }
            let root = app.panel_root(&sid).to_owned();
            let is_foreground = app.panel_session_id() == Some(root.as_str());
            let covered_by_new_tab = is_foreground
                && app.kernel.slots.get(&crate::panels::SIDE).sessions.get(&root).is_some_and(|st| {
                    let p = crate::panels::tabs::session_tab_pane(&st.tab_state.tabs, &key);
                    crate::panels::state::shown_new_tab(app, &root, p, Some(&key)).is_some()
                });
            if app.tab_state(&root, &key) == 3 && !covered_by_new_tab {
                crate::panels::close_side_tab_for_session(app, &root, &key, is_foreground, tx);
                if is_foreground {
                    finish_instant(app, tx, instant);
                } else if instant {
                    tx.instant();
                }
            } else {
                let target_pane = pane.map(resolved_session_pane);
                if is_foreground {
                    show_pane_action(app, tx, instant, |app| {
                        crate::panels::open_side_tab_for_session(app, &sid, &key, target_pane, false, false);
                    });
                    if instant {
                        crate::panels::hydrate_reopened_split_review(app);
                    }
                } else {
                    crate::panels::keeping_keyboard(app, |app| {
                        crate::panels::open_side_tab_for_session(app, &sid, &key, target_pane, false, false);
                    });
                    if instant {
                        tx.instant();
                    }
                }
            }
        }
        Request::SetPanelCompact { panel, compact } => {
            let Some(sid) = app.panel_session_id().map(str::to_owned) else { return };
            let Some(key) = validated_panel_key(app, plugin, &panel, None) else { return };
            // Own panels only: a plugin may never force another plugin's panel into compact mode.
            if !crate::panels::split_panel_key(&key).is_some_and(|(owner, _)| owner == plugin.as_ref()) {
                return;
            }
            if compact && !crate::panels::width::is_panel_compact_eligible(app, &sid, &key) {
                return;
            }
            crate::panels::width::set_panel_compact(app, &sid, &key, compact);
            tx.instant();
        }
        #[cfg(feature = "perf-monitor")]
        Request::PerfControl(control) => {
            crate::shell::perf::apply_control(app, control, tx);
        }
        Request::ClosePanel { panel, instance } => {
            if let Some(key) = validated_panel_key(app, plugin, &panel, instance.as_deref()) {
                app.close_side_tab(&key, tx);
            }
        }
        Request::HidePanel { panel, session, instance, instant } => {
            let Some(key) = validated_panel_key(app, plugin, &panel, instance.as_deref()) else { return };
            let Some(target_sid) = session.or_else(|| app.active_session_id().map(str::to_owned)) else { return };
            if app.tab_state(&target_sid, &key) != 3 {
                return;
            }
            if instant {
                tx.instant();
            }
            let root = app.panel_root(&target_sid).to_owned();
            if app.panel_session_id() != Some(root.as_str()) {
                let is_bottom = crate::panels::PanelsHost::side(app).sessions.get(&root).is_some_and(|st| {
                    crate::panels::tabs::session_tab_pane(&st.tab_state.tabs, &key) == crate::panels::SessionPane::Bottom
                });
                if is_bottom {
                    crate::panels::session_side_mut(app, &root).bottom_open = false;
                } else if crate::panels::PanelsHost::shared_side_panel(app) {
                    let side = crate::panels::PanelsHost::side_mut(app);
                    side.shared_open = Some(false);
                    side.focus.blur();
                } else {
                    crate::panels::session_side_mut(app, &root).visibility.step(false);
                }
            } else {
                crate::panels::hide_side_tab(app, &key, tx);
                finish_instant(app, tx, instant);
            }
        }
        Request::ResizeSide(width) => {
            let Some(sid) = app.panel_session_id().map(str::to_owned) else { return };
            let laid_w = app.kernel.slots.get(&crate::panels::SIDE).laid_w.get();
            if laid_w <= 0.0 {
                return;
            }
            let avail = app.session_row_available(laid_w);
            let max_chat = app.chat_width_max(laid_w);
            let min_chat = crate::panels::width::SESSION_MIN_W.min(max_chat);
            let chat_w = (avail - width).clamp(min_chat, max_chat);
            crate::panels::session_side_mut(app, &sid).session_width = Some(chat_w);
            tx.instant();
        }
        Request::LayoutScroll { key, offset } => {
            let reset_media = plugin.as_ref() == crate::plugin_host::ui::panel_scroll::PLUGIN_ID
                && key == crate::plugin_host::ui::panel_scroll::LIST_KEY
                && offset == 0.0
                && rune::Tracked::untracked(&app.plugins).is_builtin_plugin(plugin);
            services::ui::set_scroll_offset(app, plugin, key, offset);
            if reset_media {
                crate::plugin_host::ui::panel_scroll::reset_media_scroll(app, tx);
            }
        }
        Request::OpenPopover { id, anchor, point, offset, trigger, side, align, gap, data, toggle } => {
            if toggle && app.plugins.overlay.popover_open(plugin, &id) {
                close_popover(app, tx);
                return;
            }
            tx.instant();
            // Where focus goes back as it closes: its trigger, as Kobalte's popover returns it
            // even when a shortcut opened it, else what had focus.
            let back = trigger.or_else(|| tx.focused().map(str::to_owned));
            tx.focus(format!("plugin-popover-{plugin}.{id}"), tx.focus_visible());
            app.plugins.overlay = Overlay::Popover { plugin: plugin.clone(), id, anchor, point, offset, side, align, gap, data, flyout: Box::default(), back };
            if let Some(pill_key) = crate::plugin_host::ui::titlebar_pill::overlay_owner(&app.plugins) {
                app.plugins.titlebar_popovers.insert(pill_key);
            }
            crate::popover::motion::opening(&app.diag.knobs, tx);
        }
        Request::ClosePopover => close_popover(app, tx),
        Request::Focus(key) => tx.focus(key, true),
        Request::Flyout(event) => step_flyout(app, Some(plugin), event, tx),
        Request::OpenDialog { id, data } => {
            tx.instant();
            // A dialog takes over from a popover, as Kobalte's does as focus leaves it.
            close_popover(app, tx);
            // Replacing an already-open plugin dialog keeps the original pre-dialog focus target
            // rather than capturing a control inside the dialog that is about to unmount.
            let return_focus = if app.plugins.dialog.is_some() {
                app.kernel.overlays.entries().iter().rev()
                    .find(|entry| entry.id == "plugin.dialog" || entry.id == "plugin.dialog.standard")
                    .and_then(|entry| entry.return_focus.clone())
            } else {
                tx.focused().map(str::to_owned)
            };
            let is_standard = app.plugins.listed().any(|(_, p)| {
                p.half.id == *plugin
                    && p.half.contribs.borrow().dialogs.iter().any(|c| {
                        c.spec.id == id && c.spec.layer == Some(opencode_plugin_spec::DialogLayer::Standard)
                    })
            });
            let (target_overlay, other_overlay) = if is_standard {
                ("plugin.dialog.standard", "plugin.dialog")
            } else {
                ("plugin.dialog", "plugin.dialog.standard")
            };
            let _ = app.kernel.step_overlay(opencode_kernel::OverlayEvent::Close(other_overlay));
            app.plugins.dialog = Some(OpenDialog { plugin: plugin.clone(), id, data });
            opencode_kernel::AppOverlays::on_overlay_opened(app, target_overlay, return_focus);
        }
        // Only the drawer kind view of this plugin that the More drawer shows opens one.
        Request::DrawerView { title, data } => {
            let Some(view) = app.layout.narrow.more.drawn_view().filter(|v| crate::panels::split_panel_key(v).is_some_and(|(p, _)| p == &**plugin)).map(str::to_owned) else { return };
            let data = if data == Data::Nil { Data::Map(Default::default()) } else { data };
            tx.instant();
            app.more_drawer(crate::narrow::machine::MoreEvent::Nest { view, nested: crate::narrow::machine::Nested { title, data: data.to_json() } }, tx);
        }
        Request::CloseDialog => {
            if app.plugins.dialog.take().is_some() {
                tx.instant();
                close_dialog_overlay(app, tx);
            }
        }
        Request::DismissToast(handle) => {
            if let Some(id) = app.toast.id_for_handle(handle) {
                tx.instant();
                crate::status_toast::dismiss_id(app, id);
            }
        }
        // In place, timer too: a loading toast that turns into its answer starts its five seconds
        // now, and one made persistent stops counting.
        Request::UpdateToast { handle, variant, title, description, reveal, persistent, buttons } => {
            let Some(id) = app.toast.id_for_handle(handle) else { return };
            let loading = variant == "loading";
            let entry = crate::status_toast::Entry {
                icon: (variant == "success").then_some(&rune_theme_opencode::icons::CIRCLE_CHECK),
                loading,
                action: reveal.map(|(label, path)| crate::status_toast::ToastAction::Reveal(label, path.into())),
                buttons: crate::status_toast::plugin_buttons(buttons),
                ..crate::status_toast::Entry::new(title, Some(description.trim().to_owned()).filter(|d| !d.is_empty()), true)
            };
            let secs = (!(persistent || loading || variant == "error")).then_some(crate::status_toast::DURATION);
            crate::status_toast::update_id(app, id, entry, secs);
            tx.instant();
        }
        Request::OpenIn { app: id, path } => app.open_in_at(&id, &path),
        Request::Toast { variant, title, description, reveal, persistent, buttons, handle } => {
            match variant.as_str() {
                // A persistent toast stays until dismissed, as an error does.
                "error" => app.toast_fail(title, description),
                v if persistent && v != "loading" => app.toast_fail(title, description),
                "loading" => {
                    crate::status_toast::waiting(app, &title);
                }
                _ => app.toast_say(title, description),
            }
            if let Some(e) = app.toast.current_mut() {
                if variant == "success" {
                    e.icon = Some(&rune_theme_opencode::icons::CIRCLE_CHECK);
                }
                e.loading = variant == "loading";
                if let Some((label, path)) = reveal {
                    e.action = Some(crate::status_toast::ToastAction::Reveal(label, path.into()));
                }
                e.buttons = crate::status_toast::plugin_buttons(buttons);
                e.handle = Some(handle);
            }
        }
        Request::OpenSettings(page) => {
            tx.instant();
            app.open_settings();
            if let Some((page, target)) = page.as_deref().map(|s| s.split_once('#').unwrap_or((s, ""))).filter(|(p, _)| !p.is_empty()) {
                let page = match crate::settings::pages::Page::parse(page) {
                    crate::settings::pages::Page::Plugin(other) if !other.contains('.') => {
                        crate::settings::pages::Page::Plugin(format!("{plugin}.{other}"))
                    }
                    parsed => parsed,
                };
                if !target.is_empty()
                    && let Some(entry) = crate::settings::search::index(app)
                        .into_iter()
                        .find(|e| e.page == page && e.target.as_deref() == Some(target))
                {
                    crate::settings::reveal_setting(app, entry, tx);
                } else {
                    app.open_settings_page(page, tx);
                }
            }
        }
        Request::NewDraft { directory, prompt } => open_draft_with_prompt(app, None, directory, prompt, tx),
        Request::OpenDraft { server, directory, prompt } => {
            let key = server.as_deref().map_or_else(
                || crate::servers::runtime::active(app).clone(),
                services::session_peer::resolve_server_key,
            );
            if crate::servers::runtime::listed().iter().any(|l| l.key == key) {
                open_draft_with_prompt(app, Some(&key), directory, prompt, tx);
            }
        }
        Request::OpenProject { server, title } => project_request::request(app, server, title, tx),
        Request::ConnectServer(key) => crate::plugin_host::connect_server(app, &key, tx),
        Request::RunCommand { id, input } => match (id.strip_prefix("server:"), input) {
            (Some(key), _) => crate::plugin_host::connect_server(app, key, tx),
            // Session details' Automations list opens the page on one automation.
            (None, Some(input)) if id == "automations.open" => crate::automations::open_by_id(app, &input, tx),
            // Signed-out Usage dialog opens the Connect dialog straight to OpenCode.
            (None, Some(input)) if id == "provider.connect" && app.plugins.is_builtin_or_override_plugin(plugin) => {
                let from_settings = app.settings_open();
                app.open_connect(Some(&input), from_settings, tx);
            }
            // Context panel's export button exports that session off the UI thread (including subagents).
            (None, Some(input))
                if id == "session.export"
                    && !input.is_empty()
                    && plugin.as_ref() == "context"
                    && app.plugins.is_builtin_plugin(plugin) =>
            {
                let server = crate::servers::runtime::active(app).clone();
                app.export_session_on(&server, &input);
            }
            (None, Some(input))
                if id == "simple-archive.open-session-menu"
                    && plugin.as_ref() == "simple-archive"
                    && app.plugins.is_builtin_plugin(plugin) =>
            {
                crate::shell::navigation::row_actions::open_hidden_session_menu_from_plugin(app, &input, tx);
            }
            (None, Some(input)) => { crate::plugin_host::run_slash(app, &id, &input, tx); }
            (None, None) => app.run_command(&id, tx),
        },
        Request::OpenLink { href, tool_sid, in_tool } => {
            if !in_tool && app.plugins.is_builtin_plugin(plugin) {
                crate::files::split::open_reply_link(app, &href, crate::files::ops::OpenOrigin::Elsewhere, tx);
            } else {
                let target_sid = tool_sid.unwrap_or_else(|| app.active_session_id().map(str::to_owned));
                app.open_restricted_plugin_link(target_sid.as_deref(), &href, in_tool, tx);
            }
        }
        Request::OpenExternal(url) if app.live() => {
            let trimmed = url.trim();
            let is_http = trimmed.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://"))
                || trimmed.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"));
            if !browser_policy::is_safe_os_external_url(trimmed) {
                if browser_policy::classify_app_link(trimmed, browser_policy::AppSchemeSource::Conversation).is_some() {
                    tx.copy(trimmed.to_owned());
                    app.toast_say(opencode_i18n::t!("common.copied").to_owned(), String::new());
                }
            } else if is_http && !app.external_url_allowed_for_session(app.active_session_id(), trimmed) {
                app.toast_fail(opencode_i18n::t!("rune.browser.menu.pageUnavailable").to_owned(), String::new());
            } else {
                crate::open_in::open_external(tx, trimmed);
            }
        }
        Request::OpenExternal(_) => {}
        Request::Reveal(path) => crate::open_in::reveal_abs(app, path),
        Request::CopyText(text) => tx.copy(text),
        Request::ReadClipboardImage { done } => {
            let done = RefCell::new(Some(done));
            let plugin = plugin.clone();
            tx.read_clipboard(move |app: &mut App, content: &rune::ClipboardContent, _tx: &mut Tx| {
                let taken = done.borrow_mut().take();
                let Some(done) = taken else { return };
                const MAX_CLIPBOARD_DECODED_BYTES: u64 = 64 << 20;
                let still_running = app.plugins.find(&plugin).is_some_and(|i| app.plugins.list[i].running());
                let result = content
                    .image()
                    .filter(|_| still_running)
                    .and_then(|img| {
                        let (w, h) = img.size();
                        let decoded = u64::from(w).saturating_mul(u64::from(h)).saturating_mul(4);
                        (w > 0 && h > 0 && decoded <= MAX_CLIPBOARD_DECODED_BYTES).then(|| {
                            let id = app.plugins.shared.images.borrow_mut().add(&plugin, img.png(), 0, 0);
                            (id != 0).then(|| {
                                map([
                                    ("image", Data::Integer(i64::from(id))),
                                    ("width", Data::Integer(i64::from(w))),
                                    ("height", Data::Integer(i64::from(h))),
                                ])
                            })
                        })
                        .flatten()
                    })
                    .unwrap_or(Data::Nil);
                done.complete(result);
            });
        }
        Request::ReadClipboardText { done } => {
            let done = RefCell::new(Some(done));
            let plugin = plugin.clone();
            tx.read_clipboard(move |app: &mut App, content: &rune::ClipboardContent, _tx: &mut Tx| {
                let Some(done) = done.borrow_mut().take() else { return };
                const MAX_CLIPBOARD_TEXT_BYTES: usize = 4 << 20;
                let still_running = app.plugins.find(&plugin).is_some_and(|i| app.plugins.list[i].running());
                let text = still_running.then(|| content.text()).filter(|s| !s.is_empty());
                let result = match text {
                    Some(s) if s.len() <= MAX_CLIPBOARD_TEXT_BYTES => Data::String(s.to_owned()),
                    Some(s) => Data::String(s[..s.floor_char_boundary(MAX_CLIPBOARD_TEXT_BYTES)].to_owned()),
                    None => Data::Nil,
                };
                done.complete(result);
            });
        }
        Request::Notify(req) => crate::plugin_host::services::notifications::deliver(app, plugin, req),
        Request::Menu { anchor, mut menu, done } => {
            // `ServerRowItems` (`packages/app/src/servers/registry/row-items.tsx:24-33`, `opencode#67520`):
            // plugin server rows (WSL, SSH) also offer Show/Hide in their Settings › Servers row menu.
            let server_row_key = match &anchor {
                crate::popup::PopupAnchor::Key(k) => [("wsl-row-menu-", "wsl"), ("ssh-row-menu-", "ssh")]
                    .into_iter()
                    .find_map(|(pfx, kind)| k.strip_prefix(pfx).map(|id| opencode_kit::servers::ServerKey::new(format!("{kind}:{id}")))),
                _ => None,
            };
            if let Some(ref key) = server_row_key {
                if crate::servers::registry::is_hidden(app, key) {
                    menu = menu.item(crate::popup::Item::new("__host:server.show", opencode_i18n::t!("server.menu.show")));
                } else if crate::servers::registry::can_hide(app, key) {
                    menu = menu.item(crate::popup::Item::new("__host:server.hide", opencode_i18n::t!("server.menu.hide")));
                }
            }
            let done = RefCell::new(Some(done));
            crate::popup::open(app, menu, anchor, tx, move |app: &mut App, picked: Option<&str>, tx: &mut Tx| {
                let forwarded = match (picked, &server_row_key) {
                    (Some(p @ ("__host:server.show" | "__host:server.hide")), Some(key)) => {
                        tx.instant();
                        app.set_server_hidden_tx(key, p == "__host:server.hide", tx);
                        None
                    }
                    (other, _) => other,
                };
                finish_once(&done, forwarded.map_or(Data::Nil, |p| Data::String(p.to_owned())));
            });
        }
        Request::PickFile { options, multiple, done } => {
            let done = RefCell::new(Some(done));
            if multiple {
                tx.open_files(options, move |_: &mut App, res, _: &mut Tx| {
                    let out = match res {
                        Ok(Some(paths)) if !paths.is_empty() => Data::List(paths.into_iter().map(path_data).collect()),
                        _ => Data::Nil,
                    };
                    finish_once(&done, out);
                });
            } else {
                tx.open_file(options, move |_: &mut App, res, _: &mut Tx| {
                    let out = match res {
                        Ok(Some(path)) => Data::List(vec![path_data(path)]),
                        _ => Data::Nil,
                    };
                    finish_once(&done, out);
                });
            }
        }
        Request::PickDirectory { options, done } => {
            let done = RefCell::new(Some(done));
            tx.open_folder(options, move |_: &mut App, res, _: &mut Tx| {
                finish_once(&done, res.ok().flatten().map_or(Data::Nil, path_data));
            });
        }
        Request::SaveFileAs { options, bytes, done } => {
            let payload = RefCell::new(Some((bytes, done)));
            tx.save_file(options, move |_: &mut App, res, _: &mut Tx| {
                let taken = payload.borrow_mut().take();
                let Some((bytes, done)) = taken else { return };
                match res {
                    Ok(Some(path)) => {
                        #[cfg(not(target_arch = "wasm32"))]
                        crate::plugin_host::tasks::run(move || {
                            done.complete(Data::Bool(std::fs::write(&path, &bytes).is_ok()));
                        });
                        #[cfg(target_arch = "wasm32")]
                        {
                            let _ = (path, bytes);
                            done.complete(Data::Bool(false));
                        }
                    }
                    _ => done.complete(Data::Bool(false)),
                }
            });
        }
        Request::EditorChanged(index) => crate::plugin_host::input_changed(app, plugin, index, tx),
        Request::Dev { name, value } => services::diag::apply(app, &name, value, tx),
        Request::ServersChanged => crate::plugin_host::servers_changed(app, tx),
        Request::SetModelBadges { vm, badges } => {
            app.plugins.set_model_badges(plugin, vm, badges);
            crate::plugin_host::dormant::note_badge_scope(app, plugin);
            tx.instant();
        }
        Request::SetGoUsage { vm, go } => {
            app.plugins.set_go_usage(plugin, vm, go);
            crate::plugin_host::dormant::note_badge_scope(app, plugin);
            tx.instant();
        }
        Request::OpenTab { server, session_id, draft_id, directory, focus } => {
            services::tabs::apply_open(app, server, session_id, draft_id, directory, focus, tx);
        }
        Request::FocusTab(tab_id) => services::tabs::apply_focus(app, &tab_id, tx),
        Request::CloseTab(tab_id) => services::tabs::apply_close(app, &tab_id, tx),
        Request::MoveTab { tab_id, index } => services::tabs::apply_move(app, &tab_id, index, tx),
        Request::PromptDialog(req) => crate::plugin_host::ui::prompt_dialog::open(app, req, tx),
        #[cfg(not(target_arch = "wasm32"))]
        Request::Embed(action) => crate::plugin_host::native::embeds::apply_action(app, plugin, action, tx),
        Request::Window(action) => crate::plugin_host::aux_windows::apply_action(app, plugin, action, tx),
        Request::ScrollToMessage { server, session_id, message_id, highlight } => {
            services::timeline::scroll_to_message(app, server, session_id, message_id, highlight, tx);
        }
        Request::Announce { message, assertive } => {
            let region = if assertive { rune::LiveRegion::Assertive } else { rune::LiveRegion::Polite };
            let now = *app.clock;
            app.kernel.slots.get_mut(&crate::speech::SPEECH).say(message, region, now);
        }
        Request::ComposerGhostText { vm, text, kind, route_key } => {
            if !services::composer_state::route_key_matches(app, &route_key) {
                return;
            }
            let event = match text {
                Some(text) => services::composer_state::GhostEvent::Set {
                    plugin: plugin.to_string(),
                    vm,
                    text,
                    kind,
                    route_key: services::composer_state::current_route_key(app),
                },
                None => services::composer_state::GhostEvent::Clear { plugin: plugin.to_string() },
            };
            if app.kernel.slots.get_mut(&services::composer_state::COMPOSER_GHOST).step(event) {
                tx.instant();
            }
        }
        Request::ComposerAttachFile { id, spec } => services::composer_state::apply_attach_file(app, plugin, id, spec, tx),
        Request::ComposerAttachNote { id, spec } => services::composer_state::apply_attach_note(app, plugin, id, spec, tx),
        Request::ComposerUpdateAttachment { id, patch } => services::composer_state::apply_update_attachment(app, plugin, id, patch, tx),
        Request::ComposerDetachAttachment { id } => services::composer_state::apply_detach_attachment(app, plugin, id, tx),
        Request::ComposerSendAttachment { id } => services::composer_state::apply_send_attachment(app, plugin, id, tx),
        Request::CommentAdd { server, sid, id, spec } => services::comments::apply_add(app, server, sid, id, spec, tx),
        Request::CommentUpdate { server, sid, id, comment } => services::comments::apply_update(app, server, sid, id, comment, tx),
        Request::CommentRemove { server, sid, id } => services::comments::apply_remove(app, server, sid, id, tx),
        Request::CommentSetFocused { server, sid, id } => services::comments::apply_set_focused(app, server, sid, id, tx),
        Request::CustomDiffFlush => crate::plugin_host::native::custom_diff::flush_pending(app),
        Request::CustomDiffFocus { id, path } => {
            tx.instant();
            crate::plugin_host::native::custom_diff::focus_path(app, plugin, id, &path);
        }
        Request::CustomDiffClose(id) => {
            tx.instant();
            crate::plugin_host::native::custom_diff::close_doc(app, plugin, id);
        }
        Request::Redraw => {}
    }
}
