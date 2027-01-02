//! Every shortcut the app binds, in one table: a command id, its title, and a `rune::Keybind`
//! with the chords each platform uses, as Desktop's command registry keeps them
//! (`shell/commands/command.tsx` with each feature's `keybind:`, and the GUI plugins' `bind:`).
//! Key handlers ask the table (`Bind::matches`), labels come from it (`Bind::label`,
//! `Bind::keycaps`), and Settings lists it. `mod` is ⌘ on macOS and Ctrl elsewhere.
//!
//! Off macOS `ctrl+x` and `mod+x` are the same keys, so where Desktop gives a platform its own
//! chord to keep two commands apart, so does this table (`Keybind::on`).

use std::sync::LazyLock;

use rune::{ChordKey, ChordMod, KeyEvent, KeyPlatform, Keybind, Mods, Tx};

pub mod base;
pub mod overrides;
pub mod sequence;
pub mod view;

pub use base::{KeybindRef, caps, is_bare_escape, label, sentence, types_plain_text_in_field};
pub use rune::Chord;
pub use crate::keycap::{self, Size as KeycapSize, Tone as KeycapTone};
pub use view::{LABEL, chips, keycaps};

use KeyPlatform::{Linux, Mac, Windows};

/// Host command catalog hook for resolving default chords of commands outside the static
/// [`Bind`] table (such as registered shell or plugin commands).
///
/// Object-safe so callers can pass `&dyn KeymapHost` (or `&App` once `App: KeymapHost`)
/// without monomorphizing keymap helpers per host crate.
pub trait KeymapHost {
    /// The default chord for published command `id` when no user override is installed
    /// (for example, a registered command's [`Bind::chord`] or a plugin-declared chord).
    fn default_command_chord(&self, id: &str) -> Option<Chord>;

    /// The table row command `id` takes its keys from, when it has one (a registered command's
    /// `bind_id`): Settings › Shortcuts saves such a command's keys under the row's id.
    fn command_bind(&self, id: &str) -> Option<Bind> {
        let _ = id;
        None
    }
}

/// One bound command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Bind {
    Palette,
    CommandSearch,
    SessionSearch,
    QuickOpen,
    Settings,
    SettingsWindow,
    Home,
    Sidebar,
    SideToggle,
    PanelChatOnly,
    PanelSplit,
    PanelFull,
    OpenProject,
    HomeFolder,
    SelectProject,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    AutoAccept,
    FocusInput,
    TabNew,
    TabClose,
    TabCloseSession,
    TabReopen,
    TabClosedSearch,
    TabPrev,
    TabNext,
    SessionPrev,
    SessionNext,
    UnseenPrev,
    UnseenNext,
    JumpToMessage,
    MessagePrev,
    MessageNext,
    Tab1,
    Tab2,
    Tab3,
    Tab4,
    Tab5,
    Tab6,
    Tab7,
    Tab8,
    Tab9,
    GoBack,
    GoForward,
    Find,
    FindNext,
    FindPrev,
    Background,
    Rename,
    ArchiveSession,
    Model,
    Agent,
    AgentBack,
    Variant,
    Attach,
    Dictate,
    Submit,
    Newline,
    SubmitAlternate,
    SubmitFirst,
    SubmitInPlace,
    PastePlain,
    SubmitAnswer,
    Stop,
    FileOpen,
    BottomToggle,
    PaneTabNew,
    PaneTabPrev,
    PaneTabNext,
    TreeToggle,
    CopySelection,
    TerminalCopy,
    TerminalPaste,
    TerminalSelectAll,
    TerminalKillLine,
    Knobs,
    Rewind,
    DemoReplay,
    DemoPause,
    WindowNew,
    WindowClose,
    WindowFullScreen,
    AppQuit,
    McpToggle,
    BranchChoose,
    LocationSelect,
    LocationCycle,
    AddSelection,
    QuestionBack,
    SettingsSearch,
    PromptModeToggle,
    GroupTabs,
}

/// Surface or context scope in which a shortcut acts, used for conflict detection in Settings ›
/// Shortcuts. Distinct from [`Binding::scoped`] (which governs terminal interception in
/// [`takes_from_pane`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyScope {
    Global,
    Session,
    Draft,
    Settings,
    Prompt,
    Question,
    Picker,
    Pane,
    Terminal,
    Browser,
    Demo,
}

/// Whether two shortcut scopes can be active at the same time (symmetric).
///
/// Focused-surface and modal scopes (`Browser`, `Question`, `Picker`, `Pane`, `Terminal`, `Demo`)
/// intentionally shadow window-wide chords while active (for example `browser.newTab` on `mod+t`,
/// `browser.address` on `mod+l`, `project.open` on `mod+o`, and `session.question.back` on `mod+[`).
pub const fn scopes_overlap(a: KeyScope, b: KeyScope) -> bool {
    use KeyScope::*;
    matches!(
        (a, b),
        (Global, Global | Session | Draft | Settings | Prompt)
            | (Session, Global | Session | Prompt)
            | (Draft, Global | Draft | Prompt)
            | (Settings, Global | Settings)
            | (Prompt, Global | Session | Draft | Prompt)
            | (Browser, Browser)
            | (Question, Question)
            | (Picker, Picker)
            | (Pane, Pane)
            | (Terminal, Terminal)
            | (Demo, Demo)
    )
}

