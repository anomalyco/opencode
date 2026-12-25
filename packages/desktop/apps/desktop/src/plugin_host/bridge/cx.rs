//! How a binding reaches the app. Every entry into a plugin's VM happens inside [`enter`]:
//! renders and queries read the window's `App` through [`with_app`]; what a binding wants changed
//! (open a panel, show a toast) it queues with [`ask`], and the host carries the queue out with
//! `&mut App` and the transaction as soon as the entry returns ([`super::requests::carry_out`]).
//! A render also records what it read ([`read`]), so the host knows when to run it again.
// The app pointer a binding reads is set and cleared around each entry; each block says why.
#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::App;

pub use opencode_plugin_runtime::ui_nodes::{rendering, rendering_surface};

thread_local! {
    static APP: Cell<*const App> = const { Cell::new(std::ptr::null()) };
    static VIEW_APP: Cell<(*const App, Option<*const str>)> = const { Cell::new((std::ptr::null(), None)) };
    static ACTIVE_VMS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    static READS: RefCell<Option<Vec<Dep>>> = const { RefCell::new(None) };
    static UI_CALLBACK: Cell<bool> = const { Cell::new(false) };
}

/// Marks host-invoked plugin UI work (rune event callbacks and host-fired signals) for the dynamic
/// extent of `f`, so the built-in browser plugin's own chrome methods stay available while an MCP
/// tool call is in flight. Never wraps `Script::poll` or MCP tool wrappers.
pub fn enter_ui_callback<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            UI_CALLBACK.set(self.0);
        }
    }
    let _restore = Restore(UI_CALLBACK.replace(true));
    f()
}

/// Whether the current stack frame is inside a host-invoked plugin UI callback.
pub fn in_ui_callback() -> bool {
    UI_CALLBACK.get()
}

/// Runs `f` with `app` reachable from the bindings via [`with_app`]. Nests: an inner call
/// restores the outer app on return or unwind.
pub fn enter<R>(app: &App, f: impl FnOnce() -> R) -> R {
    struct Restore(*const App);
    impl Drop for Restore {
        fn drop(&mut self) {
            APP.set(self.0);
            crate::plugin_host::note_vm_entry();
        }
    }
    let _restore = Restore(APP.replace(std::ptr::from_ref(app)));
    f()
}

/// Runs `f` with the active entry's `&App`, or returns `None` outside [`enter`].
///
/// The higher-ranked closure bound prevents the `&App` from escaping this call, so the shared
/// borrow is guaranteed to end before the enclosing [`enter`] restores the pointer and releases
/// its borrow.
pub fn with_app<R>(f: impl FnOnce(&App) -> R) -> Option<R> {
    let p = APP.get();
    if p.is_null() {
        return None;
    }
    // SAFETY: `p` is only ever written by `enter` from a live `&App` on this thread and restored
    // by a stack-local `Drop` guard before `enter` returns (including on unwind). Because `enter`
    // holds that shared `&App` borrow for its entire dynamic extent, no `&mut App` to the same
    // `App` can coexist in safe code; and because `f` is higher-ranked (`for<'a> FnOnce(&'a App)
    // -> R`), the reference cannot escape `with_app` and ends before `enter` returns.
    let app = unsafe { &*p };
    Some(f(app))
}

/// Runs `f` with `app` and optional displayed `session` ID reachable via [`with_view_app`].
/// Nests cleanly and restores the prior entry on return or unwind without counting a VM entry.
pub(crate) fn enter_view<R>(app: &App, session: Option<&str>, f: impl FnOnce() -> R) -> R {
    struct Restore((*const App, Option<*const str>));
    impl Drop for Restore {
        fn drop(&mut self) {
            VIEW_APP.set(self.0);
        }
    }
    let next = (std::ptr::from_ref(app), session.map(std::ptr::from_ref::<str>));
    let _restore = Restore(VIEW_APP.replace(next));
    f()
}

