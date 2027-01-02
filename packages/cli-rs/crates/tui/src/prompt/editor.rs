//! Prompt editing, focus, draft lifecycle, and key bindings.

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use opencode_api::generated::{
    ExperimentalSessionWaitInput, MessageListInput, MessageListInputOrder, SessionBackgroundInput,
    SessionInboxDelivery, SessionInboxListInput, SessionInfo, SessionInterruptInput,
    SessionMessageAssistantContentItem, SessionMessageID, SessionMessageUser, SessionRevertClearInput,
    SessionRevertCommitInput, SessionRevertStageInput,
};
use opencode_local::cli_config::Permissions;
use opencode_local::jsonl::empty_prompt;
use opencode_plugin::{abi, slot};
use opencode_store::SessionStatus;
use opencode_store::location::Location;
use opencode_tui_ui::motion::{ScannerOptions, ScannerStyle, Spinner, SpinnerColor, scanner_colors, scanner_frames};
use opentui::input::Keymap;
use std::cell::OnceCell;
use std::path::PathBuf;

use super::autocomplete::{self, Autocomplete, parts};
use super::draft::{Draft, Drafts};
use super::editor_context::{self, LabelState, Selection};
use super::history::{self, History};
use super::metadata::{self, Catalog, Display, Row};

use crate::prelude::*;

/// How long an armed interrupt waits for the second Escape.
const INTERRUPT_WINDOW: Duration = Duration::from_secs(5);
const CLEAR_RETENTION_CHARS: usize = 20;
const PLACEHOLDERS: [&str; 3] =
    ["Fix a TODO in the codebase", "What is the tech stack of this project?", "Fix broken tests"];
const SHELL_PLACEHOLDERS: [&str; 3] = ["ls -la", "git status", "pwd"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Shell,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Shell => "shell",
        }
    }
}

/// Updates the currently mounted prompt's Quiet footer pill and reserves width after a debounced settle tick.
pub(crate) fn refresh_quiet_pill(tui: &Tui) {
    if let Some(prompt) = tui.prompt.current.borrow().upgrade() {
        prompt.tell_footer(tui, &abi::Changed { local: true, ..abi::Changed::default() });
    }
}

pub struct Shared {
    pub history: History,
    pub drafts: Drafts,
    pub complete: autocomplete::Shared,
    pub editor: editor_context::Context,
    pub stash: super::stash::Stash,
    /// Mounted prompt used to expand collapsed pastes on copy.
    pub(crate) current: RefCell<Weak<Inner>>,
    /// Each session's last pending interrupt request, which waits for the ones before it. It outlives the composer
    /// that sent it, as a later prompt from another composer must still wait for it.
    interrupts: RefCell<std::collections::HashMap<SessionID, Interrupt>>,
}

type Interrupt = futures_util::future::Shared<BoxFuture<'static, ()>>;

impl Shared {
    pub fn new(app: &App, state: Option<PathBuf>) -> Self {
        Self {
            history: History::load(app, state.clone()),
            drafts: Drafts::default(),
            stash: super::stash::Stash::load(app, state),
            current: RefCell::new(Weak::new()),
            complete: autocomplete::Shared::default(),
            editor: editor_context::Context::default(),
            interrupts: RefCell::default(),
        }
    }

    /// Wait for this session's pending interrupts before sending its next prompt.
    pub(crate) fn interrupted(&self, session: &SessionID) -> BoxFuture<'static, ()> {
        let pending = self.pending_interrupt(session);
        async move {
            if let Some(pending) = pending {
                pending.await;
            }
        }
        .boxed()
    }

    /// The request that answers once every interrupt of `session` has its answer, while one is pending.
    fn pending_interrupt(&self, session: &SessionID) -> Option<Interrupt> {
        self.interrupts.borrow().get(session).cloned()
    }

    /// Run the command after earlier interrupts of the same session finish.
    pub(crate) fn after_interrupts(&self, tui: &Tui, session: Option<&SessionID>, run: impl FnOnce(&Tui) + 'static) {
        match session.and_then(|session| self.pending_interrupt(session)) {
            Some(pending) => {
                tui.app.spawn(pending, bind!(tui, |tui, _, ()| run(&tui)));
            }
            None => run(tui),
        }
    }

    /// Sends `session.interrupt` for `session` after its pending ones. When `take_back` is set and the interrupt
    /// actually stopped a run, waits for it to settle and undoes the last prompt if the model had not answered yet.
    fn interrupt(&self, tui: &Tui, session: SessionID, take_back: bool) {
        let client = tui.data.client().clone();
        let previous = self.interrupted(&session);
        let (send, recv) = tokio::sync::oneshot::channel();
        let input = SessionInterruptInput { session_id: session.clone(), resume: Some(true) };
        let request = async move {
            previous.await;
            let _ = send.send(client.session_interrupt(&input).await);
        }
        .boxed()
        .shared();
        self.interrupts.borrow_mut().insert(session.clone(), request.clone());
        let cleanup = session.clone();
        let tracked = request.clone();
        tui.app.spawn(
            async move {
                request.await;
                recv.await.ok()
            },
            bind!(tui, |tui, _, result| {
                {
                    let mut interrupts = tui.prompt.interrupts.borrow_mut();
                    if interrupts.get(&cleanup).is_some_and(|latest| latest.ptr_eq(&tracked)) {
                        interrupts.remove(&cleanup);
                    }
                }
                match result {
                    // A repeated press finds the execution already stopping and reports nothing interrupted.
                    Some(Ok(reply)) if take_back && reply.interrupted => wait_and_take_back(&tui, session),
                    Some(Ok(_)) | None => {}
                    Some(Err(error)) => {
                        log::warn!("interrupt failed: {error}");
                        interrupt_error(&tui, &error);
                    }
                }
            }),
        );
    }
}

/// Interrupting before the model has answered with text or a tool call takes the prompt back, as `/undo` does: the
/// likeliest reason to stop that early is to reword what was just sent.
fn wait_and_take_back(tui: &Tui, session: SessionID) {
    let client = tui.data.client().clone();
    let target = session.clone();
    tui.app.spawn(
        async move {
            client.experimental_session_wait(&ExperimentalSessionWaitInput { session_id: session.clone() }).await?;
            // Read from the server: the user may have left the tab meanwhile, and the store may drop its transcript.
            let input = MessageListInput {
                session_id: session,
                limit: Some(20),
                order: Some(MessageListInputOrder::Desc),
                ..Default::default()
            };
            client.message_list(&input).await
        },
        bind!(tui, |tui, _, result| {
            let mut newest = match result {
                Ok(page) => page.data,
                Err(error) => {
                    interrupt_error(&tui, &error);
                    return;
                }
            };
            newest.reverse();
            let Some(message) = unanswered_prompt(&newest) else {
                return;
            };
            let prompt = crate::routes::session::actions::restored(
                &tui.app,
                crate::routes::session::actions::projected(
                    &message.text,
                    message.files.as_deref(),
                    message.agents.as_deref(),
                    message.skills.as_deref(),
                ),
            );
            // The commit releases the prompt's `media:` files, so their bytes are read back first.
            let (session, id) = (target.clone(), message.id);
            crate::routes::session::actions::read_back(&tui, prompt, true, move |tui, prompt| {
                commit_take_back(tui, session, id, prompt);
            });
        }),
    );
}

