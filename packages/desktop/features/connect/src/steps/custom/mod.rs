//! Two-step custom provider form inside the Connect dialog: Step 1 collects endpoint details
//! ([`endpoint`]), Step 2 configures gateway auto-discovery and/or manual models with live
//! `models.dev` autocomplete and editable limits/capabilities ([`models`]).

mod endpoint;
mod models;

use std::time::Duration;

use opencode_i18n::t;
use opencode_kit::integration::{CatalogModel, CustomProviderInput};
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::{Pal, kit};
use rune::{El, TextEdit, TextStyle, Tx, col, icon, row, spacer, text};
use rune_kit::TextInput;
use rune_theme_opencode::icons as ic;
use rustc_hash::FxHashSet;

use crate::catalog;
use crate::custom::{CreateRequest, Discovery, ErrorKey, Form, Phase, Step, Submit, Suggestions};
use crate::dialog::{Event, Mode};
use crate::picker_reads;
use crate::run::{ConnectJob, ConnectReply, ConnectRequest};
use crate::ui::{BODY, LABEL};
use crate::{Connect, ConnectHost, Open};

/// Monospace field style (`lh / size = 18 / 13 = 1.38 >= 1.28`, safe from descender clipping).
pub(super) const CODE_INPUT: TextStyle = TextStyle::new(13.0, 440.0).mono().lh(18.0);
/// Compact monospace style for model IDs in suggestion rows and collapsed cards (`16 / 12 = 1.33`).
pub(super) const MONO_SM: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(16.0);
pub(super) const ERROR_TEXT: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
pub(super) const META_TEXT: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
pub(super) const HINT_TEXT: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);

#[derive(Clone, Copy)]
pub(super) enum ModelField {
    Id,
    Name,
    Context,
    Output,
}

impl Connect {
    pub(super) fn custom_form_mut(&mut self) -> Option<&mut Form> {
        self.dialog_mut()?.custom.as_deref_mut()
    }

    pub(super) fn custom_name_mut(&mut self) -> Option<&mut TextEdit> {
        Some(&mut self.custom_form_mut()?.name)
    }

    pub(super) fn custom_id_mut(&mut self) -> Option<&mut TextEdit> {
        Some(&mut self.custom_form_mut()?.id)
    }

    pub(super) fn custom_url_mut(&mut self) -> Option<&mut TextEdit> {
        Some(&mut self.custom_form_mut()?.base_url)
    }

    pub(super) fn custom_key_mut(&mut self) -> Option<&mut TextEdit> {
        Some(&mut self.custom_form_mut()?.api_key)
    }

    pub(super) fn custom_header_mut(&mut self, row_id: u32, is_name: bool) -> Option<&mut TextEdit> {
        let row = self.custom_form_mut()?.headers.iter_mut().find(|r| r.id == row_id)?;
        Some(if is_name { &mut row.name } else { &mut row.value })
    }

    pub(super) fn custom_discovery_path_mut(&mut self) -> Option<&mut TextEdit> {
        match &mut self.custom_form_mut()?.discovery {
            Discovery::On { path, .. } => Some(path),
            Discovery::Off => None,
        }
    }

    pub(super) fn custom_model_search_mut(&mut self) -> Option<&mut TextEdit> {
        Some(&mut self.custom_form_mut()?.model_search)
    }

    pub(super) fn custom_model_mut(&mut self, row_id: u32, field: ModelField) -> Option<&mut TextEdit> {
        let row = self.custom_form_mut()?.models.iter_mut().find(|r| r.id == row_id)?;
        Some(match field {
            ModelField::Id => &mut row.model_id,
            ModelField::Name => &mut row.name,
            ModelField::Context => &mut row.context,
            ModelField::Output => &mut row.output,
        })
    }
}

pub(super) fn clear_error(host: &mut dyn ConnectHost, key: ErrorKey, tx: &mut Tx) {
    tx.instant();
    if let Some(form) = host.connect_mut().custom_form_mut() {
        form.errors.remove(&key);
    }
}

pub(super) fn taken_ids(host: &dyn ConnectHost) -> FxHashSet<String> {
    let mut ids = FxHashSet::default();
    if let Some(list) = catalog::dialog_integrations(host) {
        ids.extend(list.iter().map(|i| i.id.clone()));
    }
    if let Some(list) = catalog::dialog_provider_infos(host) {
        ids.extend(list.iter().map(|p| p.id.clone()));
    }
    ids
}

