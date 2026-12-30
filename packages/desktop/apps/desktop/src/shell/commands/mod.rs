//! The app's commands, one registry (`s.kernel.commands`) that ⌘K, ⇧⌘P, Settings › Shortcuts,
//! and the composer's `/` all read, as Desktop's `command.register` feeds its palette and slash
//! popover (`shell/commands/command.tsx`, `session/commands/use-session-commands.tsx`,
//! `composer/commands.tsx`).
//!
//! Features register their commands in `Feature::register` via
//! `builder.add_command(CommandEntry::from_key(id, key, order::..., run)...)`; core shell and
//! window commands register in [`register_shell_commands`]. Titles and descriptions are catalog
//! keys, read in the current language as the list is made.

pub mod order;
pub mod type_to_compose;

use std::collections::BTreeSet;

use opencode_kernel::{CommandEntry, KernelBuilder};
use opencode_kit::client::Write;
use rune::{KeyEvent, Tx};

use crate::App;
use crate::keymap::{Bind, Section};
use crate::pickers::PickerHost as _;

/// How a listed command runs: its own function, or a plugin's command.
#[derive(Clone, Copy, Debug)]
pub enum Run {
    Fn(fn(&mut App, &mut Tx)),
    Plugin(&'static str),
}

/// A command as the palette and the `/` popover list it.
#[derive(Clone, Debug)]
pub struct Command {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub slash: Option<&'static str>,
    /// What its `/slash` argument completes as in the composer (`/cd` lists directories).
    pub complete: Option<opencode_kernel::SlashComplete>,
    pub keys: Option<Bind>,
    /// A command's default first chord when it has no static keymap entry (for example a plugin or
    /// `.keybind(...)` feature command).
    pub chord: Option<rune::Chord>,
    /// Full default keybind (including all alternatives) when a command has no static keymap entry.
    pub keybind: Option<rune::Keybind>,
    /// Its Settings › Shortcuts group, when it names one.
    pub section: Option<Section>,
    /// Kept out of the palette; its keys and Settings › Shortcuts still have it, except
    /// argument-taking slash-only commands with no default binding.
    pub hidden: bool,
    /// Statically hidden from the palette, requires `/slash` arguments, and has no default binding.
    pub slash_only: bool,
    /// The command whose keybind it shares (a plugin's `follows`): Settings > Shortcuts lists that
    /// one, not this one, unless the user bound this one itself.
    pub follows: Option<&'static str>,
    /// A plugin's `featured` command: among the palette's opening rows.
    pub featured: bool,
    pub run: Run,
}

impl Command {
    /// Effective first chord shown in palettes and slash menus, applying Settings › Shortcuts overrides.
    pub fn effective_chord(&self) -> Option<rune::Chord> {
        if let Some(bind) = self.keys {
            return bind.chord();
        }
        crate::keymap::overrides::command(self.id)
            .map_or(self.chord, |k| k.chords().first().copied())
    }

    /// The strokes its rows show (`formatKeybind`'s first combo): a chord Settings › Shortcuts
    /// bound it (opencode#64395), else its first chord alone. Empty when unbound.
    pub fn strokes(&self) -> Vec<rune::Chord> {
        match self.keys {
            Some(bind) => bind.strokes(),
            None => crate::keymap::sequence::first(self.id).unwrap_or_else(|| self.effective_chord().into_iter().collect()),
        }
    }
}

/// Search commands' own entry: the commands-only palette doesn't list itself.
pub const SEARCH: &str = "commands";

fn parse_section(name: &str) -> Option<Section> {
    match name.to_ascii_lowercase().as_str() {
        "general" => Some(Section::General),
        "session" => Some(Section::Session),
        "navigation" => Some(Section::Navigation),
        "model" | "models" => Some(Section::Models),
        "terminal" => Some(Section::Terminal),
        "prompt" => Some(Section::Prompt),
        _ => None,
    }
}

impl App {
    /// Every enabled command: built-ins in canonical palette order, then plugins.
    pub fn commands(&self) -> Vec<Command> {
        self.listing(true)
    }

    /// What the palette lists: the enabled commands less the hidden ones.
    pub fn palette_commands(&self) -> Vec<Command> {
        self.commands().into_iter().filter(|c| !c.hidden).collect()
    }