/// Runs `f` with the active [`enter_view`] `&App` and displayed session ID, falling back to
/// [`with_app`] (with `None` session) when called inside a plugin VM callback such as `ui.markdown`.
pub(crate) fn with_view_app<R>(f: impl FnOnce(&App, Option<&str>) -> R) -> Option<R> {
    let (p, sid) = VIEW_APP.get();
    if p.is_null() {
        return with_app(|app| f(app, None));
    }
    // SAFETY: `p` (and `sid`, when `Some`) are only ever written by `enter_view` from live shared
    // `&App` and `&str` borrows on this single UI thread and restored by a stack-local `Drop` guard
    // before `enter_view` returns (including on unwind). While `enter_view` is active those shared
    // borrows remain live, so no `&mut App` can coexist in safe code; and the higher-ranked bound
    // `for<'a, 'b> FnOnce(&'a App, Option<&'b str>) -> R` prevents either reference from escaping.
    let (app, session) = unsafe { (&*p, sid.map(|sp| &*sp)) };
    Some(f(app, session))
}

/// Marks plugin VM `vm_id` active for the dynamic extent of `f` (panic-safe, nestable across
/// distinct VMs) so nested `ui.markdown` renders never re-enter the same VM.
pub(crate) fn enter_vm<R>(vm_id: Option<u64>, f: impl FnOnce() -> R) -> R {
    let Some(id) = vm_id else { return f() };
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            ACTIVE_VMS.with_borrow_mut(|v| {
                v.pop();
            });
        }
    }
    ACTIVE_VMS.with_borrow_mut(|v| v.push(id));
    let _pop = Pop;
    f()
}

/// Whether plugin VM `vm_id` is currently active on this thread's render stack.
pub(crate) fn is_vm_active(vm_id: u64) -> bool {
    ACTIVE_VMS.with_borrow(|v| v.contains(&vm_id))
}