pub(super) fn continue_to_models(host: &mut dyn ConnectHost, tx: &mut Tx) {
    tx.instant();
    let taken = taken_ids(host);
    let outcome = host.connect().dialog().and_then(|o| o.custom.as_deref()).map(|f| f.validate_endpoint(&taken));
    match outcome {
        Some(Ok(())) => {
            if let Some(form) = host.connect_mut().custom_form_mut() {
                form.errors.retain(|k, _| !matches!(k, ErrorKey::Name | ErrorKey::Id | ErrorKey::BaseUrl | ErrorKey::Header(_)));
            }
            crate::connect_event(host, Event::CustomStep(Step::Models), tx);
        }
        Some(Err(errors)) => {
            if let Some(form) = host.connect_mut().custom_form_mut() {
                form.errors.retain(|k, _| !matches!(k, ErrorKey::Name | ErrorKey::Id | ErrorKey::BaseUrl | ErrorKey::Header(_)));
                form.errors.extend(errors);
                if let Some(key) = form.first_endpoint_error_key() {
                    tx.focus(key.clone(), false);
                    tx.scroll_into_view_in("connect-custom-content", key);
                }
            }
        }
        None => {}
    }
}

pub(super) fn back_to_endpoint(host: &mut dyn ConnectHost, tx: &mut Tx) {
    tx.instant();
    if let Some(form) = host.connect_mut().custom_form_mut() {
        form.suggestions.close();
    }
    crate::connect_event(host, Event::CustomStep(Step::Endpoint), tx);
}

pub(super) fn submit(host: &mut dyn ConnectHost, tx: &mut Tx) {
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
                form.suggestions.close();
            }
            crate::connect_event(host, Event::CustomSubmitted(Box::new(input)), tx);
        }
        Some(Err(errors)) => {
            let endpoint_err = {
                let Some(form) = host.connect_mut().custom_form_mut() else { return };
                form.errors = errors;
                form.has_endpoint_errors()
            };
            if endpoint_err {
                crate::connect_event(host, Event::CustomStep(Step::Endpoint), tx);
                if let Some(key) = host.connect().dialog().and_then(|o| o.custom.as_deref()).and_then(Form::first_endpoint_error_key) {
                    tx.focus(key.clone(), false);
                    tx.scroll_into_view_in("connect-custom-content", key);
                }
            } else if let Some(key) = host.connect_mut().custom_form_mut().and_then(Form::first_models_error_key) {
                tx.focus(key.clone(), false);
                tx.scroll_into_view_in("connect-custom-content", key);
            }
        }
        None => {}
    }
}

pub(super) fn start_search(host: &mut dyn ConnectHost, delay_ms: u64) {
    if !host.is_live() {
        // In fixture/offline scenes, preserve any pre-seeded suggestions and still open the fallback row.
        if let Some(form) = host.connect_mut().custom_form_mut() {
            let generation = form.next_search.wrapping_add(1);
            form.next_search = generation;
            let items = form.suggestions.items().to_vec().into_boxed_slice();
            let active = (!items.is_empty()).then_some(0);
            form.suggestions = Suggestions::Ready { generation, items, active };
        }
        return;
    }
    let Some((server, session, query, generation)) = host.connect_mut().dialog_mut().and_then(|o| {
        let form = o.custom.as_deref_mut()?;
        let query = form.model_search.text.trim().to_owned().into_boxed_str();
        let generation = form.next_search_generation();
        Some((o.server.clone(), o.dialog.session, query, generation))
    }) else {
        return;
    };
    host.spawn_job_on(
        &server,
        ConnectJob::Server {
            delay: Duration::from_millis(delay_ms),
            request: ConnectRequest::SearchModelCatalog { session, generation, query },
        },
    );
}

/// Fetches initial models.dev suggestions once when entering Step 2 (if auto-discover is off) or
/// when focusing the model search box.
pub(crate) fn ensure_initial_search(host: &mut dyn ConnectHost, only_when_manual: bool) {
    let should = host.connect().dialog().and_then(|o| o.custom.as_deref()).is_some_and(|f| {
        !f.suggestions.is_open() && (!only_when_manual || !f.discovery.is_on())
    });
    if should {
        start_search(host, 0);
    }
}

/// Closes open autocomplete suggestions; returns `true` if Escape was consumed.
pub(crate) fn dismiss_suggestions(host: &mut dyn ConnectHost, tx: &mut Tx) -> bool {
    let open = host.connect().dialog().and_then(|o| o.custom.as_deref()).is_some_and(|f| f.suggestions.is_open());
    if !open {
        return false;
    }
    tx.instant();
    if let Some(form) = host.connect_mut().custom_form_mut() {
        form.suggestions.close();
    }
    true
}

/// Applies a completed `GET /api/experimental/model/catalog` response onto the open form.
pub(crate) fn apply_catalog(host: &mut dyn ConnectHost, reply_server: &ServerKey, session: u32, generation: u32, items: Box<[CatalogModel]>, tx: &mut Tx) {
    let matches = host.connect().dialog().is_some_and(|o| {
        host.same_peer_key(&o.server, reply_server) && o.dialog.session == session
    });
    if !matches {
        return;
    }
    if let Some(form) = host.connect_mut().custom_form_mut() {
        form.suggestions.apply(generation, items);
        tx.instant();
    }
}

