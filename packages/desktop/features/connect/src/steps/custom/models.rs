//! Step 2 of the custom provider wizard: gateway auto-discovery toggle plus manual models with
//! live `models.dev` autocomplete and editable context/output limits and capabilities.

use opencode_i18n::t;
use opencode_kit::integration::CatalogModel;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Pal, kit};
use rune::{Color, El, Key, KeyEvent, TextEdit, Transition, Tx, col, icon, row, spacer, text};
#[allow(deprecated)]
use rune_kit::{ButtonSize, ButtonVariant, Checkbox, IconButton, IconButtonVariant, RadioGroup, RadioItem, Switch, TextInput};
use rune_theme_opencode::icons as ic;

use super::{
    CODE_INPUT, META_TEXT, MONO_SM, ModelField, back_to_endpoint, build_frame, clear_error,
    ensure_initial_search, field_block, field_error, field_label, start_search, submit,
};
use crate::ConnectHost;
use crate::custom::{
    DEFAULT_CONTEXT_PLACEHOLDER, DEFAULT_OUTPUT_PLACEHOLDER, Discovery, DiscoveryFormat, ErrorKey,
    Form, ModelRow, SEARCH_DEBOUNCE_MS, Submit, format_tokens,
};
use crate::ui::{self, BODY_MED, LABEL};

#[derive(Clone, Copy)]
enum Cap {
    Tools,
    Images,
    Reasoning,
}

fn toggle_discovery(host: &mut dyn ConnectHost, on: bool, tx: &mut Tx) {
    tx.instant();
    if let Some(form) = host.connect_mut().custom_form_mut() {
        form.discovery.toggle(on);
        form.errors.remove(&ErrorKey::Models);
        form.errors.remove(&ErrorKey::DiscoveryPath);
        if on {
            form.suggestions.close();
        }
    }
}

fn set_discovery_format(host: &mut dyn ConnectHost, format: DiscoveryFormat, tx: &mut Tx) {
    tx.instant();
    if let Some(form) = host.connect_mut().custom_form_mut()
        && let Discovery::On { format: cur, .. } = &mut form.discovery
    {
        *cur = format;
    }
}

fn on_search_change(host: &mut dyn ConnectHost, tx: &mut Tx) {
    tx.instant();
    if let Some(form) = host.connect_mut().custom_form_mut() {
        form.errors.remove(&ErrorKey::Models);
    }
    start_search(host, SEARCH_DEBOUNCE_MS);
}

fn on_search_focus(host: &mut dyn ConnectHost, focused: bool, tx: &mut Tx) {
    if focused {
        tx.instant();
        ensure_initial_search(host, false);
    }
}

fn pick_suggestion(host: &mut dyn ConnectHost, index: usize, tx: &mut Tx) {
    tx.instant();
    let added = host.connect_mut().custom_form_mut().and_then(|form| {
        let entry = form.suggestions.items().get(index).cloned()?;
        Some(form.add_catalog_model(&entry))
    });
    if let Some((id, existed)) = added {
        let key = if existed { format!("connect-custom-model-id-{id}") } else { format!("connect-custom-model-card-{id}") };
        tx.scroll_into_view_in("connect-custom-content", key);
        if !existed {
            tx.focus("connect-custom-model-search", false);
        }
    }
}

fn add_query_model(host: &mut dyn ConnectHost, tx: &mut Tx) {
    tx.instant();
    let id = host.connect_mut().custom_form_mut().map(|form| {
        let q = form.model_search.text.clone();
        form.model_search = TextEdit::new("");
        form.add_blank_model(&q)
    });
    if let Some(id) = id {
        let key = format!("connect-custom-model-ctx-{id}");
        tx.focus(key.clone(), false);
        tx.scroll_into_view_in("connect-custom-content", key);
    }
}

