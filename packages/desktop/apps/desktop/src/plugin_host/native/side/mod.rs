//! The bundled Side Question plugin owns admission and navigation. The window owns its
//! native timeline, editor and pickers, including deferred draws and input.

mod commands;
mod files;
mod history;

pub(crate) use commands::{allows_command, catalog, command_stamp, run};
pub(crate) use history::undo_rewind;

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_kernel::Slot;
use opencode_kit::model::{Message, ModelRef, Transcript, parse_message};
use rune::{El, Tracked, Tx, col, spacer};
use rune_kit::ScrollBar;
use serde::Deserialize;
use serde_json::{Value, json};
use session_view::composer::{self, Submit};
use opencode_pickers::{self as pickers, Effort, PickerHost, Selection};

use crate::App;
use crate::palette::Pal;
use crate::panels::PanelViewCtx;
use crate::plugin_host::{self, cx, editors, requests, services, vm::Vmx};
use crate::suggestions::{SUGGEST, Target};
use services::{HostCtx, JsResult, Key, Val, arg_data, arg_decode, json_to_data, json_to_val, method};

pub(crate) static PANES: Slot<Panes> = Slot::new();
const SIGNAL: &str = "Sessions.SideAction";

/// Only a visible pane needs native rows. A tab switch replaces that pane's
/// projection; the plugin still has the open tab's original messages.
#[derive(Default)]
pub(crate) struct Panes(RefCell<Vec<Rc<Pane>>>);

impl Panes {
    /// Include the counted bodies of the visible transcripts in the window's memory report.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn estimated_bytes(&self) -> usize {
        self.0.borrow().iter().map(|pane| {
            let t = &pane.transcript;
            std::mem::size_of::<Pane>() + (t.messages.capacity() - t.messages.len()) * std::mem::size_of::<Message>()
                + t.prefix_retained_bytes(t.messages.len())
        }).sum()
    }

    /// Keep timestamps and file references for visible prompts during a metadata sweep.
    /// The collector `visit` receives each user message identifier.
    pub(crate) fn visit_user_message_ids(&self, visit: &mut dyn FnMut(&str)) {
        for pane in self.0.borrow().iter() {
            for message in &pane.transcript.messages {
                if let Message::User { id, .. } = message { visit(id); }
            }
        }
    }
}

/// The editing rights and action presented by the plugin's delivery machine.
#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum Mode { ReadOnly, Ready, Sending, Running, Waiting }

/// Small render arguments. The original messages cross the bridge separately,
/// only when this pane displays a different transcript revision.
#[derive(Deserialize)]
struct Binding {
    server: String,
    origin: String,
    instance: String,
    pane: String,
    draft: String,
    revision: String,
    mode: Mode,
    editor: Option<usize>,
    #[serde(rename = "followUp")]
    follow_up: bool,
    running: bool,
    choice: Option<Value>,
    session: Option<String>,
    reversed: bool,
    revert: String,
}

/// A unique view identity prevents the main timeline from resolving side rows.
struct Pane {
    binding: Binding,
    scope: String,
    selection: Selection,
    transcript: Rc<Transcript>,
    latest: Option<String>,
    fades: composer::attachments::ChipFades,
}

/// Qualify draft `id` by the owning `server` and starting conversation `origin`.
fn scope(server: &str, origin: &str, id: &str) -> String {
    format!("btw:{server}:{origin}:{id}")
}

/// Return the conversation that owns attachment `key` on `server`, or the
/// ordinary draft key unchanged. Server addresses may themselves contain colons.
pub(crate) fn attachment_owner<'a>(server: &opencode_kit::servers::ServerKey, key: &'a str) -> Option<&'a str> {
    let Some(scoped) = key.strip_prefix("btw:") else { return Some(key) };
    let (parent, draft) = scoped.rsplit_once(':')?;
    let (owner, origin) = parent.rsplit_once(':')?;
    (owner == server.scope().as_str() && !origin.is_empty() && !draft.is_empty()).then_some(origin)
}

/// Read the server's opt-in for `session` in the current window `app`.
pub(crate) fn enabled(app: &App, session: &str) -> bool {
    crate::session::meta::flags::flag(app, session, "side_questions")
}