/// Reverts prompt `id` for good and puts `prompt` back in the composer, unless a prompt was admitted while the
/// interrupt settled: the commit would delete it from the inbox without a trace. The composer was empty and nothing
/// waited when the take-back began, so anything in the inbox now came since.
fn commit_take_back(tui: &Tui, session: SessionID, id: SessionMessageID, prompt: Value) {
    if tui.data.read(|state| !state.pending(&session).is_empty()) {
        return;
    }
    let client = tui.data.client().clone();
    let target = session.clone();
    tui.app.spawn(
        async move {
            // The model called no tool, so any file that changed meanwhile is the user's own edit.
            client
                .session_revert_stage(&SessionRevertStageInput {
                    session_id: session.clone(),
                    message_id: id,
                    files: Some(false),
                })
                .await?;
            // The store may not have the admission yet; the server's inbox has it. Checked last, just before the
            // commit, and a staged revert is undone.
            let inbox = client.session_inbox_list(&SessionInboxListInput { session_id: session.clone() }).await?;
            if !inbox.is_empty() {
                client.session_revert_clear(&SessionRevertClearInput { session_id: session }).await?;
                return Ok(false);
            }
            // Nothing of an answer is lost and the prompt is back in the composer, so drop it for good instead of
            // leaving a "reverted" notice to redo from.
            client.session_revert_commit(&SessionRevertCommitInput { session_id: session }).await.map(|()| true)
        },
        bind!(tui, |tui, _, result| match result {
            Ok(true) => crate::routes::session::actions::append_prompt(&tui, &target, prompt.clone(), false),
            Ok(false) => {}
            Err(error) => interrupt_error(&tui, &error),
        }),
    );
}

fn interrupt_error(tui: &Tui, error: &opencode_api::error::Error) {
    tui.toasts.show(ToastOptions::new(Variant::Error, error.tui_message()).duration(Duration::from_millis(5000)));
}

/// The latest user prompt, unless the model has already answered it with text or a tool call, or a shell command,
/// compaction, or synthetic prompt has run since.
fn unanswered_prompt(messages: &[SessionMessageInfo]) -> Option<SessionMessageUser> {
    let index = messages.iter().rposition(|message| matches!(message, SessionMessageInfo::User(_)))?;
    let SessionMessageInfo::User(message) = &messages[index] else { return None };
    // A shell command, a compaction and a synthetic prompt each start a run of their own, so the one just stopped
    // wasn't this prompt's.
    let answered = messages[index + 1..].iter().any(|item| match item {
        SessionMessageInfo::Shell(_) | SessionMessageInfo::Compaction(_) | SessionMessageInfo::Synthetic(_) => true,
        SessionMessageInfo::Assistant(assistant) => assistant.content.iter().any(|part| match part {
            SessionMessageAssistantContentItem::Tool(_) => true,
            SessionMessageAssistantContentItem::Text(text) => !text.text.trim().is_empty(),
            _ => false,
        }),
        _ => false,
    });
    (!answered).then(|| message.clone())
}

pub struct Prompt {
    inner: Rc<Inner>,
}

pub(crate) type OnSubmit = Rc<dyn Fn(&Tui)>;

pub struct Inner {
    pub(crate) tui: Weak<Tui>,
    pub(crate) app: App,
    pub(crate) session: Option<SessionID>,
    pub(crate) textarea: Textarea,
    root: View,
    frame: View,
    body: View,
    edge: View,
    bottom: View,
    metadata: Row,
    /// The metadata row's box, which [`Row::measure`] measures.
    meta: View,
    /// The page theme the prompt last painted in, which its marks' styles came from.
    theme: RefCell<Theme>,
    footer: Text,
    editor_file: Text,
    dismissed: RefCell<Option<String>>,
    followed: Cell<bool>,
    footer_row: View,
    location_box: View,
    location_width: Cell<u16>,
    footer_slots: RefCell<(Option<opencode_plugin::SlotInput>, Vec<opencode_plugin::SlotMount>)>,
    hovered: Cell<bool>,
    running: View,
    /// The session ran at the last refresh; the keymap conditions read it, as they must not lock the store.
    busy: Cell<bool>,
    /// The scanner, only while the session runs, as `<Show when={busy}>` mounts it; dropping it stops its timer.
    spinner: RefCell<Option<Spinner>>,
    /// Host slot for Quiet's scrolled-away Living 3×3 footer pill (lazy; hidden when inactive or not Quiet).
    pill_slot: View,
    quiet_pill: OnceCell<Rc<crate::routes::session::quiet::Pill>>,
    pub(crate) mode: Cell<Mode>,
    pub(crate) placeholder: Cell<usize>,
    pub(crate) prompt: RefCell<Value>,
    /// Counts restores and resets, so kept files read again for an earlier draft are not put in this one.
    restores: Cell<u64>,
    /// While kept files are read again: the restore they belong to, and a submit that waits for them.
    pub(crate) kept: RefCell<Option<(u64, Option<SessionInboxDelivery>)>>,
    interrupt: Cell<u32>,
    interrupt_timer: Cell<Option<TimerId>>,
    pub(crate) submitting: Cell<bool>,
    pub(crate) on_submit: RefCell<Option<OnSubmit>>,
    pub(crate) catalog: RefCell<Option<Rc<Catalog>>>,
    layers: RefCell<Vec<Disposer>>,
    pub(crate) parts: parts::Parts,
    pub(crate) history: super::history::Cursor,
    pub(crate) autocomplete: OnceCell<Autocomplete>,
    /// Outstanding file and clipboard pastes.
    pub(crate) paste: super::paste::Queue,
    previews: super::attach::Previews,
    /// Pending submission while the catalogs load; editing the text cancels it.
    pub(crate) startup: RefCell<Option<(String, SessionInboxDelivery)>>,
    pub(crate) staging: super::r#move::Move,
    /// `props.disabled`: a home form holds the keys, so a click does not focus the prompt. In a session, a request or a
    /// read-only child replaces the prompt, which TS unmounts.
    disabled: Cell<bool>,
    pub(crate) this: Weak<Inner>,
}

impl Prompt {
    pub fn root(&self) -> &View {
        &self.inner.root
    }

    pub fn textarea(&self) -> &Textarea {
        &self.inner.textarea
    }

    pub fn mode(&self) -> Mode {
        self.inner.mode.get()
    }

    /// Weak reference for views that inspect the prompt mode or request focus.
    pub(crate) fn weak(&self) -> Weak<Inner> {
        Rc::downgrade(&self.inner)
    }

    /// Restyle in place to preserve text, cursor, undo history, and focus.
    pub fn restyle(&self, tui: &Tui) {
        let inner = &self.inner;
        let theme = tui.page();
        paint(&theme, &inner.textarea, &inner.body, &inner.edge);
        inner.metadata.restyle(&theme);
        let old = inner.theme.replace(theme.clone());
        parts::restyle(inner, &old, &theme);
        inner.previews.restyle(&theme);
        let restyled = inner.footer_slots.borrow().1.iter().filter(|slot| !slot.restyle(tui)).count() == 0;
        if !restyled {
            *inner.footer_slots.borrow_mut() = (None, Vec::new());
        }
        inner.refresh(tui);
        if let Some(complete) = inner.autocomplete.get() {
            complete.restyle(tui);
        }
    }