fn add_blank_model(host: &mut dyn ConnectHost, tx: &mut Tx) {
    tx.instant();
    if let Some(form) = host.connect_mut().custom_form_mut() {
        let id = form.add_blank_model("");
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

fn set_expanded(host: &mut dyn ConnectHost, target: Option<u32>, tx: &mut Tx) {
    tx.instant();
    if let Some(form) = host.connect_mut().custom_form_mut() {
        let prev = form.expanded_model;
        form.expanded_model = target;
        if let Some(id) = target {
            form.suggestions.close();
            let key = format!("connect-custom-model-id-{id}");
            tx.focus(key.clone(), false);
            tx.scroll_into_view_in("connect-custom-content", key);
        } else if let Some(id) = prev {
            tx.focus(format!("connect-custom-model-edit-{id}"), false);
        }
    }
}

fn toggle_cap(host: &mut dyn ConnectHost, row_id: u32, cap: Cap, value: bool, tx: &mut Tx) {
    tx.instant();
    if let Some(row) = host.connect_mut().custom_form_mut().and_then(|f| f.models.iter_mut().find(|r| r.id == row_id)) {
        match cap {
            Cap::Tools => row.tools = value,
            Cap::Images => row.images = value,
            Cap::Reasoning => row.reasoning = value,
        }
        row.custom_caps = true;
    }
}

fn set_suggestion_active(host: &mut dyn ConnectHost, index: usize, inside: bool, tx: &mut Tx) {
    if inside && let Some(form) = host.connect_mut().custom_form_mut() {
        tx.instant();
        form.suggestions.set_active(Some(index));
    }
}

fn search_key(host: &mut dyn ConnectHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let state = host.connect().dialog().and_then(|o| o.custom.as_deref()).map(|f| {
        (f.suggestions.is_open(), f.suggestions.items().len(), f.suggestions.active(), f.suggestion_row_count(), !f.model_search.text.trim().is_empty())
    });
    let Some((open, item_len, active, total, has_query)) = state else { return false };
    match ev.key {
        Key::Escape if open => {
            tx.instant();
            if let Some(form) = host.connect_mut().custom_form_mut() {
                form.suggestions.close();
            }
            true
        }
        Key::Down | Key::Up if open && total > 0 => {
            tx.instant();
            if let Some(form) = host.connect_mut().custom_form_mut() {
                form.suggestions.move_active(ev.key == Key::Down, total);
                if let Some(idx) = form.suggestions.active() {
                    let key = if idx < item_len { format!("connect-custom-sug-{idx}") } else { "connect-custom-sug-add".into() };
                    tx.scroll_into_view_in("connect-custom-suggestions", key);
                }
            }
            true
        }
        Key::Enter if open => {
            if let Some(idx) = active {
                if idx < item_len {
                    pick_suggestion(host, idx, tx);
                } else {
                    add_query_model(host, tx);
                }
                return true;
            }
            if has_query {
                add_query_model(host, tx);
                return true;
            }
            false
        }
        Key::Enter if has_query => {
            add_query_model(host, tx);
            true
        }
        _ => false,
    }
}

fn discovery_card<H: ConnectHost + 'static>(p: &Pal, form: &Form, busy: bool) -> El {
    let on = form.discovery.is_on();
    let switch = Switch::new(on)
        .web()
        .label(t!("rune.connect.custom.discovery.label"))
        .hide_label()
        .disabled(busy)
        .on_toggle_tx(move |s: &mut H, tx: &mut Tx| toggle_discovery(s, !on, tx))
        .build(&kit(p))
        .key("connect-custom-discovery-toggle");
    let head = row()
        .w_full()
        .center_y()
        .gap(12.0)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(text(t!("rune.connect.custom.discovery.label")).font(LABEL).color(p.text))
                .child(text(t!("rune.connect.custom.discovery.description")).font(META_TEXT).color(p.muted).wrap()),
        )
        .child(switch);
    let mut card = col()
        .key("connect-custom-discovery")
        .w_full()
        .padding(12.0)
        .gap(12.0)
        .radius(8.0)
        .fill(p.layer2)
        .border(1.0, p.border)
        .border_layout()
        .child(head);
    if let Discovery::On { format, path } = &form.discovery {
        let formats = RadioGroup::new()
            .key("connect-custom-discovery-format")
            .label(t!("rune.connect.custom.discovery.format.label"))
            .hide_label()
            .horizontal()
            .gap(16.0)
            .disabled(busy)
            .item(
                RadioItem::new(t!("rune.connect.custom.discovery.format.openai"), *format == DiscoveryFormat::OpenAi)
                    .key("openai")
                    .on_select_tx(|s: &mut H, tx: &mut Tx| set_discovery_format(s, DiscoveryFormat::OpenAi, tx)),
            )
            .item(
                RadioItem::new(t!("rune.connect.custom.discovery.format.openrouter"), *format == DiscoveryFormat::OpenRouter)
                    .key("openrouter")
                    .on_select_tx(|s: &mut H, tx: &mut Tx| set_discovery_format(s, DiscoveryFormat::OpenRouter, tx)),
            )
            .item(
                RadioItem::new(t!("rune.connect.custom.discovery.format.litellm"), *format == DiscoveryFormat::LiteLlm)
                    .key("litellm")
                    .on_select_tx(|s: &mut H, tx: &mut Tx| set_discovery_format(s, DiscoveryFormat::LiteLlm, tx)),
            )
            .build(&kit(p));
        let err = form.errors.get(&ErrorKey::DiscoveryPath).map(|e| e.message());
        let mut path_in = TextInput::new(path)
            .large()
            .width(None)
            .text_style(CODE_INPUT)
            .spellcheck(false)
            .disabled(busy)
            .label(t!("rune.connect.custom.discovery.path.label"))
            .placeholder(format.default_path())
            .selection_style(p.field_selection)
            .reveal_caret_on_focus(true)
            .invalid(err.is_some())
            .on_edit_opt(|s: &mut H| s.connect_mut().custom_discovery_path_mut())
            .on_change(|s: &mut H, tx: &mut Tx| clear_error(s, ErrorKey::DiscoveryPath, tx))
            .on_submit(|s: &mut H, tx: &mut Tx| submit(s, tx));
        if let Some(msg) = err {
            path_in = path_in.description(msg);
        }
        let mut path_el = path_in.build(&kit(p)).key("connect-custom-discovery-path");
        if err.is_some() {
            path_el = path_el.described_by("connect-custom-discovery-path-err");
        }
        card = card
            .child(rune::hairline(p.border_muted))
            .child(field_block(p, t!("rune.connect.custom.discovery.format.label"), None, formats, None))
            .child(field_block(
                p,
                t!("rune.connect.custom.discovery.path.label"),
                Some(t!("rune.connect.custom.discovery.path.hint")),
                path_el,
                err.map(|m| ("connect-custom-discovery-path-err".into(), m)),
            ));
    }
    card
}

