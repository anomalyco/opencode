//! Carrying out what plugins asked for ([`cx::ask`]) with `&mut App` and the transaction, right
//! after the entry that asked.

use std::cell::RefCell;

use opencode_kernel::AppFeedback;
use rune::Tx;
use rune_luau::Data;

use super::cx::{self, Request};
use crate::App;
use crate::plugin_host::panels::tab_key;
use crate::plugin_host::{FlyoutEvent, OpenDialog, Overlay, bump, services};

pub fn carry_out(app: &mut App, tx: &mut Tx) {
    let asked = cx::take_asked(app);
    if asked.is_empty() {
        return;
    }
    let dismiss_msg_popup = asked.iter().any(|(_, request)| {
        matches!(
            request,
            Request::ClosePopover
                | Request::CopyText(_)
                | Request::OpenDraft { .. }
                | Request::NewDraft { .. }
                | Request::OpenProject { .. }
                | Request::Toast { .. }
                | Request::OpenDialog { .. }
                | Request::OpenPopover { .. }
                | Request::PromptDialog(_)
                | Request::OpenIn { .. }
                | Request::RunCommand { .. }
                | Request::OpenPanel { .. }
                | Request::TogglePanel { .. }
                | Request::OpenExternal(_)
                | Request::Reveal(_)
                | Request::OpenLink { .. }
                | Request::OpenSettings(_)
        )
    });
    if dismiss_msg_popup
        && app.popup.tag_str().is_some_and(|t| t.starts_with("session.message\0"))
    {
        crate::popup::dismiss(app, tx);
    }
    for (plugin, request) in asked {
        apply(app, &plugin, request, tx);
    }
    services::composer_state::clear_in_flight(app);
    services::comments::clear_in_flight(app);
    bump();
}

