//! Native Rune UI for browser prompt bars (blocked pop-ups, site permissions) and in-pane modal
//! dialogs (JS alert/confirm/prompt, "Leave site?", HTTP auth), matching official `e51247f626`
//! (`packages/gui-plugins/src/browser/prompts.tsx`).

use browser_pane::prompts::DialogGate;
use browser_pane::{DialogKind, PermissionDecision, PermissionKind};
use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use rune::{Anim, El, KeyEvent, Tx, col, el, icon, row, text};
use rune_kit::{ButtonVariant, TextInput};
use rune_theme_opencode::icons as ic;
use session_view::palette::Elevate;

use super::keys::handle_modal_key;
use super::{
    AUTH_CANCEL_KEY, AUTH_CARD_KEY, AUTH_PASS_KEY, AUTH_SUBMIT_KEY, AUTH_USER_KEY,
    BROWSER_PROMPTS, PROMPT_CANCEL_KEY, PROMPT_CARD_KEY, PROMPT_INPUT_KEY, PROMPT_OK_KEY,
    PROMPT_STOP_KEY, clear_auth_fields,
};
use crate::App;
use crate::palette::{Pal, kit};
use crate::view::{UI, UI_MED, UI_SMALL};

/// Official's notice copy (`refusal-bar.tsx`): 13 px regular on 24 px lines.
const NOTICE: rune::TextStyle = rune::TextStyle::new(13.0, 440.0).lh(24.0);
/// The notice's destination row (`text-12-regular`): 12 px on 20 px lines, muted.
const NOTICE_TARGET: rune::TextStyle = rune::TextStyle::new(12.0, 440.0).lh(20.0);

