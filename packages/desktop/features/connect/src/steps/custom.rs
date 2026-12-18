//! Custom provider form inside the Connect dialog (matching `providers/connect/custom.tsx`).

use opencode_i18n::t;
use opencode_ui::palette::{Pal, kit};
use rune::{El, TextEdit, TextStyle, Tx, col, icon, row, spacer, text};
#[allow(deprecated)]
use rune_kit::{ButtonSize, ButtonVariant, IconButton, IconButtonVariant, RadioGroup, RadioItem, TextInput};
use rune_theme_opencode::icons as ic;
use rustc_hash::FxHashSet;

use crate::catalog;
use crate::custom::{self, ErrorKey, Form, IdMode, Package, Phase, Submit};
use crate::dialog::Event;
use crate::ui::{self, BODY, LABEL};
use crate::{Connect, ConnectHost, Open};

/// Monospace field style (`lh / size = 18 / 13 = 1.38 >= 1.28`, safe from descender clipping).
const CODE_INPUT: TextStyle = TextStyle::new(13.0, 440.0).mono().lh(18.0);
const ERROR_TEXT: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const HINT_TEXT: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);

impl Connect {
    fn custom_form_mut(&mut self) -> Option<&mut Form> {
        self.dialog_mut()?.custom.as_deref_mut()
    }

    pub(crate) fn custom_name_mut(&mut self) -> Option<&mut TextEdit> {
        Some(&mut self.custom_form_mut()?.name)
    }

    pub(crate) fn custom_id_mut(&mut self) -> Option<&mut TextEdit> {
        Some(&mut self.custom_form_mut()?.id)
    }

    pub(crate) fn custom_url_mut(&mut self) -> Option<&mut TextEdit> {
        Some(&mut self.custom_form_mut()?.base_url)
    }

    pub(crate) fn custom_key_mut(&mut self) -> Option<&mut TextEdit> {
        Some(&mut self.custom_form_mut()?.api_key)
    }

    pub(crate) fn custom_model_mut(&mut self, row_id: u32, is_id: bool) -> Option<&mut TextEdit> {
        let row = self.custom_form_mut()?.models.iter_mut().find(|r| r.id == row_id)?;
        Some(if is_id { &mut row.model_id } else { &mut row.name })
    }

    pub(crate) fn custom_header_mut(&mut self, row_id: u32, is_name: bool) -> Option<&mut TextEdit> {
        let row = self.custom_form_mut()?.headers.iter_mut().find(|r| r.id == row_id)?;
        Some(if is_name { &mut row.name } else { &mut row.value })
    }
}

fn set_package(host: &mut dyn ConnectHost, package: Package, tx: &mut Tx) {
    tx.instant();
    if let Some(form) = host.connect_mut().custom_form_mut() {
        form.package = package;
    }
}

fn on_name_change(host: &mut dyn ConnectHost, tx: &mut Tx) {
    tx.instant();
    if let Some(form) = host.connect_mut().custom_form_mut() {
        form.errors.remove(&ErrorKey::Name);
        if form.id_mode == IdMode::FollowName {
            let slug = custom::provider_id(&form.name.text);
            if form.id.text != slug {
                form.id = TextEdit::new(&slug);
            }
            form.errors.remove(&ErrorKey::Id);
        }
    }
}

fn on_id_change(host: &mut dyn ConnectHost, tx: &mut Tx) {
    tx.instant();
    if let Some(form) = host.connect_mut().custom_form_mut() {
        form.id_mode = if form.id.text.is_empty() { IdMode::FollowName } else { IdMode::Manual };
        form.errors.remove(&ErrorKey::Id);
    }
}

fn clear_error(host: &mut dyn ConnectHost, key: ErrorKey, also_models: bool, tx: &mut Tx) {
    tx.instant();
    if let Some(form) = host.connect_mut().custom_form_mut() {
        form.errors.remove(&key);
        if also_models {
            form.errors.remove(&ErrorKey::Models);
        }
    }
}

