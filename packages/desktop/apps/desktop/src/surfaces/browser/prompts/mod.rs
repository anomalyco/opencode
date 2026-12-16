//! In-pane browser overlays and modal key isolation for JS dialogs, permission prompts,
//! HTTP auth challenges, and blocked pop-ups (`packages/gui-plugins/src/browser/{prompts,
//! prompt-keys,page-prompts}.ts`).
//!
//! Drawn natively over `ui.browserSurface` inside `browser::view::surface` so page modals get
//! first-class Rune focus/key isolation without inflating `contract.json` or adding fields to
//! `struct App`.

mod app_link;
mod keys;
mod view;

use std::borrow::Cow;
use std::collections::BTreeMap;

use browser_pane::{DialogKind, PermissionDecision};
use opencode_kernel::{EscapeLayer, Feature, KernelBuilder, OverlayRegistration, Slot};
use rune::{KeyEvent, TextEdit, Tx};

use crate::App;
use crate::panels::SIDE;
use crate::panels::tabs::session_tab_pane;

pub use app_link::app_link_review_bar;
pub use view::{view_bars, view_modal};

pub(super) const PROMPT_CARD_KEY: &str = "browser-prompt-card";
pub(super) const PROMPT_INPUT_KEY: &str = "browser-prompt-input";
pub(super) const PROMPT_STOP_KEY: &str = "browser-prompt-stop";
pub(super) const PROMPT_CANCEL_KEY: &str = "browser-prompt-cancel";
pub(super) const PROMPT_OK_KEY: &str = "browser-prompt-ok";
pub(super) const AUTH_CARD_KEY: &str = "browser-auth-card";
pub(super) const AUTH_USER_KEY: &str = "browser-auth-user";
pub(super) const AUTH_PASS_KEY: &str = "browser-auth-pass";
pub(super) const AUTH_CANCEL_KEY: &str = "browser-auth-cancel";
pub(super) const AUTH_SUBMIT_KEY: &str = "browser-auth-submit";

/// Per-tab UI draft state for an open JavaScript dialog.
#[derive(Default)]
pub(super) struct DialogForm {
    pub(super) id: u64,
    pub(super) input: TextEdit,
    pub(super) stop: bool,
}

/// Per-tab UI draft state for an active HTTP authentication challenge.
#[derive(Default)]
pub(super) struct AuthForm {
    pub(super) id: u64,
    pub(super) user: TextEdit,
    pub(super) pass: TextEdit,
}

/// Per-window UI buffers for browser page prompts and HTTP auth challenges, keyed by `tab_id`
/// so simultaneous Side, Split, and Bottom panes never overwrite or leak each other's inputs.
#[derive(Default)]
pub struct PromptUiState {
    /// Last visible active browser tab id across open panes (re-arms `InputGuard` on reveal/switch).
    pub visible_tab: Option<u64>,
    /// `(tab_id, dialog_id)` currently focused for the active open browser tab.
    pub dialog_target: Option<(u64, u64)>,
    /// `(tab_id, auth_id)` currently focused for the active open browser tab.
    pub auth_target: Option<(u64, u64)>,
    /// `(tab_id, request_id)` for the active site permission bar (`prompts.tsx:467` focus handoff).
    pub perm_target: Option<(u64, u64)>,
    /// Per-tab JS dialog draft buffers and repeat-suppression flags keyed by `tab_id`.
    pub(super) dialogs: BTreeMap<u64, DialogForm>,
    /// Per-tab HTTP auth credential drafts keyed by `tab_id`.
    pub(super) auths: BTreeMap<u64, AuthForm>,
}

impl PromptUiState {
    pub(crate) fn forms_empty(&self) -> bool {
        self.dialogs.is_empty() && self.auths.is_empty()
    }