/// Conflict-detection scope for any command id (static [`Bind`] row or registered/plugin id).
pub fn command_scope(id: &str) -> KeyScope {
    if let Some(bind) = Bind::by_id(id) {
        return bind.scope();
    }
    match id {
        "terminal.toggle"
        | "terminal.new"
        | "browser.open"
        | "browser.reload"
        | "review.open"
        | "file.browse"
        | "details.toggle" => KeyScope::Session,
        "settings" | "settings.open" | "settings.openWindow" => KeyScope::Global,
        "model.preset.1" | "model.preset.2" | "model.preset.3" | "model.preset.4" | "model.preset.5"
        | "model.preset.6" | "model.preset.7" | "model.preset.8" | "model.preset.9" => KeyScope::Prompt,
        _ if id.starts_with("settings.") => KeyScope::Settings,
        _ if id.starts_with("browser.") => KeyScope::Browser,
        _ if id.starts_with("terminal.") => KeyScope::Terminal,
        _ if id.starts_with("question.") => KeyScope::Question,
        _ if id.starts_with("prompt.") => KeyScope::Prompt,
        _ if id.starts_with("session.") || id.starts_with("message.") || id.starts_with("review.") => {
            KeyScope::Session
        }
        _ => KeyScope::Global,
    }
}

/// Settings > Shortcuts' groups (Desktop's `CommandSection`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    General,
    Session,
    Navigation,
    Models,
    Terminal,
    Prompt,
}

impl Section {
    pub const ALL: [Section; 6] = [Section::General, Section::Session, Section::Navigation, Section::Models, Section::Terminal, Section::Prompt];

    pub fn title(self) -> &'static str {
        match self {
            Self::General => opencode_i18n::t!("settings.shortcuts.group.general"),
            Self::Session => opencode_i18n::t!("settings.shortcuts.group.session"),
            Self::Navigation => opencode_i18n::t!("settings.shortcuts.group.navigation"),
            Self::Models => opencode_i18n::t!("settings.shortcuts.group.modelAndAgent"),
            Self::Terminal => opencode_i18n::t!("settings.shortcuts.group.terminal"),
            Self::Prompt => opencode_i18n::t!("settings.shortcuts.group.prompt"),
        }
    }
}

/// A row of the table.
pub struct Binding {
    pub bind: Bind,
    /// Desktop's command id, for a settings file.
    pub id: &'static str,
    /// Its title's key (Desktop's command title); see [`Binding::title`].
    pub title_key: opencode_i18n::Key,
    pub section: Section,
    pub keybind: Keybind,
    /// Settings › Shortcuts lists it, as Desktop's catalog does every command with a title.
    pub listed: bool,
    /// Acts only in its own surface (a pane, a dock, Settings) or is a developer tool: a pane
    /// that types keys (the terminal) keeps its chord.
    pub scoped: bool,
}

static TABLE: LazyLock<Vec<Binding>> = LazyLock::new(table);