    pub fn sync(&self, tui: &Tui, changes: &Changes) {
        let location = changes.any_location().then(|| self.inner.location(tui));
        if let Some(location) = location.filter(|location| changes.location(location)) {
            if changes.location_parts(&location, Catalog::READS) {
                self.inner.read_catalog(tui);
            }
            if let Some(complete) = self.inner.autocomplete.get() {
                complete.sync();
            }
        }
        crate::plugins::host::changed(tui, changes, |changed| {
            self.inner.footer_slots.borrow().1.iter().for_each(|slot| slot.sync(tui, changed));
        });
        let Some(session) = &self.inner.session else { return };
        if changes.has(session, Touched::INFO) {
            self.inner.follow_directory(tui);
            // The session may have moved: an open list searches its location.
            if let Some(complete) = self.inner.autocomplete.get() {
                complete.sync();
            }
        }
        if changes.has(session, Touched::INFO | Touched::STATUS) {
            if changes.has(session, Touched::STATUS) && !self.inner.running(tui) {
                self.inner.interrupt.set(0);
            }
            self.inner.refresh(tui);
            self.inner.submit_startup(tui);
        } else if (changes.all()
            || changes.any(Touched::INFO | Touched::STATUS | Touched::JOBS | Touched::PERMISSIONS | Touched::FORMS)
            || changes.any_location_parts(opencode_store::Parts::catalogs(&[opencode_store::Catalog::Shell]))
            || (changes.has(session, Touched::CONTENT | Touched::SHAPE)
                && self.inner.is_quiet(tui)
                && crate::plugins::host::is_scrolled_away(tui, session)))
            && self.inner.sync_quiet_pill(tui, false)
        {
            self.inner.notify_footer_slots(tui, &abi::Changed { local: true, ..abi::Changed::default() });
        }
    }

    pub fn focus(&self, tui: &Tui) {
        tui.app.focus(&self.inner.textarea);
    }

    /// `props.disabled`: while set, a click does not focus the prompt.
    pub fn set_disabled(&self, disabled: bool) {
        self.inner.disabled.set(disabled);
    }

    pub fn on_submit(&self, run: impl Fn(&Tui) + 'static) {
        *self.inner.on_submit.borrow_mut() = Some(Rc::new(run));
    }
}

impl Drop for Prompt {
    fn drop(&mut self) {
        let inner = &self.inner;
        if let Some(pill) = inner.quiet_pill.get() {
            let _ = pill.hide_immediate();
        }
        let Some(tui) = inner.tui.upgrade() else { return };
        let text = inner.textarea.text();
        if !text.is_empty() {
            let mut prompt = inner.prompt.borrow().clone();
            prompt["text"] = Value::String(text);
            tui.prompt.drafts.save(inner.session.as_ref(), Draft { prompt, cursor: inner.textarea.cursor_offset() });
        }
        let mut slot = tui.textarea.borrow_mut();
        if slot.as_ref().is_some_and(|textarea| textarea.id() == inner.textarea.id()) {
            *slot = None;
        }
        // A command may drop the prompt while the keymap runs it, so the layers go afterwards.
        let layers = std::mem::take(&mut *inner.layers.borrow_mut());
        tui.app.defer(move |_| drop(layers));
    }
}

fn paint(theme: &Theme, textarea: &Textarea, body: &View, edge: &View) {
    let background = theme.decrease(&theme.background.raised.base, 1);
    textarea
        .colors(theme.text.base, background)
        .focused_colors(theme.text.base, background)
        .placeholder_color(theme.text.muted)
        .cursor_color(theme.text.base);
    body.bg(background);
    edge.border_color(background);
}

pub fn mount(tui: &Tui, session: Option<&SessionID>) -> Prompt {
    let app = &tui.app;
    let theme = tui.page();
    let (width, height) = app.size();
    let padding = if width < 44 { 1 } else { 2 };
    let cursor = crate::features::system_commands::cursor(&tui.config());
    let textarea = Textarea::new(app)
        .mouse_pointer(MousePointer::DEFAULT)
        .set_keymap(Keymap::new())
        .cursor_style(cursor.0, cursor.1)
        .min_height(1)
        .max_height((height / 3).max(6))
        .grow(1.0)
        .basis(Length::Auto);
    let previews = super::attach::Previews::new(app);
    let metadata = Row::new(app);
    let meta = View::new(app).row().shrink(0.0).padding_edge(Edge::Top, 1).child(metadata.root());
    let body = View::new(app)
        .column()
        .grow(1.0)
        .basis(Length::Auto)
        .shrink(0.0)
        .padding_edge(Edge::Left, padding)
        .padding_edge(Edge::Right, padding)
        .padding_edge(Edge::Top, 1)
        .child(previews.root())
        .child(&textarea)
        .child(&meta);
    let frame = View::new(app)
        .column()
        .shrink(0.0)
        .border_sides(Sides::LEFT)
        .border_chars(Some(border_chars('┃', '╹', ' ')))
        .child(&body);
    let edge = View::new(app)
        .height(1)
        .grow(1.0)
        .basis(Length::Auto)
        .border_sides(Sides::BOTTOM)
        .border_chars(Some(border_chars(' ', ' ', '▀')));
    paint(&theme, &textarea, &body, &edge);
    let bottom = View::new(app)
        .row()
        .height(1)
        .shrink(0.0)
        .border_sides(Sides::LEFT)
        .border_chars(Some(border_chars('╹', ' ', ' ')))
        .child(&edge);
    let running = View::new(app).margin_edge(Edge::Left, 1).shrink(0.0).visible(false);
    let pill_slot = View::new(app).row().shrink(0.0).visible(false);
    let footer = Text::new(app, "").truncate(true).wrap(WrapMode::None);
    let staging = super::r#move::Move::new(app, opencode_tui_ui::motion::enabled(tui.config().info.animations));
    let editor_file = Text::new(app, "").truncate(true).wrap(WrapMode::None).shrink(1.0);
    let location_box = View::new(app)
        .row()
        .grow(1.0)
        .shrink(1.0)
        .min_width(0)
        .gap(1)
        .child(&running)
        .child(staging.root())
        .child(&footer);
    let footer_row =
        View::new(app).row().width(Length::percent(100.0)).shrink(0.0).justify(Justify::SpaceBetween).gap(2);
    let root = View::new(app).column().shrink(0.0).child(&frame).child(&bottom).child(&footer_row);

    let inner = Rc::new_cyclic(|this| Inner {
        tui: tui.weak(),
        app: app.clone(),
        session: session.cloned(),
        textarea,
        root,
        frame,
        body,
        edge,
        bottom,
        metadata,
        meta,
        theme: RefCell::new(theme),
        footer,
        editor_file,
        dismissed: RefCell::new(None),
        followed: Cell::new(false),
        footer_row,
        location_box,
        location_width: Cell::new(app.size().0),
        footer_slots: RefCell::default(),
        hovered: Cell::new(false),
        running,
        busy: Cell::new(false),
        spinner: RefCell::new(None),
        pill_slot,
        quiet_pill: OnceCell::new(),
        mode: Cell::new(Mode::Normal),
        placeholder: Cell::new(rand::random::<u32>() as usize),
        prompt: RefCell::new(empty_prompt()),
        restores: Cell::new(0),
        kept: RefCell::new(None),
        interrupt: Cell::new(0),
        interrupt_timer: Cell::new(None),
        submitting: Cell::new(false),
        on_submit: RefCell::new(None),
        catalog: RefCell::new(None),
        layers: RefCell::new(Vec::new()),
        parts: parts::Parts::default(),
        history: Default::default(),
        autocomplete: OnceCell::new(),
        paste: super::paste::Queue::default(),
        previews,
        startup: RefCell::new(None),
        staging,
        disabled: Cell::new(false),
        this: this.clone(),
    });
    // A click returns focus to the enabled prompt, including from a docked pane.
    inner.textarea.on_mouse(bind!(inner, |prompt, cx, event| {
        let MouseEventKind::Down(button) = event.kind else { return };
        let Some(tui) = prompt.tui.upgrade() else { return };
        if prompt.disabled.get() || !crate::frame::session_interactive(&tui) {
            cx.prevent_default();
            return;
        }
        if button == MouseButton::Left {
            cx.focus(&prompt.textarea);
        }
    }));
    connect(&inner);
    connect_location(&inner);
    install_layers(tui, &inner);
    // Register completion last so its clear action wins while the popup is open.
    let _ = inner.autocomplete.set(autocomplete::mount(tui, &inner, &inner.root));
    *tui.textarea.borrow_mut() = Some(inner.textarea.clone());
    *tui.prompt.current.borrow_mut() = Rc::downgrade(&inner);
    if let Some(draft) = tui.prompt.drafts.take(session) {
        let cursor = draft.cursor;
        inner.restore(draft.prompt);
        inner.textarea.set_cursor_offset(cursor.min(inner.text_end()));
    }
    if let Some((text, submit)) = tui.startup.take_prompt(session) {
        let mut prompt = empty_prompt();
        prompt["text"] = Value::String(text.clone());
        inner.restore(prompt);
        inner.textarea.set_cursor_offset(inner.text_end());
        if submit {
            *inner.startup.borrow_mut() = Some((text, SessionInboxDelivery::Steer));
        }
    }
    load_catalog(tui, &inner);
    let local = tui.local.subscribe(bind!(inner, |inner| if let Some(tui) = inner.tui.upgrade() {
        inner.refresh(&tui);
        inner.submit_startup(&tui);
    }));
    inner.layers.borrow_mut().push(local);
    let editor = tui.prompt.editor.subscribe(bind!(inner, |inner| if let Some(tui) = inner.tui.upgrade() {
        inner.refresh(&tui);
    }));
    inner.layers.borrow_mut().push(editor);
    let mentions =
        tui.prompt.editor.on_mention(bind!(inner, |inner, mention| if let Some(tui) = inner.tui.upgrade() {
            editor_context::insert_mention(&inner, &tui, mention);
        }));
    inner.layers.borrow_mut().push(mentions);
    let settings = tui.settings.subscribe(bind!(inner, |inner, tui| {
        let cursor = crate::features::system_commands::cursor(&tui.config());
        inner.textarea.cursor_style(cursor.0, cursor.1);
        inner.staging.set_animations(opencode_tui_ui::motion::enabled(tui.config().info.animations));
        inner.relayout(tui, &abi::Changed::everything());
    }));
    inner.layers.borrow_mut().push(settings);
    let resize = tui.app.on_resize(bind!(inner, |inner, _, _, _| if let Some(tui) = inner.tui.upgrade() {
        inner.relayout(&tui, &abi::Changed { size: true, ..abi::Changed::default() });
    }));
    let app = tui.app.clone();
    inner.layers.borrow_mut().push(Disposer::new(move || {
        app.remove_handler(resize);
    }));
    // Home drops the last session's selection; a session follows its directory (`editor.reconnect`).
    match session {
        None => tui.prompt.editor.clear_selection(),
        Some(_) => inner.follow_directory(tui),
    }
    inner.refresh(tui);
    inner.submit_startup(tui);
    Prompt { inner }
}