/// Top-of-viewport strips (blocked pop-up notice, site permission bar) rendered above the page.
pub fn view_bars(s: &App, p: &Pal, tab_id: u64) -> Vec<El> {
    let Some(tab) = s.workspace_panes.browser.host.tab(tab_id) else { return Vec::new() };
    let mut out = Vec::new();
    let k = &kit(p);

    if let Some(reason) = tab.prompts.blocked_guard.reason()
        && (tab.prompts.agent_driven || matches!(reason, browser_pane::BlockedGuardReason::Passkey { .. }))
    {
        let plugin_name = match tab.prompts.driver.as_ref() {
            Some(browser_pane::TabDriver::Plugin(name)) => Some(name.as_str()),
            _ => None,
        };
        let (notice, reopen_url, import_signin) = match reason {
            browser_pane::BlockedGuardReason::InheritedPermission { url } => (
                match plugin_name {
                    Some(name) => t!("rune.browser.prompt.controlled.inheritedPermission.plugin", name = name),
                    None => t!("rune.browser.prompt.controlled.inheritedPermission.agent").to_owned(),
                },
                url.clone().unwrap_or_else(|| tab.url.clone()),
                false,
            ),
            browser_pane::BlockedGuardReason::Passkey { native: true, url } => (
                t!("rune.browser.prompt.passkey.off").to_owned(),
                url.clone().unwrap_or_else(|| tab.url.clone()),
                false,
            ),
            browser_pane::BlockedGuardReason::Passkey { native: false, .. } => (
                t!("rune.browser.prompt.passkey").to_owned(),
                String::new(),
                true,
            ),
            browser_pane::BlockedGuardReason::Action => (
                match plugin_name {
                    Some(name) => t!("rune.browser.prompt.controlled.plugin", name = name),
                    None => t!("rune.browser.prompt.controlled.agent").to_owned(),
                },
                tab.url.clone(),
                false,
            ),
        };
        let can_reopen = !import_signin
            && !reopen_url.is_empty()
            && !reopen_url.eq_ignore_ascii_case("about:blank")
            && tab.preview.is_none()
            && !matches!(
                tab.context,
                browser_pane::ContextKind::Preview { .. } | browser_pane::ContextKind::Artifact { .. }
            )
            && tab.refusal.as_deref() != Some("browser.proxy.required");
        let mut actions = row().gap(4.0).center_y();
        if import_signin {
            #[allow(deprecated)]
            let import_btn = crate::widgets::button(t!("rune.browser.prompt.passkey.import"), ButtonVariant::Neutral)
                .size(rune_kit::ButtonSize::Small)
                // The import opens on the page's site, chosen already only in a tab of the person's;
                // the notice stays until an import brings cookies (`panel.tsx:603-618`).
                .on_press(move |app: &mut App, tx: &mut Tx| {
                    let Some(tab) = app.workspace_panes.browser.host.tab(tab_id).filter(|t| t.prompts.blocked_guard_armed()) else {
                        return;
                    };
                    let site = page_site(&tab.url);
                    let choose = !tab.prompts.agent_driven;
                    crate::plugin_host::browser_import_site(app, site, choose, tab_id, tx);
                })
                .build(k)
                .key("browser-passkey-import");
            actions = actions.child(import_btn);
        }
        if can_reopen {
            #[allow(deprecated)]
            let reopen_btn = crate::widgets::button(
                t!("rune.browser.prompt.controlled.openNewTab"),
                ButtonVariant::Neutral,
            )
            .size(rune_kit::ButtonSize::Small)
            .on_press(move |app: &mut App| {
                if !app
                    .workspace_panes
                    .browser
                    .host
                    .tab(tab_id)
                    .is_some_and(|t| t.prompts.blocked_guard_armed())
                {
                    return;
                }
                if let Some((_, mut ctx)) = app.browser_context_for_opener(tab_id) {
                    let url = reopen_url.clone();
                    let proxy_ok = match &mut ctx {
                        browser_pane::ContextKind::RemoteServer { server_id, proxy } => {
                            *proxy = app.workspace_panes.browser.host.remote_proxy(server_id.trim()).cloned();
                            proxy.is_some()
                        }
                        _ => true,
                    };
                    if proxy_ok && !url.is_empty() && !url.eq_ignore_ascii_case("about:blank") {
                        let sid = app.browser_tab_session(tab_id).map(str::to_owned);
                        app.open_new_browser_tab_with_context(sid.as_deref(), &url, None, true, false, ctx, None);
                        app.workspace_panes.browser.host.dismiss_blocked_guard_notice(tab_id);
                    }
                }
            })
            .build(k)
            .key("browser-controlled-open-new");
            actions = actions.child(reopen_btn);
        }
        let close_btn = dismiss_icon_btn(p, "browser-controlled-dismiss", t!("common.close"), move |app: &mut App| {
            app.workspace_panes.browser.host.dismiss_blocked_guard_notice(tab_id);
        });
        actions = actions.child(close_btn);
        out.push(bar_wrap(
            "browser-controlled-bar",
            p,
            row()
                .role("status").w_full().min_h(36.0).px(12.0).py(8.0).gap(12.0).center_y().fill(p.layer1)
                .child(icon(&ic::WARNING, 14.0).color(p.icon_muted))
                .child(text(notice).font(UI_SMALL).color(p.text).grow(1.0).shrink().min_w(0.0).wrap())
                .child(actions),
        ));
    }

    if let Some((url, count, _armed)) = tab.prompts.popup.blocked() {
        let isolated = tab.preview.is_some() || tab.context.is_isolated();
        // Official's notice (`refusal-bar.tsx`): the opener's origin and the refusal stacked in one
        // cell beside the buttons, the destination on a muted row of its own under all three.
        let opener = match browser_pane::policy::destination_origin(&tab.url) {
            Some(site) if site.starts_with("http://") || site.starts_with("https://") => {
                t!("rune.browser.prompt.popup.fromSite", site = site)
            }
            _ => t!("rune.browser.prompt.popup.fromPage").to_owned(),
        };
        let msg = if count > 1 {
            format!("{} ({count})", t!("rune.browser.prompt.popup.blocked"))
        } else {
            t!("rune.browser.prompt.popup.blocked").to_owned()
        };
        let target = popup_target(p, url, isolated);
        #[allow(deprecated)]
        let open_btn = crate::widgets::button(t!("rune.browser.prompt.popup.open"), ButtonVariant::Neutral)
            .size(rune_kit::ButtonSize::Small)
            .on_press(move |app: &mut App| {
                // `take_blocked_popup_url` enforces the 500 ms activation delay.
                if let Some(url) = app.workspace_panes.browser.host.take_blocked_popup_url(tab_id)
                    && url.len() <= 16_384
                    && browser_pane::policy::destination_origin(&url).is_some()
                    && let Some((driver, ctx)) = app.browser_context_for_opener(tab_id)
                {
                    let sid = app.browser_tab_session(tab_id).map(str::to_owned);
                    app.open_new_browser_tab_with_context(sid.as_deref(), &url, None, true, false, ctx, driver);
                }
            })
            .build(k)
            .key("browser-popup-open");
        let close_btn = dismiss_icon_btn(p, "browser-popup-dismiss", t!("common.close"), move |app: &mut App| {
            app.workspace_panes.browser.host.dismiss_blocked_popup(tab_id);
        });
        let lines = col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .child(text(opener).font(NOTICE).color(p.text).wrap_anywhere())
            .child(text(msg).font(NOTICE).color(p.text).wrap_anywhere());
        out.push(bar_wrap(
            "browser-popup-bar",
            p,
            col()
                .role("status").w_full().px(12.0).py(8.0).fill(p.layer1)
                .child(row().w_full().gap(12.0).center_y().child(lines).child(open_btn).child(close_btn))
                .children(target),
        ));
    }

    if let Some(queued) = tab.prompts.permission.active() {
        let req_id = queued.request.id;
        let agent = queued.agent_driven;
        let trustworthy = browser_pane::prompts::trustworthy_origin(&queued.request.origin)
            && !starts_with_ascii_icase(&queued.request.origin, "oc-preview:");
        // Official `site-permissions.ts:116-120` & `prompts.tsx:522-555`:
        // - `Default` profile (non-agent, non-preview, trustworthy): persistent "Never allow" / "Always allow"
        // - `RemoteServer` (non-agent, non-preview, trustworthy): RAM-only "Block" / "Allow until you quit OpenCode"
        // - Agent, Preview, Artifact, Private, untrustworthy: visit-only "Block" / "Allow this time"
        let keep_profile = !agent && tab.preview.is_none() && tab.context.is_default() && trustworthy;
        let keep_session = !agent
            && tab.preview.is_none()
            && matches!(tab.context, browser_pane::ContextKind::RemoteServer { .. })
            && trustworthy;
        let can_remember = keep_profile || keep_session;
        let waiting = tab.prompts.permission.waiting_count();
        let sentence = permission_sentence(&queued.request.origin, &queued.request.kinds);

        let mut msg_col = col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(2.0)
            .child(text(sentence).font(UI).color(p.text).wrap());
        if agent {
            let driver_copy = match tab.prompts.driver.as_ref() {
                Some(browser_pane::TabDriver::Plugin(name)) => {
                    t!("rune.browser.prompt.perm.plugin", name = name.as_str())
                }
                _ => t!("rune.browser.prompt.perm.agent").to_owned(),
            };
            msg_col = msg_col.child(
                text(driver_copy)
                    .font(UI_MED)
                    .color(p.text)
                    .wrap(),
            );
        }
        msg_col = msg_col.children(waiting_badge(p, waiting));

        #[allow(deprecated)]
        let mut actions = row().gap(4.0).center_y();
        if can_remember {
            let (deny_label, deny_key, rem_label, rem_key) = if keep_profile {
                (t!("rune.browser.prompt.never"), "browser-perm-never", t!("rune.browser.prompt.allowAlways"), "browser-perm-allow-always")
            } else {
                (t!("rune.browser.prompt.block"), "browser-perm-block", t!("rune.browser.prompt.allowSession"), "browser-perm-allow-session")
            };
            actions = actions
                .child(perm_btn(k, deny_label, ButtonVariant::Ghost, deny_key, tab_id, req_id, PermissionDecision::BlockAlways))
                .child(perm_btn(k, t!("rune.browser.prompt.allowOnce"), ButtonVariant::Neutral, "browser-perm-allow-once", tab_id, req_id, PermissionDecision::AllowOnce))
                .child(perm_btn(k, rem_label, ButtonVariant::Contrast, rem_key, tab_id, req_id, PermissionDecision::AllowAlways));
        } else {
            actions = actions
                .child(perm_btn(k, t!("rune.browser.prompt.block"), ButtonVariant::Ghost, "browser-perm-block", tab_id, req_id, PermissionDecision::BlockOnce))
                .child(perm_btn(k, t!("rune.browser.prompt.allowOnce"), ButtonVariant::Contrast, "browser-perm-allow-once", tab_id, req_id, PermissionDecision::AllowOnce));
        }
        actions = actions.child(dismiss_icon_btn(p, "browser-perm-dismiss", t!("rune.browser.prompt.dismiss"), move |app: &mut App| {
            app.workspace_panes.browser.host.answer_permission(tab_id, req_id, PermissionDecision::Dismiss);
        }));

        out.push(bar_wrap(
            "browser-perm-bar",
            p,
            row()
                .role("alertdialog").label_static(t!("rune.browser.prompt.perm.label"))
                .w_full().min_h(40.0).px(12.0).py(8.0).gap(12.0).center_y().fill(p.layer1)
                .child(icon(&ic::GLOBE, 16.0).color(p.icon_muted))
                .child(msg_col)
                .child(actions),
        ));
    }

    out
}