/// Ask `tx` to focus the fresh draft in `app`'s launching `pane`. Only a
/// running built-in has placed its tab; a queued launch handles focus on replay.
pub(crate) fn focus_new(app: &App, pane: crate::panels::SessionPane, tx: &mut Tx) {
    if !app.plugins.is_builtin_plugin("btw") || !app.can_write() { return; }
    let Some(origin) = app.active_session_id() else { return };
    let Some(state) = app.session_side(origin) else { return };
    // The native field is bound on the next draw. A new draft uses its
    // instance identifier until a history reversal gives it a separate one.
    let Some(tab) = crate::panels::tabs::session_pane_tab(&state.tab_state.tabs, pane) else { return };
    let Some(("btw", id)) = crate::panels::split_panel_key(tab) else { return };
    let server = services::session::server_id(crate::servers::runtime::active(app));
    tx.focus_when_shown(format!("prompt-{}", scope(&server, origin, id)), false);
}

/// Encode the picked `choice` in the server's model and agent representation.
fn choice_json(choice: &Selection) -> Value {
    let model = &choice.model;
    json!({"agent":choice.agent, "model":{"providerID":model.provider, "id":model.id, "variant":model.variant}})
}

/// Register private side methods on `obj` for the bundled window plugin `vmx`
/// in script context `ctx`. Other plugins cannot supply native session rows.
pub(crate) fn attach(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let signal = services::make_signal(ctx, vmx, SIGNAL)?;
    ctx.obj_set(obj, Key::new("SideAction"), signal);
    method(ctx, obj, "SideQuestionsEnabled", |ctx, args| {
        let session = services::arg_str(ctx, args, 0)?;
        Ok(Val::bool(cx::with_app(|app| enabled(app, &session)).unwrap_or(false)))
    });
    method(ctx, obj, "SideSelection", |ctx, _| {
        Ok(cx::with_app(|app| json_to_val(ctx, &choice_json(&app.selection()))).unwrap_or(Val::NULL))
    });
    // The plugin transport returns a diagnostic string. Use the same error
    // classification and localized explanation as the main conversation.
    method(ctx, obj, "SideFailure", |ctx, args| {
        let server = services::session::resolve_server_key(&services::arg_str(ctx, args, 0)?);
        let raw = services::arg_str(ctx, args, 1)?;
        let Some(error) = opencode_kit::wire_error::WireError::parse(&raw) else { return Ok(Val::NULL) };
        let label = crate::servers::runtime::label(&server);
        let reason = crate::errors::UserError::from_wire("", &label, &error);
        Ok(json_to_val(ctx, &json!({
            "message": reason.description(), "transient": error.transient(),
            "denied": error.is_auth_or_redirect() || error.is_session_not_found(),
        })))
    });
    // A missing record must also release the previous native transcript. The
    // other pane and the locally saved draft belong to their respective owners.
    method(ctx, obj, "UnbindSide", |ctx, args| {
        let pane = services::arg_str(ctx, args, 0)?;
        cx::with_app(|app| {
            app.kernel.slots.untracked(&PANES).0.borrow_mut().retain(|p| p.binding.pane != pane);
        });
        Ok(Val::UNDEFINED)
    });
    method(ctx, obj, "BindSide", |ctx, args| {
        let binding: Binding = arg_decode(ctx, args, 0, "side pane")?;
        if let Some(index) = binding.editor { cx::read(cx::Dep::Editor("btw".into(), index)); }
        cx::with_app(|app| {
            let slots = app.kernel.slots.untracked(&PANES);
            let key = scope(&binding.server, &binding.origin, &binding.draft);
            let old = slots.0.borrow().iter().find(|p| p.scope == key).cloned();
            let fades = old.as_ref().map(|pane| pane.fades.clone()).unwrap_or_default();
            let transcript = if let Some(old) = old.filter(|p| p.binding.revision == binding.revision) {
                old.transcript.clone()
            } else {
                let rows = arg_data(ctx, args, 1)?.to_json();
                let messages = rows.as_array().into_iter().flatten().filter_map(parse_message).collect();
                Rc::new(Transcript::new(key.clone(), messages))
            };
            let latest = transcript.messages.iter().rev().find_map(|m| match m {
                Message::User { id, .. } => Some(id.clone()),
                _ => None,
            });
            let selection = binding.choice.as_ref().map_or_else(|| app.selection(), |v| Selection {
                model: ModelRef::parse(&v["model"]),
                agent: app.pickers().effective_agent(v["agent"].as_str().unwrap_or_default(), app.picker_agent_enabled()).to_owned(),
                effort: Effort::Chosen,
            });
            let mut panes = slots.0.borrow_mut();
            panes.retain(|p| p.binding.pane != binding.pane && p.scope != key);
            panes.push(Rc::new(Pane { binding, scope: key, selection, transcript, latest, fades }));
            Ok(Val::UNDEFINED)
        }).unwrap_or(Ok(Val::UNDEFINED))
    });
    history::attach(ctx, obj);
    files::attach(ctx, obj)
}