impl Inner {
    pub(crate) fn rc(&self) -> Option<Rc<Inner>> {
        self.this.upgrade()
    }

    pub(crate) fn restore(&self, prompt: Value) {
        let text = prompt.get("text").and_then(Value::as_str).unwrap_or_default().to_owned();
        let mode = match prompt.get("mode").and_then(Value::as_str) {
            Some("shell") => Mode::Shell,
            _ => Mode::Normal,
        };
        self.textarea.set_text(&text);
        *self.prompt.borrow_mut() = prompt;
        self.restores.set(self.restores.get() + 1);
        parts::restore(self);
        self.set_mode(mode);
        self.parts_changed();
        self.read_kept();
    }

    /// Reads again, on a worker, the files history or the stash kept as local paths, so sending has their bytes, and
    /// restarts the grace window of the kept media (`keepPromptMedia`). A submit meanwhile waits for them; a file that
    /// cannot be read is left out when the prompt is sent.
    fn read_kept(&self) {
        let prompt = self.prompt.borrow().clone();
        let files = prompt["files"].as_array().map(Vec::as_slice).unwrap_or_default();
        if !files.iter().any(|file| file["path"].is_string()) {
            self.kept.take();
            return;
        }
        let kept = files.iter().any(|file| file["uri"].as_str().is_some_and(|uri| uri.starts_with("file:")));
        let restore = self.restores.get();
        *self.kept.borrow_mut() = kept.then_some((restore, None));
        let (weak, state) = (self.this.clone(), self.tui.upgrade().and_then(|tui| tui.state_dir()));
        let read = move || {
            if let Some(state) = state {
                super::media::keep(&prompt, &state);
            }
            if kept { super::media::read_kept(&prompt) } else { Vec::new() }
        };
        self.app.spawn(async move { tokio::task::spawn_blocking(read).await.unwrap_or_default() }, move |_, read| {
            let Some(inner) = weak.upgrade().filter(|inner| inner.restores.get() == restore) else { return };
            let waiting = inner.kept.take().and_then(|(_, waiting)| waiting);
            let changed = super::media::put_kept(&mut inner.prompt.borrow_mut(), read);
            if changed {
                inner.parts_changed();
            }
            if let Some(delivery) = waiting {
                super::submit::submit(&inner, delivery);
            }
        });
    }

    pub(crate) fn set_text(&self, text: &str) {
        self.history.reset();
        let mut prompt = empty_prompt();
        prompt["text"] = Value::String(text.to_owned());
        prompt["mode"] = Value::String(self.mode.get().as_str().to_owned());
        self.restore(prompt);
        // Replacing all text bypasses the change handler; explicitly resync completion.
        if let Some(complete) = self.autocomplete.get() {
            complete.on_input(&self.textarea.text());
        }
    }

    pub(crate) fn reset(&self) {
        if let (Some(tui), Some(session)) = (self.tui.upgrade(), &self.session) {
            tui.prompt.drafts.forget(session);
        }
        if self.interrupt.replace(0) != 0
            && let Some(tui) = self.tui.upgrade()
        {
            self.refresh(&tui);
        }
        self.history.reset();
        *self.prompt.borrow_mut() = empty_prompt();
        self.restores.set(self.restores.get() + 1);
        self.kept.take();
        self.parts.clear();
        self.textarea.set_text("");
        self.parts_changed();
    }

    pub(crate) fn parts_changed(&self) {
        if let Some(tui) = self.tui.upgrade() {
            self.previews.update(&tui, self);
        }
    }

    /// `clearPrompt`: long or rich prompts go to history first.
    pub(crate) fn clear(&self, tui: &Tui) {
        let prompt = self.snapshot();
        let rich = ["pasted", "files", "agents"]
            .iter()
            .any(|key| prompt.get(*key).and_then(Value::as_array).is_some_and(|items| !items.is_empty()));
        let text = prompt.get("text").and_then(Value::as_str).unwrap_or_default();
        if text.trim().chars().count() >= CLEAR_RETENTION_CHARS || rich {
            let server = super::media::prompt_server(tui.data.client().base_url());
            tui.prompt.history.append(&tui.app, prompt, server);
        }
        self.reset();
    }

