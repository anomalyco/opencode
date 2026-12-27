//! Write-only secret form dock: a masked `SecretInput` card for a form whose only field has
//! `type: "secret"`. The value is submitted to the server's secret endpoint and never through
//! `form.reply`; the draft is cleared on submit, cancel, failure and when the form leaves.

use std::rc::Rc;
use std::sync::Arc;

use opencode_kit::model::FieldKind;
use rune::{El, SecretInput, SecretString, TextStyle, Tx, col, row, secret_input, text};

use super::super::{BoundRequest, DockHost, Variant, button, ops};
use super::Form;
use crate::palette::Pal;

const INPUT: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0);
const TITLE: TextStyle = TextStyle::new(13.0, 560.0).lh(20.0);
const DESC: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const ERROR: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const MASK: &str = "••••••••••••";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Required,
    Failed(String),
}

/// Explicit phase for the secret prompt. The secret buffer itself lives in `Prompt::input` and is
/// cleared whenever the phase is not `Editing`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Closed,
    Editing {
        form: String,
        error: Option<Error>,
    },
    Submitting {
        form: String,
    },
}

/// Per-dock secret draft. The `SecretInput` is always present so focus-edit callbacks never need to
/// unwrap; it is empty unless `state` is `Editing`.
pub struct Prompt {
    pub state: State,
    input: SecretInput,
}

impl Default for Prompt {
    fn default() -> Self {
        Self { state: State::Closed, input: SecretInput::empty() }
    }
}

impl Prompt {
    fn clear(&mut self) {
        self.input.clear_and_hide();
    }

    pub fn input_mut(&mut self) -> &mut SecretInput {
        &mut self.input
    }

    pub fn editing_input_mut(&mut self) -> Option<&mut SecretInput> {
        matches!(self.state, State::Editing { .. }).then_some(&mut self.input)
    }

    pub fn forget(&mut self, form: &str) {
        if let State::Editing { form: current, .. } | State::Submitting { form: current } = &self.state
            && current == form
        {
            self.clear();
            self.state = State::Closed;
        }
    }
}