/// Something a plugin asked the app to do, carried out after the entry returns.
pub enum Request {
    OpenPanel {
        panel: String,
        session: Option<String>,
        instance: Option<String>,
        pane: Option<opencode_plugin_spec::ResolvedPanelPane>,
        background: bool,
        mode: Option<opencode_plugin_spec::OpenPanelMode>,
        instant: bool,
    },
    TogglePanel {
        panel: String,
        session: Option<String>,
        instance: Option<String>,
        pane: Option<opencode_plugin_spec::ResolvedPanelPane>,
        instant: bool,
    },
    SetPanelCompact { panel: String, compact: bool },
    #[cfg(feature = "perf-monitor")]
    PerfControl(crate::shell::perf::Control),
    ClosePanel { panel: String, instance: Option<String> },
    HidePanel { panel: String, session: Option<String>, instance: Option<String>, instant: bool },
    ResizeSide(f32),
    LayoutScroll { key: String, offset: f64 },
    OpenPopover { id: String, anchor: String, point: Option<[f32; 2]>, offset: f32, trigger: Option<String>, side: rune::Side, align: rune::Align, gap: f32, data: rune_psychoscript::Data, toggle: bool },
    ClosePopover,
    /// `Layout:Focus`: the keyboard goes to the element with this key, with its ring.
    Focus(String),
    /// A step of the open popover's row list (`ui.flyoutRow`).
    Flyout(crate::plugin_host::FlyoutEvent),
    OpenDialog { id: String, data: rune_psychoscript::Data },
    /// A nested view in the narrow More drawer (`Layout:OpenDrawerView`).
    DrawerView { title: String, data: rune_psychoscript::Data },
    CloseDialog,
    Toast { variant: String, title: String, description: String, reveal: Option<(String, String)>, persistent: bool, buttons: Vec<crate::status_toast::PluginButton>, handle: u64 },
    /// Closes the toast Toast:Show answered with this handle, when it still shows.
    DismissToast(u64),
    /// Replaces what that toast shows, in place, while it shows (`ToastHandle:Update`).
    UpdateToast { handle: u64, variant: String, title: String, description: String, reveal: Option<(String, String)>, persistent: bool, buttons: Vec<crate::status_toast::PluginButton> },
    /// Opens a path in one of the apps `Workspace:OpenInApps` lists.
    OpenIn { app: String, path: String },
    OpenSettings(Option<String>),
    NewDraft { directory: String, prompt: String },
    /// A draft on a listed server (`Layout:OpenDraft`); `server` None for the window's.
    OpenDraft { server: Option<String>, directory: String, prompt: String },
    /// A folder on a server to open a draft in (`Layout:OpenProject`).
    OpenProject { server: String, title: String },
    RunCommand { id: String, input: Option<String> },
    ConnectServer(String),
    OpenLink { href: String, tool_sid: Option<Option<String>>, in_tool: bool },
    OpenExternal(String),
    Reveal(String),
    CopyText(String),
    /// Reads an image from the OS/browser clipboard into the plugin's `Images` store (`Audio:ClipboardImageAsync`).
    ReadClipboardImage { done: rune_psychoscript::Completer },
    ReadClipboardText { done: rune_psychoscript::Completer },
    /// Actionable deduplicated OS notification (`Notifications:Notify`).
    Notify(crate::plugin_host::services::notifications::NotifyRequest),
    Menu { anchor: crate::popup::PopupAnchor, menu: crate::popup::Menu, done: rune_psychoscript::Completer },
    /// Native file picker (`Workspace:PickFileAsync`).
    PickFile { options: rune::FileDialogOptions, multiple: bool, done: rune_psychoscript::Completer },
    /// Native folder picker (`Workspace:PickDirectoryAsync`).
    PickDirectory { options: rune::FileDialogOptions, done: rune_psychoscript::Completer },
    /// Native Save-As file dialog (`Workspace:SaveFileAsAsync`).
    SaveFileAs { options: rune::FileDialogOptions, bytes: Vec<u8>, done: rune_psychoscript::Completer },
    /// Programmatic editor mutation (`Insert`, `Undo`, `Redo`) that changed text.
    EditorChanged(usize),
    /// A developer tool (`Diagnostics:Set`).
    Dev { name: String, value: rune_psychoscript::Data },
    /// A server source's list changed: the app checks the health of servers that came up.
    ServersChanged,
    /// Replaces this plugin's inline model-picker badges (`Models:SetBadges`).
    SetModelBadges { vm: u64, badges: std::collections::HashMap<String, (String, bool, Option<f64>)> },
    /// Replaces this plugin's OpenCode Go usage meter in the model picker (`Models:SetGoUsage`).
    SetGoUsage { vm: u64, go: Option<opencode_pickers::GoUsage> },
    /// Opens or focuses a session or draft tab on any connected server (`Tabs:Open`).
    OpenTab { server: opencode_kit::servers::ServerKey, session_id: Option<String>, draft_id: Option<String>, directory: Option<String>, focus: bool },
    /// Focuses a tab by id (`Tabs:Focus`).
    FocusTab(String),
    /// Closes a tab by id (`Tabs:Close`).
    CloseTab(String),
    /// Moves a tab to 1-based `index` (`Tabs:Move`).
    MoveTab { tab_id: String, index: i64 },
    /// Opens a host confirm/alert/prompt/select modal (`Dialog:*Async`).
    PromptDialog(crate::plugin_host::ui::prompt_dialog::PromptDialogRequest),
    /// Mutation on a plugin-owned isolated web surface (`Embeds`).
    #[cfg(not(target_arch = "wasm32"))]
    Embed(crate::plugin_host::native::embeds::EmbedAction),
    /// Mutation on a plugin-contributed floating / auxiliary window (`Windows`).
    Window(crate::plugin_host::aux_windows::WindowAction),
    /// Scrolls the session timeline to `message_id` (`Timeline:ScrollToMessage`).
    ScrollToMessage { server: opencode_kit::servers::ServerKey, session_id: String, message_id: String, highlight: bool },
    /// Announces status text to assistive technology (`App:Announce`).
    Announce { message: String, assertive: bool },
    /// Sets or clears a plugin's inline composer ghost text (`Composer:SetGhostText` / `ClearGhostText`).
    ComposerGhostText { vm: u64, text: Option<String>, kind: opencode_plugin_spec::GhostTextKind, route_key: String },
    /// Attaches a file/line-range card to the active composer (`Composer:AttachFile`).
    ComposerAttachFile { id: String, spec: crate::plugin_host::services::composer_state::ComposerFileAttachmentSpec },
    /// Attaches a structured note card to the active composer (`Composer:AttachNote`).
    ComposerAttachNote { id: String, spec: crate::plugin_host::services::composer_state::ComposerNoteAttachmentSpec },
    /// Updates a composer attachment by id (`Composer:UpdateAttachment`).
    ComposerUpdateAttachment { id: String, patch: crate::plugin_host::services::composer_state::ComposerAttachmentPatch },
    /// Removes a composer attachment by id (`Composer:DetachAttachment`).
    ComposerDetachAttachment { id: String },
    /// Sends a single composer attachment immediately (`Composer:SendAttachment`).
    ComposerSendAttachment { id: String },
    /// Adds a draft line comment to the active session (`Comments:Add`).
    CommentAdd { server: opencode_kit::servers::ServerKey, sid: String, id: String, spec: crate::plugin_host::services::comments::DraftCommentSpec },
    /// Updates a draft line comment by id (`Comments:Update`).
    CommentUpdate { server: opencode_kit::servers::ServerKey, sid: String, id: String, comment: String },
    /// Removes a draft line comment by id (`Comments:Remove`).
    CommentRemove { server: opencode_kit::servers::ServerKey, sid: String, id: String },
    /// Focuses or clears focus on a draft line comment (`Comments:SetFocused`).
    CommentSetFocused { server: opencode_kit::servers::ServerKey, sid: String, id: Option<String> },
    /// Flushes newly constructed in-memory custom diff documents into `CUSTOM_DIFFS`.
    CustomDiffFlush,
    /// Focuses a file path inside a custom diff document (`DiffDocument:Focus`).
    CustomDiffFocus { id: u64, path: String },
    /// Releases a custom diff document (`DiffDocument:Close`).
    CustomDiffClose(u64),
    Redraw,
}