    /// Every command, offered here or not, as Desktop's `command.catalog` remembers them:
    /// Settings › Shortcuts lists a session's commands even when it opens from Home.
    pub fn catalog(&self) -> Vec<Command> {
        self.listing(false)
    }

    fn listing(&self, offered: bool) -> Vec<Command> {
        let mut all: Vec<(i64, usize, Command)> = self
            .kernel
            .commands
            .iter_with_keybinds()
            .filter(|(c, _)| !offered || c.is_enabled(self))
            .map(|(c, kb)| {
                let keys = c.bind_id.and_then(Bind::by_id);
                let keybind = if keys.is_some() { None } else { kb.cloned() };
                let chord = keybind.as_ref().and_then(|k| k.chords().first().copied());
                let slash_only = c.hidden && c.words.is_some() && c.bind_id.is_none() && keybind.is_none();
                (
                    i64::from(c.order),
                    Command {
                        id: c.id,
                        title: c.title_for(self),
                        description: c.description_text().unwrap_or(""),
                        slash: c.slash,
                        complete: c.complete,
                        keys,
                        chord,
                        keybind,
                        section: c.section.and_then(parse_section),
                        hidden: c.hidden,
                        slash_only,
                        follows: None,
                        featured: false,
                        run: Run::Fn(c.run),
                    },
                )
            })
            .chain(crate::plugin_host::commands(self, offered).into_iter().map(|(order, cmd)| (order.unwrap_or(i64::MAX), cmd)))
            .enumerate()
            .map(|(seq, (order, cmd))| (order, seq, cmd))
            .collect();
        all.sort_unstable_by_key(|(order, seq, _)| (*order, *seq));
        all.into_iter().map(|(_, _, cmd)| cmd).collect()
    }

    pub fn run_command(&mut self, id: &str, tx: &mut Tx) {
        if let Some(entry) = self.kernel.commands.get(id).copied().filter(|e| e.is_enabled(self)) {
            (entry.run)(self, tx);
            return;
        }
        crate::plugin_host::run_command(self, id, tx);
    }

    /// `input.focus` (⌃L): the composer takes the keys from anywhere it shows.
    pub fn focus_composer(&mut self, tx: &mut Tx) -> bool {
        if !self.has_composer() {
            return false;
        }
        tx.instant();
        self.close_switcher(false);
        self.close_picker(false);
        self.search.focused = false;
        self.kernel.slots.get_mut(&crate::find::FIND).input.focused = false;
        crate::panels::blur_side_focus(self);
        self.composer.focused = true;
        // ^L from the keys shows the prompt's ring; from the palette's pointer it doesn't.
        tx.focus("prompt", tx.by_keys());
        true
    }

    pub(crate) fn copy_id(&mut self, id: Option<String>, tx: &mut Tx) {
        let Some(id) = id.filter(|i| !i.is_empty()) else { return };
        tx.copy(id);
        *self.diag.status = opencode_i18n::t!("common.copied").into();
    }

    /// The open root session, which the session commands act on (a subagent's has no composer).
    pub(crate) fn open_root_session(&self) -> Option<String> {
        let id = self.active_session_id()?;
        self.session(id).is_none_or(|i| i.parent.is_none()).then(|| id.to_owned())
    }

    /// The open root session and whether it's archived (`archivable` / `unarchivable`,
    /// `use-session-commands.tsx`), when the window knows it: among the sessions, or on the
    /// archived list, which the session list leaves out.
    pub(crate) fn open_root_archived(&self) -> Option<(String, bool)> {
        let id = self.open_root_session()?;
        let info = self.session(&id).or_else(|| self.inbox_archived().iter().find(|a| a.id == id))?;
        let archived = info.is_archived();
        Some((id, archived))
    }

    pub(crate) fn in_root_session(&self) -> bool {
        self.open_root_session().is_some()
    }
}

/// Command ids that are statically hidden, require `/slash` arguments, and have no default
/// keybind (so [`crate::keymap::overrides::apply`] ignores stale stored overrides for them).
pub(crate) fn slash_only_ids(app: &App) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for (entry, kb) in app.kernel.commands.iter_with_keybinds() {
        if entry.hidden && entry.words.is_some() && entry.bind_id.is_none() && kb.is_none() {
            ids.insert(entry.id.to_owned());
        }
    }
    crate::plugin_host::commands::slash_only_ids(app, &mut ids);
    ids
}