fn add_model(host: &mut dyn ConnectHost, tx: &mut Tx) {
    tx.instant();
    if let Some(form) = host.connect_mut().custom_form_mut() {
        let id = form.add_model();
        let key = format!("connect-custom-model-id-{id}");
        tx.focus(key.clone(), false);
        tx.scroll_into_view_in("connect-custom-content", key);
    }
}

fn remove_model(host: &mut dyn ConnectHost, id: u32, tx: &mut Tx) {
    tx.instant();
    if let Some(form) = host.connect_mut().custom_form_mut() {
        form.remove_model(id);
    }
}

fn add_header(host: &mut dyn ConnectHost, tx: &mut Tx) {
    tx.instant();
    if let Some(form) = host.connect_mut().custom_form_mut() {
        let id = form.add_header();
        let key = format!("connect-custom-header-name-{id}");
        tx.focus(key.clone(), false);
        tx.scroll_into_view_in("connect-custom-content", key);
    }
}

fn remove_header(host: &mut dyn ConnectHost, id: u32, tx: &mut Tx) {
    tx.instant();
    if let Some(form) = host.connect_mut().custom_form_mut() {
        form.remove_header(id);
    }
}

fn taken_ids(host: &dyn ConnectHost) -> FxHashSet<String> {
    let mut ids = FxHashSet::default();
    if let Some(list) = catalog::dialog_integrations(host) {
        ids.extend(list.iter().map(|i| i.id.clone()));
    }
    if let Some(list) = catalog::dialog_provider_infos(host) {
        ids.extend(list.iter().map(|p| p.id.clone()));
    }
    ids
}

fn submit(host: &mut dyn ConnectHost, tx: &mut Tx) {
    tx.instant();
    if host.connect().dialog().and_then(|o| o.dialog.custom()).is_none_or(Submit::busy) {
        return;
    }
    let taken = taken_ids(host);
    let outcome = host.connect().dialog().and_then(|o| o.custom.as_deref()).map(|f| f.validate(&taken));
    match outcome {
        Some(Ok(input)) => {
            if let Some(form) = host.connect_mut().custom_form_mut() {
                form.errors.clear();
            }
            crate::connect_event(host, Event::CustomSubmitted(Box::new(input)), tx);
        }
        Some(Err(errors)) => {
            if let Some(form) = host.connect_mut().custom_form_mut() {
                form.errors = errors;
                if let Some(focus_key) = form.first_error_key() {
                    tx.focus(focus_key.clone(), false);
                    tx.scroll_into_view_in("connect-custom-content", focus_key);
                }
            }
        }
        None => {}
    }
}

struct FieldSpec {
    key: &'static str,
    err_key: &'static str,
    label: &'static str,
    hint: Option<&'static str>,
    placeholder: &'static str,
    code: bool,
    secure: bool,
    busy: bool,
    error: Option<&'static str>,
}

fn text_field<H: ConnectHost + 'static>(
    p: &Pal,
    edit: &TextEdit,
    spec: FieldSpec,
    lens: impl for<'a> Fn(&'a mut H) -> Option<&'a mut TextEdit> + 'static,
    on_change: Option<impl Fn(&mut H, &mut Tx) + 'static>,
) -> El {
    let mut input = TextInput::new(edit)
        .large()
        .width(None)
        .spellcheck(false)
        .disabled(spec.busy)
        .label(spec.label)
        .placeholder(spec.placeholder)
        .selection_style(p.field_selection)
        .reveal_caret_on_focus(true)
        .invalid(spec.error.is_some())
        .on_edit_opt(lens)
        .on_submit(|s: &mut H, tx: &mut Tx| submit(s, tx));
    if spec.code {
        input = input.text_style(CODE_INPUT);
    }
    if spec.secure {
        input = input.secure();
    }
    if let Some(msg) = spec.error {
        input = input.description(msg);
    }
    if let Some(cb) = on_change {
        input = input.on_change(cb);
    }
    let mut built = input.build(&kit(p)).key(spec.key);
    if spec.error.is_some() {
        built = built.described_by(spec.err_key);
    }
    field_block(p, spec.label, spec.hint, built, spec.error.map(|m| (spec.err_key.to_owned(), m)))
}