/// Queues `request` from plugin `plugin` onto the active window's host.
pub fn ask(plugin: &Rc<str>, request: Request) {
    with_app(|app| app.plugins.pending_requests.borrow_mut().push((plugin.clone(), request)));
}

/// Queues `request` from plugin `plugin` directly onto `app`'s host (outside [`enter`]).
pub fn ask_in(app: &mut App, plugin: &Rc<str>, request: Request) {
    app.plugins.pending_requests.borrow_mut().push((plugin.clone(), request));
}

/// Takes what plugins asked `app` for since the last call.
#[cfg(not(target_arch = "wasm32"))]
pub fn take_asked(app: &mut App) -> Vec<(Rc<str>, Request)> {
    // Borrowed through `&App`, so taking an empty queue does not mark the plugin host changed.
    std::mem::take(&mut *app.plugins.pending_requests.borrow_mut())
}

/// Drops queued requests for `plugin` when its VM stops or reloads, resolving any pending
/// request completers so coroutines do not hang or open modals after stop/reload.
pub fn cancel_plugin_requests(app: &mut App, plugin: &str, only_prompts: bool) {
    let emptied = {
        let mut queue = app.plugins.pending_requests.borrow_mut();
        if queue.is_empty() {
            return;
        }
        let drained = std::mem::take(&mut *queue);
        for (owner, req) in drained {
            let drop_it = owner.as_ref() == plugin
                && (!only_prompts || matches!(req, Request::PromptDialog(_)));
            if drop_it {
                match req {
                    Request::PromptDialog(dialog_req) => dialog_req.cancel(),
                    Request::SaveFileAs { done, .. } => done.complete(rune_psychoscript::Data::Bool(false)),
                    Request::ReadClipboardImage { done } | Request::ReadClipboardText { done }
                    | Request::Menu { done, .. }
                    | Request::PickFile { done, .. }
                    | Request::PickDirectory { done, .. } => done.complete(rune_psychoscript::Data::Nil),
                    _ => {}
                }
            } else {
                queue.push((owner, req));
            }
        }
        queue.is_empty()
    };
    if emptied && !super::requests::is_draining() {
        crate::plugin_host::services::composer_state::clear_in_flight(app);
        crate::plugin_host::services::comments::clear_in_flight(app);
    }
}