/// Restore the verified source `row` in window `app` after routing to its
/// owning `session`. Apply the panel selection in the navigation transaction `tx`.
pub(crate) fn return_to(app: &mut App, session: &str, row: Value, tx: &mut Tx) {
    if app.active_session_id() != Some(session) || !app.plugins.is_builtin_plugin("btw") { return; }
    let Some(i) = app.plugins.find("btw") else { return };
    let event = json!({"type":"return", "session":session, "row":row});
    if plugin_host::fire_named(app, i, SIGNAL, json_to_data(&event)) {
        requests::carry_out(app, tx);
    }
}

/// Return the physical pane name for the current panel `ctx`, including mobile.
fn placement<'a>(ctx: &'a PanelViewCtx<'_>) -> &'a str {
    if ctx.mobile { "mobile" } else { ctx.pane.name() }
}

/// Resolve the visible tab in `ctx` against the active server in `app`.
fn current(app: &App, ctx: &PanelViewCtx<'_>) -> Option<Rc<Pane>> {
    let server = services::session::server_id(crate::servers::runtime::active(app));
    app.kernel.slots.untracked(&PANES).0.borrow().iter().find(|p| {
        let b = &p.binding;
        b.pane == placement(ctx) && b.instance == ctx.tab.id && b.origin == ctx.session_id && b.server == server
    }).cloned()
}

/// A memoized script surface must bind again after another tab used the
/// physical editor. Include that editor's occupant in the panel `hash`.
pub(crate) fn stamp(app: &App, ctx: &PanelViewCtx<'_>, hash: &mut impl Hasher) {
    // Restored tabs can be drawn before this directory's flags arrive.
    enabled(app, ctx.session_id).hash(hash);
    let panes = app.kernel.slots.untracked(&PANES).0.borrow();
    panes.iter().find(|p| p.binding.pane == placement(ctx)).map(|p| &p.scope).hash(hash);
}

/// Track native updates for the routed `session` in window `app` independently
/// of the cached script header. Replies belong to their own displayed transcript;
/// disclosures and other copy controls still use the route.
pub(crate) fn body_stamp(app: &App, session: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    enabled(app, session).hash(&mut h);
    Tracked::untracked(&app.timeline_fx.expanded).session_stamp(session).hash(&mut h);
    let slots = &app.kernel.slots;
    let copied = Tracked::untracked(&app.timeline_fx.copied);
    copied.session_stamp(session).hash(&mut h);
    for pane in slots.untracked(&PANES).0.borrow().iter().filter(|p| p.binding.origin == session) {
        copied.session_stamp(&pane.scope).hash(&mut h);
    }
    slots.untracked(&crate::restore::RESTORE).parked_drafts_version().hash(&mut h);
    slots.untracked(&crate::queue::QUEUE_OPS).parked_drafts_rev().hash(&mut h);
    Tracked::version(app.composer_ext.attach.queue_tracked()).hash(&mut h);
    // A thumbnail can finish decoding after the last draft read. The cached
    // strip still holds a placeholder until the media revision changes.
    Tracked::untracked(&app.composer_ext.attach.store).media.version().hash(&mut h);
    slots.version(&crate::attachments::ALT_HELD).hash(&mut h);
    let suggestions = slots.untracked(&SUGGEST);
    if let Some(scope) = suggestions.target.scope() {
        (scope, suggestions.state.active()).hash(&mut h);
    }
    h.finish()
}

