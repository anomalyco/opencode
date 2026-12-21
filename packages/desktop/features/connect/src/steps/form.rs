//! Interactive method-form steps: external links, multiselect checkboxes, single-choice radios
//! (with optional custom input), and text/number inputs.

use opencode_kit::integration::FieldKind;
use rune::{El, TextEdit, Tx, col, row, text};
use rune_kit::{ButtonVariant, Checkbox, RadioItem, TextInput};
use opencode_ui::palette::{Pal, kit};
use opencode_i18n::t;

use super::{auth, current, input};
use crate::form::{self, FieldError, Issue};
use crate::machine::{Event as Input, State as Conn};
use crate::ui::{self, BODY, BODY_MED};
use crate::ConnectHost;

fn form_input(host: &mut dyn ConnectHost, i: form::Input, tx: &mut Tx) {
    input(host, Input::Form(i), tx);
}

fn submit_continue(host: &mut dyn ConnectHost, tx: &mut Tx) {
    let pre = host.connect().dialog().and_then(|o| {
        let Conn::Form(_, f) = o.dialog.provider.as_ref()?.step.connect()? else { return None };
        match f.step.kind {
            form::Kind::Text { .. } => Some(form::Input::TextChanged(o.field.text.clone())),
            form::Kind::Choice { choice: form::Choice::Custom { .. }, .. } => Some(form::Input::CustomChanged(o.field.text.clone())),
            _ => None,
        }
    });
    if let Some(ev) = pre {
        form_input(host, ev, tx);
    }
    form_input(host, form::Input::Submitted, tx);
}

fn add_custom(host: &mut dyn ConnectHost, tx: &mut Tx) {
    sync_field(host, form::Input::CustomChanged, tx);
    form_input(host, form::Input::CustomAdded, tx);
    if let Some(o) = host.connect_mut().dialog_mut() {
        o.field = TextEdit::new("");
        o.field.focused = true;
    }
}

fn select_custom(host: &mut dyn ConnectHost, tx: &mut Tx) {
    form_input(host, form::Input::ChoiceSelected("custom".into()), tx);
    if let Some(o) = host.connect_mut().dialog_mut() {
        o.field.focused = true;
    }
}

/// Sends the dialog's field text to the form as `input`.
fn sync_field(host: &mut dyn ConnectHost, input: fn(String) -> form::Input, tx: &mut Tx) {
    let text = host.connect().dialog().map(|o| o.field.text.clone()).unwrap_or_default();
    form_input(host, input(text), tx);
}

pub(super) fn view<H: ConnectHost + 'static>(s: &H, p: &Pal) -> El {
    let Conn::Form(_, f) = current(s) else { return col() };
    let controls = match &f.step.kind {
        form::Kind::External { url, browser } => external::<H>(p, f, url, browser),
        form::Kind::Multiselect { picked, custom } => multiselect(s, p, f, picked, custom),
        form::Kind::Choice { .. } => choice(s, p, f),
        form::Kind::Text { .. } => text_step(s, p, f),
    };
    build_form_layout(p, f, controls)
}

fn build_form_layout(p: &Pal, f: &form::Form, controls: El) -> El {
    let mut e = col().key(format!("connect-form-{}", f.key())).px(8.0).gap(16.0);
    // `dialog.tsx:619` (`#63829`): text steps render their own field label & description directly.
    if !matches!(f.step.kind, form::Kind::Text { .. }) {
        let head = col().w_full().gap(4.0).child(text(f.title()).font(BODY_MED).color(p.text).wrap());
        e = e.child(head.children(f.step.field.description.as_ref().map(|d| text(d.clone()).font(BODY).color(p.muted).wrap())));
    }
    e.child(controls)
}

fn form_error_text(f: &form::Form) -> Option<&'static str> {
    let err = f.error()?;
    Some(if err == FieldError::Required {
        t!("provider.connect.form.required")
    } else {
        t!("provider.connect.form.number")
    })
}

