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
use rune_kit::{ButtonVariant, Kit, TextInput};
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

/// Shared header and completion metadata carried by every host prompt dialog.
pub struct PromptDialogMeta {
    pub plugin: Rc<str>,
    pub title: String,
    pub body: Option<String>,
    pub done: Completer,
}

/// Shared payload for `Dialog:ConfirmAsync`.
pub struct ConfirmDialogSpec {
    pub confirm_label: String,
    pub cancel_label: String,
    pub destructive: bool,
}

/// Shared payload for `Dialog:AlertAsync`.
pub struct AlertDialogSpec {
    pub ok_label: String,
}

/// Shared payload for `Dialog:PromptAsync`.
pub struct PromptInputSpec {
    pub placeholder: String,
    pub confirm_label: String,
    pub cancel_label: String,
    pub secret: bool,
}

/// Shared payload for `Dialog:SelectAsync`.
pub struct SelectDialogSpec {
    pub options: Vec<SelectOption>,
    pub placeholder: Option<String>,
}

/// Variant-specific request payload queued by `Dialog:{Confirm,Alert,Prompt,Select}Async`.
pub enum PromptDialogRequestKind {
    Confirm(ConfirmDialogSpec),
    Alert(AlertDialogSpec),
    Prompt { spec: PromptInputSpec, initial: String },
    Select { spec: SelectDialogSpec, initial_value: Option<String> },
}

/// Request queued by `Dialog:{Confirm,Alert,Prompt,Select}Async`.
pub struct PromptDialogRequest {
    pub meta: PromptDialogMeta,
    pub kind: PromptDialogRequestKind,
}

impl PromptDialogRequest {
    pub fn new(
        plugin: Rc<str>,
        title: String,
        body: Option<String>,
        done: Completer,
        kind: PromptDialogRequestKind,
    ) -> Self {
        Self { meta: PromptDialogMeta { plugin, title, body, done }, kind }
    }

    fn plugin(&self) -> &Rc<str> {
        &self.meta.plugin
    }

    fn cancel_resolution(self) -> (Completer, Data) {
        let val = if matches!(self.kind, PromptDialogRequestKind::Confirm(_)) { Data::Bool(false) } else { Data::Nil };
        (self.meta.done, val)
    }

    /// Resolves this request with its cancelled/dismissed value without opening a modal.
    pub fn cancel(self) {
        let (done, value) = self.cancel_resolution();
        done.complete(value);
    }

    fn into_active(self) -> ActivePromptDialog {
        let kind = match self.kind {
            PromptDialogRequestKind::Confirm(spec) => ActivePromptDialogKind::Confirm(spec),
            PromptDialogRequestKind::Alert(spec) => ActivePromptDialogKind::Alert(spec),
            PromptDialogRequestKind::Prompt { spec, initial } => {
                let mut input = TextEdit::new(&initial);
                input.focused = true;
                ActivePromptDialogKind::Prompt { spec, input: Box::new(input) }
            }
            PromptDialogRequestKind::Select { spec, initial_value } => {
                let selected = initial_value
                    .as_deref()
                    .and_then(|v| spec.options.iter().position(|o| o.value == v))
                    .unwrap_or(0);
                let filter = spec.placeholder.as_ref().map(|_| {
                    let mut ed = TextEdit::default();
                    ed.focused = true;
                    Box::new(ed)
                });
                ActivePromptDialogKind::Select { spec, selected, filter }
            }
        };
        ActivePromptDialog { meta: self.meta, kind }
    }
}

/// Variant-specific live state for the currently visible modal dialog.
pub enum ActivePromptDialogKind {
    Confirm(ConfirmDialogSpec),
    Alert(AlertDialogSpec),
    Prompt { spec: PromptInputSpec, input: Box<TextEdit> },
    Select { spec: SelectDialogSpec, selected: usize, filter: Option<Box<TextEdit>> },
}

/// The currently visible modal dialog payload.
pub struct ActivePromptDialog {
    pub meta: PromptDialogMeta,
    pub kind: ActivePromptDialogKind,
}