    pub(crate) fn snapshot(&self) -> Value {
        let mut prompt = self.prompt.borrow().clone();
        prompt["text"] = Value::String(self.textarea.text());
        prompt["mode"] = Value::String(self.mode.get().as_str().to_owned());
        prompt
    }

    pub(crate) fn set_mode(&self, mode: Mode) {
        self.mode.set(mode);
        if let Some(tui) = self.tui.upgrade() {
            self.refresh(&tui);
        }
    }

    pub(crate) fn text_end(&self) -> u32 {
        opencode_tui_ui::prompt_input::end(&self.textarea)
    }

    pub(crate) fn shown(&self) -> bool {
        self.textarea.is_shown()
    }

    pub(crate) fn submittable(&self, tui: &Tui) -> bool {
        self.shown() && !self.disabled.get() && crate::frame::session_interactive(tui)
    }

    pub(crate) fn focused(&self) -> bool {
        self.app.focused().is_some_and(|widget| widget.id() == self.textarea.id())
    }

    pub(crate) fn session_info(&self, tui: &Tui) -> Option<SessionInfo> {
        let session = self.session.as_ref()?;
        tui.data.read(|state| state.session(session).cloned())
    }

    /// Points the editor context at the session's directory once the session is known.
    fn follow_directory(&self, tui: &Tui) {
        if self.followed.get() {
            return;
        }
        if let Some(info) = self.session_info(tui) {
            self.followed.set(true);
            tui.prompt.editor.reconnect(tui, Some(&info.location.directory.0));
        }
    }

    pub(crate) fn editor_context(&self, tui: &Tui) -> Option<Selection> {
        let enabled = tui.config().info.prompt.as_ref().and_then(|prompt| prompt.editor).unwrap_or(true);
        let selection = tui.prompt.editor.selection().filter(|_| enabled)?;
        (self.dismissed.borrow().as_deref() != Some(&selection.key())).then_some(selection)
    }

    fn dismiss_editor_context(&self, tui: &Tui) {
        *self.dismissed.borrow_mut() = self.editor_context(tui).map(|selection| selection.key());
        tui.prompt.editor.clear_selection();
    }