fn form_error_el(p: &Pal, f: &form::Form) -> Option<El> {
    Some(
        text(form_error_text(f)?)
            .key("connect-form-error")
            .role("alert")
            .font(BODY)
            .color(p.danger),
    )
}

fn cont<H: ConnectHost + 'static>(p: &Pal, enabled: bool) -> El {
    let button = ui::button(t!("common.continue"), ButtonVariant::Submit).disabled(!enabled).on_press(|s: &mut H, tx: &mut Tx| submit_continue(s, tx));
    opencode_ui::widgets::not_allowed(button.build(&kit(p)).key("connect-continue"), !enabled)
}

fn external<H: ConnectHost + 'static>(p: &Pal, f: &form::Form, url: &str, browser: &form::Browser) -> El {
    let opening = matches!(browser, form::Browser::Opening { .. });
    let label = t!("provider.connect.form.open");
    let mut e = col().w_full().gap(20.0).pt(12.0);
    if *browser == form::Browser::Failed {
        e = e
            .child(text(t!("provider.connect.form.browserFailed")).role("alert").font(BODY).color(p.danger))
            .child(auth::copy_field::<H>(p, "connect-link", None, Some(&f.title()), None, url.to_owned()));
    }
    let open = ui::button(label, ButtonVariant::Ghost).disabled(opening).on_press(|s: &mut H, tx: &mut Tx| form_input(s, form::Input::ExternalOpen, tx));
    let finished = ui::button(t!("provider.connect.form.finished"), ButtonVariant::Submit)
        .disabled(!f.can_finish())
        .on_press(|s: &mut H, tx: &mut Tx| form_input(s, form::Input::Submitted, tx));
    e.child(
        ui::step_actions()
            .child(open.build(&kit(p)).key("connect-open-link").busy(opening))
            .child(opencode_ui::widgets::not_allowed(finished.build(&kit(p)).key("connect-finished"), !f.can_finish())),
    )
}

fn multiselect<H: ConnectHost + 'static>(s: &H, p: &Pal, f: &form::Form, picked: &[String], _custom: &str) -> El {
    let Some(open) = s.connect().dialog() else { return col() };
    let mut options = f.options();
    let extra: Vec<String> = picked.iter().filter(|v| !options.iter().any(|o| o.0 == **v)).cloned().collect();
    options.extend(extra.into_iter().map(|v| (v.clone(), v, None)));
    let mut boxes = col().gap(8.0);
    for (value, label, description) in options {
        let checked = picked.contains(&value);
        let mut c = Checkbox::new(checked).label(label);
        if let Some(d) = description {
            c = c.description(d);
        }
        boxes = boxes.child(c.on_toggle_tx(move |s: &mut H, tx: &mut Tx| form_input(s, form::Input::OptionToggled(value.clone(), !checked), tx)).build(&kit(p)));
    }
    let mut e = col().w_full().gap(16.0).child(boxes);
    if f.step.field.custom {
        let field = TextInput::new(&open.field)
            .placeholder(t!("rune.connect.form.placeholder"))
            .label(t!("ui.messagePart.option.typeOwnAnswer"))
            .width(None)
            .spellcheck(s.spellcheck())
            .selection_style(p.field_selection)
            .on_edit_opt(|s: &mut H| s.connect_mut().field_mut())
            .on_submit(|s: &mut H, tx: &mut Tx| add_custom(s, tx))
            .build(&kit(p));
        let add = ui::button(t!("provider.connect.form.add"), ButtonVariant::Neutral).on_press(|s: &mut H, tx: &mut Tx| add_custom(s, tx)).build(&kit(p));
        e = e.child(row().w_full().gap(8.0).center_y().child(field.grow(1.0).shrink()).child(add));
    }
    if let Some(issue) = f.issue() {
        let words = match issue {
            Issue::SelectOne => t!("provider.connect.form.selectOne").to_owned(),
            Issue::MinItems => t!("provider.connect.form.minItems", count = f.step.field.min_items.unwrap_or(0)),
            Issue::MaxItems => t!("provider.connect.form.maxItems", count = f.step.field.max_items.unwrap_or(0)),
        };
        e = e.child(text(words).font(BODY).color(p.muted));
    }
    e.child(ui::step_actions().child(cont::<H>(p, f.can_continue())))
}

