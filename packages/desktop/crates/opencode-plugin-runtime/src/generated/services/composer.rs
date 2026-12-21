//! Typed host bindings for the `Composer` service.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports, clippy::too_many_arguments)]

use std::collections::BTreeMap;
use std::rc::Rc;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsResult};

use crate::bindings::{
    Bytes, EncodeVal, Encoded, HostHandle, RecordWithRaw, TypedCompleter, arg_enum, arg_opt_enum,
    arg_opt_record, arg_opt_record_with_raw, arg_opt_str_vec, arg_opt_val, arg_record_vec,
    arg_record_with_raw, arg_rest_vals, check_method_half, check_service_half,
};
use crate::generated::records;
use crate::js::{
    arg_bool, arg_bytes, arg_decode, arg_f64, arg_i64, arg_opt_bool, arg_opt_bytes,
    arg_opt_f64, arg_opt_i64, arg_opt_str, arg_opt_u64, arg_str, arg_str_vec, arg_u64,
    arg_val, async_method, method,
};

pub const SERVICE: &str = "Composer";
pub const HALVES: &[spec::Half] = &[spec::Half::Window];
pub const SIGNALS: &[&str] = &["PickerChanged", "TextChanged", "FocusChanged", "Submitted"];
pub const KEY_INSERT_PILL: Key = Key::new("InsertPill");
pub const KEY_ACTIVE: Key = Key::new("Active");
pub const KEY_DIRECTORY: Key = Key::new("Directory");
pub const KEY_MODEL: Key = Key::new("Model");
pub const KEY_PICKER: Key = Key::new("Picker");
pub const KEY_TEXT: Key = Key::new("Text");
pub const KEY_SET_TEXT: Key = Key::new("SetText");
pub const KEY_INSERT_TEXT: Key = Key::new("InsertText");
pub const KEY_FOCUS: Key = Key::new("Focus");
pub const KEY_SET_MODEL: Key = Key::new("SetModel");
pub const KEY_QUOTABLE: Key = Key::new("Quotable");
pub const KEY_ATTACH_QUOTE: Key = Key::new("AttachQuote");
pub const KEY_SET_GHOST_TEXT: Key = Key::new("SetGhostText");
pub const KEY_CLEAR_GHOST_TEXT: Key = Key::new("ClearGhostText");
pub const KEY_FOCUSED: Key = Key::new("Focused");
pub const KEY_COMPOSING: Key = Key::new("Composing");
pub const KEY_SET_VARIANT: Key = Key::new("SetVariant");
pub const KEY_DELIVERY: Key = Key::new("Delivery");
pub const KEY_ATTACH_FILE: Key = Key::new("AttachFile");
pub const KEY_ATTACH_NOTE: Key = Key::new("AttachNote");
pub const KEY_UPDATE_ATTACHMENT: Key = Key::new("UpdateAttachment");
pub const KEY_DETACH_ATTACHMENT: Key = Key::new("DetachAttachment");
pub const KEY_SEND_ATTACHMENT: Key = Key::new("SendAttachment");
pub const KEY_IS_EMPTY: Key = Key::new("IsEmpty");
pub const KEY_AGENT: Key = Key::new("Agent");
pub const KEY_SET_AGENT: Key = Key::new("SetAgent");
pub const KEY_AUTO_ACCEPT: Key = Key::new("AutoAccept");
pub const KEY_SET_AUTO_ACCEPT: Key = Key::new("SetAutoAccept");
pub const KEY_SELECTION: Key = Key::new("Selection");
pub const KEY_SET_SELECTION: Key = Key::new("SetSelection");
pub const KEY_REVEAL_CARET: Key = Key::new("RevealCaret");