fn table() -> Vec<Binding> {
    use Bind::*;
    use Section::{General, Models, Navigation, Prompt, Session, Terminal};
    use opencode_i18n::key;
    let on = |kb: &str| Keybind::new(kb);
    // The shared view shortcuts (`keymap::base`), listed here so Settings shows them.
    let view = |b: base::Bind| b.default_keybind().clone();
    let rows = vec![
        // `DEFAULT_PALETTE_KEYBIND` (`command.tsx:22`): ⇧⌘P opens the palette too, and Search
        // commands has no chord of its own (`shell.tsx:196-203`).
        row(Palette, "command.palette", key!("command.palette"), General, on("mod+k, mod+shift+p")),
        row(CommandSearch, "commands.search", key!("command.commands.search"), General, on("none")),
        row(SessionSearch, "sessions.search", key!("command.session.search"), General, on("mod+shift+f")),
        // `quickOpenCommand` (`titlebar.tsx`): recent projects and sessions.
        row(QuickOpen, "quick.open", key!("command.quickOpen"), General, on("mod+o")),
        row(Settings, "settings.open", key!("command.settings.open"), General, on("mod+comma")),
        row(SettingsWindow, "settings.openWindow", key!("command.settings.openWindow"), General, on("mod+shift+comma")),
        // `titlebar.tsx`: Windows and Linux keep Ctrl+B for Move to background.
        row(Home, "home.toggle", key!("home.title"), General, on("mod+b").on(Windows, "alt+home").on(Linux, "alt+home")),
        row(Sidebar, "sidebar.toggle", key!("command.sidebar.toggle"), General, on("mod+shift+b")),
        // ⌥⌘B is Ctrl+Alt+B off macOS, the Browser's launcher; there only `review.toggle`'s chord.
        row(SideToggle, "review.toggle", key!("rune.panel.toggle"), Session, on("mod+alt+b, mod+shift+r").on(Windows, "mod+shift+r").on(Linux, "mod+shift+r")),
        row(PanelChatOnly, "panel.chatOnly", key!("rune.panel.chatOnly"), Session, on("mod+alt+1")),
        row(PanelSplit, "panel.split", key!("rune.panel.split"), Session, on("mod+alt+2")),
        row(PanelFull, "panel.full", key!("rune.panel.full"), Session, on("mod+alt+3")),
        // ⌘O opens Quick Open; Open project keeps it inside the project dialog and picker, where
        // Desktop registers `project.open` while its location dialog is mounted.
        scoped(OpenProject, "project.open", key!("command.project.open"), General, view(base::Bind::OpenProject)),
        hidden(HomeFolder, "project.home", key!("rune.location.home"), General, on("mod+alt+n")),
        row(SelectProject, "project.select", key!("session.new.project.search"), General, on("mod+shift+o")),
        // The app menu's View items: Desktop's Settings has no row for them.
        unlisted(ZoomIn, "view.zoomIn", key!("desktop.menu.zoomIn"), General, view(base::Bind::ZoomIn)),
        unlisted(ZoomOut, "view.zoomOut", key!("desktop.menu.zoomOut"), General, view(base::Bind::ZoomOut)),
        unlisted(ZoomReset, "view.resetZoom", key!("desktop.menu.actualSize"), General, view(base::Bind::ZoomReset)),
        // Desktop's title over a project's session, which its catalog keeps (`use-session-commands.tsx:666-677`).
        row(AutoAccept, "permissions.autoaccept", key!("command.permissions.autoaccept.project"), Session, on("mod+shift+a")),
        row(FocusInput, "input.focus", key!("command.input.focus"), General, on("ctrl+l")),
        row(TabNew, "tab.new", key!("command.session.new"), General, on("mod+t, mod+n")),
        row(TabClose, "tab.close", key!("command.tab.close"), General, on("mod+w")),
        // `titlebar.tsx:480-486`: the session tab, even while a pane's tab would take Ctrl+W.
        row(TabCloseSession, "tab.closeSession", key!("command.tab.closeSession"), General, on("mod+alt+w")),
        row(TabReopen, "tab.reopenClosed", key!("command.tab.reopenClosed"), General, on("mod+shift+t")),
        // Search recently closed tabs (opencode#66196): Ctrl+H off macOS; unbound on macOS
        // to avoid Cmd+H (system Hide) and Cocoa Ctrl+H (deleteBackward).
        row(TabClosedSearch, "tab.closedSearch", key!("session.tabs.closed.search"), General, on("ctrl+h").on(Mac, "none")),
        // `opencode#53379`: macOS also binds ⇧⌘[ / ⇧⌘] for window tab cycling; focused side panes
        // still consume them first via `PaneTabPrev` / `PaneTabNext` in `panels_key`.
        scoped(
            TabPrev,
            "tab.prev",
            key!("rune.command.tab.previous"),
            Navigation,
            on("mod+alt+left, ctrl+shift+tab")
                .on(Mac, "mod+alt+left, mod+shift+[, ctrl+shift+tab")
                .on(Windows, "ctrl+shift+tab, mod+alt+left")
                .on(Linux, "ctrl+shift+tab, mod+alt+left"),
        ),
        scoped(
            TabNext,
            "tab.next",
            key!("rune.command.tab.next"),
            Navigation,
            on("mod+alt+right, ctrl+tab")
                .on(Mac, "mod+alt+right, mod+shift+], ctrl+tab")
                .on(Windows, "ctrl+tab, mod+alt+right")
                .on(Linux, "ctrl+tab, mod+alt+right"),
        ),
        row(SessionPrev, "session.previous", key!("command.session.previous"), Session, on("alt+up")),
        row(SessionNext, "session.next", key!("command.session.next"), Session, on("alt+down")),
        row(UnseenPrev, "session.previous.unseen", key!("command.session.previous.unseen"), Session, on("shift+alt+up")),
        row(UnseenNext, "session.next.unseen", key!("command.session.next.unseen"), Session, on("shift+alt+down")),
        // `use-session-commands.tsx:674-681`.
        row(JumpToMessage, "session.jumpToMessage", key!("dialog.jump.title"), Session, on("mod+alt+g")),
        // `use-session-commands.tsx:636-653`.
        row(MessagePrev, "message.previous", key!("command.message.previous"), Session, on("mod+alt+[")),
        row(MessageNext, "message.next", key!("command.message.next"), Session, on("mod+alt+]")),
        hidden(Tab1, "tab.1", key!("rune.command.tab.goTo"), Navigation, on("mod+1")),
        hidden(Tab2, "tab.2", key!("rune.command.tab.goTo"), Navigation, on("mod+2")),
        hidden(Tab3, "tab.3", key!("rune.command.tab.goTo"), Navigation, on("mod+3")),
        hidden(Tab4, "tab.4", key!("rune.command.tab.goTo"), Navigation, on("mod+4")),
        hidden(Tab5, "tab.5", key!("rune.command.tab.goTo"), Navigation, on("mod+5")),
        hidden(Tab6, "tab.6", key!("rune.command.tab.goTo"), Navigation, on("mod+6")),
        hidden(Tab7, "tab.7", key!("rune.command.tab.goTo"), Navigation, on("mod+7")),
        hidden(Tab8, "tab.8", key!("rune.command.tab.goTo"), Navigation, on("mod+8")),
        hidden(Tab9, "tab.9", key!("rune.command.tab.goTo"), Navigation, on("mod+9")),
        row(GoBack, "common.goBack", key!("common.goBack"), General, on("mod+[")),
        row(GoForward, "common.goForward", key!("common.goForward"), General, on("mod+]")),
        // The timeline's search (`timeline/search-controller.ts:189-196`); list next and previous
        // match so Settings › Shortcuts lets users see, unbind, or replace them.
        row(Find, "session.search", key!("session.search.placeholder"), Session, on("mod+f")),
        row(FindNext, "session.find.next", key!("ui.fileSearch.nextMatch"), Session, on("mod+g")),
        row(FindPrev, "session.find.previous", key!("ui.fileSearch.previousMatch"), Session, on("mod+shift+g")),
        scoped(Background, "session.background", key!("command.session.background"), Session, on("ctrl+b")),
        scoped(Rename, "session.rename", key!("command.session.rename"), Session, on("ctrl+r")),
        // `use-session-commands.tsx` `session.archive` (opencode#65428), which hides until reply here.
        row(ArchiveSession, "session.archive", key!("rune.navigation.hide.verb.reply"), Session, on("mod+shift+s")),
        row(Model, "model.choose", key!("command.model.choose"), Models, view(base::Bind::Model)),
        row(Agent, "agent.cycle", key!("command.agent.cycle"), Models, view(base::Bind::Agent)),
        row(AgentBack, "agent.cycle.reverse", key!("command.agent.cycle.reverse"), Models, view(base::Bind::AgentBack)),
        row(Variant, "model.variant.cycle", key!("command.model.variant.cycle"), Models, view(base::Bind::Variant)),
        // The composer's `file.attach` (`composer/model.ts:570-578`).
        row(Attach, "file.attach", key!("prompt.action.attachFile"), Navigation, view(base::Bind::Attach)),
        // Dictation through Hex is this app's own; Desktop has no such command.
        row(Dictate, "prompt.dictate", key!("rune.command.prompt.dictate"), Prompt, on("mod+shift+m")),
        // Composer submit and newline shortcuts; scoped so focused panes (terminal) keep Enter.
        scoped(Submit, "prompt.submit", key!("rune.command.prompt.submit"), Prompt, on("enter")),
        // Option+Shift+Return also inserts a newline on macOS; elsewhere it sends in place.
        scoped(Newline, "prompt.newline", key!("rune.command.prompt.newline"), Prompt, on("shift+enter").on(Mac, "shift+enter, alt+shift+enter")),
        scoped(SubmitAlternate, "prompt.submit.alternate", key!("rune.command.prompt.submitAlternate"), Prompt, on("mod+enter, mod+shift+enter")),
        scoped(SubmitFirst, "prompt.submit.first", key!("session.queue.first"), Prompt, on("alt+enter")),
        scoped(SubmitInPlace, "prompt.submit.inPlace", key!("rune.command.prompt.submitInPlace"), Prompt, on("ctrl+enter").on(Windows, "alt+shift+enter").on(Linux, "alt+shift+enter")),
        // Chromium's paste as plain text, which Desktop's fields get from the browser; Rune leaves
        // Ctrl+Shift+V to the app. ⇧⌘V pasted here on macOS before, and still does.
        hidden(PastePlain, "edit.pastePlain", key!("rune.command.edit.pastePlain"), Prompt, on("mod+shift+v")),
        unlisted(SubmitAnswer, "question.submit", key!("rune.command.question.submit"), Prompt, view(base::Bind::QuestionAdvance)),
        // The composer's `prompt.stop` (`composer/model.ts`, opencode#64394): Esc (and ⌃G on macOS)
        // while the session runs, one keybind Settings can change. Saved as `session.stop` before (`RENAMES`).
        row(Stop, "prompt.stop", key!("command.prompt.stop"), Session, view(base::Bind::Stop)),
        row(FileOpen, "file.open", key!("command.file.open"), Navigation, on("mod+p")),
        // The browser's commands (`browser.open` and its pane's) are the browser plugin's.
        // Desktop's `terminal.toggle` (Ctrl+`) and `terminal.new` are the terminal plugin's
        // (`TERMINAL_TOGGLE`, `TERMINAL_NEW`).
        row(BottomToggle, "bottom.toggle", key!("command.bottom.toggle"), General, on("mod+j")),
        hidden(PaneTabNew, "file.tab.new", key!("rune.command.file.tab.new"), Navigation, on("mod+t")),
        hidden(PaneTabPrev, "file.tab.prev", key!("rune.command.file.tab.previous"), Navigation, on("mod+shift+[")),
        hidden(PaneTabNext, "file.tab.next", key!("rune.command.file.tab.next"), Navigation, on("mod+shift+]")),
        hidden(TreeToggle, "fileTree.toggle", key!("ui.sessionReviewV2.toggleSidebar"), Session, on("mod+\\")),
        hidden(CopySelection, "edit.copy", key!("ui.message.copy"), General, on("mod+c").on(Windows, "mod+c, ctrl+insert").on(Linux, "mod+c, ctrl+insert")),
        // The terminal's own keys (`terminal-key-event.ts`, `terminal.tsx`): ⌘ chords on macOS;
        // on Windows, Ctrl+V also pastes (matching Windows Terminal, VS Code, and Edit › Paste);
        // on Linux, Ctrl belongs to the shell, so copy and paste add Shift.
        hidden(TerminalCopy, "terminal.copy", key!("ui.message.copy"), Terminal, on("super+c, ctrl+shift+c").on(Windows, "ctrl+shift+c, super+c").on(Linux, "ctrl+shift+c, super+c")),
        hidden(TerminalPaste, "terminal.paste", key!("desktop.menu.paste"), Terminal, on("super+v").on(Windows, "ctrl+v, ctrl+shift+v, super+v").on(Linux, "ctrl+shift+v, super+v")),
        hidden(TerminalSelectAll, "terminal.selectAll", key!("desktop.menu.selectAll"), Terminal, on("super+a")),
        hidden(TerminalKillLine, "terminal.killLine", key!("rune.command.terminal.killLine"), Terminal, on("super+backspace")),
        unlisted(Knobs, "dev.knobs", key!("rune.command.dev.knobs"), General, on("alt+shift+mod+k").on(Windows, "ctrl+alt+shift+k").on(Linux, "ctrl+alt+shift+k")),
        hidden(Rewind, "dev.rewind", key!("rune.command.dev.rewind"), General, on("mod+alt+shift+r")),
        // Ctrl+Alt+R and Ctrl+Alt+P are Review and Files off macOS.
        hidden(DemoReplay, "dev.demo.replay", key!("rune.command.dev.demoReplay"), General, on("mod+alt+r").on(Windows, "ctrl+alt+enter").on(Linux, "ctrl+alt+enter")),
        hidden(DemoPause, "dev.demo.pause", key!("rune.command.dev.demoPause"), General, on("mod+alt+p").on(Windows, "ctrl+alt+space").on(Linux, "ctrl+alt+space")),
        // The app menu's accelerators off macOS (`desktop-menu.ts`), which no command binds.
        hidden(WindowNew, "window.new", key!("desktop.menu.newWindow"), General, on("ctrl+shift+n").on(Mac, "none")),
        hidden(WindowClose, "window.close", key!("desktop.menu.closeWindow"), General, on("ctrl+shift+w").on(Mac, "none")),
        // Off macOS Desktop sets no menu, so Electron's default one stays in force with its roles'
        // keys: Toggle Full Screen is F11 (electron 44 `menu-item-roles.ts` `togglefullscreen`;
        // `native/menu.ts` builds only on macOS, where the View menu's item has Ctrl+Cmd+F).
        hidden(WindowFullScreen, "window.toggleFullScreen", key!("desktop.menu.toggleFullScreen"), General, on("f11").on(Mac, "none")),
        // Linux's Quit accelerator (Ctrl+Q); macOS keeps AppKit's ⌘Q, Windows uses Alt+F4 to close
        // windows, and wasm32 leaves Ctrl+Q to the host browser. Unlisted (not hidden) so a focused
        // terminal yields Ctrl+Q unless a terminal leader key is active.
        unlisted(
            AppQuit,
            "app.quit",
            key!("desktop.backgroundNotice.quit"),
            General,
            if cfg!(target_arch = "wasm32") { on("none") } else { on("none").on(Linux, "ctrl+q") },
        ),
        row(McpToggle, "mcp.toggle", key!("command.mcp.toggle"), Models, on("mod+semicolon")),
        // The new-session page's (`new-session/{workspace/selector,view,commands}.tsx`). Off macOS
        // Ctrl+Alt+B is also the Browser's launcher, which only a session has.
        row(BranchChoose, "session.branch.choose", key!("command.session.branch.choose"), Session, on("mod+alt+b")),
        row(LocationSelect, "session.location.select", key!("session.location.worktree"), Session, on("mod+alt+o")),
        row(LocationCycle, "session.location.cycle", key!("command.session.location.cycle"), Session, on("mod+alt+l")),
        // The open file's selected lines to the composer (`use-session-commands.tsx:597-606`).
        row(AddSelection, "context.addSelection", key!("command.context.addSelection"), General, on("mod+shift+l")),
        // The question dock's previous question and Settings' search, each while it shows.
        scoped(QuestionBack, "session.question.back", key!("ui.common.back"), Session, view(base::Bind::QuestionBack)),
        scoped(SettingsSearch, "settings.search.focus", key!("settings.search.placeholder"), General, on("mod+f")),
        // The composer's shell mode (`composer/model.ts:579-585`).
        row(PromptModeToggle, "prompt.mode.toggle", key!("command.prompt.mode.toggle"), Prompt, on("mod+shift+x")),
        // Experimental › Sidebar sections: gather selected side tabs into a new section.
        hidden(GroupTabs, "sidebar.sections.new", key!("rune.sections.new"), Navigation, on("mod+g")),
    ];
    assert!(rows.iter().enumerate().all(|(i, r)| r.bind as usize == i), "keymap rows follow `Bind`'s order");
    rows
}

