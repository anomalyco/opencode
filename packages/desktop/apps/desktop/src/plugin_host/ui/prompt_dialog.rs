//! Host modal helper dialogs for `Dialog:{Confirm,Alert,Prompt,Select}Async` (contract 1.14),
//! matching official Desktop's `ctx.dialogs.{confirm,alert,prompt,select}`.
//!
//! State lives in an explicit state machine (`PromptDialogState`) stored inside an
//! `opencode_kernel::Slot` registered by `PluginHostFeature` so `struct App` gains zero fields,
//! and renders through `opencode_ui::widgets::sized_modal` with `DialogSize::Normal`.

use std::collections::VecDeque;
use std::rc::Rc;

use opencode_ui::dialog::DialogSize;
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::widgets::{BODY, Fit, button, dialog_window, sized_modal};
use rune::{Cx, El, Key, KeyEvent, TextEdit, TextStyle, Tx, col, el, row, spacer, text};
use rune_kit::{ButtonVariant, TextInput};
use rune_psychoscript::{Completer, Data};

use crate::App;

pub const OVERLAY_ID: &str = "plugin.prompt_dialog";
const PROMPT_INPUT_KEY: &str = "plugin-prompt-input";
const SELECT_FILTER_KEY: &str = "plugin-prompt-filter";
const CANCEL_BTN_KEY: &str = "plugin-prompt-cancel";

const DIALOG_TITLE: TextStyle = TextStyle::new(15.0, 530.0).lh(20.0).tracking(-0.13);
const OPTION_LABEL: TextStyle = TextStyle::new(13.0, 500.0).lh(18.0);
const OPTION_DESC: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const GROUP_LABEL: TextStyle = TextStyle::new(11.0, 530.0).lh(14.0).tracking(0.05);

pub(crate) static PROMPT_DIALOG: opencode_kernel::Slot<PromptDialogSlot> = opencode_kernel::Slot::new();

/// Whether a host prompt/confirm/alert/select dialog is currently open.
pub fn is_open(app: &App) -> bool {
    !matches!(app.kernel.slots.get(&PROMPT_DIALOG).state, PromptDialogState::Closed)
}

/// One option in `Dialog:SelectAsync`.
#[derive(Clone, Debug)]
pub struct SelectOption {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
    pub group: Option<String>,
}

/// Request queued by `Dialog:{Confirm,Alert,Prompt,Select}Async`.
pub enum PromptDialogRequest {
    Confirm {
        plugin: Rc<str>,
        title: String,
        body: Option<String>,
        confirm_label: String,
        cancel_label: String,
        destructive: bool,
        done: Completer,
    },
    Alert {
        plugin: Rc<str>,
        title: String,
        body: Option<String>,
        ok_label: String,
        done: Completer,
    },
    Prompt {
        plugin: Rc<str>,
        title: String,
        body: Option<String>,
        initial: String,
        placeholder: String,
        confirm_label: String,
        cancel_label: String,
        secret: bool,
        done: Completer,
    },
    Select {
        plugin: Rc<str>,
        title: String,
        body: Option<String>,
        options: Vec<SelectOption>,
        initial_value: Option<String>,
        placeholder: Option<String>,
        done: Completer,
    },
}

impl PromptDialogRequest {
    fn plugin(&self) -> &Rc<str> {
        match self {
            Self::Confirm { plugin, .. }
            | Self::Alert { plugin, .. }
            | Self::Prompt { plugin, .. }
            | Self::Select { plugin, .. } => plugin,
        }
    }

    fn cancel_resolution(self) -> (Completer, Data) {
        match self {
            Self::Confirm { done, .. } => (done, Data::Bool(false)),
            Self::Alert { done, .. } | Self::Prompt { done, .. } | Self::Select { done, .. } => (done, Data::Nil),
        }
    }

    /// Resolves this request with its cancelled/dismissed value without opening a modal.
    pub fn cancel(self) {
        let (done, value) = self.cancel_resolution();
        done.complete(value);
    }