#[inline(never)]
fn suggestion_row_face(p: &Pal, idx: usize, entry: &CatalogModel, active: bool) -> El {
    let meta = format!("{} · {} · {}", format_tokens(entry.context), format_tokens(entry.output), entry.provider);
    let show_id = !entry.name.eq_ignore_ascii_case(&entry.id);
    row()
        .key(format!("connect-custom-sug-{idx}"))
        .role("option")
        .label(format!("{} ({})", entry.name, entry.id))
        .w_full()
        .min_h(30.0)
        .px(8.0)
        .py(4.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .fill(if active { p.hover } else { Color::TRANSPARENT })
        .transition(Transition::none())
        .child(text(entry.name.clone()).font(BODY_MED).color(p.text).shrink().min_w(0.0).truncate())
        .children(show_id.then(|| text(entry.id.clone()).font(MONO_SM).color(p.muted).shrink().min_w(0.0).truncate()))
        .child(spacer())
        .child(text(meta).font(META_TEXT).color(p.faint).shrink())
}

fn suggestions_box<H: ConnectHost + 'static>(p: &Pal, form: &Form) -> Option<El> {
    if !form.suggestions.is_open() {
        return None;
    }
    let items = form.suggestions.items();
    let show_add = form.show_add_query_row();
    if items.is_empty() && !show_add {
        return None;
    }
    let active = form.suggestions.active();
    let mut rows: Vec<El> = items
        .iter()
        .enumerate()
        .map(|(idx, entry)| {
            suggestion_row_face(p, idx, entry, active == Some(idx))
                .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| set_suggestion_active(s, idx, inside, tx))
                .on_press(move |s: &mut H, tx: &mut Tx| pick_suggestion(s, idx, tx))
        })
        .collect();
    if show_add {
        let idx = items.len();
        let label = t!("rune.connect.custom.models.addQuery", id = form.model_search.text.trim());
        rows.push(
            row()
                .key("connect-custom-sug-add")
                .role("option")
                .label(label.clone())
                .w_full()
                .min_h(30.0)
                .px(8.0)
                .py(4.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .focus_inset(p)
                .fill(if active == Some(idx) { p.hover } else { Color::TRANSPARENT })
                .transition(Transition::none())
                .child(icon(&ic::PLUS, 14.0).color(p.icon))
                .child(text(label).font(BODY_MED).color(p.text).shrink().min_w(0.0).truncate())
                .on_hover_change(move |s: &mut H, inside, tx: &mut Tx| set_suggestion_active(s, idx, inside, tx))
                .on_press(|s: &mut H, tx: &mut Tx| add_query_model(s, tx)),
        );
    }
    let list = col().w_full().gap(2.0).children(rows);
    let viewport = col().w_full().max_h(176.0).shrink().min_h(0.0);
    let scroller = opencode_ui::scroller::scroller("connect-custom-suggestions").build::<H>(p, viewport, list);
    Some(
        col()
            .key("connect-custom-suggestions-box")
            .role("listbox")
            .w_full()
            .padding(4.0)
            .radius(8.0)
            .fill(p.layer2)
            .border(1.0, p.border)
            .border_layout()
            .child(scroller),
    )
}