/// Typed host implementation trait for `Composer`.
pub trait Service: 'static {
    /// Puts a pill at the caret, with a space on each side, and gives the composer the keyboard.
    fn insert_pill(&self, ctx: &mut HostCtx<'_>, id: String, label: String) -> JsResult<()>;
    /// Whether the current screen has a composer (a draft or a root session).
    fn active(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// The composer's workspace folder (the active session's, or the draft's).
    fn directory(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<String>>;
    /// The model currently selected in the composer, when listed in the model catalog.
    fn model(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Option<spec::ComposerModel>>>;
    /// Which composer picker overlay is currently open, or `null | undefined` when none is open.
    fn picker(&self, ctx: &mut HostCtx<'_>) -> JsResult<Option<spec::ComposerPicker>>;
    /// Reads the active session or draft composer's text.
    fn text(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<String>>;
    /// Replaces the active composer's text.
    fn set_text(&self, ctx: &mut HostCtx<'_>, text: String) -> JsResult<()>;
    /// Inserts text at the current caret in the active composer.
    fn insert_text(&self, ctx: &mut HostCtx<'_>, text: String) -> JsResult<()>;
    /// Focuses the active composer input.
    fn focus(&self, ctx: &mut HostCtx<'_>) -> JsResult<()>;
    /// Switches the active composer's selected model and optional variant.
    fn set_model(&self, ctx: &mut HostCtx<'_>, provider_id: String, model_id: String, variant: Option<String>) -> JsResult<()>;
    /// Whether the active composer can currently accept a quote card.
    fn quotable(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// Attaches a quote card to the active composer.
    fn attach_quote(&self, ctx: &mut HostCtx<'_>, spec: spec::ComposerQuoteSpec) -> JsResult<()>;
    /// Displays inline ghost text in the active composer without shifting layout height. Auto-clears on text edits and hides during IME composition.
    fn set_ghost_text(&self, ctx: &mut HostCtx<'_>, text: Option<String>, opts: Option<spec::GhostTextOptions>) -> JsResult<()>;
    /// Clears this plugin's inline composer ghost text.
    fn clear_ghost_text(&self, ctx: &mut HostCtx<'_>) -> JsResult<()>;
    /// Whether the active composer input currently holds keyboard focus.
    fn focused(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// Whether the active composer input is currently in an IME composition.
    fn composing(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// Sets the active model's variant (or resets to default when `null | undefined`/empty), returning false if the variant is unsupported for the active model.
    fn set_variant(&self, ctx: &mut HostCtx<'_>, variant: Option<String>) -> JsResult<bool>;
    /// Returns the active composer's current prompt delivery mode (`"send"`, `"steer"`, or `"queue"`), or `null | undefined` when no composer is active.
    fn delivery(&self, ctx: &mut HostCtx<'_>) -> JsResult<Option<spec::ComposerDelivery>>;
    /// Attaches a file or line-range comment card to the active composer, returning its attachment id or `null | undefined`.
    fn attach_file(&self, ctx: &mut HostCtx<'_>, spec: spec::ComposerFileAttachmentSpec) -> JsResult<Option<String>>;
    /// Attaches a structured note card to the active composer, returning its attachment id or `null | undefined`.
    fn attach_note(&self, ctx: &mut HostCtx<'_>, spec: spec::ComposerNoteAttachmentSpec) -> JsResult<Option<String>>;
    /// Updates an existing composer attachment's comment or preview by id.
    fn update_attachment(&self, ctx: &mut HostCtx<'_>, id: String, patch: spec::ComposerAttachmentPatch) -> JsResult<bool>;
    /// Removes a composer attachment by id.
    fn detach_attachment(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool>;
    /// Sends a single composer attachment immediately using the active delivery mode without clearing the draft.
    fn send_attachment(&self, ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool>;
    /// True when the active draft has no text, files, quotes, or notes. Files still loading or uploading count as attachments.
    fn is_empty(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// The currently selected composer agent name, if any.
    fn agent(&self, ctx: &mut HostCtx<'_>) -> JsResult<Option<String>>;
    /// Selects a composer agent by name. Returns true when the agent exists in the catalog.
    fn set_agent(&self, ctx: &mut HostCtx<'_>, agent: String) -> JsResult<bool>;
    /// Whether permission requests in the active composer's session or project are auto-accepted.
    fn auto_accept(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// Turns auto-accept permissions on or off for the active composer's project (or the default on a draft), returning the requested state.
    fn set_auto_accept(&self, ctx: &mut HostCtx<'_>, on: bool) -> JsResult<bool>;
    /// The composer's active selection range in 0-based UTF-16 code-unit offsets.
    fn selection(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<spec::EditorSelection>>;
    /// Sets the composer's selection range in 0-based UTF-16 code-unit offsets.
    fn set_selection(&self, ctx: &mut HostCtx<'_>, anchor: i64, focus: i64) -> JsResult<bool>;
    /// Scrolls the composer field so the caret is visible.
    fn reveal_caret(&self, ctx: &mut HostCtx<'_>) -> JsResult<()>;
}

/// Registers all `Composer` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_INSERT_PILL.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        Ok(svc_0.insert_pill(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_ACTIVE.as_str(), move |ctx, _args| {
        Ok(svc_1.active(ctx)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_DIRECTORY.as_str(), move |ctx, _args| {
        Ok(svc_2.directory(ctx)?.into_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_MODEL.as_str(), move |ctx, _args| {
        Ok(svc_3.model(ctx)?.into_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_PICKER.as_str(), move |ctx, _args| {
        Ok(svc_4.picker(ctx)?.encode_val(ctx))
    });
    let svc_5 = Rc::clone(&svc);
    method(ctx, obj, KEY_TEXT.as_str(), move |ctx, _args| {
        Ok(svc_5.text(ctx)?.into_val(ctx))
    });
    let svc_6 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_TEXT.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_6.set_text(ctx, p0)?.encode_val(ctx))
    });
    let svc_7 = Rc::clone(&svc);
    method(ctx, obj, KEY_INSERT_TEXT.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_7.insert_text(ctx, p0)?.encode_val(ctx))
    });
    let svc_8 = Rc::clone(&svc);
    method(ctx, obj, KEY_FOCUS.as_str(), move |ctx, _args| {
        Ok(svc_8.focus(ctx)?.encode_val(ctx))
    });
    let svc_9 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_MODEL.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        let p2 = arg_opt_str(ctx, args, 2)?;
        Ok(svc_9.set_model(ctx, p0, p1, p2)?.encode_val(ctx))
    });
    let svc_10 = Rc::clone(&svc);
    method(ctx, obj, KEY_QUOTABLE.as_str(), move |ctx, _args| {
        Ok(svc_10.quotable(ctx)?.encode_val(ctx))
    });
    let svc_11 = Rc::clone(&svc);
    method(ctx, obj, KEY_ATTACH_QUOTE.as_str(), move |ctx, args| {
        let p0 = arg_decode::<spec::ComposerQuoteSpec>(ctx, args, 0, "ComposerQuoteSpec")?;
        Ok(svc_11.attach_quote(ctx, p0)?.encode_val(ctx))
    });
    let svc_12 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_GHOST_TEXT.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        let p1 = arg_opt_record::<spec::GhostTextOptions>(ctx, args, 1, "GhostTextOptions")?;
        Ok(svc_12.set_ghost_text(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_13 = Rc::clone(&svc);
    method(ctx, obj, KEY_CLEAR_GHOST_TEXT.as_str(), move |ctx, _args| {
        Ok(svc_13.clear_ghost_text(ctx)?.encode_val(ctx))
    });
    let svc_14 = Rc::clone(&svc);
    method(ctx, obj, KEY_FOCUSED.as_str(), move |ctx, _args| {
        Ok(svc_14.focused(ctx)?.encode_val(ctx))
    });
    let svc_15 = Rc::clone(&svc);
    method(ctx, obj, KEY_COMPOSING.as_str(), move |ctx, _args| {
        Ok(svc_15.composing(ctx)?.encode_val(ctx))
    });
    let svc_16 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_VARIANT.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc_16.set_variant(ctx, p0)?.encode_val(ctx))
    });
    let svc_17 = Rc::clone(&svc);
    method(ctx, obj, KEY_DELIVERY.as_str(), move |ctx, _args| {
        Ok(svc_17.delivery(ctx)?.encode_val(ctx))
    });
    let svc_18 = Rc::clone(&svc);
    method(ctx, obj, KEY_ATTACH_FILE.as_str(), move |ctx, args| {
        let p0 = arg_decode::<spec::ComposerFileAttachmentSpec>(ctx, args, 0, "ComposerFileAttachmentSpec")?;
        Ok(svc_18.attach_file(ctx, p0)?.encode_val(ctx))
    });
    let svc_19 = Rc::clone(&svc);
    method(ctx, obj, KEY_ATTACH_NOTE.as_str(), move |ctx, args| {
        let p0 = arg_decode::<spec::ComposerNoteAttachmentSpec>(ctx, args, 0, "ComposerNoteAttachmentSpec")?;
        Ok(svc_19.attach_note(ctx, p0)?.encode_val(ctx))
    });
    let svc_20 = Rc::clone(&svc);
    method(ctx, obj, KEY_UPDATE_ATTACHMENT.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_decode::<spec::ComposerAttachmentPatch>(ctx, args, 1, "ComposerAttachmentPatch")?;
        Ok(svc_20.update_attachment(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_21 = Rc::clone(&svc);
    method(ctx, obj, KEY_DETACH_ATTACHMENT.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_21.detach_attachment(ctx, p0)?.encode_val(ctx))
    });
    let svc_22 = Rc::clone(&svc);
    method(ctx, obj, KEY_SEND_ATTACHMENT.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_22.send_attachment(ctx, p0)?.encode_val(ctx))
    });
    let svc_23 = Rc::clone(&svc);
    method(ctx, obj, KEY_IS_EMPTY.as_str(), move |ctx, _args| {
        Ok(svc_23.is_empty(ctx)?.encode_val(ctx))
    });
    let svc_24 = Rc::clone(&svc);
    method(ctx, obj, KEY_AGENT.as_str(), move |ctx, _args| {
        Ok(svc_24.agent(ctx)?.encode_val(ctx))
    });
    let svc_25 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_AGENT.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_25.set_agent(ctx, p0)?.encode_val(ctx))
    });
    let svc_26 = Rc::clone(&svc);
    method(ctx, obj, KEY_AUTO_ACCEPT.as_str(), move |ctx, _args| {
        Ok(svc_26.auto_accept(ctx)?.encode_val(ctx))
    });
    let svc_27 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_AUTO_ACCEPT.as_str(), move |ctx, args| {
        let p0 = arg_bool(args, 0)?;
        Ok(svc_27.set_auto_accept(ctx, p0)?.encode_val(ctx))
    });
    let svc_28 = Rc::clone(&svc);
    method(ctx, obj, KEY_SELECTION.as_str(), move |ctx, _args| {
        Ok(svc_28.selection(ctx)?.into_val(ctx))
    });
    let svc_29 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_SELECTION.as_str(), move |ctx, args| {
        let p0 = arg_i64(args, 0)?;
        let p1 = arg_i64(args, 1)?;
        Ok(svc_29.set_selection(ctx, p0, p1)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_REVEAL_CARET.as_str(), move |ctx, _args| {
        Ok(svc.reveal_caret(ctx)?.encode_val(ctx))
    });
    Ok(())
}