/// Centered in-pane modal (JS dialog or HTTP auth) rendered over the page surface.
pub fn view_modal(s: &App, p: &Pal, tab_id: u64) -> Option<El> {
    let tab = s.workspace_panes.browser.host.tab(tab_id)?;
    let k = &kit(p);
    let ui = s.kernel.slots.get(&BROWSER_PROMPTS);

    if let DialogGate::Open { dialog, queue, repeat, .. } = &tab.prompts.dialog {
        let dialog_id = dialog.id;
        let kind = dialog.kind;
        let leave = kind == DialogKind::Leave;
        let waiting = queue.len();
        let title = if leave {
            t!("rune.browser.prompt.leave.title").to_owned()
        } else {
            prompt_site(&dialog.origin, &tab.url)
        };
        let message = if leave {
            t!("rune.browser.prompt.leave.description").to_owned()
        } else {
            dialog.message.clone()
        };

        let mut body = col()
            .w_full()
            .gap(12.0)
            .child(text(title.clone()).font(UI_MED).color(p.text).wrap());
        if !message.is_empty() {
            if leave {
                body = body.child(text(message).font(crate::widgets::BODY).color(p.muted).wrap());
            } else {
                // Scrollable bounded page text (`prompts.tsx:434`: `max-h-[160px] overflow-y-auto`).
                body = body.child(session_view::scroller::scroller("browser-prompt-msg").build::<App>(
                    p,
                    col().w_full().max_h(160.0),
                    text(message)
                        .font(crate::widgets::BODY)
                        .color(p.text)
                        .wrap_anywhere()
                        .selectable(true)
                        .selection_style(p.field_selection),
                ));
            }
        }
        if kind == DialogKind::Prompt {
            body = body.child(prompt_input(
                &ui.prompt_input, t!("rune.browser.prompt.value"), false,
                |app: &mut App| &mut app.kernel.slots.get_mut(&BROWSER_PROMPTS).prompt_input,
                move |app: &mut App, _: &mut Tx| answer_dialog_if_armed(app, tab_id, dialog_id, true, true),
                k, PROMPT_INPUT_KEY,
            ));
        }

        let mut start = row().gap(8.0).center_y().grow(1.0).shrink().min_w(0.0);
        if *repeat && !leave {
            let checked = ui.stop_dialogs;
            let toggle = row()
                .key(PROMPT_STOP_KEY).role("checkbox").focusable(true).focus_default(p)
                .radius(4.0).label_static(t!("rune.browser.prompt.stop")).gap(8.0).center_y()
                .on_press(|app: &mut App| {
                    let st = app.kernel.slots.get_mut(&BROWSER_PROMPTS);
                    st.stop_dialogs = !st.stop_dialogs;
                })
                .child(
                    el().w(14.0).h(14.0).radius(3.0)
                        .border(1.0, if checked { p.q.submit } else { p.border })
                        .fill(if checked { p.q.submit } else { p.bg_base })
                        .center()
                        .children(checked.then(|| icon(&ic::CHECK_SMALL, 12.0).color(p.q.submit_text))),
                )
                .child(text(t!("rune.browser.prompt.stop")).font(UI_SMALL).color(p.muted).wrap().grow(1.0).shrink().min_w(0.0));
            start = start.child(toggle);
        }
        start = start.children(waiting_badge(p, waiting));

        let mut footer = row().w_full().gap(8.0).pt(4.0).center_y().child(start);
        if kind != DialogKind::Alert {
            let cancel_label = if leave { t!("rune.browser.prompt.leave.stay") } else { t!("rune.browser.prompt.cancel") };
            footer = footer.child(
                crate::widgets::button(cancel_label, ButtonVariant::Ghost)
                    .on_press(move |app: &mut App| answer_dialog_if_armed(app, tab_id, dialog_id, false, false))
                    .build(k)
                    .key(PROMPT_CANCEL_KEY),
            );
        }
        let ok_label = if leave { t!("rune.browser.prompt.leave.leave") } else { t!("rune.browser.prompt.ok") };
        footer = footer.child(
            crate::widgets::button(ok_label, ButtonVariant::Contrast)
                .on_press(move |app: &mut App| answer_dialog_if_armed(app, tab_id, dialog_id, true, kind == DialogKind::Prompt))
                .build(k)
                .key(PROMPT_OK_KEY),
        );
        body = body.child(footer);

        let refocus = match kind {
            DialogKind::Prompt => PROMPT_INPUT_KEY,
            DialogKind::Alert => PROMPT_CARD_KEY,
            DialogKind::Confirm | DialogKind::Leave => PROMPT_CANCEL_KEY,
        };
        return Some(modal_frame(p, tab_id, PROMPT_CARD_KEY, refocus, title, body));
    }

    if let Some(queued) = tab.prompts.auth.active() {
        let auth_id = queued.challenge.id;
        let failed = queued.attempt > 1;
        let waiting = tab.prompts.auth.waiting_count();
        let origin_host = short_host(&queued.challenge.origin);
        let host = if origin_host.is_empty() {
            queued.challenge.host.clone()
        } else {
            origin_host
        };
        let title = t!("rune.browser.prompt.auth.title", host = host);
        let mut body = col()
            .w_full()
            .gap(12.0)
            .child(text(title.clone()).font(UI_MED).color(p.text).wrap());
        if failed {
            body = body.child(
                text(t!("rune.browser.prompt.auth.failed"))
                    .font(crate::widgets::BODY)
                    .color(p.danger)
                    .wrap(),
            );
        }
        if !queued.challenge.realm.is_empty() {
            // First-strong isolates keep RTL realms from reordering surrounding copy (`prompts.tsx:335`).
            let isolated = format!("\u{2068}{}\u{2069}", queued.challenge.realm);
            body = body.child(
                text(t!("rune.browser.prompt.auth.realm", realm = isolated))
                    .font(crate::widgets::BODY)
                    .color(p.muted)
                    .wrap_anywhere(),
            );
        }
        let user_field = prompt_input(
            &ui.auth_user, t!("rune.browser.prompt.auth.username"), false,
            |app: &mut App| &mut app.kernel.slots.get_mut(&BROWSER_PROMPTS).auth_user,
            |_: &mut App, tx: &mut Tx| tx.focus(AUTH_PASS_KEY, true),
            k, AUTH_USER_KEY,
        );
        let pass_field = prompt_input(
            &ui.auth_pass, t!("rune.browser.prompt.auth.password"), true,
            |app: &mut App| &mut app.kernel.slots.get_mut(&BROWSER_PROMPTS).auth_pass,
            move |app: &mut App, _: &mut Tx| answer_auth_if_armed(app, tab_id, auth_id, true),
            k, AUTH_PASS_KEY,
        );
        let start = row().gap(8.0).center_y().grow(1.0).shrink().min_w(0.0).children(waiting_badge(p, waiting));
        let footer = row()
            .w_full().gap(8.0).pt(4.0).center_y()
            .child(start)
            .child(
                crate::widgets::button(t!("rune.browser.prompt.cancel"), ButtonVariant::Ghost)
                    .on_press(move |app: &mut App| answer_auth_if_armed(app, tab_id, auth_id, false))
                    .build(k)
                    .key(AUTH_CANCEL_KEY),
            )
            .child(
                crate::widgets::button(t!("rune.browser.prompt.auth.signIn"), ButtonVariant::Contrast)
                    .on_press(move |app: &mut App| answer_auth_if_armed(app, tab_id, auth_id, true))
                    .build(k)
                    .key(AUTH_SUBMIT_KEY),
            );
        body = body.child(user_field).child(pass_field).child(footer);

        return Some(modal_frame(p, tab_id, AUTH_CARD_KEY, AUTH_USER_KEY, title, body));
    }

    None
}