/// Something a render read, whose change means the render must run again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Dep {
    Session(String),
    Routed,
    /// The full current window route (`App.Route`).
    Route,
    /// Plugin shader registry or compilation status (`Shaders.Status`).
    Shaders,
    /// Open N-to-1 plugin registry (`Contracts.List`).
    Registry(String),
    /// Selected composer agent name (`Composer.Agent`).
    ComposerAgent,
    /// Composer caret/selection byte range (`Composer.Selection`).
    ComposerSelection,
    /// Composer empty/attachment/quote state (`Composer.IsEmpty`).
    ComposerEmpty,
    Sessions,
    Model(String, String),
    /// The full model and provider catalog (`Models:List`).
    Models,
    Resource(Rc<str>, String),
    Store(Rc<str>, Rc<str>),
    /// An ephemeral in-memory store value (`Store:Memory`).
    MemoryStore(Rc<str>, Rc<str>),
    Editor(Rc<str>, usize),
    Popover(Rc<str>, String),
    /// Which row's list the plugin's open popover shows beside it.
    Flyout(Rc<str>),
    Dialog(Rc<str>, String),
    AnyDialog,
    Panel(Rc<str>, String),
    SideWidth,
    StoredPanels(String),
    LayoutScroll(Rc<str>, String),
    SplitPane(String),
    Narrow,
    Locale,
    ReducedMotion,
    HostWindowCount,
    Tooltip(String),
    Server,
    /// The listed servers and their health.
    Servers,
    Contract(String),
    /// A developer setting (`Diagnostics:Get`).
    Dev(String),
    /// The console's lines.
    Console,
    /// Per-window live performance monitor snapshot revision (`Diagnostics:Perf`).
    Perf,
    /// A session's changes (`Diff`).
    Diff(String),
    /// A rendered `ui.diffView` over session `sid` (kept separate from read-only `Diff.Files`
    /// so `plugins/file` never pins `ReviewPane`'s `ClosedRelease` lifetime).
    DiffView(String),
    /// Whether `Diff` draws split or unified (`Diff:Mode`).
    DiffMode,
    /// A session's changed file count and line totals (`DiffDocument:Totals`).
    DiffTotals(String),
    /// A session's change tree and file change kinds (`FileTreeModel:Version` on a diff).
    DiffTree(String),
    /// A session's change status, source, active path and available sources.
    DiffMeta(String),
    /// A session's narrow Changes list: the files open in it and the line comments drawn in it.
    NarrowReview(String),
    /// A session's workspace files: its tree, finds and open files (`Workspace`).
    Files(String),
    /// Whether one open file is missing on disk (`CodeDocument:Missing`).
    FilesMissing(String, String),
    /// A session's workspace tree and file search (`FileTreeModel`).
    FilesTree(String),
    /// A rendered workspace `ui.fileTree` widget (distinct from `Version`/`Find` reads).
    FilesTreeView(String),
    /// One open document's content, find bar, media and scroll (`CodeDocument`, `ui.codeView`).
    FilesDoc(String, String),
    /// A session's terminals (`Terminal`).
    Terminals(String),
    /// What a session's terminal surfaces and labels draw.
    TerminalScreen(String),
    /// The shared panel sidebar.
    Sidebar,
    /// A plugin's own state behind a render nested in another's (a file viewer inside the Files`n    /// panel): its script's signals and its contributions.
    Plugin(Rc<str>),
    /// An Office file's views (Office:Version).
    Office(u64),
    /// Where the app's updates stand (`Updater:State`).
    Updater,
    /// The window's browser: its pages, the sessions they belong to, where the keyboard is
    /// among them, and the engine's state (`Browser`).
    Browser,
    /// Embed web engine availability/status (decoupled from user browser tabs).
    EmbedEngine,
    /// State of one plugin-owned embedded web surface (`Embeds:State`, `ui.embed`).
    Embed(Rc<str>, String),
    /// Open/title/focus state of one plugin auxiliary window (`Windows:IsOpen`).
    AuxWindow(Rc<str>, String),
    /// Full list of one plugin's contributed auxiliary windows (`Windows:List`).
    AuxWindows(Rc<str>),
    /// Where a plugin's image stands (`Images:State`, `ui.image`).
    Image(Rc<str>, u32),
    /// Whether a plugin's inline video (`ui.video` with `src`) can play, by its source string.
    Video(Rc<str>, String),
    /// A managed plugin video handle's discrete playback state and metadata (`Video:State`, `ui.video`).
    VideoHandle(Rc<str>, u32),
    /// A managed plugin video handle's 4 Hz controls time tick (only read by `ui.video({ controls = true })`).
    VideoControls(Rc<str>, u32),
    /// The active composer's visibility, workspace folder and selected model (`Composer`).
    Composer,
    /// The active composer's text buffer (`Composer:Text`).
    ComposerText,
    /// The window's open tabs list, order, metadata, and active tab (`Tabs`).
    Tabs,
    /// Known sessions on a specific non-active connected server (`Sessions:Get`/`List`).
    PeerSessions(opencode_kit::servers::ServerKey),
    /// Known sessions across all connected servers (`Sessions:List({ server = "*" })`).
    AllSessions,
    /// Ordered turns of session `String` (`Timeline:Turns`).
    TimelineTurns(String),
    /// Active visible message anchor on the open session timeline (`Timeline:ActiveMessage`).
    TimelineActive,
    /// Active composer keyboard focus and IME composing state (`Composer:Focused` / `Composing`).
    ComposerFocus,
    /// Draft line comments and focused comment on session `String` (`Comments:List` / `Focused`).
    Comments(String),
    /// In-memory custom diff document `u64` (`Diff:FromFiles` / `Diff:FromPatch`).
    CustomDiff(u64),
}