#[inline(never)]
fn field_label(p: &Pal, label: &'static str, hint: Option<&'static str>) -> El {
    row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(text(label).font(LABEL).color(p.text))
        .children(hint.map(|h| text(h).font(HINT_TEXT).color(p.faint)))
}

#[inline(never)]
fn field_error(p: &Pal, key: String, msg: &'static str) -> El {
    text(msg).key(key).role("alert").font(ERROR_TEXT).color(p.danger).wrap()
}

#[inline(never)]
fn field_block(p: &Pal, label: &'static str, hint: Option<&'static str>, control: El, error: Option<(String, &'static str)>) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(field_label(p, label, hint))
        .child(control)
        .children(error.map(|(k, m)| field_error(p, k, m)))
}

#[inline(never)]
fn rows_group(p: &Pal, key: &'static str, label: &'static str, hint: Option<&'static str>, rows: Vec<El>, error: Option<(String, &'static str)>, add_btn: El) -> El {
    col()
        .key(key)
        .role("group")
        .label_static(label)
        .w_full()
        .gap(8.0)
        .child(field_label(p, label, hint))
        .children(rows)
        .children(error.map(|(k, m)| field_error(p, k, m)))
        .child(row().w_full().child(add_btn))
}

#[inline(never)]
fn row_line(p: &Pal, key: String, left: El, right: El, remove: El, error: Option<(String, &'static str)>) -> El {
    col()
        .key(key)
        .w_full()
        .gap(4.0)
        .child(row().w_full().center_y().gap(8.0).child(left).child(right).child(remove))
        .children(error.map(|(k, m)| field_error(p, k, m)))
}

#[inline(never)]
fn build_frame(p: &Pal, scroller: El, server_error: Option<String>, phase: Option<Phase>, submit_btn: El) -> El {
    let error_row = server_error.map(|msg| {
        row()
            .key("connect-custom-error")
            .w_full()
            .gap(8.0)
            .child(icon(&ic::CIRCLE_BAN_SIGN, 14.0).color(p.danger).mt(3.0))
            .child(text(msg).role("alert").font(BODY).color(p.text).wrap().grow(1.0).shrink())
    });
    let status = phase.map(|ph| {
        let label = match ph {
            Phase::Saving => t!("rune.connect.custom.status.saving"),
            Phase::Loading => t!("rune.connect.custom.status.loading"),
        };
        row()
            .key("connect-custom-status")
            .role("status")
            .center_y()
            .gap(8.0)
            .child(opencode_ui::style::activity_ring_sized(p, 16.0))
            .child(text(label).font(BODY).color(p.muted))
    });
    let actions = row().w_full().center_y().gap(8.0).children(status).child(spacer()).child(submit_btn);
    let footer = col()
        .key("connect-custom-footer")
        .w_full()
        .shrink()
        .child(rune::hairline(p.border).mx(-8.0))
        .child(col().w_full().px(8.0).pt(12.0).gap(12.0).children(error_row).child(actions));
    col().key("connect-custom").w_full().grow(1.0).shrink().min_h(0.0).px(8.0).pb(12.0).child(scroller).child(footer)
}

fn protocol_group<H: ConnectHost + 'static>(p: &Pal, selected: Package, busy: bool) -> El {
    let group = RadioGroup::new()
        .key("connect-custom-protocol")
        .label(t!("rune.connect.custom.protocol.label"))
        .hide_label()
        .horizontal()
        .gap(16.0)
        .disabled(busy)
        .item(
            RadioItem::new(t!("rune.connect.custom.protocol.openai"), selected == Package::OpenAiCompatible)
                .key("openai")
                .on_select_tx(|s: &mut H, tx: &mut Tx| set_package(s, Package::OpenAiCompatible, tx)),
        )
        .item(
            RadioItem::new(t!("rune.connect.custom.protocol.anthropic"), selected == Package::AnthropicCompatible)
                .key("anthropic")
                .on_select_tx(|s: &mut H, tx: &mut Tx| set_package(s, Package::AnthropicCompatible, tx)),
        )
        .build(&kit(p));
    field_block(p, t!("rune.connect.custom.protocol.label"), None, group, None)
}