fn bar_wrap(key: &'static str, p: &Pal, inner: El) -> El {
    col().key(key).w_full().child(inner).child(el().w_full().h(0.5).fill(p.border_muted))
}

fn waiting_badge(p: &Pal, waiting: usize) -> Option<El> {
    (waiting > 0).then(|| text(t!("rune.browser.prompt.waiting", count = waiting)).font(UI_SMALL).color(p.muted))
}

fn prompt_input(
    edit: &rune::TextEdit,
    label: &str,
    secure: bool,
    on_edit: impl Fn(&mut App) -> &mut rune::TextEdit + 'static,
    on_submit: impl Fn(&mut App, &mut Tx) + 'static,
    k: &rune_kit::Kit,
    key: &'static str,
) -> El {
    let input = TextInput::new(edit).large().width(None).placeholder(label.to_owned()).label(label.to_owned());
    let input = if secure { input.secure() } else { input };
    input.on_edit(on_edit).on_submit(on_submit).build(k).key(key)
}

fn answer_dialog_if_armed(app: &mut App, tab_id: u64, dialog_id: u64, accept: bool, read_input: bool) {
    if app.workspace_panes.browser.host.tab(tab_id).is_some_and(|t| t.prompts.dialog.armed()) {
        let st = app.kernel.slots.get(&BROWSER_PROMPTS);
        let val = if read_input { st.prompt_input.text.clone() } else { String::new() };
        let stop = st.stop_dialogs;
        app.workspace_panes.browser.host.answer_dialog(tab_id, dialog_id, accept, val, stop);
    }
}

