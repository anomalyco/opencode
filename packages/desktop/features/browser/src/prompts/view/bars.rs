//! In-pane notices for blocked actions, pop-ups, and site permission requests.

use browser_pane::{PermissionDecision, PermissionKind};
use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use rune::{El, Tx, col, el, icon, row, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

use super::super::pane_modal_key;
use super::{short_host, starts_with_ascii_icase, waiting_badge};
use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::{UI, UI_MED, UI_SMALL};
use super::super::super::host::BrowserSurfaceHost;
use super::super::super::openers::browser_tab_owner;

/// Official's notice copy (`refusal-bar.tsx`): 13 px regular on 24 px lines.
const NOTICE: rune::TextStyle = rune::TextStyle::new(13.0, 440.0).lh(24.0);
/// The notice's destination row (`text-12-regular`): 12 px on 20 px lines, muted.
const NOTICE_TARGET: rune::TextStyle = rune::TextStyle::new(12.0, 440.0).lh(20.0);

fn on_passkey_import(app: &mut dyn BrowserSurfaceHost, tab_id: u64, tx: &mut Tx) {
    let Some(tab) = app.browser().host.tab(tab_id).filter(|t| t.prompts.blocked_guard_armed()) else {
        return;
    };
    let site = page_site(&tab.url);
    let choose = !tab.prompts.agent_driven;
    app.browser_import_site(site, choose, tab_id, tx);
}

fn on_reopen_controlled(app: &mut dyn BrowserSurfaceHost, tab_id: u64, url: &str) {
    if !app.browser().host.tab(tab_id).is_some_and(|t| t.prompts.blocked_guard_armed()) {
        return;
    }
    if let Some((_, mut ctx)) = app.browser_context_for_opener(tab_id) {
        let proxy_ok = match &mut ctx {
            browser_pane::ContextKind::RemoteServer { server_id, proxy } => {
                *proxy = app.browser().host.remote_proxy(server_id.trim()).cloned();
                proxy.is_some()
            }
            _ => true,
        };
        if proxy_ok && !url.is_empty() && !url.eq_ignore_ascii_case("about:blank") {
            let owner = browser_tab_owner(app, tab_id).map(|(k, s)| (k.clone(), s.to_owned()));
            app.open_new_browser_tab_with_context_for(
                owner.as_ref().map(|(k, _)| k),
                owner.as_ref().map(|(_, s)| s.as_str()),
                url, None, true, false, ctx, None,
            );
            app.browser_mut().host.dismiss_blocked_guard_notice(tab_id);
        }
    }
}

fn on_open_blocked_popup(app: &mut dyn BrowserSurfaceHost, tab_id: u64) {
    // `take_blocked_popup_url` enforces the 500 ms activation delay.
    if let Some(url) = app.browser_mut().host.take_blocked_popup_url(tab_id)
        && url.len() <= 16_384
        && browser_pane::policy::destination_origin(&url).is_some()
        && let Some((driver, ctx)) = app.browser_context_for_opener(tab_id)
    {
        let owner = browser_tab_owner(app, tab_id).map(|(k, s)| (k.clone(), s.to_owned()));
        app.open_new_browser_tab_with_context_for(
            owner.as_ref().map(|(k, _)| k),
            owner.as_ref().map(|(_, s)| s.as_str()),
            &url, None, true, false, ctx, driver,
        );
    }
}

mod ops {
    use browser_pane::PermissionDecision;
    use opencode_ui::palette::Pal;
    use rune::{El, Tx};
    use rune_kit::ButtonVariant;

    use super::{
        BrowserSurfaceHost, dismiss_icon_btn, on_open_blocked_popup, on_passkey_import,
        on_reopen_controlled, perm_btn,
    };

    pub(super) struct PermBtnSpec<'a> {
        pub k: &'a rune_kit::Kit,
        pub label: &'a str,
        pub variant: ButtonVariant,
        pub key: String,
        pub tab_id: u64,
        pub req_id: u64,
        pub decision: PermissionDecision,
    }

    pub(super) trait BarsOps: 'static {
        fn import_btn(&self, k: &rune_kit::Kit, label: &str, key: String, tab_id: u64) -> El;
        fn reopen_btn(&self, k: &rune_kit::Kit, label: &str, key: String, tab_id: u64, url: String) -> El;
        fn dismiss_guard_btn(&self, p: &Pal, key: String, label: &'static str, tab_id: u64) -> El;
        fn popup_open_btn(&self, k: &rune_kit::Kit, label: &str, key: String, tab_id: u64) -> El;
        fn dismiss_popup_btn(&self, p: &Pal, key: String, label: &'static str, tab_id: u64) -> El;
        fn perm_btn(&self, spec: PermBtnSpec<'_>) -> El;
        fn dismiss_perm_btn(&self, p: &Pal, key: String, label: &'static str, tab_id: u64, req_id: u64) -> El;
        fn pair_connect_btn(&self, k: &rune_kit::Kit, label: &str, key: String) -> El;
        fn pair_dismiss_btn(&self, k: &rune_kit::Kit, label: &str, key: String) -> El;
        fn pair_close_btn(&self, p: &Pal, key: String, label: &'static str) -> El;
    }

    const _: Option<&dyn BarsOps> = None;

    impl<H: BrowserSurfaceHost + 'static> BarsOps for H {
        #[allow(deprecated)]
        fn import_btn(&self, k: &rune_kit::Kit, label: &str, key: String, tab_id: u64) -> El {
            opencode_ui::widgets::button(label, ButtonVariant::Neutral)
                .size(rune_kit::ButtonSize::Small)
                // The import opens on the page's site, chosen already only in a tab of the person's;
                // the notice stays until an import brings cookies (`panel.tsx:603-618`).
                .on_press(move |app: &mut H, tx: &mut Tx| on_passkey_import(app, tab_id, tx))
                .build(k)
                .key(key)
        }
        #[allow(deprecated)]
        fn reopen_btn(&self, k: &rune_kit::Kit, label: &str, key: String, tab_id: u64, url: String) -> El {
            opencode_ui::widgets::button(label, ButtonVariant::Neutral)
                .size(rune_kit::ButtonSize::Small)
                .on_press(move |app: &mut H| on_reopen_controlled(app, tab_id, &url))
                .build(k)
                .key(key)
        }
        fn dismiss_guard_btn(&self, p: &Pal, key: String, label: &'static str, tab_id: u64) -> El {
            dismiss_icon_btn(p, key, label, move |app: &mut H| {
                app.browser_mut().host.dismiss_blocked_guard_notice(tab_id);
            })
        }
        #[allow(deprecated)]
        fn popup_open_btn(&self, k: &rune_kit::Kit, label: &str, key: String, tab_id: u64) -> El {
            opencode_ui::widgets::button(label, ButtonVariant::Neutral)
                .size(rune_kit::ButtonSize::Small)
                .on_press(move |app: &mut H| on_open_blocked_popup(app, tab_id))
                .build(k)
                .key(key)
        }
        fn dismiss_popup_btn(&self, p: &Pal, key: String, label: &'static str, tab_id: u64) -> El {
            dismiss_icon_btn(p, key, label, move |app: &mut H| {
                app.browser_mut().host.dismiss_blocked_popup(tab_id);
            })
        }
        fn perm_btn(&self, spec: PermBtnSpec<'_>) -> El {
            perm_btn::<H>(spec.k, spec.label, spec.variant, spec.key, spec.tab_id, spec.req_id, spec.decision)
        }
        fn dismiss_perm_btn(&self, p: &Pal, key: String, label: &'static str, tab_id: u64, req_id: u64) -> El {
            dismiss_icon_btn(p, key, label, move |app: &mut H| {
                app.browser_mut().host.answer_permission(tab_id, req_id, PermissionDecision::Dismiss);
            })
        }
        #[allow(deprecated)]
        fn pair_connect_btn(&self, k: &rune_kit::Kit, label: &str, key: String) -> El {
            opencode_ui::widgets::button(label, ButtonVariant::Contrast)
                .size(rune_kit::ButtonSize::Small)
                .on_press(|app: &mut H| crate::browse::pairing::start_pairing(app))
                .build(k)
                .key(key)
        }
        #[allow(deprecated)]
        fn pair_dismiss_btn(&self, k: &rune_kit::Kit, label: &str, key: String) -> El {
            opencode_ui::widgets::button(label, ButtonVariant::Ghost)
                .size(rune_kit::ButtonSize::Small)
                .on_press(|app: &mut H| crate::browse::pairing::dismiss_pairing(app))
                .build(k)
                .key(key)
        }
        fn pair_close_btn(&self, p: &Pal, key: String, label: &'static str) -> El {
            dismiss_icon_btn(p, key, label, |app: &mut H| {
                crate::browse::pairing::dismiss_pairing(app);
            })
        }
    }
}

/// Top-of-viewport strips (blocked pop-up notice, site permission bar) rendered above the page.
#[inline]
pub fn view_bars<H: BrowserSurfaceHost + 'static>(s: &H, p: &Pal, tab_id: u64) -> Vec<El> {
    view_bars_inner(s, s, p, tab_id)
}

#[inline(never)]
fn view_bars_inner(s: &dyn BrowserSurfaceHost, ops: &dyn ops::BarsOps, p: &Pal, tab_id: u64) -> Vec<El> {
    let Some(tab) = s.browser().host.tab(tab_id) else { return Vec::new() };
    let mut out = Vec::new();
    let k = &kit(p);
    let bar_key = |base: &'static str| pane_modal_key(base, tab_id);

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
            actions = actions.child(ops.import_btn(k, t!("rune.browser.prompt.passkey.import"), bar_key("browser-passkey-import"), tab_id));
        }
        if can_reopen {
            actions = actions.child(ops.reopen_btn(k, t!("rune.browser.prompt.controlled.openNewTab"), bar_key("browser-controlled-open-new"), tab_id, reopen_url));
        }
        let close_btn = ops.dismiss_guard_btn(p, bar_key("browser-controlled-dismiss"), t!("common.close"), tab_id);
        actions = actions.child(close_btn);
        out.push(bar_wrap(
            bar_key("browser-controlled-bar"),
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
        let open_btn = ops.popup_open_btn(k, t!("rune.browser.prompt.popup.open"), bar_key("browser-popup-open"), tab_id);
        let close_btn = ops.dismiss_popup_btn(p, bar_key("browser-popup-dismiss"), t!("common.close"), tab_id);
        let lines = col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .child(text(opener).font(NOTICE).color(p.text).wrap_anywhere())
            .child(text(msg).font(NOTICE).color(p.text).wrap_anywhere());
        out.push(bar_wrap(
            bar_key("browser-popup-bar"),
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
                .child(ops.perm_btn(ops::PermBtnSpec { k, label: deny_label, variant: ButtonVariant::Ghost, key: bar_key(deny_key), tab_id, req_id, decision: PermissionDecision::BlockAlways }))
                .child(ops.perm_btn(ops::PermBtnSpec { k, label: t!("rune.browser.prompt.allowOnce"), variant: ButtonVariant::Neutral, key: bar_key("browser-perm-allow-once"), tab_id, req_id, decision: PermissionDecision::AllowOnce }))
                .child(ops.perm_btn(ops::PermBtnSpec { k, label: rem_label, variant: ButtonVariant::Contrast, key: bar_key(rem_key), tab_id, req_id, decision: PermissionDecision::AllowAlways }));
        } else {
            actions = actions
                .child(ops.perm_btn(ops::PermBtnSpec { k, label: t!("rune.browser.prompt.block"), variant: ButtonVariant::Ghost, key: bar_key("browser-perm-block"), tab_id, req_id, decision: PermissionDecision::BlockOnce }))
                .child(ops.perm_btn(ops::PermBtnSpec { k, label: t!("rune.browser.prompt.allowOnce"), variant: ButtonVariant::Contrast, key: bar_key("browser-perm-allow-once"), tab_id, req_id, decision: PermissionDecision::AllowOnce }));
        }
        actions = actions.child(ops.dismiss_perm_btn(p, bar_key("browser-perm-dismiss"), t!("rune.browser.prompt.dismiss"), tab_id, req_id));

        out.push(bar_wrap(
            bar_key("browser-perm-bar"),
            p,
            row()
                .role("alertdialog").label_static(t!("rune.browser.prompt.perm.label"))
                .w_full().min_h(40.0).px(12.0).py(8.0).gap(12.0).center_y().fill(p.layer1)
                .child(icon(&ic::GLOBE, 16.0).color(p.icon_muted))
                .child(msg_col)
                .child(actions),
        ));
    }

    // Strictly one user banner at a time: never stack the pairing offer over the cookie-import
    // banner (`!welcomed`), an active cookie import, a refusal/error notice, or any prompt bar.
    if out.is_empty()
        && tab.refusal.is_none()
        && tab.load_error.is_none()
        && let Some(pair_bar) = pairing_bar(s, ops, p, k, tab_id)
    {
        out.push(pair_bar);
    }

    out
}

/// 20×20 OpenCode monolith badge matching the OpenCode Browse extension icon
/// (`anomalyco/browse/public/icons/logo.svg`, `#131010` tile + white mark) and the cookie-import
/// banner's 20×20 browser icon slot (`plugins/browser/signins.js`).
fn opencode_badge(p: &Pal) -> El {
    el().size(20.0, 20.0)
        .radius(4.0)
        .fill(rune::Color::srgb(0x131010))
        .border(0.5, p.border_muted)
        .center()
        .a11y_hidden()
        .child(icon(&opencode_ui::widgets::OPENCODE_LOGO, 14.0).color(rune::Color::WHITE))
}

fn pairing_bar(
    s: &dyn BrowserSurfaceHost,
    ops: &dyn ops::BarsOps,
    p: &Pal,
    k: &rune_kit::Kit,
    tab_id: u64,
) -> Option<El> {
    use crate::browse::PairingState;
    let pairing = &s.prompts().pairing;
    if !pairing.gate.allows_pairing_bar(&pairing.state) || !s.browser().cookies.is_idle() {
        return None;
    }
    let state = &pairing.state;
    let bar_key = |base: &'static str| pane_modal_key(base, tab_id);
    let (msg, actions) = match state {
        PairingState::Offer { browser_name, .. } => (
            match browser_name {
                Some(name) => t!("rune.browser.pairing.offerNamed", browser = *name),
                None => t!("rune.browser.pairing.offer").to_owned(),
            },
            row()
                .gap(4.0)
                .center_y()
                .child(ops.pair_dismiss_btn(k, t!("rune.browser.prompt.dismiss"), bar_key("browser-pairing-dismiss")))
                .child(ops.pair_connect_btn(k, t!("rune.browser.pairing.connect"), bar_key("browser-pairing-connect"))),
        ),
        PairingState::Pairing { .. } => (
            t!("rune.browser.pairing.waiting").to_owned(),
            row()
                .gap(4.0)
                .center_y()
                .child(ops.pair_dismiss_btn(k, t!("rune.browser.prompt.dismiss"), bar_key("browser-pairing-dismiss"))),
        ),
        PairingState::Connected { .. } => (
            t!("rune.browser.pairing.connected").to_owned(),
            row()
                .gap(4.0)
                .center_y()
                .child(ops.pair_close_btn(p, bar_key("browser-pairing-close"), t!("common.close"))),
        ),
        PairingState::Failed { .. } => (
            t!("rune.browser.pairing.failed").to_owned(),
            row()
                .gap(4.0)
                .center_y()
                .child(ops.pair_dismiss_btn(k, t!("rune.browser.prompt.dismiss"), bar_key("browser-pairing-dismiss")))
                .child(ops.pair_connect_btn(k, t!("rune.browser.pairing.retry"), bar_key("browser-pairing-retry"))),
        ),
        PairingState::Hidden
        | PairingState::Checking { .. }
        | PairingState::RetryCheck { .. }
        | PairingState::Dismissed => return None,
    };
    Some(bar_wrap(
        bar_key("browser-pairing-bar"),
        p,
        row()
            .role("status")
            .w_full()
            .min_h(44.0)
            .px(12.0)
            .py(8.0)
            .gap(12.0)
            .center_y()
            .fill(p.layer1)
            .child(opencode_badge(p))
            .child(text(msg).font(UI_SMALL).color(p.text).grow(1.0).shrink().min_w(0.0).wrap())
            .child(actions),
    ))
}

fn bar_wrap(key: String, p: &Pal, inner: El) -> El {
    col().key(key).w_full().child(inner).child(el().w_full().h(0.5).fill(p.border_muted))
}

#[allow(deprecated)]
fn perm_btn<H: BrowserSurfaceHost + 'static>(
    k: &rune_kit::Kit,
    label: &str,
    variant: ButtonVariant,
    key: String,
    tab_id: u64,
    req_id: u64,
    decision: PermissionDecision,
) -> El {
    opencode_ui::widgets::button(label, variant)
        .size(rune_kit::ButtonSize::Small)
        .on_press(move |app: &mut H| {
            if app.browser().host.tab(tab_id).is_some_and(|t| t.prompts.permission.armed()) {
                app.browser_mut().host.answer_permission(tab_id, req_id, decision);
            }
        })
        .build(k)
        .key(key)
}

fn dismiss_icon_btn<H: 'static>(p: &Pal, key: String, label: &'static str, on_press: impl Fn(&mut H) + 'static) -> El {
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
        .on_press(on_press)
        .child(icon(&ic::XMARK_SMALL, 16.0).color(p.icon_muted))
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
