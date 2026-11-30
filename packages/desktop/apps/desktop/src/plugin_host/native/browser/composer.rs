//! The `Composer` Luau service exposed alongside `Browser` (`plugin_host::native::browser`).

use mlua::{FromLua, Lua, Table, Value};
use opencode_plugin_spec as spec;
use rune::Tx;
use rune_luau::Data;
use session_view::composer::ComposerHost as _;

use super::super::super::cx::{self, Dep, Request};
use super::super::super::services::{composer_state, lazy_signals, method, with_app};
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

/// The `Composer` service.
pub fn composer(lua: &Lua, vmx: &std::rc::Rc<Vmx>, t: &Table) -> mlua::Result<()> {
    method(lua, t, "InsertPill", |_, (id, label): (String, String)| {
        with_app("Composer:InsertPill", |app| {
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
    })?;
    method(lua, t, "Active", |_, ()| {
        cx::read(Dep::Composer);
        with_app("Composer:Active", |app| Ok(app.has_composer()))
    })?;
    method(lua, t, "Directory", |_, ()| {
        cx::read(Dep::Composer);
        with_app("Composer:Directory", |app| Ok(app.composer_directory()))
    })?;
    method(lua, t, "Model", |lua, ()| {
        cx::read(Dep::Composer);
        with_app("Composer:Model", |app| {
            use crate::pickers::PickerHost as _;
            let selection = app.selection();
            let found = app
                .pickers()
                .models
                .iter()
                .find(|m| m.provider == selection.model.provider && m.id == selection.model.id);
            match found {
                Some(m) => {
                    let out = lua.create_table_with_capacity(0, 4)?;
                    out.raw_set("providerId", m.provider.as_str())?;
                    out.raw_set("modelId", m.id.as_str())?;
                    out.raw_set("name", m.name.as_str())?;
                    if !selection.model.variant.is_empty() && selection.model.variant != "default" {
                        out.raw_set("variant", selection.model.variant.as_str())?;
                    }
                    Ok(Value::Table(out))
                }
                None => Ok(Value::Nil),
            }
        })
    })?;
    method(lua, t, "Picker", |_, ()| {
        cx::read(Dep::Composer);
        with_app("Composer:Picker", |app| Ok(app.composer_ext.pickers.open().map(|k| k.key().to_owned())))
    })?;
    method(lua, t, "Text", |_, ()| {
        cx::read(Dep::ComposerText);
        with_app("Composer:Text", |app| Ok(app.composer.text.clone()))
    })?;
    method(lua, t, "SetText", |_, text: String| {
        with_app("Composer:SetText", |app| {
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
    })?;
    method(lua, t, "InsertText", |_, text: String| {
        with_app("Composer:InsertText", |app| {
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
    })?;
    method(lua, t, "Focus", |_, ()| {
        with_app("Composer:Focus", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if !composer_editable(s) {
                    return;
                }
                tx.instant();
                focus_composer(s, tx);
            }));
            Ok(())
        })
    })?;
    method(lua, t, "SetModel", |_, (provider_id, model_id, variant): (String, String, Option<String>)| {
        with_app("Composer:SetModel", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                use crate::pickers::{Effort, PickerHost as _};
                if !composer_editable(s) {
                    return;
                }
                let known = s
                    .composer_ext
                    .pickers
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
    })?;
    method(lua, t, "Quotable", |_, ()| {
        cx::read(Dep::Composer);
        with_app("Composer:Quotable", |app| Ok(crate::quote::QuoteHost::quote_session(app).is_some()))
    })?;
    method(lua, t, "AttachQuote", |lua, spec_val: Value| {
        let q: spec::ComposerQuoteSpec = Data::from_lua(spec_val, lua)?
            .decode()
            .map_err(|e| mlua::Error::runtime(format!("ComposerQuoteSpec: {e}")))?;
        with_app("Composer:AttachQuote", |app| {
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
    })?;
    let plugin = vmx.half.id.clone();
    let v_ghost = vmx.clone();
    method(lua, t, "SetGhostText", move |lua, (text, opts): (Option<String>, Option<Value>)| {
        let kind = match opts {
            Some(v) if !v.is_nil() => {
                let decoded: composer_state::GhostTextOptions = Data::from_lua(v, lua)?
                    .decode()
                    .map_err(|e| mlua::Error::runtime(format!("GhostTextOptions: {e}")))?;
                decoded.kind.unwrap_or(spec::GhostTextKind::Suggestion)
            }
            _ => spec::GhostTextKind::Suggestion,
        };
        let text = text.filter(|s| !s.trim().is_empty());
        cx::ask(&v_ghost.half.id, Request::ComposerGhostText { vm: v_ghost.vm.get(), text, kind });
        Ok(())
    })?;
    let p_clear = plugin.clone();
    let v_clear = vmx.clone();
    method(lua, t, "ClearGhostText", move |_, ()| {
        cx::ask(&p_clear, Request::ComposerGhostText {
            vm: v_clear.vm.get(),
            text: None,
            kind: spec::GhostTextKind::Suggestion,
        });
        Ok(())
    })?;
    method(lua, t, "Focused", |_, ()| {
        cx::read(Dep::ComposerFocus);
        with_app("Composer:Focused", |app| {
            Ok(composer_editable(app) && rune::Tracked::untracked(&app.composer).focused)
        })
    })?;
    method(lua, t, "Composing", |_, ()| {
        cx::read(Dep::ComposerFocus);
        with_app("Composer:Composing", |app| {
            Ok(composer_editable(app) && rune::Tracked::untracked(&app.composer).is_composing())
        })
    })?;
    method(lua, t, "SetVariant", |_, variant: Option<String>| {
        with_app("Composer:SetVariant", |app| {
            use crate::pickers::{Effort, PickerHost as _};
            if !composer_editable(app) {
                return Ok(false);
            }
            let selection = app.selection();
            let Some(model) = app
                .composer_ext
                .pickers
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
        })
    })?;
    method(lua, t, "Delivery", |_, ()| {
        cx::read(Dep::Composer);
        cx::read(Dep::Routed);
        with_app("Composer:Delivery", |app| {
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
        })
    })?;
    let p_file = plugin.clone();
    method(lua, t, "AttachFile", move |lua, spec_val: Value| {
        let s: composer_state::ComposerFileAttachmentSpec = Data::from_lua(spec_val, lua)?
            .decode()
            .map_err(|e| mlua::Error::runtime(format!("ComposerFileAttachmentSpec: {e}")))?;
        if s.path.trim().is_empty() {
            return Ok(None::<String>);
        }
        with_app("Composer:AttachFile", |app| {
            if !composer_editable(app) {
                return Ok(None);
            }
            let id = composer_state::next_attachment_id();
            composer_state::note_in_flight_add(app, &p_file, &id);
            cx::ask(&p_file, Request::ComposerAttachFile { id: id.clone(), spec: s });
            Ok(Some(id))
        })
    })?;
    let p_note = plugin.clone();
    method(lua, t, "AttachNote", move |lua, spec_val: Value| {
        let s: composer_state::ComposerNoteAttachmentSpec = Data::from_lua(spec_val, lua)?
            .decode()
            .map_err(|e| mlua::Error::runtime(format!("ComposerNoteAttachmentSpec: {e}")))?;
        if s.text.trim().is_empty() {
            return Ok(None::<String>);
        }
        with_app("Composer:AttachNote", |app| {
            if !composer_editable(app) {
                return Ok(None);
            }
            let id = composer_state::next_attachment_id();
            composer_state::note_in_flight_add(app, &p_note, &id);
            cx::ask(&p_note, Request::ComposerAttachNote { id: id.clone(), spec: s });
            Ok(Some(id))
        })
    })?;
    let p_upd = plugin.clone();
    method(lua, t, "UpdateAttachment", move |lua, (id, patch_val): (String, Value)| {
        let patch: composer_state::ComposerAttachmentPatch = Data::from_lua(patch_val, lua)?
            .decode()
            .map_err(|e| mlua::Error::runtime(format!("ComposerAttachmentPatch: {e}")))?;
        if id.is_empty() || patch.comment.as_deref().is_some_and(|c| c.trim().is_empty()) {
            return Ok(false);
        }
        with_app("Composer:UpdateAttachment", |app| {
            if !composer_editable(app) || !composer_state::attachment_exists(app, &p_upd, &id) {
                return Ok(false);
            }
            cx::ask(&p_upd, Request::ComposerUpdateAttachment { id, patch });
            Ok(true)
        })
    })?;
    let p_det = plugin.clone();
    method(lua, t, "DetachAttachment", move |_, id: String| {
        if id.is_empty() {
            return Ok(false);
        }
        with_app("Composer:DetachAttachment", |app| {
            if !composer_editable(app) || !composer_state::attachment_exists(app, &p_det, &id) {
                return Ok(false);
            }
            composer_state::note_in_flight_remove(app, &p_det, &id);
            cx::ask(&p_det, Request::ComposerDetachAttachment { id });
            Ok(true)
        })
    })?;
    let p_send = plugin;
    method(lua, t, "SendAttachment", move |_, id: String| {
        if id.is_empty() {
            return Ok(false);
        }
        with_app("Composer:SendAttachment", |app| {
            if !composer_editable(app)
                || !crate::quote::QuoteHost::can_send_comment(app)
                || !composer_state::attachment_exists(app, &p_send, &id)
            {
                return Ok(false);
            }
            composer_state::note_in_flight_remove(app, &p_send, &id);
            cx::ask(&p_send, Request::ComposerSendAttachment { id });
            Ok(true)
        })
    })?;
    lazy_signals(lua, vmx, t, "Composer", &["PickerChanged", "TextChanged", "FocusChanged"])
}