fn answer_auth_if_armed(app: &mut App, tab_id: u64, auth_id: u64, submit: bool) {
    if app.workspace_panes.browser.host.tab(tab_id).is_some_and(|t| t.prompts.auth.armed()) {
        let creds = submit.then(|| {
            let st = app.kernel.slots.get(&BROWSER_PROMPTS);
            (st.auth_user.text.clone(), st.auth_pass.text.clone())
        });
        clear_auth_fields(app);
        app.workspace_panes.browser.host.answer_auth(tab_id, auth_id, creds);
    }
}

#[allow(deprecated)]
fn perm_btn(
    k: &rune_kit::Kit,
    label: &str,
    variant: ButtonVariant,
    key: &'static str,
    tab_id: u64,
    req_id: u64,
    decision: PermissionDecision,
) -> El {
    crate::widgets::button(label, variant)
        .size(rune_kit::ButtonSize::Small)
        .on_press(move |app: &mut App| {
            if app.workspace_panes.browser.host.tab(tab_id).is_some_and(|t| t.prompts.permission.armed()) {
                app.workspace_panes.browser.host.answer_permission(tab_id, req_id, decision);
            }
        })
        .build(k)
        .key(key)
}

fn dismiss_icon_btn(p: &Pal, key: &'static str, label: &'static str, on_press: impl Fn(&mut App) + 'static) -> El {
    el().key(key)
        .role("button")
        .focusable(true)
        .label_static(label)
        .help(label)
        .size(24.0, 24.0)
        .radius(4.0)
        .center()
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(on_press)
        .child(icon(&ic::XMARK_SMALL, 16.0).color(p.icon_muted))
}