    /// Whether any stored form belongs to a closed or superseded prompt, or any visible browser
    /// tab (or active prompt target) lacks a matching form entry.
    pub(crate) fn has_unsynced_visible_forms(&self, host: &browser_pane::BrowserHost) -> bool {
        if self.dialog_target.is_some_and(|(tid, did)| self.dialogs.get(&tid).is_none_or(|f| f.id != did))
            || self.auth_target.is_some_and(|(tid, aid)| self.auths.get(&tid).is_none_or(|f| f.id != aid))
        {
            return true;
        }
        if self.dialogs.iter().any(|(&tid, form)| {
            host.tab(tid).and_then(|t| t.prompts.dialog.open()).is_none_or(|d| d.id != form.id)
        }) {
            return true;
        }
        if self.auths.iter().any(|(&tid, form)| {
            host.tab(tid)
                .and_then(|t| t.prompts.auth.active())
                .is_none_or(|c| c.challenge.id != form.id)
        }) {
            return true;
        }
        host.visible_tabs().iter().copied().any(|tid| {
            let Some(t) = host.tab(tid) else { return false };
            t.prompts
                .dialog
                .open()
                .is_some_and(|d| self.dialogs.get(&tid).is_none_or(|f| f.id != d.id))
                || t.prompts
                    .auth
                    .active()
                    .is_some_and(|c| self.auths.get(&tid).is_none_or(|f| f.id != c.challenge.id))
        })
    }
}

/// Returns the routed session's active browser tab id when its pane (Side, Split, or Bottom) is
/// currently open in a wide window.
pub(crate) fn active_open_browser_tab_id(s: &App) -> Option<u64> {
    let (side_open, bottom_open) = (s.side_open(), s.bottom_open());
    if s.narrow() || (!side_open && !bottom_open) {
        return None;
    }
    let sid = s.panel_session_id()?;
    let id = s.active_browser_tab_id()?;
    let side = s.kernel.slots.get(&SIDE);
    let st = side.sessions.get(sid)?;
    let act = st.tab_state.tabs.active.as_deref()?;
    let pane = session_tab_pane(&st.tab_state.tabs, act);
    super::poll::pane_is_open(pane, side_open, bottom_open).then_some(id)
}

/// Returns the canonical Rune element key on the primary visible prompt tab and a tab-suffixed
/// key on secondary simultaneous panes so sibling modal elements never collide.
pub(super) fn pane_modal_key(base: &'static str, tab_id: u64, primary: bool) -> Cow<'static, str> {
    if primary {
        Cow::Borrowed(base)
    } else {
        Cow::Owned(format!("{base}-{tab_id}"))
    }
}

pub static BROWSER_PROMPTS: Slot<PromptUiState> = Slot::new();

pub struct BrowserFeature;

impl Feature<App> for BrowserFeature {
    fn id(&self) -> &'static str {
        "browser-prompts"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&BROWSER_PROMPTS);
        builder.register_slot(&super::extensions::BROWSER_EXTENSIONS);
        // Page JS dialogs and HTTP auth challenges isolate keys inside the MODAL band so shell
        // shortcuts cannot leak behind them (`prompt-keys.ts`).
        builder.register_overlay(
            OverlayRegistration::new("browser-page-prompt")
                .with_key_in(crate::overlays::key_band::MODAL, keys::modal_key),
        );
        builder.register_escape_layer(EscapeLayer::new(
            "browser-page-bar",
            crate::overlays::escape_band::CHROME,
            has_dismissible_bar,
            dismiss_bar,
        ));
        builder.add_visibility("browser.visibility", |s, shown, _| {
            s.on_browser_window_visibility(shown);
        });
    }
}

