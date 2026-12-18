//! Step 1 of the custom provider wizard: API format, display name, ID, base URL, API key, headers.

use opencode_i18n::t;
use opencode_ui::palette::{Pal, kit};
use rune::{El, TextEdit, Tx, col, row};
#[allow(deprecated)]
use rune_kit::{ButtonSize, ButtonVariant, IconButton, IconButtonVariant, RadioGroup, RadioItem, TextInput};
use rune_theme_opencode::icons as ic;

use super::{CODE_INPUT, FieldSpec, build_frame, clear_error, continue_to_models, field_block, field_error, field_label, text_field};
use crate::ConnectHost;
use crate::custom::{self, ErrorKey, Form, IdMode, Package};
use crate::ui;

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
                .on_change(move |s: &mut H, tx: &mut Tx| clear_error(s, ErrorKey::Header(rid), tx))
                .on_submit(|s: &mut H, tx: &mut Tx| continue_to_models(s, tx));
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
                .on_change(move |s: &mut H, tx: &mut Tx| clear_error(s, ErrorKey::Header(rid), tx))
                .on_submit(|s: &mut H, tx: &mut Tx| continue_to_models(s, tx));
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
            col()
                .key(format!("connect-custom-header-row-{rid}"))
                .w_full()
                .gap(4.0)
                .child(row().w_full().center_y().gap(8.0).child(name_el).child(val_el).child(remove))
                .children(err.map(|m| field_error(p, err_key, m)))
        })
        .collect::<Vec<_>>();
    #[allow(deprecated)]
    let add = ui::button(t!("rune.connect.custom.headers.add"), ButtonVariant::GhostMuted)
        .size(ButtonSize::Small)
        .icon(&ic::PLUS)
        .disabled(busy)
        .on_press(|s: &mut H, tx: &mut Tx| add_header(s, tx))
        .build(&kit(p))
        .key("connect-custom-header-add");
    col()
        .key("connect-custom-headers")
        .role("group")
        .label_static(t!("rune.connect.custom.headers.label"))
        .w_full()
        .gap(8.0)
        .child(field_label(p, t!("rune.connect.custom.headers.label"), Some(t!("rune.connect.custom.headers.hint"))))
        .children(rows)
        .child(row().w_full().child(add))
}

pub(super) fn view<H: ConnectHost + 'static>(form: &Form, busy: bool, p: &Pal) -> El {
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
        |s, tx| continue_to_models(s, tx),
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
        |s, tx| continue_to_models(s, tx),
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
        Some(|s: &mut H, tx: &mut Tx| clear_error(s, ErrorKey::BaseUrl, tx)),
        |s, tx| continue_to_models(s, tx),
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
        |s, tx| continue_to_models(s, tx),
    );
    let fields = col()
        .w_full()
        .px(8.0)
        .pb(12.0)
        .gap(16.0)
        .child(crate::steps::step_text(p, t!("rune.connect.custom.description").into()))
        .child(protocol_group::<H>(p, form.package, busy))
        .child(row().w_full().gap(12.0).child(name_field).child(id_field))
        .child(url_field)
        .child(key_field)
        .child(headers_section::<H>(p, form, busy));
    let viewport = col().w_full().shrink().min_h(0.0);
    let scroller = opencode_ui::scroller::scroller("connect-custom-content").build::<H>(p, viewport, col().w_full().child(fields));
    let next_btn = ui::button(t!("common.continue"), ButtonVariant::Submit)
        .disabled(busy)
        .on_press(|s: &mut H, tx: &mut Tx| continue_to_models(s, tx))
        .build(&kit(p))
        .key("connect-custom-next");
    build_frame(p, scroller, None, None, None, next_btn)
}