fn collapsed_model<H: ConnectHost + 'static>(p: &Pal, form: &Form, m: &ModelRow, busy: bool) -> El {
    let rid = m.id;
    let mid = m.model_id.text.trim();
    let mname = m.name.text.trim();
    let title = if !mname.is_empty() { mname } else if !mid.is_empty() { mid } else { t!("rune.connect.custom.models.unnamed") };
    let show_id = !mname.is_empty() && !mid.is_empty() && !mname.eq_ignore_ascii_case(mid);
    let invalid = m.has_error(&form.errors);
    let edit_btn = IconButton::new(&ic::EDIT)
        .variant(IconButtonVariant::GhostMuted)
        .label(t!("rune.connect.custom.models.edit"))
        .disabled(busy)
        .on_press(move |s: &mut H, tx: &mut Tx| set_expanded(s, Some(rid), tx))
        .build(&kit(p))
        .key(format!("connect-custom-model-edit-{rid}"));
    let remove_btn = IconButton::new(&ic::TRASH)
        .variant(IconButtonVariant::GhostMuted)
        .label(t!("rune.connect.custom.models.remove"))
        .disabled(busy)
        .on_press(move |s: &mut H, tx: &mut Tx| remove_model(s, rid, tx))
        .build(&kit(p))
        .key(format!("connect-custom-model-remove-{rid}"));
    row()
        .key(format!("connect-custom-model-card-{rid}"))
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(p.layer2)
        .border(1.0, if invalid { p.danger } else { p.border })
        .border_layout()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    row()
                        .w_full()
                        .gap(6.0)
                        .center_y()
                        .child(text(title.to_owned()).font(BODY_MED).color(p.text).shrink().min_w(0.0).truncate())
                        .children(show_id.then(|| text(mid.to_owned()).font(MONO_SM).color(p.muted).shrink().min_w(0.0).truncate())),
                )
                .child(text(m.summary()).font(META_TEXT).color(p.faint).truncate()),
        )
        .child(edit_btn)
        .child(remove_btn)
}

#[allow(clippy::too_many_arguments)]
fn model_input<H: ConnectHost + 'static>(
    p: &Pal,
    rid: u32,
    field: ModelField,
    edit: &TextEdit,
    key: String,
    label: &'static str,
    hint: Option<&'static str>,
    placeholder: &'static str,
    code: bool,
    busy: bool,
    err: Option<(&'static str, String)>,
    clear_key: Option<ErrorKey>,
) -> El {
    let mut input = TextInput::new(edit)
        .large()
        .width(None)
        .spellcheck(false)
        .disabled(busy)
        .label(label)
        .placeholder(placeholder)
        .selection_style(p.field_selection)
        .reveal_caret_on_focus(true)
        .invalid(err.is_some())
        .on_edit_opt(move |s: &mut H| s.connect_mut().custom_model_mut(rid, field))
        .on_submit(|s: &mut H, tx: &mut Tx| submit(s, tx));
    if code {
        input = input.text_style(CODE_INPUT);
    }
    if let Some((msg, _)) = &err {
        input = input.description(*msg);
    }
    if let Some(ck) = clear_key {
        input = input.on_change(move |s: &mut H, tx: &mut Tx| clear_error(s, ck, tx));
    }
    let mut built = input.build(&kit(p)).key(key);
    if let Some((_, ek)) = &err {
        built = built.described_by(ek.clone());
    }
    field_block(p, label, hint, built, err.map(|(m, ek)| (ek, m))).grow(1.0).shrink().min_w(0.0)
}