#[inline]
fn starts_with_ascii_icase(s: &str, prefix: &str) -> bool {
    s.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

/// The blocked pop-up's destination row: a web address's host whole, then the rest cut short
/// (`refusal-bar.tsx`'s `hostDisplay`); an isolated tab's or another scheme's address in full
/// (bounded), so the scheme is never hidden.
fn popup_target(p: &Pal, url: &str, isolated: bool) -> Option<El> {
    let web = !isolated
        && (starts_with_ascii_icase(url, "http://") || starts_with_ascii_icase(url, "https://"));
    let row = row().w_full().min_w(0.0).dir(rune::Direction::Ltr);
    if !web {
        let shown = bounded_origin_url(url);
        return (!shown.is_empty()).then(|| {
            row.child(text(shown).font(NOTICE_TARGET).color(p.muted).truncate().grow(1.0).shrink().min_w(0.0))
        });
    }
    let host = short_host(url);
    let after = url.split_once("://").map_or(url, |(_, r)| r);
    let rest = after.find(['/', '?', '#']).map_or("", |i| &after[i..]);
    Some(
        row.child(text(host).font(NOTICE_TARGET).color(p.muted))
            .child(text(rest.to_owned()).font(NOTICE_TARGET).color(p.muted).truncate().shrink().min_w(0.0)),
    )
}

fn modal_frame(
    p: &Pal,
    tab_id: u64,
    key: &'static str,
    refocus_key: &'static str,
    title: String,
    body: El,
) -> El {
    let card = col()
        .key(key)
        .role("alertdialog")
        .focusable(true)
        // The card holds focus for its keys but draws no ring (`prompts.tsx:198` `outline: none`).
        .no_focus_ring()
        .label(title)
        .w_full()
        .max_w(480.0) // dialog-size: ok (in-pane browser prompt card matching upstream #63002 prompts.tsx width: min(100%, 480px))
        .padding(16.0)
        .radius(12.0)
        .fill(p.layer1)
        .elevate(p.overlay)
        .on_key(move |s: &mut App, ev: &KeyEvent, tx: &mut Tx| {
            handle_modal_key(s, tab_id, ev, tx, true)
        })
        .child(body);
    col()
        .key("browser-prompt-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .padding(16.0)
        .fill(p.scrim)
        // Swallow clicks on the dimmed page and keep keyboard focus inside the dialog (`prompts.tsx:174`).
        .on_press(move |_app: &mut App, tx: &mut Tx| {
            if !super::is_modal_key(tx.focused()) {
                tx.focus(refocus_key, false);
            }
        })
        .child(card)
}

/// Full-origin + bounded path display (max 96 chars) for blocked pop-ups from isolated/preview
/// tabs so the user sees the complete scheme, host, and port before clicking Open.
fn bounded_origin_url(url: &str) -> String {
    let mut full = match browser_pane::policy::destination_origin(url) {
        Some(mut o) => {
            let tail = url.get(o.len()..).unwrap_or("");
            if !tail.is_empty() && tail != "/" {
                o.push_str(tail);
            }
            o
        }
        None => url.to_owned(),
    };
    if full.len() > 96 {
        let mut ci = full.char_indices();
        if let Some((idx95, _)) = ci.nth(95)
            && ci.next().is_some()
        {
            full.truncate(idx95);
            full.push('…');
        }
    }
    full
}

/// UTF-8 safe left-elided authority display (up to 64 characters, keeping the registrable tail),
/// with bidi overrides and control characters stripped.
fn short_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.find(['/', '?', '#']).map_or(rest, |i| &rest[..i]);
    let clean = browser_pane::prompts::sanitize_single_line_prompt(authority, 256);
    if clean.len() <= 64 {
        return clean;
    }
    let tail_start = if clean.is_ascii() {
        Some(clean.len() - 63)
    } else {
        let mut rci = clean.char_indices().rev();
        rci.nth(62).and_then(|(idx, _)| rci.nth(1).map(|_| idx))
    };
    let Some(tail_start) = tail_start else {
        return clean;
    };
    let tail = &clean[tail_start..];
    let mut out = String::with_capacity('…'.len_utf8() + tail.len());
    out.push('…');
    out.push_str(tail);
    out
}

/// The site (registrable domain) of the page at `url`, which the passkey notice's import opens on
/// (`model.ts:899-905` `notice.site`): `github.com` for `https://gist.github.com:8443/x`.
fn page_site(url: &str) -> Option<String> {
    let origin = browser_pane::destination_origin(url)?;
    let authority = origin.split_once("://")?.1;
    // A port ends the authority; an IPv6 literal's own colons sit inside its brackets.
    let host = match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => authority,
    };
    browser_pane::cookies::sites::cookie_site(host)
}