fn choice<H: ConnectHost + 'static>(s: &H, p: &Pal, f: &form::Form) -> El {
    let Some(open) = s.connect().dialog() else { return col() };
    let selected = f.selected();
    let mut radios = col().key("connect-radios").w_full().gap(12.0);
    for (value, label, description) in f.options() {
        let mut r = RadioItem::new(label, selected.as_deref() == Some(value.as_str()));
        if let Some(d) = description {
            r = r.description(d);
        }
        let key = format!("connect-radio-{value}");
        radios = radios.child(r.on_select_tx(move |s: &mut H, tx: &mut Tx| form_input(s, form::Input::ChoiceSelected(value.clone()), tx)).build(&kit(p)).key(key));
    }
    if f.step.field.kind == FieldKind::String && f.step.field.custom {
        let custom = selected.as_deref() == Some("custom");
        let own = RadioItem::new(t!("ui.messagePart.option.typeOwnAnswer"), custom)
            .on_select_tx(|s: &mut H, tx: &mut Tx| select_custom(s, tx));
        radios = radios.child(own.build(&kit(p)));
        if custom {
            let placeholder = f.step.field.placeholder.clone().unwrap_or_else(|| t!("rune.connect.form.placeholder").into());
            let field = TextInput::new(&open.field)
                .large()
                .placeholder(placeholder)
                .label(t!("ui.messagePart.option.typeOwnAnswer"))
                .width(None)
                .spellcheck(s.spellcheck())
                .selection_style(p.field_selection)
                .on_edit_opt(|s: &mut H| s.connect_mut().field_mut())
                .on_change(|s: &mut H, tx: &mut Tx| sync_field(s, form::Input::CustomChanged, tx))
                .on_submit(|s: &mut H, tx: &mut Tx| submit_continue(s, tx))
                .build(&kit(p))
                .key("connect-choice-custom")
                .autofocus();
            radios = radios.child(col().pl(24.0).child(field));
        }
    }
    let skip = (!f.step.field.required).then(|| {
        ui::button(t!("provider.connect.form.skip"), ButtonVariant::Ghost).on_press(|s: &mut H, tx: &mut Tx| form_input(s, form::Input::Skipped, tx)).build(&kit(p))
    });
    let actions = ui::step_actions().children(skip).child(cont::<H>(p, f.can_continue()));
    col().w_full().gap(20.0).child(radios).children(form_error_el(p, f)).child(actions)
}

fn text_step<H: ConnectHost + 'static>(s: &H, p: &Pal, f: &form::Form) -> El {
    let Some(open) = s.connect().dialog() else { return col() };
    let err_msg = form_error_text(f);
    let mut input = TextInput::new(&open.field)
        .large()
        .placeholder(f.step.field.placeholder.clone().unwrap_or_default())
        .label(f.title())
        .width(None)
        .spellcheck(false)
        .selection_style(p.field_selection)
        .invalid(err_msg.is_some())
        .on_edit_opt(|s: &mut H| s.connect_mut().field_mut())
        .on_change(|s: &mut H, tx: &mut Tx| sync_field(s, form::Input::TextChanged, tx))
        .on_submit(|s: &mut H, tx: &mut Tx| form_input(s, form::Input::Submitted, tx));
    if let Some(msg) = err_msg {
        input = input.description(msg);
    }
    let mut field = input.build(&kit(p)).key("connect-field");
    if err_msg.is_some() {
        field = field.described_by("connect-form-error");
    }
    let description = f.step.field.description.as_ref().map(|d| text(d.clone()).font(BODY).color(p.muted).mt(-4.0).wrap());
    let group = col().w_full().gap(8.0).child(text(f.title()).font(ui::LABEL).color(p.text)).children(description).child(field).children(form_error_el(p, f));
    col().w_full().gap(20.0).child(group).child(ui::step_actions().child(cont::<H>(p, true)))
}