fn expanded_model<H: ConnectHost + 'static>(p: &Pal, form: &Form, m: &ModelRow, busy: bool) -> El {
    let rid = m.id;
    let id_err = form.errors.get(&ErrorKey::ModelId(rid)).map(|e| (e.message(), format!("connect-custom-model-id-err-{rid}")));
    let ctx_err = form.errors.get(&ErrorKey::ModelContext(rid)).map(|e| (e.message(), format!("connect-custom-model-ctx-err-{rid}")));
    let out_err = form.errors.get(&ErrorKey::ModelOutput(rid)).map(|e| (e.message(), format!("connect-custom-model-out-err-{rid}")));
    #[allow(deprecated)]
    let done_btn = ui::button(t!("rune.connect.custom.models.done"), ButtonVariant::GhostMuted)
        .size(ButtonSize::Small)
        .disabled(busy)
        .on_press(|s: &mut H, tx: &mut Tx| set_expanded(s, None, tx))
        .build(&kit(p))
        .key(format!("connect-custom-model-done-{rid}"));
    let remove_btn = IconButton::new(&ic::TRASH)
        .variant(IconButtonVariant::GhostMuted)
        .label(t!("rune.connect.custom.models.remove"))
        .disabled(busy)
        .on_press(move |s: &mut H, tx: &mut Tx| remove_model(s, rid, tx))
        .build(&kit(p))
        .key(format!("connect-custom-model-remove-{rid}"));
    let id_el = model_input::<H>(p, rid, ModelField::Id, &m.model_id, format!("connect-custom-model-id-{rid}"), t!("rune.connect.custom.models.id"), None, t!("rune.connect.custom.models.id.placeholder"), true, busy, id_err, Some(ErrorKey::ModelId(rid)));
    let name_el = model_input::<H>(p, rid, ModelField::Name, &m.name, format!("connect-custom-model-name-{rid}"), t!("rune.connect.custom.models.name"), None, t!("rune.connect.custom.models.name.placeholder"), false, busy, None, None);
    let ctx_el = model_input::<H>(p, rid, ModelField::Context, &m.context, format!("connect-custom-model-ctx-{rid}"), t!("rune.connect.custom.models.context.label"), Some(t!("rune.connect.custom.models.tokens")), DEFAULT_CONTEXT_PLACEHOLDER, true, busy, ctx_err, Some(ErrorKey::ModelContext(rid)));
    let out_el = model_input::<H>(p, rid, ModelField::Output, &m.output, format!("connect-custom-model-out-{rid}"), t!("rune.connect.custom.models.output.label"), Some(t!("rune.connect.custom.models.tokens")), DEFAULT_OUTPUT_PLACEHOLDER, true, busy, out_err, Some(ErrorKey::ModelOutput(rid)));
    let (tools, images, reasoning) = (m.tools, m.images, m.reasoning);
    let caps = row()
        .w_full()
        .gap(16.0)
        .center_y()
        .child(Checkbox::new(tools).label(t!("rune.connect.custom.models.cap.tools")).disabled(busy).on_toggle_tx(move |s: &mut H, tx: &mut Tx| toggle_cap(s, rid, Cap::Tools, !tools, tx)).build(&kit(p)).key(format!("connect-custom-model-tools-{rid}")))
        .child(Checkbox::new(images).label(t!("rune.connect.custom.models.cap.images")).disabled(busy).on_toggle_tx(move |s: &mut H, tx: &mut Tx| toggle_cap(s, rid, Cap::Images, !images, tx)).build(&kit(p)).key(format!("connect-custom-model-images-{rid}")))
        .child(Checkbox::new(reasoning).label(t!("rune.connect.custom.models.cap.reasoning")).disabled(busy).on_toggle_tx(move |s: &mut H, tx: &mut Tx| toggle_cap(s, rid, Cap::Reasoning, !reasoning, tx)).build(&kit(p)).key(format!("connect-custom-model-reasoning-{rid}")));
    let invalid = m.has_error(&form.errors);
    col()
        .key(format!("connect-custom-model-card-{rid}"))
        .w_full()
        .padding(12.0)
        .gap(12.0)
        .radius(8.0)
        .fill(p.layer2)
        .border(1.0, if invalid { p.danger } else { p.border })
        .border_layout()
        .child(row().w_full().center_y().gap(8.0).child(text(t!("rune.connect.custom.models.details")).font(BODY_MED).color(p.text)).child(spacer()).child(done_btn).child(remove_btn))
        .child(row().w_full().gap(10.0).child(id_el).child(name_el))
        .child(row().w_full().gap(10.0).child(ctx_el).child(out_el))
        .child(field_block(p, t!("rune.connect.custom.models.capabilities"), None, caps, None))
}