fn models_section<H: ConnectHost + 'static>(p: &Pal, form: &Form, busy: bool) -> El {
    let can_remove = form.models.len() > 1;
    let rows = form
        .models
        .iter()
        .map(|m| {
            let rid = m.id;
            let err = form.errors.get(&ErrorKey::Model(rid)).map(|e| e.message());
            let err_key = format!("connect-custom-model-err-{rid}");
            let mut id_in = TextInput::new(&m.model_id)
                .large()
                .width(None)
                .text_style(CODE_INPUT)
                .spellcheck(false)
                .disabled(busy)
                .label(t!("rune.connect.custom.models.id"))
                .placeholder(t!("rune.connect.custom.models.id.placeholder"))
                .selection_style(p.field_selection)
        .reveal_caret_on_focus(true)
                .invalid(err.is_some())
                .on_edit_opt(move |s: &mut H| s.connect_mut().custom_model_mut(rid, true))
                .on_change(move |s: &mut H, tx: &mut Tx| clear_error(s, ErrorKey::Model(rid), true, tx))
                .on_submit(|s: &mut H, tx: &mut Tx| submit(s, tx));
            if let Some(msg) = err {
                id_in = id_in.description(msg);
            }
            let mut id_el = id_in.build(&kit(p)).key(format!("connect-custom-model-id-{rid}")).grow(1.0).shrink().min_w(0.0);
            if err.is_some() {
                id_el = id_el.described_by(err_key.clone());
            }
            let name_el = TextInput::new(&m.name)
                .large()
                .width(None)
                .spellcheck(false)
                .disabled(busy)
                .label(t!("rune.connect.custom.models.name"))
                .placeholder(t!("rune.connect.custom.models.name.placeholder"))
                .selection_style(p.field_selection)
        .reveal_caret_on_focus(true)
                .on_edit_opt(move |s: &mut H| s.connect_mut().custom_model_mut(rid, false))
                .on_submit(|s: &mut H, tx: &mut Tx| submit(s, tx))
                .build(&kit(p))
                .key(format!("connect-custom-model-name-{rid}"))
                .grow(1.0)
                .shrink()
                .min_w(0.0);
            let remove = IconButton::new(&ic::TRASH)
                .variant(IconButtonVariant::GhostMuted)
                .label(t!("rune.connect.custom.models.remove"))
                .disabled(busy || !can_remove)
                .on_press(move |s: &mut H, tx: &mut Tx| remove_model(s, rid, tx))
                .build(&kit(p))
                .key(format!("connect-custom-model-remove-{rid}"));
            row_line(p, format!("connect-custom-model-row-{rid}"), id_el, name_el, remove, err.map(|m| (err_key, m)))
        })
        .collect();
    #[allow(deprecated)]
    let add = ui::button(t!("rune.connect.custom.models.add"), ButtonVariant::GhostMuted)
        .size(ButtonSize::Small)
        .icon(&ic::PLUS)
        .disabled(busy)
        .on_press(|s: &mut H, tx: &mut Tx| add_model(s, tx))
        .build(&kit(p))
        .key("connect-custom-model-add");
    let section_err = form.errors.get(&ErrorKey::Models).map(|e| ("connect-custom-models-err".into(), e.message()));
    rows_group(p, "connect-custom-models", t!("rune.connect.custom.models.label"), None, rows, section_err, add)
}