fn row(bind: Bind, id: &'static str, title_key: opencode_i18n::Key, section: Section, keybind: Keybind) -> Binding {
    Binding { bind, id, title_key, section, keybind, listed: true, scoped: false }
}

/// Listed, but acting only in its own surface.
fn scoped(bind: Bind, id: &'static str, title_key: opencode_i18n::Key, section: Section, keybind: Keybind) -> Binding {
    Binding { scoped: true, ..row(bind, id, title_key, section, keybind) }
}

/// Window-wide, but not a command Desktop's Settings lists.
fn unlisted(bind: Bind, id: &'static str, title_key: opencode_i18n::Key, section: Section, keybind: Keybind) -> Binding {
    Binding { listed: false, ..row(bind, id, title_key, section, keybind) }
}

/// Scoped to a pane or a developer tool, and not listed.
fn hidden(bind: Bind, id: &'static str, title_key: opencode_i18n::Key, section: Section, keybind: Keybind) -> Binding {
    Binding { listed: false, scoped: true, ..row(bind, id, title_key, section, keybind) }
}

impl Binding {
    /// The command's title in the current language; the tab numbers name their tab.
    pub fn title(&self) -> String {
        match Bind::TABS.iter().position(|b| *b == self.bind) {
            Some(at) => opencode_i18n::I18N.format(self.title_key, &[("number", &(at + 1))]),
            None => opencode_i18n::I18N.text(self.title_key).to_owned(),
        }
    }
}

