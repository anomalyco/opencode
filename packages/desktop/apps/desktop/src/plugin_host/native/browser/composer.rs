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
    if s.kernel.slots.try_untracked(&crate::find::FIND).is_some_and(|f| f.input.focused) {
        s.kernel.slots.get_mut(&crate::find::FIND).input.focused = false;
    }
    if s.kernel.slots.try_untracked(&crate::panels::SIDE).is_some_and(|side| side.focus.is_focused()) {
        s.kernel.slots.get_mut(&crate::panels::SIDE).focus.blur();
    }
    super::super::super::blur_fields(s);
    s.composer.focused = true;
    tx.focus("prompt", tx.focus_visible());
}

fn composer_later(what: &str, f: impl FnOnce(&mut App, &mut Tx) + Send + 'static) -> JsResult<()> {
    with_app(what, |app| {
        app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
            if composer_editable(s) {
                f(s, tx);
            }
        }));
        Ok(())
    })
}

fn edit_composer_later(what: &str, focus: bool, f: impl FnOnce(&mut App) + Send + 'static) -> JsResult<()> {
    composer_later(what, move |s, tx| {
        tx.instant();
        f(s);
        s.composer.mark_edited();
        s.composer_on_change(tx);
        if focus {
            focus_composer(s, tx);
        } else {
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Composer);
        }
    })
}

fn commit_picker(s: &mut App, scope: String, sel: crate::pickers::Selection) {
    use crate::pickers::PickerHost as _;
    let draft = s.picker_draft();
    s.composer_ext.pickers.pick(scope.clone(), sel, draft);
    crate::pickers::saved::save(s, &scope);
    crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Composer);
}

struct ComposerServiceHost {
    vmx: Rc<Vmx>,
}

impl ComposerServiceHost {
    fn same_origin(&self, app: &App) -> bool {
        super::super::super::services::origin_matches_app(self.vmx.half.server.as_deref(), app)
    }

    fn check_origin(&self, what: &str) -> JsResult<()> {
        super::super::super::services::require_active_server(self.vmx.half.server.as_deref(), what)
    }

    fn attach_new(&self, what: &str, empty: bool, make: impl FnOnce(String) -> Request) -> JsResult<Option<String>> {
        self.check_origin(what)?;
        if empty {
            return Ok(None);
        }
        let plugin = &self.vmx.half.id;
        with_app(what, |app| {
            if !composer_editable(app) {
                return Ok(None);
            }
            let id = composer_state::next_attachment_id();
            composer_state::note_in_flight_add(app, plugin, &id);
            cx::ask(plugin, make(id.clone()));
            Ok(Some(id))
        })
    }

    fn mutate_attachment(
        &self,
        what: &str,
        id: String,
        remove: bool,
        guard: impl FnOnce(&App) -> bool,
        make: impl FnOnce(String) -> Request,
    ) -> JsResult<bool> {
        self.check_origin(what)?;
        if id.is_empty() {
            return Ok(false);
        }
        let plugin = &self.vmx.half.id;
        with_app(what, |app| {
            if !composer_editable(app) || !guard(app) || !composer_state::attachment_exists(app, plugin, &id) {
                return Ok(false);
            }
            if remove {
                composer_state::note_in_flight_remove(app, plugin, &id);
            }
            cx::ask(plugin, make(id));
            Ok(true)
        })
    }
}

impl binding::Service for ComposerServiceHost {
    fn insert_pill(&self, _ctx: &mut HostCtx<'_>, id: String, label: String) -> JsResult<()> {
        self.check_origin("Composer.InsertPill")?;
        edit_composer_later("Composer.InsertPill", true, move |s| {
            if !s.composer.text.is_empty() && !s.composer.text.ends_with(char::is_whitespace) {
                s.composer.insert(" ");
            }
            s.composer.insert_pill(id, &label);
            s.composer.insert(" ");
        })
    }

    fn active(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        cx::read(Dep::Composer);
        with_app("Composer.Active", |app| Ok(self.same_origin(app) && app.has_composer()))
    }