fn headers_section<H: ConnectHost + 'static>(p: &Pal, form: &Form, busy: bool) -> El {
    let rows = form
        .headers
        .iter()
        .map(|h| {
            let rid = h.id;
            let err = form.errors.get(&ErrorKey::Header(rid)).map(|e| e.message());
            let err_key = format!("connect-custom-header-err-{rid}");
            let name_bad = err.is_some() && h.name.text.trim().is_empty();
            let val_bad = err.is_some() && h.value.text.trim().is_empty();
            let mut name_in = TextInput::new(&h.name)
                .large()
                .width(None)
                .text_style(CODE_INPUT)
                .spellcheck(false)
                .disabled(busy)
                .label(t!("rune.connect.custom.headers.name"))
                .placeholder(t!("rune.connect.custom.headers.name.placeholder"))
                .selection_style(p.field_selection)
        .reveal_caret_on_focus(true)
                .invalid(name_bad)
                .on_edit_opt(move |s: &mut H| s.connect_mut().custom_header_mut(rid, true))
                .on_change(move |s: &mut H, tx: &mut Tx| clear_error(s, ErrorKey::Header(rid), false, tx))
                .on_submit(|s: &mut H, tx: &mut Tx| submit(s, tx));
            if let Some(msg) = err.filter(|_| name_bad) {
                name_in = name_in.description(msg);
            }
            let mut name_el = name_in.build(&kit(p)).key(format!("connect-custom-header-name-{rid}")).grow(1.0).shrink().min_w(0.0);
            if name_bad {
                name_el = name_el.described_by(err_key.clone());
            }
            let mut val_in = TextInput::new(&h.value)
                .large()
                .width(None)
                .text_style(CODE_INPUT)
                .spellcheck(false)
                .disabled(busy)
                .label(t!("rune.connect.custom.headers.value"))
                .placeholder(t!("rune.connect.custom.headers.value.placeholder"))
                .selection_style(p.field_selection)
        .reveal_caret_on_focus(true)
                .invalid(val_bad)
                .on_edit_opt(move |s: &mut H| s.connect_mut().custom_header_mut(rid, false))
                .on_change(move |s: &mut H, tx: &mut Tx| clear_error(s, ErrorKey::Header(rid), false, tx))
                .on_submit(|s: &mut H, tx: &mut Tx| submit(s, tx));
            if let Some(msg) = err.filter(|_| val_bad) {
                val_in = val_in.description(msg);
            }
            let mut val_el = val_in.build(&kit(p)).key(format!("connect-custom-header-value-{rid}")).grow(1.0).shrink().min_w(0.0);
            if val_bad {
                val_el = val_el.described_by(err_key.clone());
            }
            let remove = IconButton::new(&ic::TRASH)
                .variant(IconButtonVariant::GhostMuted)
                .label(t!("rune.connect.custom.headers.remove"))
                .disabled(busy)
                .on_press(move |s: &mut H, tx: &mut Tx| remove_header(s, rid, tx))
                .build(&kit(p))
                .key(format!("connect-custom-header-remove-{rid}"));
            row_line(p, format!("connect-custom-header-row-{rid}"), name_el, val_el, remove, err.map(|m| (err_key, m)))
        })
        .collect();
    #[allow(deprecated)]
    let add = ui::button(t!("rune.connect.custom.headers.add"), ButtonVariant::GhostMuted)
        .size(ButtonSize::Small)
        .icon(&ic::PLUS)
        .disabled(busy)
        .on_press(|s: &mut H, tx: &mut Tx| add_header(s, tx))
        .build(&kit(p))
        .key("connect-custom-header-add");
    rows_group(p, "connect-custom-headers", t!("rune.connect.custom.headers.label"), Some(t!("rune.connect.custom.headers.hint")), rows, None, add)
}