    fn running(&self, tui: &Tui) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| tui.data.read(|state| state.status(session)) == SessionStatus::Running)
    }

    /// Whether the footer shows the directory and branch, which a click opens: on the home screen. A session leaves them
    /// to the sidebar's footer.
    fn shows_location(&self) -> bool {
        self.session.is_none()
    }

    pub(crate) fn location(&self, tui: &Tui) -> Location {
        let session = self.session.as_ref().and_then(|id| {
            tui.data.read(|state| state.session(id).map(|session| session.location.directory.0.clone()))
        });
        Location::new(session.unwrap_or_else(|| {
            crate::features::location::current(tui).map_or_else(|| tui.directory.clone(), |location| location.directory)
        }))
    }

    /// Reads the catalogs again after a home `/cd`, and an open list searches the new location.
    pub(crate) fn relocate(&self, tui: &Tui) {
        if let Some(inner) = self.rc() {
            load_catalog(tui, &inner);
        }
        self.refresh(tui);
        if let Some(complete) = self.autocomplete.get() {
            complete.sync();
        }
    }

    fn read_catalog(&self, tui: &Tui) {
        let location = self.location(tui);
        let catalog = tui.data.read(|state| Catalog::read(state, &location));
        // Read again unchanged, it shows nothing new.
        if let Some(catalog) = catalog.filter(|new| !self.catalog.borrow().as_deref().is_some_and(|old| old.same(new)))
        {
            *self.catalog.borrow_mut() = Some(Rc::new(catalog));
            self.refresh(tui);
            self.submit_startup(tui);
        }
    }

    /// Submits `--prompt` once everything a submit needs has loaded, if it is still the prompt's text.
    fn submit_startup(&self, tui: &Tui) {
        let ready = self.startup.borrow().is_some()
            && self.catalog.borrow().is_some()
            && (self.session.is_none() || self.session_info(tui).is_some())
            && tui.local.ready()
            && tui.local.catalog_ready()
            && tui.local.agent().is_some()
            && tui.local.current().is_some();
        if !ready {
            return;
        }
        let Some((text, delivery)) = self.startup.take() else { return };
        if self.textarea.text() != text {
            return;
        }
        // After the change that made it ready: a submit can navigate, which drops this prompt.
        tui.app.defer(bind!(self.this, |prompt, _| {
            super::submit::submit(&prompt, delivery);
        }));
    }

    pub(crate) fn refresh(&self, tui: &Tui) {
        let theme = tui.page();
        let catalog = self.catalog.borrow().clone();
        let selection = catalog.as_ref().and_then(|_| crate::dialogs::model::prompt_selection(tui));
        let agent_color =
            selection.as_ref().and_then(|selection| catalog.as_ref()?.color(&theme, selection.agent.id.as_str()));
        let mode = self.mode.get();
        let highlight = match mode {
            // The new designs' interactive color matches the first agent's, so shell takes the second categorical
            // color (#63605).
            Mode::Shell => match theme.categorical() {
                [_, second, ..] | [second] => second.step(400),
                [] => theme.text.action.primary.selected,
            },
            Mode::Normal => agent_color.unwrap_or(theme.border.base),
        };
        let display = match (&catalog, &selection) {
            (Some(catalog), Some(selection)) => {
                let (model, provider) = catalog.labels(selection.model.as_ref());
                let free = catalog.is_free_label(selection.model.as_ref(), &model);
                Display {
                    agent: Some(opencode_tui_ui::tool_info::titlecase(selection.agent.id.as_str())),
                    auto: tui.config().permissions == Permissions::Autoaccept,
                    model,
                    provider,
                    free,
                    variant: selection.model.as_ref().and_then(|model| model.variant.clone()),
                    limit: tui.local.limit_label(),
                }
            }
            _ => Display::default(),
        };
        let display = match mode {
            Mode::Shell => Display { agent: Some("Shell".into()), ..display },
            Mode::Normal => display,
        };
        // Tinting produces an opaque border, even when the source token has alpha.
        let border =
            opencode_tui_ui::theme::tint(theme.border.base, highlight, if display.agent.is_some() { 1.0 } else { 0.0 });
        self.frame.border_color(border);
        self.bottom.border_color(border);
        self.metadata.set(&theme, mode, &display, highlight, self.app.size().0);
        if self.session.is_none() {
            self.textarea.placeholder(self.placeholder_text());
        }

        let running = self.running(tui);
        self.busy.set(running);
        let quiet_mode = self.is_quiet(tui);
        // In Quiet, Living 3×3 above the prompt owns the working indicator; drop the redundant left-side scanner.
        let show_scanner = running && !quiet_mode;
        self.show_spinner(tui, &theme, show_scanner, agent_color.unwrap_or(theme.border.base));
        self.running.visible(show_scanner);
        self.footer.margin_edge(Edge::Left, if running && !show_scanner { 1 } else { 0 });
        let staged = !running && self.staging.render(&theme);
        self.footer.visible(!staged);
        let footer: Vec<Span> = if running {
            let armed = self.interrupt.get() > 0;
            let (key, label) = if armed {
                (theme.text.feedback.warning.base, theme.text.feedback.warning.base)
            } else {
                (theme.text.base, theme.text.muted)
            };
            vec!["esc ".fg(key), (if armed { "again to interrupt" } else { "interrupt" }).fg(label)]
        } else if !self.shows_location() {
            Vec::new()
        } else {
            let home = opencode_local::paths::home();
            let directory = opencode_tui_ui::path::abbreviate_home(&self.location(tui).directory, &home);
            let branch = catalog.as_ref().and_then(|catalog| catalog.branch.as_ref());
            let label = match branch {
                Some(branch) => format!("{directory}:{branch}"),
                None => directory,
            };
            let color = if self.hovered.get() { theme.text.base } else { theme.text.muted };
            let label = crate::dialogs::open::truncate_file_path(&label, i64::from(self.location_width.get()));
            vec![label.fg(color)]
        };
        self.footer.set_text(footer);
        // The file label, highlighted until the selection is sent.
        let state = tui.prompt.editor.label_state();
        let file = self
            .editor_context(tui)
            .filter(|_| state != LabelState::None)
            .map(|selection| {
                let width = (self.app.size().0 / 3).clamp(12, 48) as usize;
                opencode_tui_ui::select::truncate_middle(&selection.label(), width)
            })
            .unwrap_or_default();
        let color = if state == LabelState::Pending { theme.accent().step(500) } else { theme.text.muted };
        // `<Show>`: no file, no child, so the row keeps no gap for it.
        self.editor_file.visible(!file.is_empty());
        self.editor_file.set_text(vec![file.fg(color)]);
        self.mount_footer(tui);
        if self.sync_quiet_pill(tui, false) {
            self.notify_footer_slots(tui, &abi::Changed { local: true, ..abi::Changed::default() });
        }
        self.app.request_redraw();
    }

    fn placeholder_text(&self) -> String {
        let (label, examples) = match self.mode.get() {
            Mode::Shell => ("Run a command…", SHELL_PLACEHOLDERS),
            Mode::Normal => ("Ask anything…", PLACEHOLDERS),
        };
        let text = format!("{label} \"{}\"", examples[self.placeholder.get() % examples.len()]);
        let width = usize::from(self.app.size().0);
        let width =
            if width < 44 { width.saturating_sub(5) } else { 75.min(width.saturating_sub(4)).saturating_sub(5) };
        let mut used = 0;
        let cut: String = text
            .chars()
            .take_while(|char| {
                used += unicode_width::UnicodeWidthChar::width(*char).unwrap_or(0);
                used <= width.max(1)
            })
            .collect();
        cut.trim_end().to_owned()
    }

    /// Activity scanner in the agent's color. Show a still glyph when animations are disabled.
    fn show_spinner(&self, tui: &Tui, theme: &Theme, running: bool, color: Color) {
        let mut spinner = self.spinner.borrow_mut();
        if !running {
            if spinner.take().is_some() {
                self.running.clear();
            }
            return;
        }
        let animations = opencode_tui_ui::motion::enabled(tui.config().info.animations);
        let color = if animations { scanner_colors(&scanner(color)) } else { SpinnerColor::from(theme.text.muted) };
        if let Some(spinner) = spinner.as_ref() {
            spinner.set_animations(animations);
            spinner.set_color(color);
            return;
        }
        let mounted = Spinner::new(&self.app)
            .frames(&scanner_frames(&scanner(theme.border.base)))
            .interval(Duration::from_millis(40))
            .still("[⋯]")
            .animations(animations)
            .color(color);
        self.running.add(&mounted);
        *spinner = Some(mounted);
    }

    /// Repaints after a change outside the store, the terminal size or the settings, which the footer slots read too:
    /// a resize tells them only the size changed, so they do not read the whole session again at each step of a drag.
    fn relayout(&self, tui: &Tui, changed: &abi::Changed) {
        self.refresh(tui);
        self.tell_footer(tui, changed);
    }

    /// Draws the footer slots again for a change outside the store, such as the reader scrolling Quiet's live line
    /// away, which no other plugin reads.
    pub(crate) fn tell_footer(&self, tui: &Tui, changed: &abi::Changed) {
        let _ = self.sync_quiet_pill(tui, changed.local && !changed.all && !changed.size);
        self.notify_footer_slots(tui, changed);
    }

    fn notify_footer_slots(&self, tui: &Tui, changed: &abi::Changed) {
        self.footer_slots.borrow().1.iter().for_each(|slot| slot.sync(tui, Some(changed)));
    }

    fn is_quiet(&self, tui: &Tui) -> bool {
        let Some(session) = &self.session else { return false };
        let child = tui.data.read(|state| state.session(session).is_some_and(|info| info.parent_id.is_some()));
        !child && crate::routes::session::grouping::quiet(&tui.settings.info())
    }

    fn sync_quiet_pill(&self, tui: &Tui, scrolled: bool) -> bool {
        if !self.is_quiet(tui) || self.mode.get() == Mode::Shell {
            return self.quiet_pill.get().is_some_and(|pill| pill.hide_immediate());
        }
        let Some(session) = &self.session else { return false };
        let away = crate::plugins::host::is_scrolled_away(tui, session);
        let (asks, busy, working) = tui.data.read(|state| {
            let asks = crate::routes::session::quiet::asks(state, session);
            if asks {
                return (true, crate::subagents::Busy::default(), None);
            }
            let busy = crate::subagents::Busy::read(state, session);
            let working =
                (!busy.any()).then(|| crate::routes::session::quiet::working_status(tui, state, session)).flatten();
            (false, busy, working)
        });
        if asks {
            return self.quiet_pill.get().is_some_and(|pill| pill.hide_immediate());
        }
        if !(away && (busy.any() || working.is_some())) && self.quiet_pill.get().is_none() {
            return false;
        }
        let theme = self.theme.borrow().clone();
        let pill =
            self.quiet_pill.get_or_init(|| crate::routes::session::quiet::Pill::new(tui, &theme, &self.pill_slot));
        pill.sync(tui, &theme, busy, working, away, scrolled)
    }

    fn mount_footer(&self, tui: &Tui) {
        // A subagent's view mounts the footer in its own strip; a second mount for the same session, hidden here,
        // would only race it.
        let child = self.session.as_ref().is_some_and(|session| {
            tui.data.read(|state| state.session(session).is_some_and(|info| info.parent_id.is_some()))
        });
        if child {
            if !self.footer_slots.borrow().1.is_empty() {
                *self.footer_slots.borrow_mut() = (None, Vec::new());
                self.footer_row.clear();
            }
            return;
        }
        let input = opencode_plugin::SlotInput {
            session_id: self.session.as_ref().map(|session| session.0.clone()),
            prompt: Some(opencode_plugin::slot::PromptFooter {
                shell: self.mode.get() == Mode::Shell,
                show_details: self.interrupt.get() == 0 || self.app.size().0 >= 80,
            }),
            ..opencode_plugin::SlotInput::default()
        };
        let mut slots = self.footer_slots.borrow_mut();
        if slots.0.as_ref() == Some(&input) {
            return;
        }
        if !slots.1.is_empty() {
            // The slots stay; their claims take the new input in place.
            slots.0 = Some(input.clone());
            let mounts = slots.1.clone();
            drop(slots);
            tui.plugins.batch(|| mounts.iter().for_each(|slot| slot.set_input(&input)));
            return;
        }
        self.footer_row.clear();
        let mounts = tui.plugins.batch(|| {
            let footer = crate::plugins::host::slot(tui, &self.footer_row, slot::PROMPT_FOOTER, &input);
            let inner = |path| footer.mount(path, &input).expect("the footer's slots are inside it");
            let (status, file) = (inner(slot::PROMPT_FOOTER_STATUS), inner(slot::PROMPT_FOOTER_FILE));
            status.content().add(&self.location_box);
            file.content().add(&self.editor_file);
            footer.content().add(&status).add(&file).add(&self.pill_slot);
            vec![footer, status, file]
        });
        *slots = (Some(input), mounts);
    }

    fn interrupt(&self, tui: &Tui) {
        if self.mode.get() == Mode::Shell {
            self.set_mode(Mode::Normal);
            return;
        }
        let Some(session) = self.session.clone() else { return };
        self.interrupt.set(self.interrupt.get() + 1);
        if let Some(timer) = self.interrupt_timer.take() {
            self.app.cancel_timer(timer);
        }
        self.interrupt_timer.set(Some(self.app.set_timeout(
            INTERRUPT_WINDOW,
            bind!(self.this, |prompt, _| if let Some(tui) = prompt.tui.upgrade() {
                prompt.interrupt.set(0);
                prompt.refresh(&tui);
            }),
        )));
        if self.interrupt.get() >= 2 {
            // A draft or a pending prompt means the user has moved on to something else, so keep the plain interrupt.
            let take_back =
                self.textarea.text().trim().is_empty() && tui.data.read(|state| state.pending(&session).is_empty());
            tui.prompt.interrupt(tui, session, take_back);
            self.interrupt.set(0);
        }
        tui.dialogs.clear();
        self.refresh(tui);
    }

    fn background(&self, tui: &Tui) {
        let Some(session) = self.session.clone() else { return };
        let client = tui.data.client().clone();
        tui.app.runtime().spawn(async move {
            let input = SessionBackgroundInput { session_id: session };
            if let Err(error) = client.session_background(&input).await {
                log::warn!("background failed: {error}");
            }
        });
        tui.dialogs.clear();
    }
}