/// Find the displayed `key` in this window `app` without holding a borrow
/// during nested timeline resolution or a plugin callback.
fn find(app: &App, key: &str) -> Option<Rc<Pane>> {
    app.kernel.slots.untracked(&PANES).0.borrow().iter().find(|p| p.scope == key).cloned()
}

/// Locate the composer for the restored `draft` in Side Question `instance`.
/// A hidden tab in `app` can retain its binding after its editor leaves the screen.
pub(crate) fn rewind_anchor(app: &App, instance: &str, draft: &str) -> Option<String> {
    let panes = app.kernel.slots.untracked(&PANES).0.borrow();
    let pane = panes.iter().find(|p| p.binding.instance == instance && p.binding.draft == draft)?;
    if !writable(app, pane) || app.tab_state(&pane.binding.origin, &crate::panels::panel_key("btw", instance)) != 3 {
        return None;
    }
    Some(format!("{}-composer", pane.scope))
}

/// Resolve deferred row and copy requests for `key` in `app`.
pub(crate) fn transcript(app: &App, key: &str) -> Option<Rc<Transcript>> {
    find(app, key).map(|p| p.transcript.clone())
}

/// Report the current run of side timeline `key` in `app`. Its view identity
/// differs from the server session identifier used by the main running set.
pub(crate) fn running(app: &App, key: &str) -> bool {
    find(app, key).is_some_and(|p| p.binding.running)
}

/// Drop the closed `tab` of `origin` and its picker in window `app` during `tx`.
pub(crate) fn close(app: &mut App, origin: &str, tab: &str, tx: &mut Tx) {
    let target = app.pickers().embedded_scope().map(str::to_owned);
    let list = app.kernel.slots.untracked(&SUGGEST).target.clone();
    let mut dismiss = false;
    let mut drop_list = false;
    app.kernel.slots.get_mut(&PANES).0.get_mut().retain(|p| {
        let closing = p.binding.origin == origin && p.binding.instance == tab;
        dismiss |= closing && target.as_deref() == Some(&p.scope);
        drop_list |= closing && list.scope() == Some(&p.scope);
        !closing
    });
    if drop_list { app.suggest_drop(); }
    if dismiss { app.close_picker_with(pickers::menu::CloseReason::Replaced, tx); }
}

/// A physical `editor` can be rebound to another tab. Check that window
/// `app` still shows the owning draft `key` before accepting a list event.
pub(crate) fn owns_editor(app: &App, key: &str, editor: usize) -> bool {
    find(app, key).is_some_and(|p| {
        let b = &p.binding;
        b.editor == Some(editor) && writable(app, &p) && b.mode != Mode::Sending
            && app.tab_state(&b.origin, &crate::panels::panel_key("btw", &b.instance)) == 3
    })
}

/// Limit native events to the routed owner of `pane` in writable window `app`.
fn writable(app: &App, pane: &Pane) -> bool {
    app.can_write() && pane.binding.mode != Mode::ReadOnly
        && app.active_session_id() == Some(&pane.binding.origin)
        && enabled(app, &pane.binding.origin)
        && services::session::server_id(crate::servers::runtime::active(app)) == pane.binding.server
}

/// Deliver `event` to the tab identified by `pane`, checking the actual window
/// `app` again since the input may refer to an earlier frame.
fn emit(app: &App, pane: &Pane, mut event: Value) {
    if writable(app, pane) && let Some(i) = app.plugins.find("btw") {
        event["instance"] = Value::from(pane.binding.instance.as_str());
        event["draft"] = Value::from(pane.binding.draft.as_str());
        plugin_host::fire_named(app, i, SIGNAL, json_to_data(&event));
    }
}