/// The whole table, in `Bind` order.
pub fn all() -> &'static [Binding] {
    &TABLE
}

/// Whether the app takes `ev` from a focused pane that would otherwise type it (the terminal): a
/// window-wide command's chord. Scoped ones stay with the pane: Rename, which Desktop leaves to
/// plugin panes, Move to background, which acts only while something blocks, and the dock's,
/// Settings' and the browser pane's own.
static PANEL_LAYOUT_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Syncs whether `Experimental › Full panel` layout shortcuts (`mod+alt+1/2/3`) are claimed from
/// focused browser and terminal panes.
pub fn set_panel_layout_enabled(on: bool) {
    PANEL_LAYOUT_ENABLED.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn panel_layout_enabled() -> bool {
    PANEL_LAYOUT_ENABLED.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn takes_from_pane(ev: &KeyEvent, tx: &Tx) -> bool {
    hits(ev, tx).any(|b| {
        !b.binding().scoped
            && (!matches!(b, Bind::PanelChatOnly | Bind::PanelSplit | Bind::PanelFull) || panel_layout_enabled())
    })
}

/// Whether `m` holds the logo key: ⌘ on macOS, where it is the primary key; Win or Super elsewhere.
pub fn logo_held(m: Mods) -> bool {
    m.logo || (m.cmd && KeyPlatform::current() == Mac)
}

/// A modifier's cap alone, for a hint about holding it: "⌥" on macOS, "Alt" elsewhere.
pub fn modifier_label(m: rune::ChordMod) -> String {
    Chord::new(rune::ChordKey::Char('x')).with(m).keycaps_on(KeyPlatform::current()).swap_remove(0)
}

/// Whether `chord` can start a prompt shortcut without hijacking typing, `Space`, `Tab`, or
/// navigation keys in the composer: requires a shortcut modifier (not `Shift` alone), `Enter`,
/// or a function key (`F1`–`F24`).
pub fn valid_prompt_first_stroke(chord: Chord) -> bool {
    chord.has(ChordMod::Primary)
        || chord.has(ChordMod::Ctrl)
        || chord.has(ChordMod::Alt)
        || chord.has(ChordMod::Super)
        || chord.has(ChordMod::Hyper)
        || matches!(chord.key(), ChordKey::Enter | ChordKey::Function(_))
}

/// The bindings `ev` is, here.
pub fn hits<'a>(ev: &'a KeyEvent, tx: &'a Tx) -> impl Iterator<Item = Bind> + 'a {
    all().iter().filter(move |b| b.bind.matches_tx(ev, tx)).map(|b| b.bind)
}

impl Bind {
    /// Numbered navigation chords, also used to pick projects while the picker has focus.
    pub const TABS: [Bind; 9] = [Bind::Tab1, Bind::Tab2, Bind::Tab3, Bind::Tab4, Bind::Tab5, Bind::Tab6, Bind::Tab7, Bind::Tab8, Bind::Tab9];

    /// Configurable composer submit and newline shortcuts in dispatch priority order.
    pub const PROMPT: [Bind; 5] = [Bind::SubmitFirst, Bind::SubmitInPlace, Bind::SubmitAlternate, Bind::Submit, Bind::Newline];

    /// Whether this binding is one of the composer's five prompt shortcuts ([`Self::PROMPT`]).
    pub const fn is_prompt(self) -> bool {
        matches!(self, Self::Submit | Self::Newline | Self::SubmitAlternate | Self::SubmitFirst | Self::SubmitInPlace)
    }

    pub fn binding(self) -> &'static Binding {
        &TABLE[self as usize]
    }

    /// This binding's canonical command id in the keymap table (for example `"settings.open"`).
    pub fn id(self) -> &'static str {
        self.binding().id
    }

    /// Looks up a keymap table entry by its canonical command id.
    pub fn by_id(id: &str) -> Option<Bind> {
        all().iter().find(|b| b.id == id).map(|b| b.bind)
    }

    /// The chords bound here: Settings › Shortcuts' when changed there, else the default.
    pub fn keybind(self) -> KeybindRef {
        match overrides::get(self) {
            Some(keybind) => KeybindRef::Override(keybind),
            None => KeybindRef::Static(&self.binding().keybind),
        }
    }

    /// The chords before Settings › Shortcuts changes them.
    pub fn default_keybind(self) -> &'static Keybind {
        &self.binding().keybind
    }

    /// Whether `ev` is one of this command's chords here; see `Keybind::matches`. While a key
    /// chord's command is fired (`sequence::with_fired`), whether this is that command.
    pub fn matches(self, ev: &KeyEvent) -> bool {
        sequence::fired_is(self.id()).unwrap_or_else(|| self.keybind().matches(ev))
    }

    /// Conflict-detection scope for this static binding.
    pub const fn scope(self) -> KeyScope {
        use KeyScope as S;
        match self {
            Self::SideToggle
            | Self::PanelChatOnly
            | Self::PanelSplit
            | Self::PanelFull
            | Self::AutoAccept
            | Self::JumpToMessage
            | Self::MessagePrev
            | Self::MessageNext
            | Self::Find
            | Self::FindNext
            | Self::FindPrev
            | Self::Background
            | Self::Rename
            | Self::ArchiveSession
            | Self::Stop
            | Self::FileOpen
            | Self::AddSelection => S::Session,
            Self::BranchChoose | Self::LocationSelect | Self::LocationCycle => S::Draft,
            Self::SettingsSearch => S::Settings,
            Self::Model
            | Self::Agent
            | Self::AgentBack
            | Self::Variant
            | Self::Attach
            | Self::Dictate
            | Self::Submit
            | Self::Newline
            | Self::SubmitAlternate
            | Self::SubmitFirst
            | Self::SubmitInPlace
            | Self::McpToggle
            | Self::PromptModeToggle => S::Prompt,
            Self::SubmitAnswer | Self::QuestionBack => S::Question,
            Self::OpenProject | Self::GroupTabs => S::Picker,
            Self::PaneTabNew | Self::PaneTabPrev | Self::PaneTabNext | Self::TreeToggle => S::Pane,
            Self::TerminalCopy | Self::TerminalPaste | Self::TerminalSelectAll | Self::TerminalKillLine => S::Terminal,
            Self::DemoReplay | Self::DemoPause => S::Demo,
            Self::Palette
            | Self::CommandSearch
            | Self::SessionSearch
            | Self::QuickOpen
            | Self::Settings
            | Self::SettingsWindow
            | Self::Home
            | Self::Sidebar
            | Self::HomeFolder
            | Self::SelectProject
            | Self::ZoomIn
            | Self::ZoomOut
            | Self::ZoomReset
            | Self::FocusInput
            | Self::TabNew
            | Self::TabClose
            | Self::TabCloseSession
            | Self::TabReopen
            | Self::TabClosedSearch
            | Self::TabPrev
            | Self::TabNext
            | Self::SessionPrev
            | Self::SessionNext
            | Self::UnseenPrev
            | Self::UnseenNext
            | Self::Tab1
            | Self::Tab2
            | Self::Tab3
            | Self::Tab4
            | Self::Tab5
            | Self::Tab6
            | Self::Tab7
            | Self::Tab8
            | Self::Tab9
            | Self::GoBack
            | Self::GoForward
            | Self::PastePlain
            | Self::BottomToggle
            | Self::CopySelection
            | Self::Knobs
            | Self::Rewind
            | Self::WindowNew
            | Self::WindowClose
            | Self::WindowFullScreen
            | Self::AppQuit => S::Global,
        }
    }

    /// `matches`, following the keyboard layout (`Keybind::matches_tx`); use it in key handlers.
    pub fn matches_tx(self, ev: &KeyEvent, tx: &Tx) -> bool {
        sequence::fired_is(self.id())
            .unwrap_or_else(|| !types_plain_text_in_field(ev, tx) && self.keybind().matches_tx(ev, tx))
    }

    /// Whether `ev` matched a secondary chord (`chords[1..]`) rather than the primary chord or a
    /// fired multi-stroke sequence (e.g. `⇧⌘P` on `Bind::Palette` without checking `ev.mods.shift`).
    pub fn matches_secondary_tx(self, ev: &KeyEvent, tx: &Tx) -> bool {
        if sequence::fired_is(self.id()).is_some() || types_plain_text_in_field(ev, tx) {
            return false;
        }
        let kb = self.keybind();
        let Some((first, rest)) = kb.chords_on(tx.key_platform()).split_first() else { return false };
        !first.matches_tx(ev, tx) && rest.iter().any(|c| c.matches_tx(ev, tx))
    }

    /// The tab-number command `ev` is: 0 for the first tab, 8 for the last.
    pub fn tab_at(ev: &KeyEvent, tx: &Tx) -> Option<usize> {
        Self::TABS.iter().position(|b| b.matches_tx(ev, tx))
    }

    fn with_strokes<R>(self, f: impl FnOnce(&[Chord]) -> R) -> R {
        overrides::with_table_first_strokes(self.id(), |strokes| {
            f(match strokes {
                Some(strokes) => strokes,
                None => match self.default_keybind().chords().first() {
                    Some(chord) => std::slice::from_ref(chord),
                    None => &[],
                },
            })
        })
    }

    /// How the first chord reads here: "⇧⌘T" on macOS, "Ctrl+Shift+T" elsewhere, and a chord of
    /// several strokes with a space between them ("Ctrl+K Ctrl+C"). "" when unbound.
    pub fn label(self) -> String {
        self.with_strokes(sequence::label)
    }

    /// One string per keycap, modifiers first, as Desktop's keybind chips draw it; a chord of
    /// several strokes gives one per stroke.
    pub fn keycaps(self) -> Vec<String> {
        self.with_strokes(sequence::caps)
    }

    /// The first chord here, if any.
    pub fn chord(self) -> Option<Chord> {
        self.keybind().chords().first().copied()
    }

    /// The strokes its labels show: its first saved alternative when overridden, else its first
    /// default chord alone. Empty when unbound.
    pub fn strokes(self) -> Vec<Chord> {
        self.with_strokes(|s| s.to_vec())
    }

    /// The first chord as a menu item's key equivalent.
    pub fn shortcut(self) -> Option<rune::Shortcut> {
        self.chord().and_then(|c| c.to_string().parse().ok())
    }
}