    fn into_active(self) -> ActivePromptDialog {
        match self {
            Self::Confirm { plugin, title, body, confirm_label, cancel_label, destructive, done } => {
                ActivePromptDialog::Confirm { plugin, title, body, confirm_label, cancel_label, destructive, done }
            }
            Self::Alert { plugin, title, body, ok_label, done } => {
                ActivePromptDialog::Alert { plugin, title, body, ok_label, done }
            }
            Self::Prompt { plugin, title, body, initial, placeholder, confirm_label, cancel_label, secret, done } => {
                let mut input = TextEdit::new(&initial);
                input.focused = true;
                ActivePromptDialog::Prompt { plugin, title, body, placeholder, confirm_label, cancel_label, secret, input: Box::new(input), done }
            }
            Self::Select { plugin, title, body, options, initial_value, placeholder, done } => {
                let selected = initial_value
                    .as_deref()
                    .and_then(|v| options.iter().position(|o| o.value == v))
                    .unwrap_or(0);
                let filter = placeholder.as_ref().map(|_| {
                    let mut ed = TextEdit::default();
                    ed.focused = true;
                    Box::new(ed)
                });
                ActivePromptDialog::Select { plugin, title, body, options, selected, placeholder, filter, done }
            }
        }
    }
}

/// The currently visible modal dialog payload.
pub enum ActivePromptDialog {
    Confirm {
        plugin: Rc<str>,
        title: String,
        body: Option<String>,
        confirm_label: String,
        cancel_label: String,
        destructive: bool,
        done: Completer,
    },
    Alert {
        plugin: Rc<str>,
        title: String,
        body: Option<String>,
        ok_label: String,
        done: Completer,
    },
    Prompt {
        plugin: Rc<str>,
        title: String,
        body: Option<String>,
        placeholder: String,
        confirm_label: String,
        cancel_label: String,
        secret: bool,
        input: Box<TextEdit>,
        done: Completer,
    },
    Select {
        plugin: Rc<str>,
        title: String,
        body: Option<String>,
        options: Vec<SelectOption>,
        selected: usize,
        placeholder: Option<String>,
        filter: Option<Box<TextEdit>>,
        done: Completer,
    },
}

fn filtered_indices(options: &[SelectOption], filter: Option<&TextEdit>) -> Vec<usize> {
    let query = filter.map(|f| f.text.trim().to_ascii_lowercase()).unwrap_or_default();
    if query.is_empty() {
        return (0..options.len()).collect();
    }
    options
        .iter()
        .enumerate()
        .filter(|(_, o)| {
            o.label.to_ascii_lowercase().contains(&query)
                || o.value.to_ascii_lowercase().contains(&query)
                || o.description.as_deref().is_some_and(|d| d.to_ascii_lowercase().contains(&query))
                || o.group.as_deref().is_some_and(|g| g.to_ascii_lowercase().contains(&query))
        })
        .map(|(i, _)| i)
        .collect()
}

impl ActivePromptDialog {
    fn plugin(&self) -> &Rc<str> {
        match self {
            Self::Confirm { plugin, .. }
            | Self::Alert { plugin, .. }
            | Self::Prompt { plugin, .. }
            | Self::Select { plugin, .. } => plugin,
        }
    }

    fn focus_key(&self) -> Option<&'static str> {
        match self {
            Self::Prompt { .. } => Some(PROMPT_INPUT_KEY),
            Self::Select { filter: Some(_), .. } => Some(SELECT_FILTER_KEY),
            _ => None,
        }
    }

    fn cancel_resolution(self) -> (Completer, Data) {
        match self {
            Self::Confirm { done, .. } => (done, Data::Bool(false)),
            Self::Alert { done, .. } | Self::Prompt { done, .. } | Self::Select { done, .. } => (done, Data::Nil),
        }
    }

    fn accept_resolution(self) -> (Completer, Data) {
        match self {
            Self::Confirm { done, .. } => (done, Data::Bool(true)),
            Self::Alert { done, .. } => (done, Data::Nil),
            Self::Prompt { input, done, .. } => (done, Data::String(input.text.clone())),
            Self::Select { options, selected, filter, done, .. } => {
                let visible = filtered_indices(&options, filter.as_deref());
                let idx = if visible.contains(&selected) {
                    Some(selected)
                } else {
                    visible.first().copied()
                };
                let value = idx
                    .and_then(|i| options.get(i))
                    .map_or(Data::Nil, |o| Data::String(o.value.clone()));
                (done, value)
            }
        }
    }
}

/// Explicit state machine for host prompt/confirm/alert/select modals.
/// `queue` and `return_focus` exist only while `Open`, so `Closed` can never hold queued dialogs.
#[derive(Default)]
pub enum PromptDialogState {
    #[default]
    Closed,
    Open {
        active: ActivePromptDialog,
        queue: VecDeque<PromptDialogRequest>,
        return_focus: Option<String>,
    },
}