/// Store `selection` only on the side `key` that opened the picker in `app`.
pub(crate) fn selected(app: &mut App, key: &str, selection: &Selection) {
    if let Some(pane) = find(app, key) {
        emit(app, &pane, json!({"type":"selection","choice":choice_json(selection)}));
    }
}

/// Decide whether `id` is the newest prompt and whether `app` can edit
/// history in `key`. Both facts are part of the virtual footer's identity.
pub(crate) fn action_stamp(app: &App, key: &str, id: &str) -> u64 {
    find(app, key).map_or(0, |p| {
        u64::from(p.latest.as_deref() == Some(id))
            | (u64::from(p.binding.mode == Mode::Ready && writable(app, &p) && !files::pending(app, key)) << 1)
    })
}

/// Reuse the native controls in palette `p` for prompt `id` in `app`'s side `key`.
pub(crate) fn actions(app: &App, p: &Pal, key: &str, id: &str) -> Option<El> {
    let stamp = action_stamp(app, key, id);
    let turn = opencode_ui::style::a11y_active()
        .then(|| transcript(app, key).and_then(|t| t.hot_index_of(id).map(|i| session_view::timeline::turn_of(&t, i).0)))
        .flatten();
    Some(opencode_feature_history::rewind::prompt_actions(p, key, id, turn, stamp & 1 != 0, stamp & 2 == 0,
        |s: &mut App, key, id, action, tx| {
            if let Some(pane) = find(s, key) && action_stamp(s, key, id) & 2 != 0 {
                emit(s, &pane, json!({"type":action,"id":id}));
                requests::carry_out(s, tx);
            }
        }))
}

/// Run `action` for the displayed side `key` in `app`, restoring its own
/// field focus after the input transaction `tx`.
fn submit(app: &mut App, key: &str, action: Submit, tx: &mut Tx) {
    let Some(pane) = find(app, key).filter(|p| writable(app, p)) else { return };
    match (&pane.binding.mode, action) {
        (Mode::Running, Submit::Stop) => {
            emit(app, &pane, json!({"type":"stop"}));
            requests::carry_out(app, tx);
        }
        (Mode::Ready, Submit::Send) if !files::pending(app, key) => {
            if let Some(index) = pane.binding.editor {
                // Read text and selected ranges together, including edits made by
                // a pointer selection immediately before pressing Send.
                let Some(entry) = Tracked::untracked(&app.plugins).editors.borrow().get("btw", index)
                    .map(composer::history::Entry::of) else { return };
                app.suggest_drop();
                if !commands::allows_draft(&entry.text) { return; }
                if entry.text.trim_start().starts_with('/') {
                    app.target_suggestions(Target::Embedded { scope: key.into(), editor: index });
                    let handled = app.run_slash(&entry.text, tx);
                    app.suggest_drop();
                    if handled { return; }
                }
                let mut event = entry.json();
                event["type"] = "submit".into();
                event["command"] = app.slash_command(entry.text.trim()).map(|(name, _)| name).into();
                emit(app, &pane, event);
                requests::carry_out(app, tx);
                tx.scroll_to_y(format!("scroll-{key}"), f32::MAX);
            }
        }
        _ => return,
    }
    tx.focus(format!("prompt-{key}"), false);
}

/// Save changes to `editor` in `app` and feed its text and caret into the
/// shared suggestion machine during `tx`. `key` identifies its current draft.
fn changed(app: &mut App, key: &str, editor: usize, tx: &mut Tx) {
    plugin_host::input_changed(app, "btw", editor, tx);
    let list = app.kernel.slots.untracked(&SUGGEST);
    if list.target.scope() != Some(key) {
        let triggered = Tracked::untracked(&app.plugins).editors.borrow().get("btw", editor)
            .is_some_and(|e| e.text.starts_with('/') || e.text.contains('@'));
        if !triggered {
            if list.state.is_open() { app.suggest_drop(); }
            return;
        }
        app.target_suggestions(Target::Embedded { scope: key.into(), editor });
    }
    app.suggest_input(tx);
}