fn apply(app: &mut App, plugin: &std::rc::Rc<str>, request: Request, tx: &mut Tx) {
    match request {
        Request::OpenPanel { panel, instance, instant } => {
            if instant {
                tx.instant();
            }
            if let Some(sid) = app.active_session_id().map(str::to_owned) {
                app.open_side_tab(&tab_key(plugin, &panel, instance.as_deref()), None, false, false, tx);
                if plugin.as_ref() == "review" && panel == "changes" {
                    crate::plugin_host::native::diff::open_review(app, &sid);
                }
            }
        }
        Request::TogglePanel { panel, session, instant } => {
            if instant {
                tx.instant();
            }
            let Some(active) = app.active_session_id().map(str::to_owned) else { return };
            let session = session.unwrap_or(active);
            let key = tab_key(plugin, &panel, None);
            if services::ui_panel_state(app, plugin, &panel, &session) == 3 {
                app.close_side_tab(&key, tx);
            } else {
                app.open_side_tab(&key, None, false, false, tx);
                if plugin.as_ref() == "review" && panel == "changes" {
                    crate::plugin_host::native::diff::open_review(app, &session);
                }
            }
        }
        Request::ClosePanel { panel, .. } => app.close_side_tab(&tab_key(plugin, &panel, None), tx),
        Request::OpenPopover { id, anchor, trigger, side, align, gap, data, toggle } => {
            if toggle && app.plugins.overlay.popover_open(plugin, &id) {
                close_popover(app, tx);
                return;
            }
            tx.instant();
            // Where focus goes back as it closes: its trigger, as Kobalte's popover returns it
            // even when a shortcut opened it, else what had focus.
            let back = trigger.or_else(|| tx.focused().map(str::to_owned));
            tx.focus(format!("plugin-popover-{plugin}.{id}"), tx.focus_visible());
            app.plugins.overlay = Overlay::Popover { plugin: plugin.clone(), id, anchor, side, align, gap, data, flyout: Box::default(), back };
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
                app.kernel
                    .overlays
                    .entries()
                    .iter()
                    .rev()
                    .find(|entry| entry.id == "plugin.dialog")
                    .and_then(|entry| entry.return_focus.clone())
            } else {
                tx.focused().map(str::to_owned)
            };
            app.plugins.dialog = Some(OpenDialog { plugin: plugin.clone(), id, data });
            opencode_kernel::AppOverlays::on_overlay_opened(app, "plugin.dialog", return_focus);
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
        Request::UpdateToast { handle, variant, title, description, reveal, persistent, buttons } => {
            let Some(entry) = app.toast.by_handle_mut(handle) else { return };
            entry.title = title;
            entry.description = Some(description.trim().to_owned()).filter(|d| !d.is_empty());
            entry.icon = (variant == "success").then_some(&rune_theme_opencode::icons::CIRCLE_CHECK);
            entry.persistent = persistent || variant == "error";
            entry.action = reveal.map(|(label, path)| crate::status_toast::ToastAction::Reveal(label, path.into()));
            entry.buttons = crate::status_toast::plugin_buttons(buttons);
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
            match page.as_deref() {
                Some("servers") => app.open_settings_page(crate::settings::pages::Page::Servers, tx),
                Some(page) if !page.is_empty() => app.open_settings_page(crate::settings::pages::Page::Plugin(format!("{plugin}.{page}")), tx),
                _ => {}
            }
        }
        Request::NewDraft { directory, prompt } => {
            tx.instant();
            if !directory.is_empty() {
                *app.default_dir = directory;
            }
            app.close_settings();
            app.open_draft_tab();
            app.composer.replace_text(prompt);
            tx.settle();
        }
        Request::OpenDraft { server, directory, prompt } => {
            let key = match server.as_deref() {
                None => crate::servers::runtime::active(app).clone(),
                Some(opencode_kit::servers::ServerScope::LOCAL) => opencode_kit::servers::ServerKey::sidecar(),
                Some(key) => opencode_kit::servers::ServerKey::new(key),
            };
            if !crate::servers::runtime::listed().iter().any(|l| l.key == key) {
                return;
            }
            tx.instant();
            app.close_settings();
            crate::servers::runtime::switch(app, &key);
            if !directory.is_empty() {
                *app.default_dir = directory;
            }
            app.open_draft_tab();
            app.composer.replace_text(prompt);
            tx.settle();
        }
        Request::OpenProject { server, title } => super::project_request::request(app, server, title, tx),
        Request::RunCommand { id, input } => match (id.strip_prefix("server:"), input) {
            (Some(key), _) => crate::plugin_host::connect_server(app, key, tx),
            (None, Some(input)) => {
                crate::plugin_host::run_slash(app, &id, &input, tx);
            }
            (None, None) => app.run_command(&id, tx),
        },
        Request::OpenLink { href, tool_sid, in_tool } => {
            if !in_tool && app.plugins.is_builtin_plugin(plugin) {
                app.open_reply_link(&href, tx);
            } else {
                let target_sid = match tool_sid {
                    Some(caller) => caller,
                    None => app.active_session_id().map(str::to_owned),
                };
                app.open_restricted_plugin_link(target_sid.as_deref(), &href, in_tool, tx);
            }
        }
        Request::OpenExternal(url) => {
            if app.live() {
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
        }
        Request::Reveal(path) => crate::open_in::reveal_abs(app, path),
        Request::CopyText(text) => tx.copy(text),
        Request::ReadClipboardImage { done } => {
            let done = RefCell::new(Some(done));
            let plugin = plugin.clone();
            tx.read_clipboard(move |app: &mut App, content: &rune::ClipboardContent, _tx: &mut Tx| {
                let Some(done) = done.borrow_mut().take() else { return };
                const MAX_CLIPBOARD_DECODED_BYTES: u64 = 64 << 20;
                let still_running = app.plugins.find(&plugin).is_some_and(|i| app.plugins.list[i].running());
                let result = match content.image().filter(|_| still_running) {
                    Some(img) => {
                        let (w, h) = img.size();
                        let decoded_bytes = u64::from(w).saturating_mul(u64::from(h)).saturating_mul(4);
                        if w > 0 && h > 0 && decoded_bytes <= MAX_CLIPBOARD_DECODED_BYTES {
                            let id = app.plugins.shared.images.borrow_mut().add(&plugin, img.png(), 0, 0);
                            if id != 0 {
                                services::map([
                                    ("image", Data::Integer(i64::from(id))),
                                    ("width", Data::Integer(i64::from(w))),
                                    ("height", Data::Integer(i64::from(h))),
                                ])
                            } else {
                                Data::Nil
                            }
                        } else {
                            Data::Nil
                        }
                    }
                    None => Data::Nil,
                };
                done.complete(result);
            });
        }
        // A muted session, or one under a muted root, shows nothing (`host-apis.tsx`'s notify).
        Request::Notify { session: Some(id), .. } if crate::session_menu::preferences::silenced(app, crate::servers::runtime::active(app), &id) => {}
        Request::Notify { title, body, .. } => app.toast_say(title, body),
        Request::Menu { anchor, menu, done } => {
            let done = RefCell::new(Some(done));
            crate::popup::open(app, menu, anchor, tx, move |_: &mut App, picked: Option<&str>, _: &mut Tx| {
                if let Some(done) = done.borrow_mut().take() {
                    done.complete(picked.map_or(Data::Nil, |p| Data::String(p.to_owned())));
                }
            });
        }
        Request::PickFile { options, multiple, done } => {
            let done = RefCell::new(Some(done));
            if multiple {
                tx.open_files(options, move |_: &mut App, res, _: &mut Tx| {
                    if let Some(done) = done.borrow_mut().take() {
                        let out = match res {
                            Ok(Some(paths)) if !paths.is_empty() => Data::List(
                                paths.into_iter().map(|p| Data::String(p.to_string_lossy().into_owned())).collect(),
                            ),
                            _ => Data::Nil,
                        };
                        done.complete(out);
                    }
                });
            } else {
                tx.open_file(options, move |_: &mut App, res, _: &mut Tx| {
                    if let Some(done) = done.borrow_mut().take() {
                        let out = match res {
                            Ok(Some(path)) => Data::List(vec![Data::String(path.to_string_lossy().into_owned())]),
                            _ => Data::Nil,
                        };
                        done.complete(out);
                    }
                });
            }
        }
        Request::PickDirectory { options, done } => {
            let done = RefCell::new(Some(done));
            tx.open_folder(options, move |_: &mut App, res, _: &mut Tx| {
                if let Some(done) = done.borrow_mut().take() {
                    let out = match res {
                        Ok(Some(path)) => Data::String(path.to_string_lossy().into_owned()),
                        _ => Data::Nil,
                    };
                    done.complete(out);
                }
            });
        }
        Request::EditorChanged(index) => crate::plugin_host::input_changed(app, plugin, index, tx),
        Request::Dev { name, value } => services::diag::apply(app, &name, value, tx),
        Request::ServersChanged => crate::plugin_host::servers_changed(app, tx),
        Request::SetModelBadges { vm, badges } => {
            app.plugins.set_model_badges(plugin, vm, badges);
            tx.instant();
        }
        Request::OpenTab { server, session_id, draft_id, directory, focus } => {
            services::tabs::apply_open(app, server, session_id, draft_id, directory, focus, tx);
        }
        Request::FocusTab(tab_id) => services::tabs::apply_focus(app, &tab_id, tx),
        Request::CloseTab(tab_id) => services::tabs::apply_close(app, &tab_id, tx),
        Request::MoveTab { tab_id, index } => services::tabs::apply_move(app, &tab_id, index, tx),
        Request::PromptDialog(req) => crate::plugin_host::ui::prompt_dialog::open(app, req, tx),
        Request::Embed(action) => crate::plugin_host::native::embeds::apply_action(app, plugin, action, tx),
        Request::Window(action) => crate::plugin_host::aux_windows::apply_action(app, plugin, action, tx),
        Request::ScrollToMessage { session_id, message_id, highlight } => {
            services::timeline::scroll_to_message(app, session_id, message_id, highlight, tx);
        }
        Request::Announce { message, assertive } => {
            let region = if assertive { rune::LiveRegion::Assertive } else { rune::LiveRegion::Polite };
            app.kernel.slots.get_mut(&crate::speech::SPEECH).say(message, region);
        }
        Request::ComposerGhostText { vm, text, kind } => {
            let route_key = services::composer_state::current_route_key(app);
            let event = match text {
                Some(text) => services::composer_state::GhostEvent::Set {
                    plugin: plugin.to_string(),
                    vm,
                    text,
                    kind,
                    route_key,
                },
                None => services::composer_state::GhostEvent::Clear { plugin: plugin.to_string() },
            };
            if app.kernel.slots.get_mut(&services::composer_state::COMPOSER_GHOST).step(event) {
                tx.instant();
            }
        }
        Request::ComposerAttachFile { id, spec } => {
            services::composer_state::apply_attach_file(app, plugin, id, spec, tx);
        }
        Request::ComposerAttachNote { id, spec } => {
            services::composer_state::apply_attach_note(app, plugin, id, spec, tx);
        }
        Request::ComposerUpdateAttachment { id, patch } => {
            services::composer_state::apply_update_attachment(app, plugin, id, patch, tx);
        }
        Request::ComposerDetachAttachment { id } => {
            services::composer_state::apply_detach_attachment(app, plugin, id, tx);
        }
        Request::ComposerSendAttachment { id } => {
            services::composer_state::apply_send_attachment(app, plugin, id, tx);
        }
        Request::CommentAdd { sid, id, spec } => {
            services::comments::apply_add(app, sid, id, spec, tx);
        }
        Request::CommentUpdate { sid, id, comment } => {
            services::comments::apply_update(app, sid, id, comment, tx);
        }
        Request::CommentRemove { sid, id } => {
            services::comments::apply_remove(app, sid, id, tx);
        }
        Request::CommentSetFocused { sid, id } => {
            services::comments::apply_set_focused(app, sid, id, tx);
        }
        Request::CustomDiffFlush => {
            crate::plugin_host::native::custom_diff::flush_pending(app);
        }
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

/// Steps the open popover's flyout (of `plugin`, when named) with `event`.
pub fn step_flyout(app: &mut App, plugin: Option<&std::rc::Rc<str>>, event: FlyoutEvent, tx: &mut Tx) {
    let clock = *app.clock;
    let Overlay::Popover { plugin: owner, flyout, .. } = &mut app.plugins.overlay else { return };
    if plugin.is_some_and(|p| p != owner) {
        return;
    }
    let (next, effect) = std::mem::take(&mut **flyout).step(event);
    **flyout = next;
    if effect.changed {
        // Lists swap at once, as Desktop's do without the submenu motion knob.
        tx.instant();
    }
    if let Some(at) = effect.wake_at {
        tx.wake_after(std::time::Duration::from_secs_f64((at - clock).max(0.0)));
    }
}

/// Pops `"plugin.dialog"` from `OverlayStack` and restores focus to whatever held it before open
/// (yielding to any focus move the close handler itself makes).
fn close_dialog_overlay(app: &mut App, tx: &mut Tx) {
    let effects = app.kernel.step_overlay(opencode_kernel::OverlayEvent::Close("plugin.dialog"));
    for effect in effects {
        if let opencode_kernel::OverlayEffect::Dismissed { restore_focus: Some(focus), .. } = effect {
            tx.return_focus(focus, tx.focus_visible());
        }
    }
}

/// Esc or a press outside closed the open dialog: its `onDismiss` runs.
pub fn dismiss_dialog(app: &mut App, tx: &mut Tx) {
    let Some(open) = app.plugins.dialog.take() else { return };
    tx.instant();
    close_dialog_overlay(app, tx);
    let found = app.plugins.running().find_map(|(i, p)| (p.half.id == open.plugin).then(|| p.half.contribs.borrow().dialogs.iter().find(|c| c.spec.id == open.id).and_then(|c| c.f("onDismiss").cloned()).map(|f| (i, f))).flatten());
    if let Some((i, f)) = found {
        super::commands::spawn(app, i, &f, (), tx);
    }
}

pub fn close_popover(app: &mut App, tx: &mut Tx) {
    let closed = std::mem::take(&mut app.plugins.overlay);
    if closed.is_open() {
        tx.instant();
        crate::popover::motion::closing(&app.diag.knobs, tx);
    }
    // Focus inside it goes back where it came from (`Tx::return_focus`: a press elsewhere that
    // focused something keeps it).
    if let Overlay::Popover { back: Some(back), .. } = closed {
        tx.return_focus(back, tx.focus_visible());
    }
}