/// A built-in plugin's command that the shell's own menus and key routing name: its id and the
/// chord its plugin binds it to, which Settings › Shortcuts can change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PluginBind {
    pub id: &'static str,
    pub default: &'static str,
}

/// The terminal plugin's `terminal.toggle` (`plugins/terminal`).
pub const TERMINAL_TOGGLE: PluginBind = PluginBind { id: "terminal.toggle", default: "ctrl+`" };
/// The terminal plugin's `terminal.new`.
pub const TERMINAL_NEW: PluginBind = PluginBind { id: "terminal.new", default: "ctrl+alt+t" };
/// The browser plugin's `browser.reloadPage`, the system browser's reload inside its pane.
pub const BROWSER_RELOAD_PAGE: PluginBind = PluginBind { id: "browser.reloadPage", default: "mod+r" };

impl PluginBind {
    fn with_keybind<R>(&self, f: impl FnOnce(&Keybind) -> R) -> R {
        overrides::with_command(self.id, |kb| match kb {
            Some(kb) => f(kb),
            None => overrides::with_default_keybind(self.default, f),
        })
    }

    /// The first chord here, if any.
    pub fn chord(self) -> Option<Chord> {
        self.with_keybind(|kb| kb.chords().first().copied())
    }

    fn with_strokes<R>(self, f: impl FnOnce(&[Chord]) -> R) -> R {
        overrides::with_first_strokes(self.id, |strokes| match strokes {
            Some(strokes) => f(strokes),
            None => overrides::with_default_keybind(self.default, |kb| {
                f(match kb.chords().first() {
                    Some(chord) => std::slice::from_ref(chord),
                    None => &[],
                })
            }),
        })
    }