pub enum Event<'a> {
    Open(&'a str),
    Submit(&'a str),
    Dismiss(&'a str),
    Failed(&'a str, &'a str),
}

pub enum Effect {
    Submit { form: String, value: Arc<SecretString> },
    Dismiss,
}

pub fn step(prompt: &mut Prompt, event: Event<'_>) -> Option<Effect> {
    match event {
        Event::Open(form) => {
            let same = matches!(&prompt.state, State::Editing { form: f, .. } | State::Submitting { form: f } if f == form);
            if !same {
                prompt.clear();
                prompt.state = State::Editing { form: form.to_owned(), error: None };
            }
            None
        }
        Event::Submit(form) => {
            let State::Editing { form: current, error } = &mut prompt.state else {
                return None;
            };
            if current != form {
                return None;
            }
            let value = prompt.input.expose_secret(|text| {
                if text.is_empty() {
                    None
                } else {
                    Some(Arc::new(SecretString::new(text)))
                }
            });
            match value {
                None => {
                    *error = Some(Error::Required);
                    None
                }
                Some(value) => {
                    prompt.clear();
                    prompt.state = State::Submitting { form: form.to_owned() };
                    Some(Effect::Submit { form: form.to_owned(), value })
                }
            }
        }
        Event::Dismiss(form) => {
            let State::Editing { form: current, .. } = &prompt.state else {
                return None;
            };
            if current != form {
                return None;
            }
            prompt.clear();
            prompt.state = State::Closed;
            Some(Effect::Dismiss)
        }
        Event::Failed(form, message) => {
            let matches_form = match &prompt.state {
                State::Editing { form: current, .. } | State::Submitting { form: current } => current == form,
                State::Closed => false,
            };
            if !matches_form {
                return None;
            }
            prompt.clear();
            prompt.state = State::Editing {
                form: form.to_owned(),
                error: Some(Error::Failed(message.to_owned())),
            };
            None
        }
    }
}

fn input_mut<S: DockHost>(s: &mut S) -> &mut SecretInput {
    s.dock_mut().secret.get_mut().input_mut()
}

fn on_submit<S: DockHost>(s: &mut S, tx: &mut Tx) {
    if let Some(f) = super::asking(s) {
        submit_with(s, &f);
    }
    tx.instant();
}

fn bind_submit<S: DockHost>(s: &mut S, bound: &BoundRequest) {
    let Some(f) = super::asking(s) else { return };
    if f.id != bound.id || f.session != bound.session {
        return;
    }
    submit_with(s, &f);
}

fn bind_dismiss<S: DockHost>(s: &mut S, bound: &BoundRequest, tx: &mut Tx) {
    let Some(f) = super::asking(s) else { return };
    if f.id != bound.id || f.session != bound.session {
        return;
    }
    dismiss_with(s, &f, tx);
}

pub fn submit_with<S: DockHost>(s: &mut S, f: &Form) {
    if s.dock_busy(&f.id) {
        return;
    }
    let effect = step(s.dock_mut().secret.get_mut(), Event::Submit(&f.id));
    if let Some(Effect::Submit { form, value }) = effect
        && !s.dock_submit_secret(&form, value)
    {
        step(
            s.dock_mut().secret.get_mut(),
            Event::Failed(&form, opencode_i18n::t!("common.requestFailed")),
        );
    }
}

pub fn dismiss_with<S: DockHost>(s: &mut S, f: &Form, tx: &mut Tx) {
    if s.dock_busy(&f.id) {
        return;
    }
    if matches!(step(s.dock_mut().secret.get_mut(), Event::Dismiss(&f.id)), Some(Effect::Dismiss)) {
        ops::question_dismiss(s, f, tx);
    }
}

pub fn ops_submit(s: &mut dyn ops::DockOps, f: &Form) {
    if s.dock_busy(&f.id) {
        return;
    }
    let effect = step(s.dock_mut().secret.get_mut(), Event::Submit(&f.id));
    if let Some(Effect::Submit { form, value }) = effect
        && !s.dock_submit_secret(&form, value)
    {
        step(
            s.dock_mut().secret.get_mut(),
            Event::Failed(&form, opencode_i18n::t!("common.requestFailed")),
        );
    }
}

pub fn ops_dismiss(s: &mut dyn ops::DockOps, f: &Form, tx: &mut Tx) {
    if s.dock_busy(&f.id) {
        return;
    }
    if matches!(step(s.dock_mut().secret.get_mut(), Event::Dismiss(&f.id)), Some(Effect::Dismiss)) {
        ops::question_dismiss(s, f, tx);
    }
}

/// Keep the prompt phase aligned with the active pending form and its busy state.
fn sync<S: DockHost>(s: &S, f: &Form) {
    let busy = s.dock_busy(&f.id);
    let mut prompt = s.dock().secret.borrow_mut();
    let needs_open = match &prompt.state {
        State::Closed => true,
        State::Editing { form, .. } | State::Submitting { form } => form != &f.id,
    };
    if needs_open {
        step(&mut prompt, Event::Open(&f.id));
    } else if let State::Submitting { form } = &prompt.state
        && form == &f.id
        && !busy
    {
        step(&mut prompt, Event::Failed(&f.id, opencode_i18n::t!("common.requestFailed")));
    }
}

fn error_text(p: &Pal, error: &Error) -> El {
    let msg = match error {
        Error::Required => opencode_i18n::t!("provider.connect.apiKey.required").to_owned(),
        Error::Failed(message) => message.clone(),
    };
    text(msg).key("q-secret-error").role("alert").font(ERROR).color(p.danger).wrap()
}

fn field_el<S: DockHost>(s: &S, p: &Pal, label: &str, busy: bool, invalid: bool) -> El {
    let prompt = s.dock().secret.borrow();
    let raw = secret_input(&prompt.input, INPUT)
        .key("input")
        .color(p.text)
        .placeholder(MASK.to_owned(), p.faint)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_secret_edit(input_mut::<S>);
    let field = rune_kit::headless::TextField::wrap(raw)
        .single_line()
        .label(label.to_owned())
        .placeholder_text(MASK.to_owned())
        .disabled(busy)
        .invalid(invalid)
        .read_only(false)
        .secure(true)
        .on_submit(on_submit::<S>)
        .build();
    row()
        .key("q-secret-input")
        .w_full()
        .h(36.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(p.bg_base)
        .box_shadow(crate::palette::Pal::ring_in(p.border))
        .child(field)
}

pub fn face<S: DockHost + 'static>(
    s: &S,
    p: &Pal,
    f: &Form,
    bound: Rc<BoundRequest>,
) -> Vec<El> {
    sync(s, f);
    let (busy, editing, error) = {
        let prompt = s.dock().secret.borrow();
        match &prompt.state {
            State::Editing { error, .. } => (s.dock_busy(&f.id), true, error.clone()),
            State::Submitting { .. } | State::Closed => (true, false, None),
        }
    };
    let field = f.fields.first();
    let title = field.map(|field| field.title.trim()).filter(|t| !t.is_empty()).unwrap_or("Secret");
    let description = field.map(|field| field.description.trim()).filter(|d| !d.is_empty());
    let mut header = col().key("q-secret-header").w_full().gap(4.0).child(
        text(title.to_owned()).key("q-secret-title").font(TITLE).color(p.text).wrap(),
    );
    if let Some(desc) = description {
        header = header.child(text(desc.to_owned()).font(DESC).color(p.muted).wrap());
    }
    let mut body = col().key("q-secret-body").w_full().gap(8.0);
    if editing {
        body = body.child(field_el(s, p, title, busy, error.is_some()));
    } else {
        body = body.child(
            row()
                .key("q-secret-box")
                .w_full()
                .h(36.0)
                .px(10.0)
                .center_y()
                .radius(8.0)
                .fill(p.bg_base)
                .box_shadow(crate::palette::Pal::ring_in(p.border))
                .child(text(MASK.to_owned()).font(INPUT).color(p.faint)),
        );
    }
    if let Some(err) = error.as_ref() {
        body = body.child(error_text(p, err));
    }
    let live = !busy;
    let save = button(
        p,
        "q-secret-save",
        opencode_i18n::t!("common.save"),
        Variant::Submit,
        None,
        live,
    );
    let b_save = Rc::clone(&bound);
    let save = if live {
        save.preserve_focus_on_press(true).on_press(move |s: &mut S, tx: &mut Tx| {
            bind_submit(s, &b_save);
            tx.instant();
        })
    } else {
        save
    };
    let cancel = button(
        p,
        "q-secret-cancel",
        opencode_i18n::t!("common.cancel"),
        Variant::Ghost,
        None,
        live,
    );
    let b_cancel = bound;
    let cancel = if live {
        cancel.preserve_focus_on_press(true).on_press(move |s: &mut S, tx: &mut Tx| {
            bind_dismiss(s, &b_cancel, tx);
            tx.instant();
        })
    } else {
        cancel
    };
    let footer = row()
        .key("q-secret-footer")
        .w_full()
        .gap(8.0)
        .center_y()
        .justify_end()
        .child(cancel)
        .child(save);
    let card = col()
        .key("q-secret-card")
        .w_full()
        .gap(10.0)
        .pt(12.0)
        .pr(12.0)
        .pb(12.0)
        .pl(16.0)
        .radius(crate::composer::RADIUS)
        .fill(p.bg_base)
        .box_shadow(crate::palette::Pal::ring_in(p.border))
        .child(header)
        .child(body)
        .child(footer);
    vec![card]
}

pub fn is_secret(f: &Form) -> bool {
    f.fields.len() == 1 && f.fields[0].kind == FieldKind::Secret
}