/// Eleven border glyphs (`BorderStyle::chars` order) with the given vertical, bottom-left corner,
/// and horizontal.
pub(crate) fn border_chars(vertical: char, bottom_left: char, horizontal: char) -> [char; 11] {
    [' ', ' ', bottom_left, ' ', horizontal, vertical, ' ', ' ', ' ', ' ', ' ']
}

fn connect(inner: &Rc<Inner>) {
    inner.textarea.on_change(bind!(inner, |prompt, _, text| {
        prompt.prompt.borrow_mut()["text"] = Value::String(text.to_owned());
        parts::sync(&prompt);
        prompt.parts_changed();
        if let Some(complete) = prompt.autocomplete.get() {
            complete.on_input(text);
        }
    }));
    super::paste::connect(inner);
    inner.textarea.on_submit(bind!(inner, |prompt, _, _| {
        super::submit::submit(&prompt, SessionInboxDelivery::Steer);
    }));
}

/// Show and open the working directory from the footer.
fn connect_location(inner: &Rc<Inner>) {
    inner.meta.on_resize(bind!(inner, |prompt, _, rect| {
        if prompt.metadata.measure(rect.width.max(0.0) as u16)
            && let Some(tui) = prompt.tui.upgrade()
        {
            prompt.refresh(&tui);
        }
    }));
    inner.metadata.on_model_click(bind!(inner, |prompt, _, event| {
        if event.kind != MouseEventKind::Up(MouseButton::Left) {
            return;
        }
        let Some(tui) = prompt.tui.upgrade() else { return };
        let command = if tui.local.current().is_none() || prompt.metadata.is_unselected() {
            "provider.connect"
        } else {
            "model.list"
        };
        tui.keymap.dispatch(command, None);
    }));
    inner.location_box.on_resize(bind!(inner, |prompt, _, rect| {
        let width = rect.width.max(0.0) as u16;
        if prompt.location_width.replace(width) != width
            && let Some(tui) = prompt.tui.upgrade()
        {
            prompt.refresh(&tui);
        }
    }));
    inner.footer.on_hover(bind!(inner, |prompt, _, hovered| {
        prompt.hovered.set(hovered);
        if let Some(tui) = prompt.tui.upgrade() {
            prompt.footer.mouse_pointer(opencode_tui_ui::click_pointer(prompt.shows_location()));
            prompt.refresh(&tui);
        }
    }));
    inner.footer.on_mouse(bind!(inner, |prompt, _, event| {
        if event.kind != MouseEventKind::Up(MouseButton::Left) {
            return;
        }
        let Some(tui) = prompt.tui.upgrade() else { return };
        if prompt.shows_location() {
            crate::dialogs::working_directory::show(&tui, &prompt.location(&tui).directory);
        }
    }));
}

pub(crate) fn load_catalog(tui: &Tui, inner: &Rc<Inner>) {
    inner.read_catalog(tui);
    for task in metadata::sync(&tui.data, &inner.location(tui)) {
        tui.app.spawn(
            task,
            bind!(inner, |prompt, _, result| {
                let Some(tui) = prompt.tui.upgrade() else { return };
                match result {
                    Ok(()) => prompt.read_catalog(&tui),
                    Err(error) => log::warn!("prompt catalog: {error}"),
                }
            }),
        );
    }
}

fn insert_skill(prompt: Weak<Inner>) -> crate::dialogs::skill::OnSelect {
    Rc::new(bind!(prompt, |prompt, _, id| parts::insert_skill(&prompt, &id.0)))
}