/// Runs the enabled command bound to `bind` in `s.kernel.commands`, returning `true` if one ran.
pub fn run_bind(s: &mut App, bind: Bind, tx: &mut Tx) -> bool {
    let Some(entry) = s.kernel.commands.find_bind(bind.id(), s) else {
        return false;
    };
    (entry.run)(s, tx);
    true
}

/// Dispatches `shortcuts::TABLE`'s `BeforePlugins` entries ahead of plugin shortcuts, plus any
/// kernel command with a default `.keybind(...)` that has no Settings › Shortcuts override.
///
/// Key dispatch rule for duplicate chords (matching pre-`6a8c7eb` behaviour):
/// - User overrides for non-table commands (`overrides::commands()`) are dispatched once, earlier
///   in `App::shortcut`, by `settings::pages::shortcuts::run_bound`. The first matching override
///   decides: if its command is disabled or unknown, `run_bound` declines the key and
///   `commands::key` never re-dispatches `overrides::command(id)` or fires a fallback default
///   `.keybind(...)` for that chord.
/// - Among `BeforePlugins` entries in `shortcuts::TABLE`, the first matching `Bind` decides (as in
///   `shortcuts::run`); if its command is disabled, no second `BeforePlugins` entry or fallback
///   default `.keybind(...)` fires for the same key.
/// - Among un-overridden default `.keybind(...)` commands, the first matching command decides; if
///   it is disabled, no second default command fires for the same key.
pub fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(handled) = crate::shortcuts::match_before_plugins(s, ev, tx) {
        return handled;
    }
    if crate::keymap::overrides::commands().iter().any(|(_, kb)| kb.matches_tx(ev, tx)) {
        return false;
    }
    if let Some(entry) = s
        .kernel
        .commands
        .find_default_key(s, ev, tx, |id| crate::keymap::overrides::command(id).is_some())
    {
        (entry.run)(s, tx);
        return true;
    }
    false
}

fn is_live(s: &App) -> bool {
    matches!(*s.source, crate::Source::Live { .. })
}

/// `/reload` (`composer/commands.tsx:45-84`): the server rebuilds every location, and the app
/// says so while it does and once it has.
fn reload(s: &mut App, _: &mut Tx) {
    *s.diag.status = opencode_i18n::t!("command.config.reload.pending").into();
    s.write(Write::Reload);
}

fn compact(s: &mut App, _: &mut Tx) {
    let Some(session) = s.open_root_session() else { return };
    // `packages/app/src/session/commands/use-session-commands.tsx:256-261`,
    // `packages/client/src/solid/data.ts:1948-1972`: switch to the composer's selected model
    // before compacting, and mint a client message id for the request.
    let (_, model) = crate::pickers::PickerHost::picked_choice(s);
    if let Some(m) = model.clone() {
        s.composer_ext.pickers.note_switched(&session, m);
    }
    let id = opencode_kit::client::message_id();
    s.write(Write::Compact { session, id, model });
}

fn toggle_sidebar(s: &mut App, tx: &mut Tx) {
    s.toggle_sidebar(tx);
}

/// Top tabs have no sidebar to toggle (`shell.tsx` registers the command for side tabs only).
fn has_sidebar(s: &App) -> bool {
    s.shows_sidebar()
}

