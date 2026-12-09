//! The `Composer` JS service exposed alongside `Browser` (`plugin_host::native::browser`).

use std::rc::Rc;

use opencode_plugin_runtime::bindings::{Encoded, services::composer as binding};
use opencode_plugin_runtime::js::{HostCtx, JsResult, Val};
use opencode_plugin_spec as spec;
use rune::Tx;
use session_view::composer::ComposerHost as _;

use super::super::super::cx::{self, Dep, Request};
use super::super::super::services::{composer_state, lazy_signals, spec_half, with_app};
use super::super::super::vm::Vmx;
use crate::{App, Route};

fn composer_editable(s: &App) -> bool {
    s.has_composer() && !s.settings_open()
}

fn focus_composer(s: &mut App, tx: &mut Tx) {
    if !composer_editable(s) {
        return;
    }
    s.search.focused = false;
    s.kernel.slots.get_mut(&crate::find::FIND).input.focused = false;
    s.kernel.slots.get_mut(&crate::panels::SIDE).focus.blur();
    super::super::super::blur_fields(s);
    s.composer.focused = true;
    tx.focus("prompt", tx.focus_visible());
}

struct ComposerServiceHost {
    vmx: Rc<Vmx>,
}

impl binding::Service for ComposerServiceHost {
    fn insert_pill(&self, _ctx: &mut HostCtx<'_>, id: String, label: String) -> JsResult<()> {
        with_app("Composer.InsertPill", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if !composer_editable(s) {
                    return;
                }
                tx.instant();
                if !s.composer.text.is_empty() && !s.composer.text.ends_with(char::is_whitespace) {
                    s.composer.insert(" ");
                }
                s.composer.insert_pill(id, &label);
                s.composer.insert(" ");
                s.composer.mark_edited();
                s.composer_on_change(tx);
                focus_composer(s, tx);
            }));
            Ok(())
        })
    }

    fn active(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        cx::read(Dep::Composer);
        with_app("Composer.Active", |app| Ok(app.has_composer()))
    }

    fn directory(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<String>> {
        cx::read(Dep::Composer);
        with_app("Composer.Directory", |app| Ok(app.composer_directory().into()))
    }

    fn model(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Option<spec::ComposerModel>>> {
        cx::read(Dep::Composer);
        with_app("Composer.Model", |app| {
            use crate::pickers::PickerHost as _;
            let selection = app.selection();
            let found = app
                .pickers()
                .catalog
                .models
                .iter()
                .find(|m| m.provider == selection.model.provider && m.id == selection.model.id);
            let out = found.map(|m| {
                let variant = (!selection.model.variant.is_empty()
                    && selection.model.variant != "default")
                    .then(|| selection.model.variant.clone());
                spec::ComposerModel {
                    provider_id: m.provider.clone(),
                    model_id: m.id.clone(),
                    name: m.name.clone(),
                    variant,
                }
            });
            Ok(out.into())
        })
    }

    fn picker(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Option<spec::ComposerPicker>> {
        cx::read(Dep::Composer);
        with_app("Composer.Picker", |app| {
            Ok(app.composer_ext.pickers.open().and_then(|k| spec::ComposerPicker::parse(k.key())))
        })
    }

    fn text(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<String>> {
        cx::read(Dep::ComposerText);
        with_app("Composer.Text", |app| Ok(app.composer.text.clone().into()))
    }

    fn set_text(&self, _ctx: &mut HostCtx<'_>, text: String) -> JsResult<()> {
        with_app("Composer.SetText", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if !composer_editable(s) {
                    return;
                }
                tx.instant();
                // Replace via select-all + insert to preserve undo history rather than wiping it.
                let len = s.composer.text.len();
                s.composer.set_selection(0, len);
                s.composer.insert(&text);
                if text.is_empty() && !s.composer.text.is_empty() {
                    s.composer.replace_text(String::new());
                }
                s.composer.mark_edited();
                s.composer_on_change(tx);
                crate::plugin_host::bump();
            }));
            Ok(())
        })
    }

    fn insert_text(&self, _ctx: &mut HostCtx<'_>, text: String) -> JsResult<()> {
        with_app("Composer.InsertText", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if !composer_editable(s) {
                    return;
                }
                tx.instant();
                s.composer.insert(&text);
                s.composer.mark_edited();
                s.composer_on_change(tx);
                crate::plugin_host::bump();
            }));
            Ok(())
        })
    }

    fn focus(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        with_app("Composer.Focus", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if !composer_editable(s) {
                    return;
                }
                tx.instant();
                focus_composer(s, tx);
            }));
            Ok(())
        })
    }

    fn set_model(
        &self,
        _ctx: &mut HostCtx<'_>,
        provider_id: String,
        model_id: String,
        variant: Option<String>,
    ) -> JsResult<()> {
        with_app("Composer.SetModel", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                use crate::pickers::{Effort, PickerHost as _};
                if !composer_editable(s) {
                    return;
                }
                let known = s
                    .composer_ext
                    .pickers
                    .catalog
                    .models
                    .iter()
                    .any(|m| m.provider == provider_id && m.id == model_id);
                if !known {
                    return;
                }
                tx.instant();
                let scope = s.picker_scope();
                let mut selection = s.selection();
                let (var, effort) = match variant.as_deref() {
                    Some(v) if !v.is_empty() && v != "default" => (v.to_owned(), Effort::Chosen),
                    Some(_) => (String::new(), Effort::Chosen),
                    None => (String::new(), Effort::Inherited),
                };
                selection.model = opencode_kit::model::ModelRef {
                    provider: provider_id.clone(),
                    id: model_id.clone(),
                    variant: var,
                };
                selection.effort = effort;
                let key = format!("{provider_id}:{model_id}");
                s.composer_ext.pickers.prefs.picked(&key);
                let draft = s.picker_draft();
                s.composer_ext.pickers.pick(scope.clone(), selection, draft);
                crate::pickers::saved::save(s, &scope);
                crate::plugin_host::bump();
            }));
            Ok(())
        })
    }

    fn quotable(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        cx::read(Dep::Composer);
        with_app("Composer.Quotable", |app| {
            Ok(crate::quote::QuoteHost::quote_session(app).is_some())
        })
    }

    fn attach_quote(&self, _ctx: &mut HostCtx<'_>, q: spec::ComposerQuoteSpec) -> JsResult<()> {
        with_app("Composer.AttachQuote", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if !composer_editable(s) || crate::quote::QuoteHost::quote_session(s).is_none() {
                    return;
                }
                // `quote_text` normalizes whitespace and truncates cleanly at `MAX_LEN`.
                let (text, _truncated) = crate::quote::quote_text(&q.text);
                if text.is_empty() {
                    return;
                }
                let mut obj = serde_json::Map::new();
                if let Some(label) = q.label.filter(|l| !l.is_empty()) {
                    if q.source.as_deref().is_none_or(str::is_empty) {
                        obj.insert("subject".into(), serde_json::Value::String(label.clone()));
                    }
                    obj.insert("label".into(), serde_json::Value::String(label));
                }
                if let Some(src) = q.source.filter(|x| !x.is_empty()) {
                    obj.insert("subject".into(), serde_json::Value::String(src));
                }
                if let Some(mid) = q.message_id.filter(|m| !m.is_empty()) {
                    obj.insert("messageID".into(), serde_json::Value::String(mid));
                }
                let source = (!obj.is_empty()).then_some(serde_json::Value::Object(obj));
                let quote = opencode_kit::model::Quote { text, comment: None, source };
                tx.instant();
                s.kernel.slots.get_mut(&crate::quote::QUOTE).push(quote);
                if q.focus.unwrap_or(true) {
                    focus_composer(s, tx);
                }
                crate::plugin_host::bump();
            }));
            Ok(())
        })
    }

    fn set_ghost_text(
        &self,
        _ctx: &mut HostCtx<'_>,
        text: Option<String>,
        opts: Option<spec::GhostTextOptions>,
    ) -> JsResult<()> {
        let kind = opts.and_then(|o| o.kind).unwrap_or(spec::GhostTextKind::Suggestion);
        let text = text.filter(|s| !s.trim().is_empty());
        cx::ask(
            &self.vmx.half.id,
            Request::ComposerGhostText { vm: self.vmx.vm.get(), text, kind },
        );
        Ok(())
    }

    fn clear_ghost_text(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        cx::ask(
            &self.vmx.half.id,
            Request::ComposerGhostText {
                vm: self.vmx.vm.get(),
                text: None,
                kind: spec::GhostTextKind::Suggestion,
            },
        );
        Ok(())
    }

    fn focused(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        cx::read(Dep::ComposerFocus);
        with_app("Composer.Focused", |app| {
            Ok(composer_editable(app) && rune::Tracked::untracked(&app.composer).focused)
        })
    }

    fn composing(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        cx::read(Dep::ComposerFocus);
        with_app("Composer.Composing", |app| {
            Ok(composer_editable(app) && rune::Tracked::untracked(&app.composer).is_composing())
        })
    }

    fn set_variant(&self, _ctx: &mut HostCtx<'_>, variant: Option<String>) -> JsResult<bool> {
        with_app("Composer.SetVariant", |app| {
            use crate::pickers::{Effort, PickerHost as _};
            if !composer_editable(app) {
                return Ok(false);
            }
            let selection = app.selection();
            let Some(model) = app
                .composer_ext
                .pickers
                .catalog
                .models
                .iter()
                .find(|m| m.provider == selection.model.provider && m.id == selection.model.id)
            else {
                return Ok(false);
            };
            let normalized = match variant.as_deref() {
                None | Some("") | Some("default") => String::new(),
                Some(v) => {
                    if !model.variants.iter().any(|x| x == v) {
                        return Ok(false);
                    }
                    v.to_owned()
                }
            };
            let want_provider = selection.model.provider.clone();
            let want_id = selection.model.id.clone();
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if !composer_editable(s) {
                    return;
                }
                let scope = s.picker_scope();
                let mut sel = s.selection();
                if sel.model.provider != want_provider || sel.model.id != want_id {
                    return;
                }
                tx.instant();
                let key = sel.model.key();
                sel.model.variant = normalized.clone();
                sel.effort = Effort::Chosen;
                s.composer_ext.pickers.prefs.set_variant(&key, &normalized);
                let draft = s.picker_draft();
                s.composer_ext.pickers.pick(scope.clone(), sel, draft);
                crate::pickers::saved::save(s, &scope);
                crate::plugin_host::bump();
            }));
            Ok(true)
        })
    }

    fn delivery(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Option<spec::ComposerDelivery>> {
        cx::read(Dep::Composer);
        cx::read(Dep::Routed);
        with_app("Composer.Delivery", |app| {
            if !composer_editable(app) {
                return Ok(None);
            }
            if app.kernel.slots.get(&crate::add_menu::ADD_MENU).shell() {
                return Ok(Some(spec::ComposerDelivery::Send));
            }
            match &*app.route {
                Route::Draft(_) => Ok(Some(spec::ComposerDelivery::Send)),
                Route::Session { id, .. } => {
                    cx::read(Dep::Session(id.clone()));
                    if app.busy(id) {
                        let d = match app.settings.follow_up {
                            crate::settings::FollowUp::Steer => spec::ComposerDelivery::Steer,
                            crate::settings::FollowUp::Queue => spec::ComposerDelivery::Queue,
                        };
                        Ok(Some(d))
                    } else if !app.session(id).is_some_and(opencode_kit::model::SessionInfo::has_revert)
                        && app.inbox_for(id).is_some_and(|i| i.steering().next().is_some())
                    {
                        Ok(Some(spec::ComposerDelivery::Steer))
                    } else {
                        Ok(Some(spec::ComposerDelivery::Send))
                    }
                }
                _ => Ok(None),
            }
        })
    }

    fn attach_file(
        &self,
        _ctx: &mut HostCtx<'_>,
        s: spec::ComposerFileAttachmentSpec,
    ) -> JsResult<Option<String>> {
        if s.path.trim().is_empty() {
            return Ok(None);
        }
        let plugin = &self.vmx.half.id;
        with_app("Composer.AttachFile", |app| {
            if !composer_editable(app) {
                return Ok(None);
            }
            let id = composer_state::next_attachment_id();
            composer_state::note_in_flight_add(app, plugin, &id);
            cx::ask(plugin, Request::ComposerAttachFile { id: id.clone(), spec: s });
            Ok(Some(id))
        })
    }

    fn attach_note(
        &self,
        _ctx: &mut HostCtx<'_>,
        s: spec::ComposerNoteAttachmentSpec,
    ) -> JsResult<Option<String>> {
        if s.text.trim().is_empty() {
            return Ok(None);
        }
        let plugin = &self.vmx.half.id;
        with_app("Composer.AttachNote", |app| {
            if !composer_editable(app) {
                return Ok(None);
            }
            let id = composer_state::next_attachment_id();
            composer_state::note_in_flight_add(app, plugin, &id);
            cx::ask(plugin, Request::ComposerAttachNote { id: id.clone(), spec: s });
            Ok(Some(id))
        })
    }

    fn update_attachment(
        &self,
        _ctx: &mut HostCtx<'_>,
        id: String,
        patch: spec::ComposerAttachmentPatch,
    ) -> JsResult<bool> {
        if id.is_empty() || patch.comment.as_deref().is_some_and(|c| c.trim().is_empty()) {
            return Ok(false);
        }
        let plugin = &self.vmx.half.id;
        with_app("Composer.UpdateAttachment", |app| {
            if !composer_editable(app) || !composer_state::attachment_exists(app, plugin, &id) {
                return Ok(false);
            }
            cx::ask(plugin, Request::ComposerUpdateAttachment { id, patch });
            Ok(true)
        })
    }

    fn detach_attachment(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool> {
        if id.is_empty() {
            return Ok(false);
        }
        let plugin = &self.vmx.half.id;
        with_app("Composer.DetachAttachment", |app| {
            if !composer_editable(app) || !composer_state::attachment_exists(app, plugin, &id) {
                return Ok(false);
            }
            composer_state::note_in_flight_remove(app, plugin, &id);
            cx::ask(plugin, Request::ComposerDetachAttachment { id });
            Ok(true)
        })
    }

    fn send_attachment(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool> {
        if id.is_empty() {
            return Ok(false);
        }
        let plugin = &self.vmx.half.id;
        with_app("Composer.SendAttachment", |app| {
            if !composer_editable(app)
                || !crate::quote::QuoteHost::can_send_comment(app)
                || !composer_state::attachment_exists(app, plugin, &id)
            {
                return Ok(false);
            }
            composer_state::note_in_flight_remove(app, plugin, &id);
            cx::ask(plugin, Request::ComposerSendAttachment { id });
            Ok(true)
        })
    }
}

/// The `Composer` service.
pub fn composer(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(
        ctx,
        obj,
        spec_half(vmx.half.kind),
        Rc::new(ComposerServiceHost { vmx: vmx.clone() }),
    )?;
    lazy_signals(ctx, vmx, obj, binding::SERVICE, binding::SIGNALS)
}