    /// How the first chord reads here; "" when unbound.
    pub fn label(self) -> String {
        self.with_strokes(sequence::label)
    }

    /// One string per keycap, modifiers first; one per stroke for a chord of several.
    pub fn keycaps(self) -> Vec<String> {
        self.with_strokes(sequence::caps)
    }

    /// The first chord as a menu item's key equivalent.
    pub fn shortcut(self) -> Option<rune::Shortcut> {
        self.chord().and_then(|c| c.to_string().parse().ok())
    }

    /// Whether `ev` is one of its chords here.
    pub fn matches(self, ev: &KeyEvent) -> bool {
        sequence::fired_is(self.id).unwrap_or_else(|| self.with_keybind(|kb| kb.matches(ev)))
    }

    /// `matches`, following the keyboard layout (`Keybind::matches_tx`, including physical-key
    /// fallback on non-Latin layouts, `packages/app/src/shell/commands/keymap.ts`, `opencode#66179`).
    pub fn matches_tx(self, ev: &KeyEvent, tx: &Tx) -> bool {
        sequence::fired_is(self.id).unwrap_or_else(|| {
            !types_plain_text_in_field(ev, tx) && self.with_keybind(|kb| kb.matches_tx(ev, tx))
        })
    }
}

/// The first single-stroke chord published command `id` answers to here: its static [`Bind`] row
/// (if any), else its explicit override (returning `None` when unbound with `"none"` or bound
/// exclusively to multi-stroke sequences), else [`KeymapHost::default_command_chord`].
pub fn command_chord(host: &dyn KeymapHost, id: &str) -> Option<Chord> {
    if let Some(bind) = Bind::by_id(id).or_else(|| host.command_bind(id)) {
        return bind.chord();
    }
    match overrides::bindings(id) {
        Some(kb) => kb
            .sequences()
            .iter()
            .find(|seq| seq.len() == 1)
            .and_then(|seq| seq.chords().first().copied()),
        None => host.default_command_chord(id),
    }
}

/// The strokes published command `id`'s labels show (`formatKeybind`'s first combo): its static
/// [`Bind`] row (if any), else its first saved override alternative (empty when unbound with
/// `"none"`), else [`KeymapHost::default_command_chord`]. Empty when unbound.
pub fn command_strokes(host: &dyn KeymapHost, id: &str) -> Vec<Chord> {
    if let Some(bind) = Bind::by_id(id).or_else(|| host.command_bind(id)) {
        return bind.strokes();
    }
    match overrides::bindings(id) {
        Some(kb) => kb.first().map_or_else(Vec::new, |seq| seq.chords().to_vec()),
        None => host.default_command_chord(id).into_iter().collect(),
    }
}