pub(super) fn view<H: ConnectHost + 'static>(form: &Form, submit_state: &Submit, p: &Pal) -> El {
    let busy = submit_state.busy();
    let models_err = form.errors.get(&ErrorKey::Models).map(|e| e.message());
    let mut search_in = TextInput::new(&form.model_search)
        .large()
        .width(None)
        .leading_icon(&ic::MAGNIFYING_GLASS)
        .spellcheck(false)
        .disabled(busy)
        .label(t!("rune.connect.custom.models.search.label"))
        .placeholder(t!("rune.connect.custom.models.search.placeholder"))
        .selection_style(p.field_selection)
        .reveal_caret_on_focus(true)
        .invalid(models_err.is_some())
        .on_edit_opt(|s: &mut H| s.connect_mut().custom_model_search_mut())
        .on_change(|s: &mut H, tx: &mut Tx| on_search_change(s, tx))
        .on_focus_change(|s: &mut H, focused, tx: &mut Tx| on_search_focus(s, focused, tx))
        .on_key(|s: &mut H, ev, tx| search_key(s, ev, tx))
        .on_submit(|s: &mut H, tx: &mut Tx| submit(s, tx));
    if let Some(msg) = models_err {
        search_in = search_in.description(msg);
    }
    let mut search_el = search_in.build(&kit(p)).key("connect-custom-model-search");
    if models_err.is_some() {
        search_el = search_el.described_by("connect-custom-models-err");
    }
    let cards: Vec<El> = form
        .models
        .iter()
        .map(|m| {
            if form.expanded_model == Some(m.id) {
                expanded_model::<H>(p, form, m, busy)
            } else {
                collapsed_model::<H>(p, form, m, busy)
            }
        })
        .collect();
    #[allow(deprecated)]
    let add_btn = ui::button(t!("rune.connect.custom.models.add"), ButtonVariant::GhostMuted)
        .size(ButtonSize::Small)
        .icon(&ic::PLUS)
        .disabled(busy)
        .on_press(|s: &mut H, tx: &mut Tx| add_blank_model(s, tx))
        .build(&kit(p))
        .key("connect-custom-model-add");
    let models_section = col()
        .key("connect-custom-models")
        .role("group")
        .label_static(t!("rune.connect.custom.models.label"))
        .w_full()
        .gap(8.0)
        .child(field_label(p, t!("rune.connect.custom.models.label"), form.discovery.is_on().then(|| t!("rune.connect.custom.models.hint"))))
        .child(search_el)
        .children(suggestions_box::<H>(p, form))
        .children(models_err.map(|m| field_error(p, "connect-custom-models-err".into(), m)))
        .children(cards)
        .child(row().w_full().child(add_btn));
    let fields = col()
        .w_full()
        .px(8.0)
        .pb(12.0)
        .gap(16.0)
        .child(crate::steps::step_text(p, t!("rune.connect.custom.models.description").into()))
        .child(discovery_card::<H>(p, form, busy))
        .child(models_section);
    let viewport = col().w_full().shrink().min_h(0.0);
    let scroller = opencode_ui::scroller::scroller("connect-custom-content").build::<H>(p, viewport, col().w_full().child(fields));
    let back_btn = ui::button(t!("rune.connect.custom.back"), ButtonVariant::Ghost)
        .disabled(busy)
        .on_press(|s: &mut H, tx: &mut Tx| back_to_endpoint(s, tx))
        .build(&kit(p))
        .key("connect-custom-back");
    let submit_btn = ui::button(t!("rune.connect.custom.submit"), ButtonVariant::Submit)
        .disabled(busy)
        .on_press(|s: &mut H, tx: &mut Tx| submit(s, tx))
        .build(&kit(p))
        .key("connect-custom-submit")
        .busy(busy);
    build_frame(p, scroller, submit_state.error().map(str::to_owned), submit_state.phase(), Some(back_btn), submit_btn)
}