fn contains_ignore_ascii_case(hay: &str, needle: &str) -> bool {
    let needle = needle.as_bytes();
    !needle.is_empty()
        && hay.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

fn filtered_indices(options: &[SelectOption], filter: Option<&TextEdit>) -> Vec<usize> {
    let query = filter.map_or("", |f| f.text.trim());
    if query.is_empty() {
        return (0..options.len()).collect();
    }
    options
        .iter()
        .enumerate()
        .filter(|(_, o)| {
            contains_ignore_ascii_case(&o.label, query)
                || contains_ignore_ascii_case(&o.value, query)
                || o.description.as_deref().is_some_and(|d| contains_ignore_ascii_case(d, query))
                || o.group.as_deref().is_some_and(|g| contains_ignore_ascii_case(g, query))
        })
        .map(|(i, _)| i)
        .collect()
}

impl ActivePromptDialog {
    fn plugin(&self) -> &Rc<str> {
        &self.meta.plugin
    }

    fn focus_key(&self) -> Option<&'static str> {
        match &self.kind {
            ActivePromptDialogKind::Prompt { .. } => Some(PROMPT_INPUT_KEY),
            ActivePromptDialogKind::Select { filter: Some(_), .. } => Some(SELECT_FILTER_KEY),
            _ => None,
        }
    }

    fn cancel_resolution(self) -> (Completer, Data) {
        let val = if matches!(self.kind, ActivePromptDialogKind::Confirm(_)) { Data::Bool(false) } else { Data::Nil };
        (self.meta.done, val)
    }

    fn accept_resolution(self) -> (Completer, Data) {
        let value = match self.kind {
            ActivePromptDialogKind::Confirm(_) => Data::Bool(true),
            ActivePromptDialogKind::Alert(_) => Data::Nil,
            ActivePromptDialogKind::Prompt { input, .. } => Data::String(input.text.clone()),
            ActivePromptDialogKind::Select { spec, selected, filter } => {
                let visible = filtered_indices(&spec.options, filter.as_deref());
                let idx = if visible.contains(&selected) { Some(selected) } else { visible.first().copied() };
                idx.and_then(|i| spec.options.get(i)).map_or(Data::Nil, |o| Data::String(o.value.clone()))
            }
        };
        (self.meta.done, value)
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
            if let PromptDialogState::Open {
                active: ActivePromptDialog { kind: ActivePromptDialogKind::Select { spec, filter, .. }, .. },
                ..
            } = state
                && filtered_indices(&spec.options, filter.as_deref()).is_empty()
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
            if let PromptDialogState::Open {
                active: ActivePromptDialog { kind: ActivePromptDialogKind::Select { spec, selected, filter }, .. },
                ..
            } = state
            {
                let visible = filtered_indices(&spec.options, filter.as_deref());
                if !visible.is_empty() {
                    *selected = match visible.iter().position(|&i| i == *selected) {
                        Some(pos) => visible[(pos as i32 + delta).rem_euclid(visible.len() as i32) as usize],
                        None => if delta >= 0 { visible[0] } else { visible[visible.len() - 1] },
                    };
                }
            }
        }
        PromptDialogEvent::ChooseIndex(idx) => {
            if matches!(
                state,
                PromptDialogState::Open { active: ActivePromptDialog { kind: ActivePromptDialogKind::Select { .. }, .. }, .. }
            ) {
                let PromptDialogState::Open {
                    active: ActivePromptDialog { meta, kind: ActivePromptDialogKind::Select { spec, .. } },
                    queue,
                    return_focus,
                } = std::mem::take(state)
                else {
                    return effects;
                };
                let value = spec.options.get(idx).map_or(Data::Nil, |o| Data::String(o.value.clone()));
                effects.push(PromptDialogEffect::Resolve { done: meta.done, value });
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

fn step_tx(app: &mut App, event: PromptDialogEvent, tx: &mut Tx) {
    dispatch(app, event, Some(tx));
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
    match &active.kind {
        ActivePromptDialogKind::Confirm(_) | ActivePromptDialogKind::Alert(_) => {
            if unmodified && ev.key == Key::Enter && !on_cancel {
                step_tx(app, PromptDialogEvent::Accept, tx);
                return true;
            }
            false
        }
        ActivePromptDialogKind::Prompt { input, .. } => {
            if unmodified && ev.key == Key::Enter && !on_cancel && !input.is_composing() {
                step_tx(app, PromptDialogEvent::Accept, tx);
                return true;
            }
            false
        }
        ActivePromptDialogKind::Select { spec, filter, .. } => {
            if unmodified && !filter.as_deref().is_some_and(TextEdit::is_composing) {
                let visible = filtered_indices(&spec.options, filter.as_deref());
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

fn cancel_btn(label: String, k: &Kit) -> El {
    button(label, ButtonVariant::Ghost)
        .on_press(|s: &mut App, tx: &mut Tx| dismiss(s, tx))
        .build(k)
        .key(CANCEL_BTN_KEY)
}

fn accept_btn(label: String, variant: ButtonVariant, disabled: bool, autofocus: bool, btn_key: &'static str, k: &Kit) -> El {
    let btn = button(label, variant)
        .disabled(disabled)
        .on_press(|s: &mut App, tx: &mut Tx| step_tx(s, PromptDialogEvent::Accept, tx))
        .build(k)
        .key(btn_key);
    if autofocus { btn.autofocus() } else { btn }
}

fn footer_row(cancel: Option<El>, primary: El) -> El {
    row()
        .key("plugin-prompt-footer")
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .child(spacer())
        .children(cancel)
        .child(primary)
}

/// Renders the active host prompt dialog using `DialogSize::Normal`.
pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let PromptDialogState::Open { active, .. } = &s.kernel.slots.get(&PROMPT_DIALOG).state else {
        return Vec::new();
    };
    let k = &kit(p);
    let title = &active.meta.title;
    let body = active.meta.body.as_deref();
    let content = match &active.kind {
        ActivePromptDialogKind::Confirm(spec) => {
            let variant = if spec.destructive { ButtonVariant::Danger } else { ButtonVariant::Contrast };
            let cancel = cancel_btn(spec.cancel_label.clone(), k);
            let confirm = accept_btn(spec.confirm_label.clone(), variant, false, true, "plugin-prompt-confirm", k);
            vec![footer_row(Some(cancel), confirm)]
        }
        ActivePromptDialogKind::Alert(spec) => {
            let ok = accept_btn(spec.ok_label.clone(), ButtonVariant::Contrast, false, true, "plugin-prompt-ok", k);
            vec![footer_row(None, ok)]
        }
        ActivePromptDialogKind::Prompt { spec, input } => {
            let mut input_builder = TextInput::new(input)
                .large()
                .width(None)
                .placeholder(spec.placeholder.clone())
                .label(title.clone())
                .on_edit_opt(|s: &mut App| match &mut s.kernel.slots.get_mut(&PROMPT_DIALOG).state {
                    PromptDialogState::Open {
                        active: ActivePromptDialog { kind: ActivePromptDialogKind::Prompt { input, .. }, .. },
                        ..
                    } => Some(input.as_mut()),
                    _ => None,
                })
                .on_submit(|s: &mut App, tx: &mut Tx| step_tx(s, PromptDialogEvent::Accept, tx));
            if spec.secret {
                input_builder = input_builder.secure().dir(rune::Direction::Ltr);
            }
            let field = input_builder.build(k).key(PROMPT_INPUT_KEY).autofocus();
            let field_wrap = col().key("plugin-prompt-field-wrap").w_full().px(16.0).pt(4.0).pb(4.0).child(field);
            let cancel = cancel_btn(spec.cancel_label.clone(), k);
            let confirm = accept_btn(spec.confirm_label.clone(), ButtonVariant::Contrast, false, false, "plugin-prompt-confirm", k);
            vec![field_wrap, footer_row(Some(cancel), confirm)]
        }
        ActivePromptDialogKind::Select { spec, selected, filter } => {
            let visible = filtered_indices(&spec.options, filter.as_deref());
            let active_idx = if visible.contains(selected) { Some(*selected) } else { visible.first().copied() };
            let mut list = col().key("plugin-prompt-options").w_full().gap(2.0);
            let mut last_group: Option<&str> = None;
            for idx in visible.iter().copied() {
                let opt = &spec.options[idx];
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
                    .on_press(move |s: &mut App, tx: &mut Tx| step_tx(s, PromptDialogEvent::ChooseIndex(idx), tx))
                    .child(text(opt.label.clone()).font(OPTION_LABEL).color(p.text).w_full());
                if Some(idx) == active_idx {
                    item = item.fill(p.row_active);
                }
                if let Some(desc) = opt.description.as_ref().filter(|d| !d.is_empty()) {
                    item = item.child(text(desc.clone()).font(OPTION_DESC).color(p.muted).wrap().w_full());
                }
                list = list.child(item);
            }
            let scroll = session_view::scroller::scroller("plugin-prompt-select-scroll")
                .build::<App>(p, col().w_full().max_h(220.0).px(12.0), list);
            let cancel = cancel_btn(opencode_i18n::t!("common.cancel").to_owned(), k);
            let confirm = accept_btn(
                opencode_i18n::t!("common.ok").to_owned(),
                ButtonVariant::Contrast,
                visible.is_empty(),
                false,
                "plugin-prompt-confirm",
                k,
            );
            let mut content = Vec::new();
            if let (Some(ph), Some(ed)) = (spec.placeholder.as_ref(), filter.as_deref()) {
                let search = TextInput::new(ed)
                    .width(None)
                    .placeholder(ph.clone())
                    .label(title.clone())
                    .on_edit_opt(|s: &mut App| match &mut s.kernel.slots.get_mut(&PROMPT_DIALOG).state {
                        PromptDialogState::Open {
                            active: ActivePromptDialog { kind: ActivePromptDialogKind::Select { filter: Some(ed), .. }, .. },
                            ..
                        } => Some(ed.as_mut()),
                        _ => None,
                    })
                    .on_key(|s: &mut App, ev, tx| key(s, ev, tx))
                    .on_submit(|s: &mut App, tx: &mut Tx| step_tx(s, PromptDialogEvent::Accept, tx))
                    .build(k)
                    .key(SELECT_FILTER_KEY)
                    .autofocus();
                content.push(col().key("plugin-prompt-filter-wrap").w_full().px(16.0).pb(8.0).child(search));
            }
            content.push(el().key("plugin-prompt-select-wrap").w_full().child(scroll));
            content.push(footer_row(Some(cancel), confirm));
            content
        }
    };
    let card = shell_card(p, title, body, content);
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