fn matches_pane_key(key: Option<&str>, bases: &[&str]) -> bool {
    let Some(key) = key else { return false };
    bases.iter().any(|&base| {
        key == base
            || key
                .strip_prefix(base)
                .and_then(|rest| rest.strip_prefix('-'))
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Whether `key` is a control owned by an open in-pane browser modal (primary or tab-suffixed).
pub(super) fn is_modal_key(key: Option<&str>) -> bool {
    matches_pane_key(
        key,
        &[
            PROMPT_CARD_KEY,
            PROMPT_INPUT_KEY,
            PROMPT_STOP_KEY,
            PROMPT_CANCEL_KEY,
            PROMPT_OK_KEY,
            AUTH_CARD_KEY,
            AUTH_USER_KEY,
            AUTH_PASS_KEY,
            AUTH_CANCEL_KEY,
            AUTH_SUBMIT_KEY,
        ],
    )
}

fn is_perm_key(key: Option<&str>) -> bool {
    matches_pane_key(
        key,
        &[
            "browser-perm-never",
            "browser-perm-block",
            "browser-perm-allow-once",
            "browser-perm-allow-always",
            "browser-perm-allow-session",
            "browser-perm-dismiss",
        ],
    )
}

/// Immediately clears credentials for `tab_id` once submitted or cancelled (`prompts.tsx:320`),
/// leaving any other visible pane's auth draft intact.
pub(super) fn clear_auth_for_tab(s: &mut App, tab_id: u64) {
    if s.kernel.slots.untracked(&BROWSER_PROMPTS).auths.contains_key(&tab_id) {
        s.kernel.slots.get_mut(&BROWSER_PROMPTS).auths.remove(&tab_id);
    }
}

fn new_dialog_form(id: u64, kind: DialogKind, default_text: String) -> DialogForm {
    let mut input = TextEdit::new(default_text);
    if kind == DialogKind::Prompt {
        let len = input.text.len();
        input.set_selection(0, len);
    }
    DialogForm { id, input, stop: false }
}

/// Ticks prompt arming/timeout timers, syncs modal `TextEdit` fields, and interrupts DevTools
/// calls blocked behind an open page dialog (`dialog-machine.ts`). Returns `(changed, next_wake)`
/// so the caller arms at most one deduplicated wake across all browser timers.
pub fn poll(
    s: &mut App,
    tx: &mut Tx,
    now: rune::time::Instant,
    engine_ready: bool,
) -> (bool, Option<rune::time::Instant>) {
    let (needs_tick, fast_wake) = rune::Tracked::untracked(&s.workspace_panes.browser)
        .host
        .prompt_tick_or_wake(now);
    let (mut changed, wake) = if needs_tick {
        s.workspace_panes.browser.host.tick_prompts(now)
    } else {
        (false, fast_wake)
    };
    changed |= super::extensions::poll(s, engine_ready);
    sync_ui(s, tx);
    if !s.workspace_panes.browser.devtools.is_empty() {
        let blocked: Vec<u64> = s
            .workspace_panes
            .browser
            .devtools
            .iter()
            .filter(|(_, pending)| {
                !pending.is_dialog
                    && s.workspace_panes
                        .browser
                        .host
                        .tab(pending.tab_id)
                        .is_some_and(|t| t.prompts.dialog.open().is_some())
            })
            .map(|(&req, _)| req)
            .collect();
        for req in blocked {
            if let Some(pending) = s.workspace_panes.browser.devtools.remove(&req) {
                let tab = pending.tab_id;
                let msg = format!(
                    "[browser.dialog_interrupted] A JavaScript dialog opened in tab {tab} while the action was running. Answer or dismiss the dialog before continuing."
                );
                pending.done.complete(rune_psychoscript::Data::Map(std::collections::BTreeMap::from([(
                    "error".to_owned(),
                    rune_psychoscript::Data::String(msg),
                )])));
                changed = true;
            }
        }
    }
    (changed, wake)
}

/// Syncs prompt/auth `TextEdit` state and keyboard focus when the active tab's dialog or auth
/// challenge opens, changes, or closes (`page-prompts.ts:212`).
pub fn sync_ui(s: &mut App, tx: &mut Tx) {
    let tab_id = active_open_browser_tab_id(s);
    let prev_visible = s.kernel.slots.get(&BROWSER_PROMPTS).visible_tab;
    if prev_visible != tab_id {
        s.kernel.slots.get_mut(&BROWSER_PROMPTS).visible_tab = tab_id;
        if let Some(tid) = tab_id {
            s.workspace_panes.browser.host.rearm_tab_prompts(tid);
        }
    }
    let forms_dirty = {
        let host = &rune::Tracked::untracked(&s.workspace_panes.browser).host;
        let (dialog_key, auth_key, perm_key) = match tab_id.and_then(|id| host.tab(id).map(|t| (id, t))) {
            Some((id, t)) => (
                t.prompts.dialog.open().map(|d| (id, d.id)),
                t.prompts.auth.active().map(|c| (id, c.challenge.id)),
                t.prompts.permission.active().map(|q| (id, q.request.id)),
            ),
            None => (None, None, None),
        };
        let ui = s.kernel.slots.untracked(&BROWSER_PROMPTS);
        let active_missing_dialog =
            dialog_key.is_some_and(|(tid, did)| ui.dialogs.get(&tid).is_none_or(|f| f.id != did));
        let active_missing_auth =
            auth_key.is_some_and(|(tid, aid)| ui.auths.get(&tid).is_none_or(|f| f.id != aid));
        let dirty = active_missing_dialog || active_missing_auth || ui.has_unsynced_visible_forms(host);
        if ui.dialog_target == dialog_key && ui.auth_target == auth_key && ui.perm_target == perm_key && !dirty {
            return;
        }
        dirty
    };
    let (dialog_now, auth_now, perm_now) = {
        let host = &rune::Tracked::untracked(&s.workspace_panes.browser).host;
        let tab = tab_id.and_then(|id| host.tab(id).map(|t| (id, t)));
        let dialog_now = tab.and_then(|(id, t)| {
            let d = t.prompts.dialog.open()?;
            Some((id, d.id, d.kind, t.prompts.agent_driven))
        });
        let auth_now = tab.and_then(|(id, t)| {
            let c = t.prompts.auth.active()?;
            Some((id, c.challenge.id, t.prompts.agent_driven))
        });
        let perm_now = tab.and_then(|(id, t)| {
            let q = t.prompts.permission.active()?;
            let trustworthy = browser_pane::prompts::trustworthy_origin(&q.request.origin)
                && !q.request.origin.get(..11).is_some_and(|p| p.eq_ignore_ascii_case("oc-preview:"));
            let keep_profile = !q.agent_driven && t.preview.is_none() && t.context.is_default() && trustworthy;
            Some((id, q.request.id, q.agent_driven, keep_profile))
        });
        (dialog_now, auth_now, perm_now)
    };
    let mut stale_dialogs = Vec::new();
    let mut stale_auths = Vec::new();
    let mut new_dialogs: Vec<(u64, u64, DialogKind, String)> = Vec::new();
    let mut new_auths: Vec<(u64, u64)> = Vec::new();
    if forms_dirty {
        let host = &rune::Tracked::untracked(&s.workspace_panes.browser).host;
        let ui = s.kernel.slots.untracked(&BROWSER_PROMPTS);
        for (&tid, form) in &ui.dialogs {
            if host.tab(tid).and_then(|t| t.prompts.dialog.open()).is_none_or(|d| d.id != form.id) {
                stale_dialogs.push(tid);
            }
        }
        for (&tid, form) in &ui.auths {
            if host.tab(tid).and_then(|t| t.prompts.auth.active()).is_none_or(|c| c.challenge.id != form.id) {
                stale_auths.push(tid);
            }
        }
        for tid in host.visible_tabs().iter().copied().chain(tab_id) {
            let Some(t) = host.tab(tid) else { continue };
            if let Some(d) = t.prompts.dialog.open()
                && ui.dialogs.get(&tid).is_none_or(|f| f.id != d.id)
                && !new_dialogs.iter().any(|(id, ..)| *id == tid)
            {
                new_dialogs.push((tid, d.id, d.kind, d.default_text.clone()));
            }
            if let Some(c) = t.prompts.auth.active()
                && ui.auths.get(&tid).is_none_or(|f| f.id != c.challenge.id)
                && !new_auths.iter().any(|&(id, _)| id == tid)
            {
                new_auths.push((tid, c.challenge.id));
            }
        }
    }
    let in_browser = s.focused_browser_pane(false).is_some()
        || is_modal_key(tx.focused())
        || is_perm_key(tx.focused())
        || tx.focused() == Some("browser-surface");
    let user_elsewhere = s.composer.focused || (tx.focused().is_some() && !in_browser);
    let mut focus_target: Option<&'static str> = None;
    let mut restore_surface = false;
    let has_dialog = dialog_now.is_some();
    let has_auth = auth_now.is_some();

    let ui = s.kernel.slots.get_mut(&BROWSER_PROMPTS);
    for tid in stale_dialogs {
        ui.dialogs.remove(&tid);
    }
    for tid in stale_auths {
        ui.auths.remove(&tid);
    }
    for (tid, did, kind, default_text) in new_dialogs {
        ui.dialogs.insert(tid, new_dialog_form(did, kind, default_text));
    }
    for (tid, aid) in new_auths {
        ui.auths.insert(tid, AuthForm { id: aid, user: TextEdit::default(), pass: TextEdit::default() });
    }
    match dialog_now {
        Some((tid, did, kind, agent)) => {
            if ui.dialog_target != Some((tid, did)) {
                ui.dialog_target = Some((tid, did));
                // Match `page-prompts.ts:212`: take focus when the page had it or a human tab opened it,
                // never auto-focusing Accept (`PROMPT_OK_KEY`) so a held Enter/Space cannot auto-confirm.
                if in_browser || (!agent && !user_elsewhere) {
                    focus_target = Some(match kind {
                        DialogKind::Prompt => PROMPT_INPUT_KEY,
                        DialogKind::Alert => PROMPT_CARD_KEY,
                        DialogKind::Confirm | DialogKind::Leave => PROMPT_CANCEL_KEY,
                    });
                }
            }
        }
        None => {
            if ui.dialog_target.take().is_some() && is_modal_key(tx.focused()) && !has_auth {
                restore_surface = true;
            }
        }
    }
    match auth_now {
        Some((tid, aid, agent)) => {
            if ui.auth_target != Some((tid, aid)) {
                ui.auth_target = Some((tid, aid));
                if !has_dialog && (in_browser || (!agent && !user_elsewhere)) {
                    focus_target = Some(AUTH_USER_KEY);
                }
            }
        }
        None => {
            if ui.auth_target.take().is_some() && is_modal_key(tx.focused()) && !has_dialog {
                restore_surface = true;
            }
        }
    }
    match perm_now {
        Some((tid, pid, agent, keep_profile)) => {
            if ui.perm_target != Some((tid, pid)) {
                ui.perm_target = Some((tid, pid));
                // Match `prompts.tsx:467` & `page-prompts.ts:213` (`bar = page && !agent`): never
                // pull keyboard focus on an agent-driven tab, and only focus the first (deny) button.
                if !agent && !has_dialog && !has_auth && (in_browser || !user_elsewhere) {
                    focus_target = Some(if keep_profile { "browser-perm-never" } else { "browser-perm-block" });
                }
            }
        }
        None => {
            if ui.perm_target.take().is_some() && is_perm_key(tx.focused()) && !has_dialog && !has_auth {
                restore_surface = true;
            }
        }
    }
    if let Some(target) = focus_target {
        tx.focus(target, true);
    } else if restore_surface {
        tx.focus("browser-surface", false);
    }
}

fn has_dismissible_bar(s: &App) -> bool {
    let Some(id) = active_open_browser_tab_id(s) else { return false };
    let Some(t) = s.workspace_panes.browser.host.tab(id) else { return false };
    t.prompts.popup.blocked().is_some() || t.prompts.permission.active().is_some()
}

fn dismiss_bar(s: &mut App, _ev: &KeyEvent, _tx: &mut Tx) {
    let Some(id) = active_open_browser_tab_id(s) else { return };
    if s.workspace_panes.browser.host.dismiss_blocked_popup(id) {
        return;
    }
    if let Some(req_id) = s
        .workspace_panes
        .browser
        .host
        .tab(id)
        .and_then(|t| t.prompts.permission.active().map(|p| p.request.id))
    {
        s.workspace_panes
            .browser
            .host
            .answer_permission(id, req_id, PermissionDecision::Dismiss);
    }
}