fn install_layers(tui: &Tui, inner: &Rc<Inner>) {
    let target = inner.textarea.id();
    let when = |check: fn(&Inner, &Tui) -> bool| {
        Condition::when(bind!(inner, |prompt| prompt.tui.upgrade().is_some_and(|tui| check(&prompt, &tui))))
    };
    let run = |action: fn(&Inner, &Tui) -> bool| {
        bind!(inner, |prompt, _: Option<&str>, _: Option<&KeyEvent>| {
            prompt.tui.upgrade().is_some_and(|tui| action(&prompt, &tui))
        })
    };
    let command = |id: &str, title: &str, group: &str, action: fn(&Inner, &Tui) -> bool| {
        TuiCommand::new(id, run(action)).title(title).group(group).bind(Bind::Off)
    };

    let layers = vec![
        // Palette order follows layer registration order.
        KeymapLayer::global(vec![
            command("prompt.clear", "Clear prompt", "Prompt", |prompt, tui| {
                prompt.clear(tui);
                tui.dialogs.clear();
                true
            }),
            command("prompt.submit", "Submit prompt", "Prompt", |prompt, tui| {
                if prompt.focused()
                    && prompt
                        .rc()
                        .is_some_and(|rc| super::submit::submit(&rc, SessionInboxDelivery::Steer).clears_dialogs())
                {
                    tui.dialogs.clear();
                }
                true
            }),
            command("prompt.queue", "Queue prompt", "Prompt", |prompt, tui| {
                // An open popup first completes a server command, else keeps the key.
                if prompt.focused()
                    && !prompt
                        .autocomplete
                        .get()
                        .is_some_and(|complete| complete.visible().is_some() && !complete.complete_queueable())
                    && prompt
                        .rc()
                        .is_some_and(|rc| super::submit::submit(&rc, SessionInboxDelivery::Queue).clears_dialogs())
                {
                    tui.dialogs.clear();
                }
                true
            })
            .palette(),
            command("prompt.editor_context.clear", "Remove editor context", "Prompt", |prompt, tui| {
                prompt.dismiss_editor_context(tui);
                tui.dialogs.clear();
                true
            })
            .palette()
            .enabled(when(|prompt, tui| prompt.editor_context(tui).is_some())),
            command("prompt.paste", "Paste", "Prompt", |prompt, _| {
                if let Some(prompt) = prompt.rc() {
                    super::paste::from_clipboard(&prompt);
                }
                true
            }),
            command("prompt.images.view", "View image attachments", "Prompt", |prompt, tui| {
                super::attach::view(tui, prompt);
                true
            })
            .palette()
            .enabled(when(|prompt, tui| super::attach::has_media(tui, prompt))),
            command("session.interrupt", "Interrupt session", "Session", |prompt, tui| {
                if prompt.focused() {
                    prompt.interrupt(tui);
                }
                true
            })
            .enabled(when(|prompt, _| prompt.busy.get())),
            command("session.background", "Background blocking tools", "Session", |prompt, tui| {
                // An open completion keeps the key (`auto()?.visible`).
                if prompt.focused() && !prompt.autocomplete.get().is_some_and(|complete| complete.visible().is_some()) {
                    prompt.background(tui);
                }
                true
            })
            // Without the prompt (TS unmounts it), the session route's command runs instead; while the right pane has
            // the input, neither does.
            .enabled(when(|prompt, tui| {
                prompt.busy.get() && !prompt.disabled.get() && crate::frame::session_interactive(tui)
            })),
            command("prompt.editor", "Open editor", "Session", |prompt, tui| {
                if let Some(prompt) = prompt.rc() {
                    super::external_editor::open(tui, &prompt);
                }
                true
            })
            .palette()
            .slash("editor")
            // A read-only child hides its prompt: nothing may edit it unseen.
            .enabled(when(|prompt, _| prompt.shown())),
            command("prompt.skills", "Skills", "Prompt", |prompt, tui| {
                crate::dialogs::skill::show(tui, Some(prompt.location(tui)), insert_skill(prompt.this.clone()));
                true
            })
            .palette()
            .slash("skills")
            .enabled(when(|prompt, _| prompt.shown())),
            super::r#move::command(inner.this.clone()),
            autocomplete::cd::command(inner.this.clone()),
        ]),
        super::stash::layer(inner),
        // `prompt.images.view` shares its default key with `session.media.view`; the draft's attachments come first.
        KeymapLayer::default().priority(1).bindings(["prompt.queue", "prompt.images.view"]),
        KeymapLayer::default().enabled(when(|prompt, _| prompt.shown())).bindings([
            "prompt.submit",
            "prompt.editor",
            "prompt.editor_context.clear",
            "prompt.stash",
            "prompt.stash.pop",
            "prompt.stash.list",
            "prompt.skills",
            "session.interrupt",
            "session.background",
            super::r#move::COMMAND,
        ]),
        KeymapLayer::default().target(target).bindings(["prompt.paste"]),
        KeymapLayer::default()
            .enabled(when(|prompt, _| !prompt.textarea.text().is_empty()))
            .target(target)
            .bindings(["prompt.clear"]),
        // History moves the cursor first, then steps (`prompt.history.*`).
        KeymapLayer::new(vec![
            TuiCommand::new(
                "prompt.history.previous",
                run(|prompt, tui| history::previous(prompt, &tui.prompt.history)),
            )
            .title("Previous prompt history")
            .group("Prompt"),
            TuiCommand::new("prompt.history.next", run(|prompt, tui| history::next(prompt, &tui.prompt.history)))
                .title("Next prompt history")
                .group("Prompt"),
        ])
        .target(target)
        .priority(1),
        // Down also toggles the subagent picker; keep it moving through a multi-line prompt when history doesn't claim it.
        KeymapLayer::default()
            .enabled(when(|prompt, _| history::above_last_row(&prompt.textarea)))
            .target(target)
            .priority(1)
            .bindings(["input.move.down"]),
    ]
    .into_iter()
    .chain(super::shell::layers(inner, target));
    for layer in layers {
        match tui.keymap.layer(layer) {
            Ok(disposer) => inner.layers.borrow_mut().push(disposer),
            Err(error) => log::error!("prompt keymap layer: {error}"),
        }
    }
}

fn scanner(color: Color) -> ScannerOptions {
    ScannerOptions { style: ScannerStyle::Blocks, inactive_factor: 0.6, min_alpha: 0.3, ..ScannerOptions::new(color) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(value: Value) -> SessionMessageInfo {
        serde_json::from_value(value).unwrap()
    }

    fn user(id: &str, text: &str) -> SessionMessageInfo {
        message(json!({ "type": "user", "id": id, "text": text, "time": { "created": 1 } }))
    }

    fn assistant(id: &str, content: Value) -> SessionMessageInfo {
        message(json!({
            "type": "assistant", "id": id, "agent": "build",
            "model": { "providerID": "p", "id": "m" }, "time": { "created": 2 }, "content": content,
        }))
    }

    #[test]
    fn unanswered_prompt_matches_typescript_rules() {
        assert_eq!(unanswered_prompt(&[]), None);
        assert_eq!(unanswered_prompt(&[user("msg_1", "hello")]).map(|m| m.id.0), Some("msg_1".into()));
        // Reasoning and blank text do not count as an answer.
        let reasoning_only = [
            user("msg_1", "hello"),
            assistant(
                "msg_2",
                json!([{ "type": "reasoning", "text": "thinking" }, { "type": "text", "text": " \n " }]),
            ),
        ];
        assert_eq!(unanswered_prompt(&reasoning_only).map(|m| m.id.0), Some("msg_1".into()));
        // Non-empty text or a tool call counts as an answer.
        let answered_text = [user("msg_1", "hello"), assistant("msg_2", json!([{ "type": "text", "text": "hi" }]))];
        assert_eq!(unanswered_prompt(&answered_text), None);
        let answered_tool = [
            user("msg_1", "hello"),
            assistant(
                "msg_2",
                json!([{
                    "type": "tool", "id": "call_1", "name": "read", "time": { "created": 2 },
                    "state": { "status": "running", "input": {}, "metadata": {} },
                }]),
            ),
        ];
        assert_eq!(unanswered_prompt(&answered_tool), None);
        // Shell, compaction, and synthetic each start a run of their own.
        let after_shell = [
            user("msg_1", "hello"),
            message(json!({
                "type": "shell", "id": "msg_s", "shellID": "sh_1", "command": "ls",
                "status": "completed", "time": { "created": 2 },
            })),
        ];
        assert_eq!(unanswered_prompt(&after_shell), None);
        let after_compaction = [
            user("msg_1", "hello"),
            message(json!({
                "type": "compaction", "id": "msg_c", "status": "running", "reason": "manual",
                "summary": "", "time": { "created": 2 },
            })),
        ];
        assert_eq!(unanswered_prompt(&after_compaction), None);
        let after_synthetic = [
            user("msg_1", "hello"),
            message(json!({ "type": "synthetic", "id": "msg_y", "text": "notice", "time": { "created": 2 } })),
        ];
        assert_eq!(unanswered_prompt(&after_synthetic), None);
        // Only the latest user prompt matters.
        let second_turn = [
            user("msg_1", "first"),
            assistant("msg_2", json!([{ "type": "text", "text": "done" }])),
            user("msg_3", "second"),
            assistant("msg_4", json!([])),
        ];
        assert_eq!(unanswered_prompt(&second_turn).map(|m| m.id.0), Some("msg_3".into()));
    }
}
