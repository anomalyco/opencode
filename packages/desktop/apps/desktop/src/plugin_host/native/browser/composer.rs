//! The `Composer` JS service exposed alongside `Browser` (`plugin_host::native::browser`).

use std::rc::Rc;

use opencode_plugin_runtime::js::{
    HostCtx, JsResult, Val, arg_decode, arg_opt_decode, arg_opt_str, arg_str, method, record,
};
use opencode_plugin_spec as spec;
use rune::Tx;
use session_view::composer::ComposerHost as _;

use super::super::super::cx::{self, Dep, Request};
use super::super::super::services::{composer_state, lazy_signals, with_app};
use super::super::super::vm::Vmx;
use super::super::opt_str_val;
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

/// The `Composer` service.
pub fn composer(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    method(ctx, obj, "InsertPill", |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        let label = arg_str(ctx, args, 1)?;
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
        })?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Active", |_, _| {
        cx::read(Dep::Composer);
        let active = with_app("Composer.Active", |app| Ok(app.has_composer()))?;
        Ok(Val::bool(active))
    });
    method(ctx, obj, "Directory", |ctx, _| {
        cx::read(Dep::Composer);
        let dir = with_app("Composer.Directory", |app| Ok(app.composer_directory()))?;
        Ok(ctx.new_str(&dir))
    });
    method(ctx, obj, "Model", |ctx, _| {
        cx::read(Dep::Composer);
        let info = with_app("Composer.Model", |app| {
            use crate::pickers::PickerHost as _;
            let selection = app.selection();
            let found = app
                .pickers()
                .catalog
                .models
                .iter()
                .find(|m| m.provider == selection.model.provider && m.id == selection.model.id);
            Ok(found.map(|m| {
                let variant = (!selection.model.variant.is_empty() && selection.model.variant != "default")
                    .then(|| selection.model.variant.clone());
                (m.provider.clone(), m.id.clone(), m.name.clone(), variant)
            }))
        })?;
        Ok(match info {
            Some((provider, model_id, name, variant)) => record(ctx, 4, |o| {
                o.str("providerId", &provider);
                o.str("modelId", &model_id);
                o.str("name", &name);
                o.opt_str("variant", variant.as_deref());
            }),
            None => Val::NULL,
        })
    });
    method(ctx, obj, "Picker", |ctx, _| {
        cx::read(Dep::Composer);
        let picker = with_app("Composer.Picker", |app| {
            Ok(app.composer_ext.pickers.open().map(|k| k.key().to_owned()))
        })?;
        Ok(opt_str_val(ctx, picker.as_deref()))
    });
    method(ctx, obj, "Text", |ctx, _| {
        cx::read(Dep::ComposerText);
        let text = with_app("Composer.Text", |app| Ok(app.composer.text.clone()))?;
        Ok(ctx.new_str(&text))
    });
    method(ctx, obj, "SetText", |ctx, args| {
        let text = arg_str(ctx, args, 0)?;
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
        })?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "InsertText", |ctx, args| {
        let text = arg_str(ctx, args, 0)?;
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
        })?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Focus", |_, _| {
        with_app("Composer.Focus", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if !composer_editable(s) {
                    return;
                }
                tx.instant();
                focus_composer(s, tx);
            }));
            Ok(())
        })?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "SetModel", |ctx, args| {
        let provider_id = arg_str(ctx, args, 0)?;
        let model_id = arg_str(ctx, args, 1)?;
        let variant = arg_opt_str(ctx, args, 2)?;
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
        })?;
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "Quotable", |_, _| {
        cx::read(Dep::Composer);
        let quotable = with_app("Composer.Quotable", |app| {
            Ok(crate::quote::QuoteHost::quote_session(app).is_some())
        })?;
        Ok(Val::bool(quotable))
    });
    method(ctx, obj, "AttachQuote", |ctx, args| {
        let q: spec::ComposerQuoteSpec = arg_decode(ctx, args, 0, "ComposerQuoteSpec")?;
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
        })?;
        Ok(Val::UNDEFINED)
    });

    let plugin = vmx.half.id.clone();
    let v_ghost = vmx.clone();
    method(ctx, obj, "SetGhostText", move |ctx, args| {
        let text = arg_opt_str(ctx, args, 0)?;
        let decoded: composer_state::GhostTextOptions =
            arg_opt_decode(ctx, args, 1, "GhostTextOptions")?;
        let kind = decoded.kind.unwrap_or(spec::GhostTextKind::Suggestion);
        let text = text.filter(|s| !s.trim().is_empty());
        cx::ask(&v_ghost.half.id, Request::ComposerGhostText { vm: v_ghost.vm.get(), text, kind });
        Ok(Val::UNDEFINED)
    });

    let p_clear = plugin.clone();
    let v_clear = vmx.clone();
    method(ctx, obj, "ClearGhostText", move |_, _| {
        cx::ask(
            &p_clear,
            Request::ComposerGhostText {
                vm: v_clear.vm.get(),
                text: None,
                kind: spec::GhostTextKind::Suggestion,
            },
        );
        Ok(Val::UNDEFINED)
    });

    method(ctx, obj, "Focused", |_, _| {
        cx::read(Dep::ComposerFocus);
        let focused = with_app("Composer.Focused", |app| {
            Ok(composer_editable(app) && rune::Tracked::untracked(&app.composer).focused)
        })?;
        Ok(Val::bool(focused))
    });
    method(ctx, obj, "Composing", |_, _| {
        cx::read(Dep::ComposerFocus);
        let composing = with_app("Composer.Composing", |app| {
            Ok(composer_editable(app) && rune::Tracked::untracked(&app.composer).is_composing())
        })?;
        Ok(Val::bool(composing))
    });
    method(ctx, obj, "SetVariant", |ctx, args| {
        let variant = arg_opt_str(ctx, args, 0)?;
        let ok = with_app("Composer.SetVariant", |app| {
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
                let key = s.composer_ext.pickers.standard_key(&sel.model.key());
                sel.model.variant = normalized.clone();
                sel.effort = Effort::Chosen;
                s.composer_ext.pickers.prefs.set_variant(&key, &normalized);
                let draft = s.picker_draft();
                s.composer_ext.pickers.pick(scope.clone(), sel, draft);
                crate::pickers::saved::save(s, &scope);
                crate::plugin_host::bump();
            }));
            Ok(true)
        })?;
        Ok(Val::bool(ok))
    });
    method(ctx, obj, "Delivery", |ctx, _| {
        cx::read(Dep::Composer);
        cx::read(Dep::Routed);
        let delivery = with_app("Composer.Delivery", |app| {
            if !composer_editable(app) {
                return Ok(None::<&'static str>);
            }
            if app.kernel.slots.get(&crate::add_menu::ADD_MENU).shell() {
                return Ok(Some(spec::ComposerDelivery::Send.as_str()));
            }
            match &*app.route {
                Route::Draft(_) => Ok(Some(spec::ComposerDelivery::Send.as_str())),
                Route::Session { id, .. } => {
                    cx::read(Dep::Session(id.clone()));
                    if app.busy(id) {
                        let d = match app.settings.follow_up {
                            crate::settings::FollowUp::Steer => spec::ComposerDelivery::Steer,
                            crate::settings::FollowUp::Queue => spec::ComposerDelivery::Queue,
                        };
                        Ok(Some(d.as_str()))
                    } else if app.session(id).and_then(|i| i.revert.as_ref()).is_none()
                        && app.inbox_for(id).is_some_and(|i| i.steering().next().is_some())
                    {
                        Ok(Some(spec::ComposerDelivery::Steer.as_str()))
                    } else {
                        Ok(Some(spec::ComposerDelivery::Send.as_str()))
                    }
                }
                _ => Ok(None),
            }
        })?;
        Ok(opt_str_val(ctx, delivery))
    });

    let p_file = plugin.clone();
    method(ctx, obj, "AttachFile", move |ctx, args| {
        let s: composer_state::ComposerFileAttachmentSpec =
            arg_decode(ctx, args, 0, "ComposerFileAttachmentSpec")?;
        if s.path.trim().is_empty() {
            return Ok(Val::NULL);
        }
        let id = with_app("Composer.AttachFile", |app| {
            if !composer_editable(app) {
                return Ok(None);
            }
            let id = composer_state::next_attachment_id();
            composer_state::note_in_flight_add(app, &p_file, &id);
            cx::ask(&p_file, Request::ComposerAttachFile { id: id.clone(), spec: s });
            Ok(Some(id))
        })?;
        Ok(opt_str_val(ctx, id.as_deref()))
    });

    let p_note = plugin.clone();
    method(ctx, obj, "AttachNote", move |ctx, args| {
        let s: composer_state::ComposerNoteAttachmentSpec =
            arg_decode(ctx, args, 0, "ComposerNoteAttachmentSpec")?;
        if s.text.trim().is_empty() {
            return Ok(Val::NULL);
        }
        let id = with_app("Composer.AttachNote", |app| {
            if !composer_editable(app) {
                return Ok(None);
            }
            let id = composer_state::next_attachment_id();
            composer_state::note_in_flight_add(app, &p_note, &id);
            cx::ask(&p_note, Request::ComposerAttachNote { id: id.clone(), spec: s });
            Ok(Some(id))
        })?;
        Ok(opt_str_val(ctx, id.as_deref()))
    });

    let p_upd = plugin.clone();
    method(ctx, obj, "UpdateAttachment", move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        let patch: composer_state::ComposerAttachmentPatch =
            arg_decode(ctx, args, 1, "ComposerAttachmentPatch")?;
        if id.is_empty() || patch.comment.as_deref().is_some_and(|c| c.trim().is_empty()) {
            return Ok(Val::bool(false));
        }
        let ok = with_app("Composer.UpdateAttachment", |app| {
            if !composer_editable(app) || !composer_state::attachment_exists(app, &p_upd, &id) {
                return Ok(false);
            }
            cx::ask(&p_upd, Request::ComposerUpdateAttachment { id, patch });
            Ok(true)
        })?;
        Ok(Val::bool(ok))
    });

    let p_det = plugin.clone();
    method(ctx, obj, "DetachAttachment", move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        if id.is_empty() {
            return Ok(Val::bool(false));
        }
        let ok = with_app("Composer.DetachAttachment", |app| {
            if !composer_editable(app) || !composer_state::attachment_exists(app, &p_det, &id) {
                return Ok(false);
            }
            composer_state::note_in_flight_remove(app, &p_det, &id);
            cx::ask(&p_det, Request::ComposerDetachAttachment { id });
            Ok(true)
        })?;
        Ok(Val::bool(ok))
    });

    let p_send = plugin;
    method(ctx, obj, "SendAttachment", move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        if id.is_empty() {
            return Ok(Val::bool(false));
        }
        let ok = with_app("Composer.SendAttachment", |app| {
            if !composer_editable(app)
                || !crate::quote::QuoteHost::can_send_comment(app)
                || !composer_state::attachment_exists(app, &p_send, &id)
            {
                return Ok(false);
            }
            composer_state::note_in_flight_remove(app, &p_send, &id);
            cx::ask(&p_send, Request::ComposerSendAttachment { id });
            Ok(true)
        })?;
        Ok(Val::bool(ok))
    });

    lazy_signals(ctx, vmx, obj, "Composer", &["PickerChanged", "TextChanged", "FocusChanged"])
}