/// Draw the native timeline and independent composer beneath the plugin's
/// `header` for panel `ctx`, using window `app` and its palette `p`.
pub(crate) fn view(app: &App, p: &Pal, ctx: &PanelViewCtx<'_>, header: El) -> El {
    let Some(pane) = current(app, ctx) else { return header };
    let key = &pane.scope;
    // A short pane must scroll past the header and attachments rather than
    // collapse the timeline to zero or push the toolbar outside the clip.
    let mut body = col().key(key.clone()).w_full().h_full().fill(p.bg_base)
        .scroll(rune::ScrollSpec { stick_bottom: true })
        .child(header);
    if !pane.transcript.messages.is_empty() {
        let width = session_view::style::content_w();
        let timeline = session_view::read_only(app, p, key, Some(&pane.transcript));
        body = body.child(timeline.min_h(96.0));
        session_view::style::set_content_w(width);
    } else {
        // Undoing the first prompt leaves neither a timeline nor the new-chat
        // hint to fill the space between the header and the composer.
        body = body.justify_between();
    }
    body.children(dock(app, p, ctx, &pane)).scroll_bar_styled(opencode_ui::scroller::native_bar(p))
}

/// Bind the independent composer for `pane` to its writable editor in `app`.
/// The panel context `ctx` supplies its dimensions and `p` its window palette.
fn dock(app: &App, p: &Pal, ctx: &PanelViewCtx<'_>, pane: &Pane) -> Option<El> {
    let key = &pane.scope;
    let index = pane.binding.editor.filter(|_| writable(app, pane))?;
    let editors = Tracked::untracked(&app.plugins).editors.borrow();
    let edit = editors.get("btw", index)?;
    let ready = pane.binding.mode == Mode::Ready;
    let files = app.draft_parked(key).unwrap_or_default();
    let chips = (pane.binding.mode != Mode::Sending).then(|| files::chips(app, p, pane, &files)).flatten();
    let action = match pane.binding.mode {
        Mode::Running => Submit::Stop,
        Mode::Ready if (!edit.text.trim().is_empty() || !files.is_empty())
            && commands::allows_draft(&edit.text) && !files::pending(app, key) => Submit::Send,
        _ => Submit::Disabled,
    };
    let mut toolbar = vec![files::button(p, key)];
    toolbar.extend(pickers::view::embedded(app, p, key, &pane.selection, ctx.pane_size.0 < 475.0));
    if !ready { toolbar = toolbar.into_iter().map(|e| e.inert().disabled(true)).collect(); }
    toolbar.push(spacer());
    let input = composer::Embedded {
        edit, height: ctx.pane_size.1, follow_up: pane.binding.follow_up,
        active_popup: app.suggestion_popup(Some(key)), active_option: app.suggestion_option(Some(key)),
        chips, toolbar, action, submit,
    };
    let paste = key.clone();
    let target = key.clone();
    let draft = Rc::<str>::from(key.as_str());
    Some(composer::embedded(app, p, key, input, |field| {
        let field = field.pill_style(session_view::user_parts::composer_pill_style(p, edit, &[], &files.paths))
            .on_pill_secondary(<App as composer::ComposerHost>::composer_on_pill_secondary);
        if pane.binding.mode == Mode::Sending { return field.inert(); }
        // A menu can outlive its tab, including while the clipboard is read.
        // Recheck the draft before editing the physical pane's shared field.
        let owner = draft.clone();
        let publish = move |app: &mut App, tx: &mut Tx| changed(app, &draft, index, tx);
        let field = composer::with_field_menu(
            field,
            move |app: &mut App| owns_editor(app, &owner, index).then(|| editors::get_mut(app, "btw", index)),
            publish.clone(),
            None,
        );
        field.on_edit(move |app: &mut App| {
            editors::note_side_field(app, "btw");
            editors::get_mut(app, "btw", index)
        })
        .on_input_change(publish)
        .on_input_paste(move |app: &mut App, content, tx| files::paste(app, &paste, content, tx))
        .on_input_key(move |app: &mut App, event, tx| {
            app.kernel.slots.untracked(&SUGGEST).target.scope() == Some(&target)
                && app.suggest_key(event, tx)
        })
    }))
}