/// Records that the running render read `dep`. Outside a recorded render it does nothing.
pub fn read(dep: Dep) {
    READS.with_borrow_mut(|r| {
        if let Some(r) = r
            && !r.contains(&dep)
        {
            r.push(dep);
        }
    });
}

/// Runs `f`, returning what it read alongside its result. Nested recordings each get their own.
pub fn recording<R>(f: impl FnOnce() -> R) -> (R, Vec<Dep>) {
    struct Restore(Option<Vec<Dep>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            READS.set(self.0.take());
        }
    }
    let mut restore = Restore(READS.replace(Some(Vec::new())));
    let out = f();
    let reads = READS.replace(restore.0.take()).unwrap_or_default();
    std::mem::forget(restore);
    (out, reads)
}

/// A reactive function's last answer: the script's version it was asked at, what the call read
/// and how that read then.
pub(crate) struct Answer {
    asked: (Option<u64>, u64, u64),
    reads: Vec<Dep>,
    read: u64,
    value: rune_psychoscript::Data,
}

impl Answer {
    pub(crate) fn vm(&self) -> Option<u64> { self.asked.0 }
    pub(crate) fn reads(&self) -> &[Dep] { &self.reads }
}

/// A plugin function's answer that the host reads as it lists things (a command's `enabled`, a
/// panel's `enabled`), from `ask`, which calls into `script`. It is answered from the last call
/// under `key` while the script hasn't run since and nothing that call read changed, so a list
/// built every frame enters no VM.
pub fn answer(app: &App, asked: (Option<u64>, u64, u64), key: String, ask: impl FnOnce() -> rune_psychoscript::Data) -> rune_psychoscript::Data {
    let hit = app.plugins.command_answers.borrow().get(&key).filter(|a| a.asked == asked && stamp(app, &a.reads) == a.read).map(|a| a.value.clone());
    crate::plugin_host::ui::dep_stamps::lookup(hit.is_some());
    if let Some(value) = hit {
        return value;
    }
    let (value, reads) = recording(|| enter(app, ask));
    let read = stamp(app, &reads);
    let touches_composer_text = reads.contains(&Dep::ComposerText);
    let prev = app.plugins.command_answers.borrow_mut().insert(key, Answer { asked, reads, read, value: value.clone() });
    if touches_composer_text || prev.is_some_and(|a| a.reads.contains(&Dep::ComposerText)) {
        crate::plugin_host::services::composer_state::refresh_composer_text_observers(app);
    }
    value
}

/// A hash of what `deps` read now: equal while none of them changed. Opt-in
/// `ui::dep_stamps` measures each dep per caller (`#[track_caller]`).
#[track_caller]
pub fn stamp(app: &App, deps: &[Dep]) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    for dep in deps {
        let _probe = crate::plugin_host::ui::dep_stamps::probe(dep);
        crate::plugin_host::services::dep_version(app, dep).hash(&mut h);
    }
    h.finish()
}