    fn directory(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<String>> {
        cx::read(Dep::Composer);
        with_app("Composer.Directory", |app| Ok(if self.same_origin(app) { app.composer_directory() } else { String::new() }.into()))
    }

    fn model(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Option<spec::ComposerModel>>> {
        cx::read(Dep::Composer);
        with_app("Composer.Model", |app| {
            if !self.same_origin(app) { return Ok(None.into()); }
            use crate::pickers::PickerHost as _;
            let sel = app.selection();
            let found = app
                .pickers()
                .catalog
                .models
                .iter()
                .find(|m| m.provider() == sel.model.provider && m.id() == sel.model.id);
            let out = found.map(|m| {
                let variant = (!sel.model.variant.is_empty() && sel.model.variant != "default")
                    .then(|| sel.model.variant.clone());
                spec::ComposerModel {
                    provider_id: m.provider().to_owned(),
                    model_id: m.id().to_owned(),
                    name: m.name.to_string(),
                    variant,
                }
            });
            Ok(out.into())
        })
    }

    fn picker(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Option<spec::ComposerPicker>> {
        cx::read(Dep::Composer);
        with_app("Composer.Picker", |app| {
            Ok(self.same_origin(app).then(|| app.composer_ext.pickers.open().and_then(|k| spec::ComposerPicker::parse(k.key()))).flatten())
        })
    }

    fn text(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<String>> {
        cx::read(Dep::ComposerText);
        with_app("Composer.Text", |app| Ok(if self.same_origin(app) { app.composer.text.clone() } else { String::new() }.into()))
    }

    fn set_text(&self, _ctx: &mut HostCtx<'_>, text: String) -> JsResult<()> {
        self.check_origin("Composer.SetText")?;
        edit_composer_later("Composer.SetText", false, move |s| {
            // Replace via select-all + insert to preserve undo history rather than wiping it.
            let len = s.composer.text.len();
            s.composer.set_selection(0, len);
            s.composer.insert(&text);
            if text.is_empty() && !s.composer.text.is_empty() {
                s.composer.replace_text(String::new());
            }
        })
    }

    fn insert_text(&self, _ctx: &mut HostCtx<'_>, text: String) -> JsResult<()> {
        self.check_origin("Composer.InsertText")?;
        edit_composer_later("Composer.InsertText", false, move |s| s.composer.insert(&text))
    }

    fn focus(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        self.check_origin("Composer.Focus")?;
        composer_later("Composer.Focus", |s, tx| {
            tx.instant();
            focus_composer(s, tx);
        })
    }

    fn set_model(
        &self,
        _ctx: &mut HostCtx<'_>,
        provider_id: String,
        model_id: String,
        variant: Option<String>,
    ) -> JsResult<()> {
        self.check_origin("Composer.SetModel")?;
        composer_later("Composer.SetModel", move |s, tx| {
            use crate::pickers::{Effort, PickerHost as _};
            if !s.composer_ext.pickers.catalog.models.iter().any(|m| m.provider() == provider_id && m.id() == model_id) {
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
            crate::model_prefs::ensure_loaded(s);
            s.composer_ext.pickers.prefs.picked(&format!("{provider_id}:{model_id}"));
            commit_picker(s, scope, selection);
        })
    }

    fn quotable(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        cx::read(Dep::Composer);
        with_app("Composer.Quotable", |app| Ok(self.same_origin(app) && crate::quote::QuoteHost::quote_session(app).is_some()))
    }

    fn attach_quote(&self, _ctx: &mut HostCtx<'_>, q: spec::ComposerQuoteSpec) -> JsResult<()> {
        self.check_origin("Composer.AttachQuote")?;
        composer_later("Composer.AttachQuote", move |s, tx| {
            if crate::quote::QuoteHost::quote_session(s).is_none() {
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
            tx.instant();
            s.kernel
                .slots
                .get_mut(&crate::quote::QUOTE)
                .push(opencode_kit::model::Quote { text, comment: None, source });
            if q.focus.unwrap_or(true) {
                focus_composer(s, tx);
            }
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Composer);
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
        let Some(route_key) = cx::with_app(|app| self.same_origin(app).then(|| composer_state::current_route_key(app))).flatten() else {
            return Ok(());
        };
        cx::ask(
            &self.vmx.half.id,
            Request::ComposerGhostText { vm: self.vmx.vm.get(), text, kind, route_key },
        );
        Ok(())
    }

    fn clear_ghost_text(&self, ctx: &mut HostCtx<'_>) -> JsResult<()> {
        self.set_ghost_text(ctx, None, None)
    }

    fn focused(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        cx::read(Dep::ComposerFocus);
        with_app("Composer.Focused", |app| {
            Ok(self.same_origin(app) && composer_editable(app) && rune::Tracked::untracked(&app.composer).focused)
        })
    }

    fn composing(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        cx::read(Dep::ComposerFocus);
        with_app("Composer.Composing", |app| {
            Ok(self.same_origin(app) && composer_editable(app) && rune::Tracked::untracked(&app.composer).is_composing())
        })
    }

    fn set_variant(&self, _ctx: &mut HostCtx<'_>, variant: Option<String>) -> JsResult<bool> {
        self.check_origin("Composer.SetVariant")?;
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
                .find(|m| m.provider() == selection.model.provider && m.id() == selection.model.id)
            else {
                return Ok(false);
            };
            let normalized = match variant.as_deref() {
                None | Some("") | Some("default") => String::new(),
                Some(v) if model.variants.iter().any(|x| x == v) => v.to_owned(),
                Some(_) => return Ok(false),
            };
            let (want_provider, want_id) = (selection.model.provider, selection.model.id);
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
                crate::model_prefs::ensure_loaded(s);
                s.composer_ext.pickers.prefs.set_variant(&key, &normalized);
                sel.model.variant = normalized;
                sel.effort = Effort::Chosen;
                commit_picker(s, scope, sel);
            }));
            Ok(true)
        })
    }

    fn delivery(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Option<spec::ComposerDelivery>> {
        cx::read(Dep::Composer);
        cx::read(Dep::Routed);
        with_app("Composer.Delivery", |app| {
            if !self.same_origin(app) || !composer_editable(app) {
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
                        Ok(Some(match app.settings.follow_up {
                            crate::settings::FollowUp::Steer => spec::ComposerDelivery::Steer,
                            crate::settings::FollowUp::Queue => spec::ComposerDelivery::Queue,
                        }))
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

    fn attach_file(&self, _ctx: &mut HostCtx<'_>, s: spec::ComposerFileAttachmentSpec) -> JsResult<Option<String>> {
        let empty = s.path.trim().is_empty();
        self.attach_new("Composer.AttachFile", empty, |id| Request::ComposerAttachFile { id, spec: s })
    }

    fn attach_note(&self, _ctx: &mut HostCtx<'_>, s: spec::ComposerNoteAttachmentSpec) -> JsResult<Option<String>> {
        let empty = s.text.trim().is_empty();
        self.attach_new("Composer.AttachNote", empty, |id| Request::ComposerAttachNote { id, spec: s })
    }

    fn update_attachment(&self, _ctx: &mut HostCtx<'_>, id: String, patch: spec::ComposerAttachmentPatch) -> JsResult<bool> {
        if patch.comment.as_deref().is_some_and(|c| c.trim().is_empty()) {
            return Ok(false);
        }
        self.mutate_attachment("Composer.UpdateAttachment", id, false, |_| true, |id| Request::ComposerUpdateAttachment { id, patch })
    }

    fn detach_attachment(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool> {
        self.mutate_attachment("Composer.DetachAttachment", id, true, |_| true, |id| Request::ComposerDetachAttachment { id })
    }

    fn send_attachment(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool> {
        self.vmx.half.require(spec::Capability::ServerWrite, "Composer.SendAttachment")?;
        self.mutate_attachment("Composer.SendAttachment", id, true, crate::quote::QuoteHost::can_send_comment, |id| Request::ComposerSendAttachment { id })
    }

    fn is_empty(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        cx::read(Dep::ComposerEmpty);
        with_app("Composer.IsEmpty", |app| Ok(!self.same_origin(app) || app.composer_draft_is_empty()))
    }

    fn agent(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Option<String>> {
        cx::read(Dep::ComposerAgent);
        with_app("Composer.Agent", |app| {
            if !self.same_origin(app) { return Ok(None); }
            use crate::pickers::PickerHost as _;
            let a = app.selection().agent;
            Ok((!a.is_empty()).then_some(a))
        })
    }

    fn set_agent(&self, _ctx: &mut HostCtx<'_>, agent: String) -> JsResult<bool> {
        self.check_origin("Composer.SetAgent")?;
        let exists = with_app("Composer.SetAgent", |app| {
            Ok(app.composer_ext.pickers.catalog.agents.iter().any(|a| a == &agent))
        })?;
        if !exists {
            return Ok(false);
        }
        composer_later("Composer.SetAgent", move |s, tx| {
            use crate::pickers::PickerHost as _;
            tx.instant();
            let scope = s.picker_scope();
            let mut selection = s.selection();
            selection.agent = agent;
            commit_picker(s, scope, selection);
        })?;
        Ok(true)
    }

    fn auto_accept(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        cx::read(Dep::ComposerAutoAccept);
        with_app("Composer.AutoAccept", |app| Ok(app.auto_accepting()))
    }

    fn set_auto_accept(&self, _ctx: &mut HostCtx<'_>, on: bool) -> JsResult<bool> {
        self.vmx.half.require(spec::Capability::ServerWrite, "Composer.SetAutoAccept")?;
        if !with_app("Composer.SetAutoAccept", |app| Ok(composer_editable(app)))? {
            return Ok(false);
        }
        composer_later("Composer.SetAutoAccept", move |s, tx| {
            if s.auto_accepting() != on {
                s.toggle_auto_accept(tx);
            }
            crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Composer);
        })?;
        Ok(on)
    }

    fn selection(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<spec::EditorSelection>> {
        cx::read(Dep::ComposerSelection);
        with_app("Composer.Selection", |app| {
            if !self.same_origin(app) { return Ok(spec::EditorSelection { start: 0, stop: 0 }.into()); }
            let (s, e) = app.composer.range();
            let start = crate::plugin_host::editors::utf8_to_utf16(&app.composer.text, s) as i64;
            let stop = crate::plugin_host::editors::utf8_to_utf16(&app.composer.text, e) as i64;
            Ok(spec::EditorSelection { start, stop }.into())
        })
    }

    fn set_selection(&self, _ctx: &mut HostCtx<'_>, anchor: i64, focus: i64) -> JsResult<bool> {
        let a = usize::try_from(anchor.max(0)).unwrap_or(usize::MAX);
        let b = usize::try_from(focus.max(0)).unwrap_or(usize::MAX);
        self.check_origin("Composer.SetSelection")?;
        composer_later("Composer.SetSelection", move |s, tx| {
            let ba = crate::plugin_host::editors::utf16_to_utf8(&s.composer.text, a);
            let bb = crate::plugin_host::editors::utf16_to_utf8(&s.composer.text, b);
            if s.composer.anchor != ba || s.composer.focus != bb {
                s.composer.set_selection(ba, bb);
                tx.instant();
                crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Composer);
            }
        })?;
        Ok(true)
    }

    fn reveal_caret(&self, _ctx: &mut HostCtx<'_>) -> JsResult<()> {
        self.check_origin("Composer.RevealCaret")?;
        composer_later("Composer.RevealCaret", |s, tx| {
            focus_composer(s, tx);
            tx.focus("prompt", false);
            tx.scroll_into_view("prompt");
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
