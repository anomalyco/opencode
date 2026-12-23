//! Request and live-dialog payloads for the host prompt dialogs, and the option filter.

use std::rc::Rc;

use rune::TextEdit;
use rune_psychoscript::{Completer, Data};

use super::{PROMPT_INPUT_KEY, SELECT_FILTER_KEY};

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

    pub(super) fn cancel_resolution(self) -> (Completer, Data) {
        let val = if matches!(self.kind, PromptDialogRequestKind::Confirm(_)) { Data::Bool(false) } else { Data::Nil };
        (self.meta.done, val)
    }

    /// Resolves this request with its cancelled/dismissed value without opening a modal.
    pub fn cancel(self) {
        let (done, value) = self.cancel_resolution();
        done.complete(value);
    }

    pub(super) fn into_active(self) -> ActivePromptDialog {
        let kind = match self.kind {
            PromptDialogRequestKind::Confirm(spec) => ActivePromptDialogKind::Confirm(spec),
            PromptDialogRequestKind::Alert(spec) => ActivePromptDialogKind::Alert(spec),
            PromptDialogRequestKind::Prompt { spec, initial } => {
                ActivePromptDialogKind::Prompt { spec, input: focused(TextEdit::new(&initial)) }
            }
            PromptDialogRequestKind::Select { spec, initial_value } => {
                let selected = initial_value
                    .as_deref()
                    .and_then(|v| spec.options.iter().position(|o| o.value == v))
                    .unwrap_or(0);
                let filter = spec.placeholder.as_ref().map(|_| focused(TextEdit::default()));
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

fn focused(mut ed: TextEdit) -> Box<TextEdit> {
    ed.focused = true;
    Box::new(ed)
}

fn contains_ignore_ascii_case(hay: &str, needle: &str) -> bool {
    let needle = needle.as_bytes();
    !needle.is_empty()
        && hay.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

pub(super) fn filtered_indices(options: &[SelectOption], filter: Option<&TextEdit>) -> Vec<usize> {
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
    pub(super) fn focus_key(&self) -> Option<&'static str> {
        match &self.kind {
            ActivePromptDialogKind::Prompt { .. } => Some(PROMPT_INPUT_KEY),
            ActivePromptDialogKind::Select { filter: Some(_), .. } => Some(SELECT_FILTER_KEY),
            _ => None,
        }
    }

    pub(super) fn cancel_resolution(self) -> (Completer, Data) {
        let val = if matches!(self.kind, ActivePromptDialogKind::Confirm(_)) { Data::Bool(false) } else { Data::Nil };
        (self.meta.done, val)
    }

    pub(super) fn accept_resolution(self) -> (Completer, Data) {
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