/// Registers core shell, navigation, tab, zoom, and window commands into `b`.
pub fn register_shell_commands(b: &mut KernelBuilder<App>) {
    // `session.new` has no keybind of its own; it runs `tab.new` (`use-session-commands.tsx:446-451`).
    b.add_command(
        CommandEntry::<App>::from_key("session.new", opencode_i18n::key!("command.session.new"), order::NEW, |s, tx| s.new_session(tx))
            .slash("new")
            .section("session"),
    );
    // `titlebar.tsx:428-434`: hidden from the palette; its key and Settings keep it.
    b.add_command(
        CommandEntry::<App>::from_key("home", opencode_i18n::key!("home.title"), order::HOME, |s, tx| s.open_home(tx))
            .bind_id(Bind::Home.id())
            .hidden(),
    );
    // `titlebar.tsx:148-160`.
    b.add_command(
        CommandEntry::<App>::from_key("back", opencode_i18n::key!("common.goBack"), order::BACK, |s, tx| {
            s.navigate(false, tx);
        })
        .bind_id(Bind::GoBack.id()),
    );
    b.add_command(
        CommandEntry::<App>::from_key("forward", opencode_i18n::key!("common.goForward"), order::FORWARD, |s, tx| {
            s.navigate(true, tx);
        })
        .bind_id(Bind::GoForward.id()),
    );
    b.add_command(
        CommandEntry::<App>::from_key("sidebar", opencode_i18n::key!("command.sidebar.toggle"), order::SIDEBAR, toggle_sidebar)
            .bind_id(Bind::Sidebar.id())
            .when(has_sidebar),
    );
    b.add_command(
        CommandEntry::<App>::from_key("config.reload", opencode_i18n::key!("command.config.reload"), order::RELOAD, reload)
            .describe(opencode_i18n::key!("command.config.reload.description"))
            .slash("reload")
            .when(is_live),
    );
    b.add_command(
        CommandEntry::<App>::from_key("session.compact", opencode_i18n::key!("command.session.compact"), order::COMPACT, compact)
            .describe(opencode_i18n::key!("command.session.compact.description"))
            .slash("compact")
            .section("session")
            .when(App::in_root_session),
    );
    b.add_command(
        CommandEntry::<App>::from_key("next-tab", opencode_i18n::key!("command.session.next"), order::NEXT_TAB, |s, tx| {
            s.select_adjacent(1, tx);
        })
        .bind_id(Bind::SessionNext.id()),
    );
    b.add_command(
        CommandEntry::<App>::from_key("previous-tab", opencode_i18n::key!("command.session.previous"), order::PREVIOUS_TAB, |s, tx| {
            s.select_adjacent(-1, tx);
        })
        .bind_id(Bind::SessionPrev.id()),
    );
    b.add_command(
        CommandEntry::<App>::from_key(
            "previous-unread",
            opencode_i18n::key!("command.session.previous.unseen"),
            order::PREVIOUS_UNREAD,
            |s, tx| s.select_unread(-1, tx),
        )
        .bind_id(Bind::UnseenPrev.id()),
    );
    b.add_command(
        CommandEntry::<App>::from_key(
            "next-unread",
            opencode_i18n::key!("command.session.next.unseen"),
            order::NEXT_UNREAD,
            |s, tx| s.select_unread(1, tx),
        )
        .bind_id(Bind::UnseenNext.id()),
    );
    b.add_command(
        CommandEntry::<App>::from_key("close-tab", opencode_i18n::key!("command.tab.close"), order::CLOSE_TAB, |s, tx| {
            s.close_tab_key(tx);
        })
        .bind_id(Bind::TabClose.id())
        .when(|s| s.side_open() || s.bottom_open() || (!s.session_list_surface() && s.current_tab().is_some()))
        // `titlebar.tsx:453-458`.
        .hidden(),
    );
    // `titlebar.tsx:480-486`: the same close, listed.
    b.add_command(
        CommandEntry::<App>::from_key(
            "close-session-tab",
            opencode_i18n::key!("command.tab.closeSession"),
            order::CLOSE_SESSION_TAB,
            |s, tx| {
                if !s.session_list_surface()
                    && let Some(id) = s.current_tab()
                {
                    s.close_tab_animated(&id, tx);
                }
            },
        )
        .bind_id(Bind::TabCloseSession.id())
        .when(|s| !s.session_list_surface() && s.current_tab().is_some()),
    );
    b.add_command(
        CommandEntry::<App>::from_key("reopen-tab", opencode_i18n::key!("command.tab.reopenClosed"), order::REOPEN_TAB, |s, tx| {
            crate::view::splits::drop::reopen(s, tx);
        })
        .bind_id(Bind::TabReopen.id()),
    );
    b.add_command(
        CommandEntry::<App>::from_key("split-right", opencode_i18n::key!("rune.session.splitHorizontal"), order::SPLIT_RIGHT, |s, tx| {
            crate::view::splits::pick(s, crate::view::splits::ACROSS, tx);
        })
        .bind_id(Bind::SplitRight.id())
        .when(crate::view::splits::enabled),
    );
    b.add_command(
        CommandEntry::<App>::from_key("split-down", opencode_i18n::key!("rune.session.splitVertical"), order::SPLIT_DOWN, |s, tx| {
            crate::view::splits::pick(s, crate::view::splits::BELOW, tx);
        })
        .bind_id(Bind::SplitDown.id())
        .when(crate::view::splits::enabled),
    );
    b.add_command(
        CommandEntry::<App>::from_key(
            "tab.closedSearch",
            opencode_i18n::key!("session.tabs.closed.search"),
            order::TAB_CLOSED_SEARCH,
            crate::recently_closed::toggle,
        )
        .bind_id(Bind::TabClosedSearch.id())
        .when(|s| !s.window.is_settings()),
    );
    // Beyond Desktop, which forgets a closed window: the newest one kept opens again.
    #[cfg(not(target_arch = "wasm32"))]
    b.add_command(CommandEntry::<App>::from_key(
        "reopen-window",
        opencode_i18n::key!("rune.command.window.reopenClosed"),
        order::REOPEN_WINDOW,
        |s, _| crate::windows::reopen::reopen_newest(s),
    ));
    b.add_command(
        CommandEntry::<App>::from_key("zoom-in", opencode_i18n::key!("desktop.menu.zoomIn"), order::ZOOM_IN, |s, tx| s.zoom_by(1, tx))
            .bind_id(Bind::ZoomIn.id()),
    );
    b.add_command(
        CommandEntry::<App>::from_key("zoom-out", opencode_i18n::key!("desktop.menu.zoomOut"), order::ZOOM_OUT, |s, tx| s.zoom_by(-1, tx))
            .bind_id(Bind::ZoomOut.id()),
    );
    b.add_command(
        CommandEntry::<App>::from_key("zoom-reset", opencode_i18n::key!("desktop.menu.actualSize"), order::ZOOM_RESET, |s, tx| s.zoom_by(0, tx))
            .bind_id(Bind::ZoomReset.id()),
    );
    // Beyond Desktop: the same link as Help & feedback (`settings/general/general.tsx`), from the composer.
    b.add_command(
        CommandEntry::<App>::from_key("feedback", opencode_i18n::key!("rune.command.feedback"), order::FEEDBACK, |_, tx| {
            crate::open_in::open_external(tx, "https://opencode.ai/desktop-feedback");
        })
        .describe(opencode_i18n::key!("rune.command.feedback.description"))
        .slash("feedback"),
    );
    // Desktop's `logs.export` (`shell/commands/desktop.tsx`), beside the app menu's Export Logs….
    #[cfg(not(target_arch = "wasm32"))]
    b.add_command(CommandEntry::<App>::from_key(
        "logs.export",
        opencode_i18n::key!("command.logs.export"),
        order::LOGS_EXPORT,
        |s, _| s.export_logs(),
    ));
    // Privacy-safe `.runecap` v1 diagnostic capture (`docs/diagnostic-capture.md`).
    #[cfg(not(target_arch = "wasm32"))]
    b.add_command(
        CommandEntry::<App>::from_key(
            "diag.save_capture",
            opencode_i18n::key!("rune.command.diag.saveCapture"),
            order::DIAG_SAVE_CAPTURE,
            |s, _| s.save_diagnostic_capture(),
        )
        .describe(opencode_i18n::key!("rune.command.diag.saveCapture.description")),
    );
    #[cfg(not(target_arch = "wasm32"))]
    b.add_command(
        CommandEntry::<App>::from_key(
            "diag.inspect_capture",
            opencode_i18n::key!("rune.diagCapture.inspectLive"),
            order::DIAG_INSPECT_CAPTURE,
            |s, tx| {
                // Carry the palette's focus-return origin across Open/Dispatching instead of
                // capturing the soon-to-be-unmounted `switcher-input` (`projects.rs:200-201`,
                // `timeline/fork.rs:88`).
                let sw = s.kernel.slots.get(&crate::switcher::SWITCHER);
                let from_palette = !matches!(sw.phase, crate::switcher::SwitcherPhase::Closed)
                    || tx.focused() == Some("switcher-input");
                let return_focus = if from_palette {
                    sw.restore_composer().then(|| "prompt".to_owned())
                } else {
                    tx.focused().map(str::to_owned)
                };
                s.inspect_diagnostic_capture(return_focus, tx);
            },
        )
        .describe(opencode_i18n::key!("rune.diagCapture.inspectLiveHelp"))
        .when(|s| !s.window.is_settings()),
    );
    #[cfg(feature = "perf-monitor")]
    b.add_command(
        CommandEntry::<App>::new(
            "perf.toggle",
            "Toggle Performance",
            order::PERF_TOGGLE,
            crate::shell::perf::toggle,
        )
        .describe("Show or hide the live Performance monitor")
        .section("general")
        .keybind("mod+shift+f3"),
    );
}