#[derive(Default)]
pub struct PromptDialogSlot {
    pub state: PromptDialogState,
    /// Scratch field returned by `TextInput::on_edit` only if a late input event arrives after close.
    scratch: TextEdit,
}

impl Drop for PromptDialogSlot {
    fn drop(&mut self) {
        if let PromptDialogState::Open { active, mut queue, .. } = std::mem::take(&mut self.state) {
            let (done, val) = active.cancel_resolution();
            done.complete(val);
            while let Some(req) = queue.pop_front() {
                req.cancel();
            }
        }
    }
}

pub enum PromptDialogEvent {
    Open { req: PromptDialogRequest, return_focus: Option<String> },
    Accept,
    Cancel,
    MoveSelection(i32),
    ChooseIndex(usize),
    PluginStopped(Rc<str>),
}

pub enum PromptDialogEffect {
    Resolve { done: Completer, value: Data },
    OverlayOpened { return_focus: Option<String>, focus_key: Option<&'static str> },
    OverlayContinued { return_focus: Option<String>, focus_key: Option<&'static str> },
    OverlayClosed,
}

/// Pure transition function for `PromptDialogState`.
pub fn step(state: &mut PromptDialogState, event: PromptDialogEvent) -> Vec<PromptDialogEffect> {
    let mut effects = Vec::new();
    match event {
        PromptDialogEvent::Open { req, return_focus } => match state {
            PromptDialogState::Closed => {
                let active = req.into_active();
                let focus_key = active.focus_key();
                *state = PromptDialogState::Open {
                    active,
                    queue: VecDeque::new(),
                    return_focus: return_focus.clone(),
                };
                effects.push(PromptDialogEffect::OverlayOpened { return_focus, focus_key });
            }
            PromptDialogState::Open { queue, .. } => {
                queue.push_back(req);
            }
        },
        PromptDialogEvent::Accept => {
            if let PromptDialogState::Open { active: ActivePromptDialog::Select { options, filter, .. }, .. } = state
                && filtered_indices(options, filter.as_deref()).is_empty()
            {
                return effects;
            }
            if let PromptDialogState::Open { active, queue, return_focus } = std::mem::take(state) {
                let (done, value) = active.accept_resolution();
                effects.push(PromptDialogEffect::Resolve { done, value });
                advance_or_close(state, queue, return_focus, &mut effects);
            }
        }
        PromptDialogEvent::Cancel => {
            if let PromptDialogState::Open { active, queue, return_focus } = std::mem::take(state) {
                let (done, value) = active.cancel_resolution();
                effects.push(PromptDialogEffect::Resolve { done, value });
                advance_or_close(state, queue, return_focus, &mut effects);
            }
        }
        PromptDialogEvent::MoveSelection(delta) => {
            if let PromptDialogState::Open { active: ActivePromptDialog::Select { options, selected, filter, .. }, .. } = state {
                let visible = filtered_indices(options, filter.as_deref());
                if !visible.is_empty() {
                    match visible.iter().position(|&i| i == *selected) {
                        Some(pos) => {
                            let next_pos = (pos as i32 + delta).rem_euclid(visible.len() as i32) as usize;
                            *selected = visible[next_pos];
                        }
                        None => {
                            *selected = if delta >= 0 { visible[0] } else { visible[visible.len() - 1] };
                        }
                    }
                }
            }
        }
        PromptDialogEvent::ChooseIndex(idx) => {
            if matches!(state, PromptDialogState::Open { active: ActivePromptDialog::Select { .. }, .. }) {
                let PromptDialogState::Open { active: ActivePromptDialog::Select { options, done, .. }, queue, return_focus } =
                    std::mem::take(state)
                else {
                    return effects;
                };
                let value = options.get(idx).map_or(Data::Nil, |o| Data::String(o.value.clone()));
                effects.push(PromptDialogEffect::Resolve { done, value });
                advance_or_close(state, queue, return_focus, &mut effects);
            }
        }
        PromptDialogEvent::PluginStopped(plugin) => {
            let PromptDialogState::Open { active, mut queue, return_focus } = std::mem::take(state) else {
                return effects;
            };
            let mut kept = VecDeque::with_capacity(queue.len());
            while let Some(req) = queue.pop_front() {
                if *req.plugin() == plugin {
                    let (done, value) = req.cancel_resolution();
                    effects.push(PromptDialogEffect::Resolve { done, value });
                } else {
                    kept.push_back(req);
                }
            }
            if *active.plugin() == plugin {
                let (done, value) = active.cancel_resolution();
                effects.push(PromptDialogEffect::Resolve { done, value });
                advance_or_close(state, kept, return_focus, &mut effects);
            } else {
                *state = PromptDialogState::Open { active, queue: kept, return_focus };
            }
        }
    }
    effects
}

fn advance_or_close(
    state: &mut PromptDialogState,
    mut queue: VecDeque<PromptDialogRequest>,
    return_focus: Option<String>,
    effects: &mut Vec<PromptDialogEffect>,
) {
    if let Some(next) = queue.pop_front() {
        let active = next.into_active();
        let focus_key = active.focus_key();
        *state = PromptDialogState::Open { active, queue, return_focus: return_focus.clone() };
        effects.push(PromptDialogEffect::OverlayContinued { return_focus, focus_key });
    } else {
        *state = PromptDialogState::Closed;
        effects.push(PromptDialogEffect::OverlayClosed);
    }
}

/// Opens (or queues) a host prompt/confirm/alert/select dialog.
pub fn open(app: &mut App, req: PromptDialogRequest, tx: &mut Tx) {
    crate::plugin_host::requests::close_popover(app, tx);
    let return_focus = tx.focused().map(str::to_owned);
    let effects = step(&mut app.kernel.slots.get_mut(&PROMPT_DIALOG).state, PromptDialogEvent::Open { req, return_focus });
    run_effects(app, effects, Some(tx));
}

/// Dismisses the active host prompt dialog (Escape / backdrop / cancel).
pub fn dismiss(app: &mut App, tx: &mut Tx) {
    let effects = step(&mut app.kernel.slots.get_mut(&PROMPT_DIALOG).state, PromptDialogEvent::Cancel);
    run_effects(app, effects, Some(tx));
}

/// Cancels any open or queued prompt dialogs owned by `plugin` (plugin stop, reload, or disable).
pub fn cancel_plugin(app: &mut App, plugin: &Rc<str>, tx: Option<&mut Tx>) {
    let effects = step(&mut app.kernel.slots.get_mut(&PROMPT_DIALOG).state, PromptDialogEvent::PluginStopped(plugin.clone()));
    run_effects(app, effects, tx);
}

fn run_effects(app: &mut App, effects: Vec<PromptDialogEffect>, mut tx: Option<&mut Tx>) {
    let mut changed = false;
    for effect in effects {
        match effect {
            PromptDialogEffect::Resolve { done, value } => {
                done.complete(value);
                changed = true;
            }
            PromptDialogEffect::OverlayOpened { return_focus, focus_key } => {
                app.composer.focused = false;
                crate::plugin_host::blur_fields(app);
                opencode_kernel::AppOverlays::on_overlay_opened(app, OVERLAY_ID, return_focus);
                if let Some(key) = focus_key && let Some(t) = tx.as_deref_mut() {
                    t.focus(key, t.focus_visible());
                }
                changed = true;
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
                changed = true;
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
                changed = true;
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

fn step_tx(app: &mut App, event: PromptDialogEvent, tx: &mut Tx) {
    let effects = step(&mut app.kernel.slots.get_mut(&PROMPT_DIALOG).state, event);
    run_effects(app, effects, Some(tx));
}

/// Key handler registered with `OverlayDispatcher`.
pub fn key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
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
    match active {
        ActivePromptDialog::Confirm { .. } | ActivePromptDialog::Alert { .. } => {
            if unmodified && ev.key == Key::Enter && !on_cancel {
                step_tx(app, PromptDialogEvent::Accept, tx);
                return true;
            }
            false
        }
        ActivePromptDialog::Prompt { input, .. } => {
            if unmodified && ev.key == Key::Enter && !on_cancel && !input.is_composing() {
                step_tx(app, PromptDialogEvent::Accept, tx);
                return true;
            }
            false
        }
        ActivePromptDialog::Select { options, filter, .. } => {
            if unmodified && !filter.as_deref().is_some_and(TextEdit::is_composing) {
                let visible = filtered_indices(options, filter.as_deref());
                match ev.key {
                    Key::Up if !ev.mods.shift => {
                        step_tx(app, PromptDialogEvent::MoveSelection(-1), tx);
                        return true;
                    }
                    Key::Down if !ev.mods.shift => {
                        step_tx(app, PromptDialogEvent::MoveSelection(1), tx);
                        return true;
                    }
                    Key::Enter if !on_cancel => {
                        if !visible.is_empty() {
                            step_tx(app, PromptDialogEvent::Accept, tx);
                        }
                        return true;
                    }
                    _ => {}
                }
            }
            false
        }
    }
}

/// Renders the active host prompt dialog using `DialogSize::Normal`.
pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let PromptDialogState::Open { active, .. } = &s.kernel.slots.get(&PROMPT_DIALOG).state else {
        return Vec::new();
    };
    let k = kit(p);
    let card = match active {
        ActivePromptDialog::Confirm { title, body, confirm_label, cancel_label, destructive, .. } => {
            let cancel = button(cancel_label.clone(), ButtonVariant::Ghost)
                .on_press_tx(|s: &mut App, tx: &mut Tx| dismiss(s, tx))
                .build(k)
                .key(CANCEL_BTN_KEY);
            let variant = if *destructive { ButtonVariant::Danger } else { ButtonVariant::Contrast };
            let confirm = button(confirm_label.clone(), variant)
                .on_press_tx(|s: &mut App, tx: &mut Tx| step_tx(s, PromptDialogEvent::Accept, tx))
                .build(k)
                .key("plugin-prompt-confirm")
                .autofocus();
            let footer = row().key("plugin-prompt-footer").w_full().padding(16.0).gap(8.0).child(spacer()).child(cancel).child(confirm);
            shell_card(p, title, body.as_deref(), vec![footer])
        }
        ActivePromptDialog::Alert { title, body, ok_label, .. } => {
            let ok = button(ok_label.clone(), ButtonVariant::Contrast)
                .on_press_tx(|s: &mut App, tx: &mut Tx| step_tx(s, PromptDialogEvent::Accept, tx))
                .build(k)
                .key("plugin-prompt-ok")
                .autofocus();
            let footer = row().key("plugin-prompt-footer").w_full().padding(16.0).gap(8.0).child(spacer()).child(ok);
            shell_card(p, title, body.as_deref(), vec![footer])
        }
        ActivePromptDialog::Prompt { title, body, placeholder, confirm_label, cancel_label, secret, input, .. } => {
            let mut input_builder = TextInput::new(input)
                .large()
                .width(None)
                .placeholder(placeholder.clone())
                .label(title.clone())
                .on_edit(|s: &mut App| {
                    let slot = s.kernel.slots.get_mut(&PROMPT_DIALOG);
                    match &mut slot.state {
                        PromptDialogState::Open { active: ActivePromptDialog::Prompt { input, .. }, .. } => input.as_mut(),
                        _ => &mut slot.scratch,
                    }
                })
                .on_submit(|s: &mut App, tx: &mut Tx| step_tx(s, PromptDialogEvent::Accept, tx));
            if *secret {
                input_builder = input_builder.secure().dir(rune::Direction::Ltr);
            }
            let field = input_builder.build(k).key(PROMPT_INPUT_KEY).autofocus();
            let cancel = button(cancel_label.clone(), ButtonVariant::Ghost)
                .on_press_tx(|s: &mut App, tx: &mut Tx| dismiss(s, tx))
                .build(k)
                .key(CANCEL_BTN_KEY);
            let confirm = button(confirm_label.clone(), ButtonVariant::Contrast)
                .on_press_tx(|s: &mut App, tx: &mut Tx| step_tx(s, PromptDialogEvent::Accept, tx))
                .build(k)
                .key("plugin-prompt-confirm");
            let field_wrap = col().key("plugin-prompt-field-wrap").w_full().px(16.0).pt(4.0).pb(4.0).child(field);
            let footer = row().key("plugin-prompt-footer").w_full().padding(16.0).gap(8.0).child(spacer()).child(cancel).child(confirm);
            shell_card(p, title, body.as_deref(), vec![field_wrap, footer])
        }
        ActivePromptDialog::Select { title, body, options, selected, placeholder, filter, .. } => {
            let visible = filtered_indices(options, filter.as_deref());
            let active_idx = if visible.contains(selected) { Some(*selected) } else { visible.first().copied() };
            let mut list = col().key("plugin-prompt-options").w_full().gap(2.0);
            let mut last_group: Option<&str> = None;
            for idx in visible.iter().copied() {
                let opt = &options[idx];
                let grp = opt.group.as_deref().filter(|g| !g.is_empty());
                if grp != last_group {
                    last_group = grp;
                    if let Some(g) = grp {
                        list = list.child(
                            row()
                                .key(format!("plugin-prompt-grp-{idx}"))
                                .w_full()
                                .px(10.0)
                                .pt(8.0)
                                .pb(2.0)
                                .child(text(g.to_owned()).font(GROUP_LABEL).color(p.faint)),
                        );
                    }
                }
                let is_selected = Some(idx) == active_idx;
                let mut item = col()
                    .key(format!("plugin-prompt-opt-{idx}"))
                    .role("option")
                    .label(opt.label.clone())
                    .w_full()
                    .px(10.0)
                    .py(8.0)
                    .gap(2.0)
                    .radius(6.0)
                    .hover(p.hover)
                    .press(p.pressed)
                    .on_press_tx(move |s: &mut App, tx: &mut Tx| step_tx(s, PromptDialogEvent::ChooseIndex(idx), tx))
                    .child(text(opt.label.clone()).font(OPTION_LABEL).color(p.text).w_full());
                if is_selected {
                    item = item.fill(p.row_active);
                }
                if let Some(desc) = opt.description.as_ref().filter(|d| !d.is_empty()) {
                    item = item.child(text(desc.clone()).font(OPTION_DESC).color(p.muted).wrap().w_full());
                }
                list = list.child(item);
            }
            let scroll = session_view::scroller::scroller("plugin-prompt-select-scroll")
                .build::<App>(p, col().w_full().max_h(220.0).px(12.0), list);
            let cancel = button(opencode_i18n::t!("common.cancel").to_owned(), ButtonVariant::Ghost)
                .on_press_tx(|s: &mut App, tx: &mut Tx| dismiss(s, tx))
                .build(k)
                .key(CANCEL_BTN_KEY);
            let confirm = button(opencode_i18n::t!("common.ok").to_owned(), ButtonVariant::Contrast)
                .disabled(visible.is_empty())
                .on_press_tx(|s: &mut App, tx: &mut Tx| step_tx(s, PromptDialogEvent::Accept, tx))
                .build(k)
                .key("plugin-prompt-confirm");
            let mut content = Vec::new();
            if let (Some(ph), Some(ed)) = (placeholder.as_ref(), filter.as_deref()) {
                let search = TextInput::new(ed)
                    .width(None)
                    .placeholder(ph.clone())
                    .label(title.clone())
                    .on_edit(|s: &mut App| {
                        let slot = s.kernel.slots.get_mut(&PROMPT_DIALOG);
                        match &mut slot.state {
                            PromptDialogState::Open { active: ActivePromptDialog::Select { filter: Some(ed), .. }, .. } => ed.as_mut(),
                            _ => &mut slot.scratch,
                        }
                    })
                    .on_key(|s: &mut App, ev, tx| key(s, ev, tx))
                    .on_submit(|s: &mut App, tx: &mut Tx| step_tx(s, PromptDialogEvent::Accept, tx))
                    .build(k)
                    .key(SELECT_FILTER_KEY)
                    .autofocus();
                content.push(col().key("plugin-prompt-filter-wrap").w_full().px(16.0).pb(8.0).child(search));
            }
            content.push(el().key("plugin-prompt-select-wrap").w_full().child(scroll));
            content.push(row().key("plugin-prompt-footer").w_full().padding(16.0).gap(8.0).child(spacer()).child(cancel).child(confirm));
            shell_card(p, title, body.as_deref(), content)
        }
    };
    sized_modal("plugin-prompt-dialog", p, DialogSize::Normal, Fit::Content, dialog_window(cx, *s.zoom), card)
}

fn shell_card(p: &Pal, title: &str, body: Option<&str>, content: Vec<El>) -> El {
    let mut header = col()
        .key("plugin-prompt-header")
        .w_full()
        .padding(16.0)
        .gap(4.0)
        .child(text(title.to_owned()).font(DIALOG_TITLE).color(p.text).wrap().w_full());
    if let Some(body) = body.filter(|b| !b.is_empty()) {
        header = header.child(text(body.to_owned()).font(BODY).color(p.muted).wrap().w_full());
    }
    let inner = col().w_full().clip_rounded(6.0).child(header).children(content);
    col()
        .key("plugin-prompt-card")
        .role("dialog")
        .label(title.to_owned())
        .radius(6.0)
        .fill(p.layer1)
        .elevate(p.overlay)
        .modal_tx(true, |s: &mut App, tx: &mut Tx| dismiss(s, tx))
        .child(inner)
}