/// Renders the custom provider form with a scrollable fields body and a pinned submit footer.
pub fn view<H: ConnectHost + 'static>(open: &Open, p: &Pal) -> El {
    let (Some(submit_state), Some(form)) = (open.dialog.custom(), open.custom.as_deref()) else {
        return col();
    };
    let busy = submit_state.busy();
    let name_field = text_field::<H>(
        p,
        &form.name,
        FieldSpec {
            key: "connect-custom-name",
            err_key: "connect-custom-name-err",
            label: t!("rune.connect.custom.name.label"),
            hint: None,
            placeholder: t!("rune.connect.custom.name.placeholder"),
            code: false,
            secure: false,
            busy,
            error: form.errors.get(&ErrorKey::Name).map(|e| e.message()),
        },
        |s| s.connect_mut().custom_name_mut(),
        Some(|s: &mut H, tx: &mut Tx| on_name_change(s, tx)),
    )
    .grow(1.0)
    .shrink()
    .min_w(0.0);
    let id_field = text_field::<H>(
        p,
        &form.id,
        FieldSpec {
            key: "connect-custom-id",
            err_key: "connect-custom-id-err",
            label: t!("rune.connect.custom.id.label"),
            hint: None,
            placeholder: t!("rune.connect.custom.id.placeholder"),
            code: true,
            secure: false,
            busy,
            error: form.errors.get(&ErrorKey::Id).map(|e| e.message()),
        },
        |s| s.connect_mut().custom_id_mut(),
        Some(|s: &mut H, tx: &mut Tx| on_id_change(s, tx)),
    )
    .grow(1.0)
    .shrink()
    .min_w(0.0);
    let url_field = text_field::<H>(
        p,
        &form.base_url,
        FieldSpec {
            key: "connect-custom-url",
            err_key: "connect-custom-url-err",
            label: t!("rune.connect.custom.baseURL.label"),
            hint: None,
            placeholder: t!("rune.connect.custom.baseURL.placeholder"),
            code: true,
            secure: false,
            busy,
            error: form.errors.get(&ErrorKey::BaseUrl).map(|e| e.message()),
        },
        |s| s.connect_mut().custom_url_mut(),
        Some(|s: &mut H, tx: &mut Tx| clear_error(s, ErrorKey::BaseUrl, false, tx)),
    );
    let key_field = text_field::<H>(
        p,
        &form.api_key,
        FieldSpec {
            key: "connect-custom-key",
            err_key: "connect-custom-key-err",
            label: t!("rune.connect.custom.apiKey.label"),
            hint: Some(t!("rune.connect.custom.apiKey.hint")),
            placeholder: t!("provider.connect.apiKey.placeholder"),
            code: false,
            secure: true,
            busy,
            error: None,
        },
        |s| s.connect_mut().custom_key_mut(),
        None::<fn(&mut H, &mut Tx)>,
    );
    let fields = col()
        .w_full()
        .px(8.0)
        .pb(12.0)
        .gap(16.0)
        .child(super::step_text(p, t!("rune.connect.custom.description").into()))
        .child(protocol_group::<H>(p, form.package, busy))
        .child(row().w_full().gap(12.0).child(name_field).child(id_field))
        .child(url_field)
        .child(key_field)
        .child(models_section::<H>(p, form, busy))
        .child(headers_section::<H>(p, form, busy));
    let viewport = col().w_full().shrink().min_h(0.0);
    let scroller = opencode_ui::scroller::scroller("connect-custom-content").build::<H>(p, viewport, col().w_full().child(fields));
    let submit_btn = ui::button(t!("rune.connect.custom.submit"), ButtonVariant::Submit)
        .disabled(busy)
        .on_press(|s: &mut H, tx: &mut Tx| submit(s, tx))
        .build(&kit(p))
        .key("connect-custom-submit")
        .busy(busy);
    build_frame(p, scroller, submit_state.error().map(str::to_owned), submit_state.phase(), submit_btn)
}