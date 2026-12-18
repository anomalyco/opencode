//! Host modal helper dialogs for `Dialog:{Confirm,Alert,Prompt,Select}Async` (contract 1.14),
//! matching official Desktop's `ctx.dialogs.{confirm,alert,prompt,select}`.
//!
//! State lives in an explicit state machine (`PromptDialogState`) stored inside an
//! `opencode_kernel::Slot` registered by `PluginHostFeature` so `struct App` gains zero fields,
//! and renders through `opencode_ui::widgets::sized_modal` with `DialogSize::Normal`.

use std::rc::Rc;

use rune::{Key, KeyEvent, TextEdit, Tx};

use crate::App;

mod machine;
mod model;
mod render;

use machine::{PromptDialogEffect, PromptDialogEvent, PromptDialogSlot, PromptDialogState, step};
use model::{ActivePromptDialogKind, filtered_indices};

pub use model::{
    AlertDialogSpec, ConfirmDialogSpec, PromptDialogRequest, PromptDialogRequestKind, PromptInputSpec, SelectDialogSpec,
    SelectOption,
};
pub(in crate::plugin_host) use render::view as view_impl;

pub fn view(app: &App, p: &crate::palette::Pal, cx: &rune::Cx<App>) -> Vec<rune::El> {
    crate::plugin_host::runtime::engine::ready(app).map_or_else(Vec::new, |e| (e.prompt_view)(app, p, cx))
}

pub const OVERLAY_ID: &str = "plugin.prompt_dialog";
const PROMPT_INPUT_KEY: &str = "plugin-prompt-input";
const SELECT_FILTER_KEY: &str = "plugin-prompt-filter";
const CANCEL_BTN_KEY: &str = "plugin-prompt-cancel";

pub(crate) static PROMPT_DIALOG: opencode_kernel::Slot<PromptDialogSlot> = opencode_kernel::Slot::new();

/// Whether a host prompt/confirm/alert/select dialog is currently open.
pub fn is_open(app: &App) -> bool {
    !matches!(app.kernel.slots.get(&PROMPT_DIALOG).state, PromptDialogState::Closed)
}

fn dispatch(app: &mut App, event: PromptDialogEvent, tx: Option<&mut Tx>) {
    let effects = step(&mut app.kernel.slots.get_mut(&PROMPT_DIALOG).state, event);
    run_effects(app, effects, tx);
}

/// Opens (or queues) a host prompt/confirm/alert/select dialog.
pub fn open(app: &mut App, req: PromptDialogRequest, tx: &mut Tx) {
    crate::plugin_host::requests::close_popover(app, tx);
    let return_focus = tx.focused().map(str::to_owned);
    dispatch(app, PromptDialogEvent::Open { req, return_focus }, Some(tx));
}

/// Dismisses the active host prompt dialog (Escape / backdrop / cancel).
pub fn dismiss(app: &mut App, tx: &mut Tx) {
    if let Some(e) = crate::plugin_host::runtime::engine::ready(app) { (e.prompt_dismiss)(app, tx); }
}

pub(in crate::plugin_host) fn dismiss_impl(app: &mut App, tx: &mut Tx) {
    dispatch(app, PromptDialogEvent::Cancel, Some(tx));
}

/// Cancels any open or queued prompt dialogs owned by `plugin` (plugin stop, reload, or disable).
pub fn cancel_plugin(app: &mut App, plugin: &Rc<str>, tx: Option<&mut Tx>) {
    dispatch(app, PromptDialogEvent::PluginStopped(plugin.clone()), tx);
}

fn run_effects(app: &mut App, effects: Vec<PromptDialogEffect>, mut tx: Option<&mut Tx>) {
    let changed = !effects.is_empty();
    for effect in effects {
        match effect {
            PromptDialogEffect::Resolve { done, value } => done.complete(value),
            PromptDialogEffect::OverlayOpened { return_focus, focus_key } => {
                app.composer.focused = false;
                crate::plugin_host::blur_fields(app);
                opencode_kernel::AppOverlays::on_overlay_opened(app, OVERLAY_ID, return_focus);
                if let Some(key) = focus_key && let Some(t) = tx.as_deref_mut() {
                    t.focus(key, t.focus_visible());
                }
            }
            PromptDialogEffect::OverlayContinued { return_focus, focus_key } => {
                // `OverlayEvent::Escape` pops `OVERLAY_ID` before invoking `dismiss`, so re-push
                // it when a queued dialog immediately takes over.
                if !app.kernel.overlays.contains(OVERLAY_ID) {
                    opencode_kernel::AppOverlays::on_overlay_opened(app, OVERLAY_ID, return_focus);
                }
                if let Some(key) = focus_key && let Some(t) = tx.as_deref_mut() {
                    t.focus(key, t.focus_visible());
                }
            }
            PromptDialogEffect::OverlayClosed => {
                let overlay_effects = app.kernel.step_overlay(opencode_kernel::OverlayEvent::Close(OVERLAY_ID));
                for fx in overlay_effects {
                    if let opencode_kernel::OverlayEffect::Dismissed { restore_focus: Some(focus), .. } = fx
                        && let Some(t) = tx.as_deref_mut()
                    {
                        t.return_focus(focus, t.focus_visible());
                    }
                }
            }
        }
    }
    if changed {
        crate::plugin_host::bump();
        if let Some(t) = tx {
            t.instant();
        }
    }
}

/// Key handler registered with `OverlayDispatcher`.
pub fn key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    crate::plugin_host::runtime::engine::ready(app).is_some_and(|e| (e.prompt_key)(app, ev, tx))
}

pub(in crate::plugin_host) fn key_impl(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let PromptDialogState::Open { active, .. } = &app.kernel.slots.get(&PROMPT_DIALOG).state else {
        return false;
    };
    if app.kernel.overlays.top().is_some_and(|top| top.id != OVERLAY_ID) {
        return false;
    }
    if ev.key == Key::Escape {
        dismiss(app, tx);
        return true;
    }
    let unmodified = !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt;
    let on_cancel = tx.focused() == Some(CANCEL_BTN_KEY);
    match &active.kind {
        ActivePromptDialogKind::Select { spec, filter, .. } => {
            if unmodified && !filter.as_deref().is_some_and(TextEdit::is_composing) {
                let visible = filtered_indices(&spec.options, filter.as_deref());
                match ev.key {
                    Key::Up | Key::Down if !ev.mods.shift => {
                        let delta = if ev.key == Key::Up { -1 } else { 1 };
                        dispatch(app, PromptDialogEvent::MoveSelection(delta), Some(tx));
                        return true;
                    }
                    Key::Enter if !on_cancel => {
                        if !visible.is_empty() {
                            dispatch(app, PromptDialogEvent::Accept, Some(tx));
                        }
                        return true;
                    }
                    _ => {}
                }
            }
            false
        }
        kind => {
            let composing = if let ActivePromptDialogKind::Prompt { input, .. } = kind { input.is_composing() } else { false };
            if unmodified && ev.key == Key::Enter && !on_cancel && !composing {
                dispatch(app, PromptDialogEvent::Accept, Some(tx));
                return true;
            }
            false
        }
    }
}