/// Applies a `CustomCreated` reply, keeping `run.rs` compact.
pub(crate) fn apply_created(host: &mut dyn ConnectHost, reply_server: &ServerKey, session: u32, attempt: u32, result: Result<(), Box<str>>, tx: &mut Tx) {
    let matches = host.connect().dialog().is_some_and(|o| host.same_peer_key(&o.server, reply_server));
    if matches {
        crate::connect_event(host, Event::CustomSaveResult { session, attempt, result: result.map_err(String::from) }, tx);
    } else if result.is_ok() {
        catalog::sync_catalogs_on(host, reply_server, None);
    }
}

/// Dispatches `Effect::CustomSave`, deferring a read-only error when the window cannot write.
pub(crate) fn run_save(host: &mut dyn ConnectHost, server: &ServerKey, dir: Option<&str>, session: u32, attempt: u32, input: CustomProviderInput) {
    if !host.can_write() {
        let reply = ConnectReply::CustomCreated { session, attempt, result: Err(crate::run::read_only().into_boxed_str()) };
        host.spawn_job_on(server, ConnectJob::Defer { reply });
        return;
    }
    let req = ConnectRequest::CreateCustomProvider(Box::new(CreateRequest { session, attempt, dir: dir.map(str::to_owned), input }));
    host.spawn_job_on(server, ConnectJob::Server { delay: Duration::ZERO, request: req });
}

/// Refreshes catalogs after a custom provider save (invalidating non-default slots when saved globally).
pub(crate) fn run_sync(host: &mut dyn ConnectHost, server: &ServerKey, dir: Option<&str>) {
    if dir.is_none() {
        picker_reads::invalidate_non_default(host);
    }
    catalog::sync_catalogs_on(host, server, dir.map(str::to_owned));
}

pub(super) struct FieldSpec {
    pub key: &'static str,
    pub err_key: &'static str,
    pub label: &'static str,
    pub hint: Option<&'static str>,
    pub placeholder: &'static str,
    pub code: bool,
    pub secure: bool,
    pub busy: bool,
    pub error: Option<&'static str>,
}

pub(super) fn text_field<H: ConnectHost + 'static>(
    p: &Pal,
    edit: &TextEdit,
    spec: FieldSpec,
    lens: impl for<'a> Fn(&'a mut H) -> Option<&'a mut TextEdit> + 'static,
    on_change: Option<impl Fn(&mut H, &mut Tx) + 'static>,
    on_submit: impl Fn(&mut H, &mut Tx) + 'static,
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
        .on_submit(on_submit);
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
pub(super) fn field_label(p: &Pal, label: &'static str, hint: Option<&'static str>) -> El {
    row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(text(label).font(LABEL).color(p.text))
        .children(hint.map(|h| text(h).font(HINT_TEXT).color(p.faint)))
}

#[inline(never)]
pub(super) fn field_error(p: &Pal, key: String, msg: &'static str) -> El {
    text(msg).key(key).role("alert").font(ERROR_TEXT).color(p.danger).wrap()
}

#[inline(never)]
pub(super) fn field_block(p: &Pal, label: &'static str, hint: Option<&'static str>, control: El, error: Option<(String, &'static str)>) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(field_label(p, label, hint))
        .child(control)
        .children(error.map(|(k, m)| field_error(p, k, m)))
}

#[inline(never)]
pub(super) fn build_frame(p: &Pal, scroller: El, server_error: Option<String>, phase: Option<Phase>, leading: Option<El>, primary: El) -> El {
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
    let actions = row().w_full().center_y().gap(8.0).children(leading).children(status).child(spacer()).child(primary);
    let footer = col()
        .key("connect-custom-footer")
        .w_full()
        .shrink()
        .child(rune::hairline(p.border).mx(-8.0))
        .child(col().w_full().px(8.0).pt(12.0).gap(12.0).children(error_row).child(actions));
    col().key("connect-custom").w_full().grow(1.0).shrink().min_h(0.0).px(8.0).pb(12.0).child(scroller).child(footer)
}

/// Renders the active step of the custom provider wizard.
pub fn view<H: ConnectHost + 'static>(open: &Open, p: &Pal) -> El {
    let (Mode::Custom { step, submit: submit_state }, Some(form)) = (&open.dialog.mode, open.custom.as_deref()) else {
        return col();
    };
    match step {
        Step::Endpoint => endpoint::view::<H>(form, submit_state.busy(), p),
        Step::Models => models::view::<H>(form, submit_state, p),
    }
}