fn prompt_site(origin: &str, top_url: &str) -> String {
    if starts_with_ascii_icase(origin, "file:") || starts_with_ascii_icase(origin, "oc-preview:") {
        return t!("rune.browser.prompt.site.file").to_owned();
    }
    let orig = browser_pane::destination_origin(origin);
    let top = browser_pane::destination_origin(top_url);
    let embedded = if orig.is_some() {
        orig != top
    } else {
        // Empty, `about:srcdoc`, `data:`, or `blob:` dialog origins on a web page come from an
        // embedded/sandboxed frame rather than the top-level site (`review-rd-engine.md`).
        top.is_some() || (!origin.is_empty() && origin != top_url)
    };
    if let Some(o) = orig {
        let host = short_host(&o);
        return if embedded {
            t!("rune.browser.prompt.site.embedded", host = host)
        } else {
            t!("rune.browser.prompt.site.web", host = host)
        };
    }
    if embedded {
        t!("rune.browser.prompt.site.embeddedPage").to_owned()
    } else {
        t!("rune.browser.prompt.site.page").to_owned()
    }
}

fn permission_sentence(origin: &str, kinds: &[PermissionKind]) -> String {
    let is_file = starts_with_ascii_icase(origin, "oc-preview:");
    let has_cam = kinds.contains(&PermissionKind::Camera);
    let has_mic = kinds.contains(&PermissionKind::Microphone);
    if is_file {
        if has_cam && has_mic {
            return t!("rune.browser.prompt.perm.file.cameraMicrophone").to_owned();
        }
        return match kinds.first().copied().unwrap_or(PermissionKind::Camera) {
            PermissionKind::Camera => t!("rune.browser.prompt.perm.file.camera"),
            PermissionKind::Microphone => t!("rune.browser.prompt.perm.file.microphone"),
            PermissionKind::Location => t!("rune.browser.prompt.perm.file.location"),
            PermissionKind::Notifications => t!("rune.browser.prompt.perm.file.notifications"),
            PermissionKind::ClipboardRead => t!("rune.browser.prompt.perm.file.clipboard"),
        }
        .to_owned();
    }
    let host = short_host(origin);
    if has_cam && has_mic {
        return t!("rune.browser.prompt.perm.web.cameraMicrophone", host = host);
    }
    match kinds.first().copied().unwrap_or(PermissionKind::Camera) {
        PermissionKind::Camera => t!("rune.browser.prompt.perm.web.camera", host = host),
        PermissionKind::Microphone => t!("rune.browser.prompt.perm.web.microphone", host = host),
        PermissionKind::Location => t!("rune.browser.prompt.perm.web.location", host = host),
        PermissionKind::Notifications => t!("rune.browser.prompt.perm.web.notifications", host = host),
        PermissionKind::ClipboardRead => t!("rune.browser.prompt.perm.web.clipboard", host = host),
    }
}
