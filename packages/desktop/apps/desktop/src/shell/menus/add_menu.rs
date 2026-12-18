//! The composer's + menu and what it opens, as in Desktop (`composer/editor/editor.tsx`
//! `ComposerEditorAddMenu`, `suggestions/machine.ts`, `composer/submit.ts`): ⌘U's file picker,
//! the `/` command popover, `@` context and `!` shell mode.
//!
//! A `/name` the server knows sends its arguments to `POST …/command`; shell mode sends the
//! composer's text to `POST …/shell` and can't wait in the queue.

use std::collections::VecDeque;

use opencode_ui::focus::FocusExt;
use opencode_ui::virtual_key::with_prefixed_key;
use rustc_hash::FxHashMap;

use rune::{Color, El, Key, KeyEvent, Tx, col, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;
use session_view::composer::mode::{self, Effect, Event, Mode};

use opencode_kit::client::{Prompt, Write};
use opencode_kit::model::Delivery;

use crate::palette::{Elevate as _, Pal};
use crate::view::UI;
use crate::slash::Slash;
use crate::{App, Route, Source};
use opencode_i18n::t;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Attach,
    Secret,
    Commands,
    Context,
    Shell,
}

impl Item {
    fn visible(env_secrets: bool) -> Vec<Item> {
        if env_secrets {
            vec![Item::Attach, Item::Secret, Item::Commands, Item::Context, Item::Shell]
        } else {
            vec![Item::Attach, Item::Commands, Item::Context, Item::Shell]
        }
    }

    fn key(self) -> &'static str {
        match self {
            Item::Attach => "attach",
            Item::Secret => "secret",
            Item::Commands => "commands",
            Item::Context => "context",
            Item::Shell => "shell",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Item::Attach => t!("ui.promptInput.attachments"),
            Item::Secret => t!("settings.secrets.action.add"),
            Item::Commands => t!("ui.promptInput.commands"),
            Item::Context => t!("ui.promptInput.context"),
            Item::Shell => t!("ui.promptInput.shell"),
        }
    }

    fn keycaps(self) -> Vec<String> {
        match self {
            Item::Attach => crate::keymap::Bind::Attach.keycaps(),
            Item::Secret => Vec::new(),
            Item::Commands => vec!["/".into()],
            Item::Context => vec!["@".into()],
            Item::Shell => vec!["!".into()],
        }
    }
}

/// The + menu, as Desktop's dropdown menu machine runs it (`ui/src/navigation/menu/machine.ts`):
/// shut, or open with the item hovered or moved to, if any, and whether the keys opened it
/// (`MenuOpenModality`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Menu {
    #[default]
    Closed,
    Open { active: Option<Item>, keyboard: bool },
}

/// Why the menu closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Close {
    /// Escape: focus goes back to the +, its ring only for a menu the keys opened
    /// (`selectMenuRestoreTriggerWithoutRing`, `pointerFocusReturn` in `editor.tsx`).
    Keys,
    /// A press outside: focus stays where it landed.
    Outside,
    /// A pick: what the item does decides focus.
    Picked,
}

pub enum MenuEvent {
    Opened { keyboard: bool },
    Lit(Item),
    Step(i64),
    Closed(Close),
}

#[derive(Debug, PartialEq, Eq)]
pub enum MenuEffect {
    FocusTrigger { ring: bool },
}

pub fn step_menu(menu: &mut Menu, items: &[Item], event: MenuEvent) -> Option<MenuEffect> {
    match (*menu, event) {
        (Menu::Closed, MenuEvent::Opened { keyboard }) => {
            *menu = Menu::Open { active: keyboard.then(|| items.first().copied()).flatten(), keyboard };
            None
        }
        (Menu::Open { keyboard, .. }, MenuEvent::Lit(item)) => {
            *menu = Menu::Open { active: Some(item), keyboard };
            None
        }
        (Menu::Open { active, keyboard }, MenuEvent::Step(d)) if !items.is_empty() => {
            let n = items.len() as i64;
            let at = active.and_then(|i| items.iter().position(|x| *x == i)).map_or(if d > 0 { -1 } else { 0 }, |p| p as i64);
            *menu = Menu::Open { active: Some(items[(at + d).rem_euclid(n) as usize]), keyboard };
            None
        }
        (Menu::Open { keyboard, .. }, MenuEvent::Closed(why)) => {
            *menu = Menu::Closed;
            (why == Close::Keys).then_some(MenuEffect::FocusTrigger { ring: keyboard })
        }
        _ => None,
    }
}

/// In-flight `/command` or `!shell` submission held until the server confirms (`PromptAccepted`)
/// or refuses (`SendFailed`), so submitted inline attachments never leak into subsequent prompts
/// and auth/network failures restore draft text, shell mode, and attachments cleanly.
struct PendingExec {
    server: opencode_kit::servers::ServerKey,
    target: String,
    draft: crate::prompt_history::Entry,
    files: Vec<opencode_kit::model::Attachment>,
    shell: bool,
}

const MAX_PENDING_EXEC: usize = 32;

#[derive(Default)]
pub struct AddMenu {
    pub menu: Menu,
    active_plugin: Option<String>,
    /// The open draft's mode: prompts or shell commands (see [`mode`]).
    pub mode: Mode,
    /// The other drafts' shell modes, by draft key: Desktop keeps the mode in each draft. Draft
    /// keys are the app's own ids, so Fx.
    parked: FxHashMap<String, Mode>,
    /// Bounded FIFO queue of unconfirmed `/command` and `!shell` writes by request message ID.
    pending_exec: VecDeque<(String, PendingExec)>,
    pub slash: Slash,
}

pub(crate) static ADD_MENU: opencode_kernel::Slot<AddMenu> = opencode_kernel::Slot::new();

impl AddMenu {
    pub fn open(&self) -> bool {
        matches!(self.menu, Menu::Open { .. })
    }

    fn active(&self) -> Option<Item> {
        match self.menu {
            Menu::Open { active, .. } => active,
            Menu::Closed => None,
        }
    }

    /// The composer sends shell commands instead of prompts.
    pub fn shell(&self) -> bool {
        self.mode == Mode::Shell
    }

    /// Draft `key`'s mode, kept while another draft shows (or come back from the last run).
    pub fn parked(&self) -> impl Iterator<Item = (&str, Mode)> {
        self.parked.iter().map(|(k, m)| (k.as_str(), *m))
    }

    /// Draft `key` keeps `mode` until it shows: the saved drafts at launch.
    pub fn park(&mut self, key: String, mode: Mode) {
        if mode == Mode::Shell { self.parked.insert(key, mode); } else { self.parked.remove(&key); }
    }

    /// The composer moves from draft `from` to draft `to`: each keeps its own mode.
    pub fn swap_draft(&mut self, from: Option<&str>, to: Option<&str>) {
        if let Some(from) = from {
            if self.shell() { self.parked.insert(from.to_owned(), Mode::Shell); } else { self.parked.remove(from); }
        }
        let next = to.and_then(|k| self.parked.remove(k)).unwrap_or_default();
        mode::step(&mut self.mode, Event::Synced(next));
    }

    /// Approximate heap bytes retained by parked draft shell modes, pending command/shell writes,
    /// and `Slash` command slots and projection buffers.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = self
            .parked
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<Mode>() + 1);
        for key in self.parked.keys() {
            total = total.saturating_add(key.capacity());
        }
        total = total
            .saturating_add(
                self.pending_exec
                    .capacity()
                    .saturating_mul(size_of::<(String, PendingExec)>()),
            )
            .saturating_add(self.slash.estimated_bytes());
        total
    }
}

impl App {
    /// The open page has a composer: a draft, or a session that isn't a subagent's.
    pub fn has_composer(&self) -> bool {
        match &*self.route {
            Route::Draft(_) => true,
            Route::Session { server, id } => {
                (!self.live()
                    || crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(self)))
                    && self.session(id).is_none_or(|i| i.parent.is_none())
            }
            Route::Home | Route::Automations => false,
        }
    }

    pub fn add_menu(&mut self, event: MenuEvent, tx: &mut Tx) {
        let items = Item::visible(crate::session::meta::flags::env_secrets_for_composer(self));
        let slot: &mut AddMenu = &mut *self.kernel.slots.get_mut(&ADD_MENU);
        slot.active_plugin = None;
        if let Some(MenuEffect::FocusTrigger { ring }) = step_menu(&mut slot.menu, &items, event) {
            self.composer.focused = false;
            tx.focus("add", ring);
        }
    }

    pub fn open_add_menu(&mut self, tx: &mut Tx) {
        if self.kernel.slots.get(&ADD_MENU).shell() {
            return;
        }
        let keyboard = !(!tx.by_keys() && !tx.focus_visible() && tx.focused() == Some("add"));
        self.composer.focused = false;
        self.add_menu(MenuEvent::Opened { keyboard }, tx);
        if self.kernel.slots.get(&ADD_MENU).open() { tx.focus_when_shown("add-menu", false); }
    }

    pub fn close_add_menu(&mut self, why: Close, tx: &mut Tx) {
        self.add_menu(MenuEvent::Closed(why), tx);
    }

    pub fn choose_add(&mut self, item: Item, tx: &mut Tx) {
        tx.instant();
        self.close_add_menu(Close::Picked, tx);
        match item {
            Item::Attach => self.pick_attachment(tx),
            Item::Secret => crate::session::composer::secrets::open_add(self, "", tx),
            Item::Commands => self.open_commands(tx),
            Item::Context => self.open_context(tx),
            Item::Shell => {
                tx.animated();
                self.enter_shell(tx);
            }
        }
    }

    /// Steps the composer's mode and runs what it asks; true when it took the key.
    pub fn composer_mode(&mut self, event: Event) -> bool {
        let was = self.kernel.slots.get(&ADD_MENU).shell();
        let step = mode::step(&mut self.kernel.slots.get_mut(&ADD_MENU).mode, event);
        for effect in step.effects {
            match effect {
                Effect::ClosePopovers => self.kernel.slots.get_mut(&ADD_MENU).menu = Menu::Closed,
                Effect::ClearDraft => self.composer.clear(),
            }
        }
        // The suggestion lists hear the mode when it changes (`mode.shell`, `mode.normal`), not
        // on every keystroke, which would close the @ list a shell command's `@` opened.
        if self.kernel.slots.get(&ADD_MENU).shell() != was {
            self.suggest_mode();
        }
        step.handled
    }

    pub fn enter_shell(&mut self, tx: &Tx) {
        self.composer_mode(Event::Shell);
        if crate::auto_focus_composer(tx) {
            self.composer.focused = true;
        }
    }

    pub fn exit_shell(&mut self) {
        self.composer_mode(Event::Normal);
    }

    /// The draft became exactly `!`: prompt mode switches to shell (`inputChanged`).
    pub fn composer_typed(&mut self) -> bool {
        let bang = self.composer.text == "!" && self.composer.preedit().is_none();
        self.composer_mode(Event::Input { bang })
    }

    /// Keys for the + menu, ⌘U, shell mode and the command popover. The composer's handler
    /// and the window's both call it.
    pub fn add_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if let Menu::Open { active, .. } = self.kernel.slots.get(&ADD_MENU).menu {
            match ev.key {
                Key::Escape => {
                    tx.instant();
                    self.close_add_menu(Close::Keys, tx);
                }
                Key::Down => self.move_add_active(Some(1), false),
                Key::Up => self.move_add_active(Some(-1), false),
                Key::Home | Key::End => self.move_add_active(None, ev.key == Key::End),
                Key::Enter => {
                    if let Some(pkey) = self.kernel.slots.get_mut(&ADD_MENU).active_plugin.take() {
                        if crate::plugin_host::commands::composer_add_menu_items(self).iter().any(|(k, _, en, _)| *en && k == &pkey) {
                            tx.instant();
                            self.close_add_menu(Close::Picked, tx);
                            crate::plugin_host::run_menu_item(self, &pkey, "", tx);
                        }
                    } else if let Some(item) = active {
                        self.choose_add(item, tx);
                    }
                }
                _ => {}
            }
            return true;
        }
        if crate::keymap::Bind::Attach.matches_tx(ev, tx) && self.has_composer() {
            if !self.kernel.slots.get(&ADD_MENU).shell() {
                self.pick_attachment(tx);
            }
            return true;
        }
        if !self.composer.focused {
            return false;
        }
        // With no list open, Escape and Backspace reach the machine, which leaves shell mode.
        let event = match ev.key {
            Key::Escape => Event::Escape,
            Key::Backspace => Event::Backspace { empty: self.composer.text.is_empty() },
            _ => return false,
        };
        if self.composer.preedit().is_some() || self.kernel.slots.get(&crate::suggestions::SUGGEST).state.is_open() || !self.composer_mode(event) {
            return false;
        }
        // The + button and the pickers fade back in (`editor.tsx:178-182`).
        tx.animated();
        true
    }

    fn move_add_active(&mut self, step: Option<i64>, end: bool) {
        let items = Item::visible(crate::session::meta::flags::env_secrets_for_composer(self));
        let plugins: Vec<String> = crate::plugin_host::commands::composer_add_menu_items(self).into_iter().filter(|x| x.2).map(|x| x.0).collect();
        let total = items.len() + plugins.len();
        if total == 0 { return; }
        let slot: &mut AddMenu = &mut *self.kernel.slots.get_mut(&ADD_MENU);
        let Menu::Open { active, .. } = &mut slot.menu else { return };
        let cur = slot.active_plugin.as_deref().and_then(|p| plugins.iter().position(|x| x == p).map(|i| items.len() + i)).or_else(|| active.and_then(|a| items.iter().position(|x| *x == a)));
        let idx = match step {
            Some(d) => (cur.map_or(if d > 0 { -1 } else { 0 }, |i| i as i64) + d).rem_euclid(total as i64) as usize,
            None => if end { total - 1 } else { 0 },
        };
        if idx < items.len() { *active = Some(items[idx]); slot.active_plugin = None; } else { *active = None; slot.active_plugin = Some(plugins[idx - items.len()].clone()); }
    }

    fn push_pending_exec(&mut self, req_id: String, entry: PendingExec) {
        let pending = &mut self.kernel.slots.get_mut(&ADD_MENU).pending_exec;
        if let Some(pos) = pending.iter().position(|(id, _)| id == &req_id) {
            pending.remove(pos);
        }
        while pending.len() >= MAX_PENDING_EXEC {
            pending.pop_front();
        }
        pending.push_back((req_id, entry));
    }

    fn take_pending_exec(&mut self, id: &str) -> Option<PendingExec> {
        let pos = self.kernel.slots.try_untracked(&ADD_MENU)?.pending_exec.iter().position(|(req_id, _)| req_id == id)?;
        self.kernel.slots.get_mut(&ADD_MENU).pending_exec.remove(pos).map(|(_, entry)| entry)
    }

    /// Runs a `/command` prompt: in the open session (steered or queued while it works, by
    /// the server), or in a new one from a draft. Moves inline attachments into [`PendingExec`]
    /// immediately on send so they never leak into subsequent prompts and restore cleanly if the
    /// server rejects or fails the command.
    pub fn send_command(&mut self, mut prompt: Prompt, alternate: bool, tx: &mut Tx) {
        let req_id = prompt.id.get_or_insert_with(opencode_kit::client::message_id).clone();
        let target = crate::restore::draft_key(&self.route).unwrap_or_default();
        let draft = crate::prompt_history::Entry::of(&self.composer);
        match (*self.route).clone() {
            Route::Session { .. } if matches!(*self.source, Source::Fixture) => {
                crate::status_toast::say(self, t!("rune.composer.commandsNeedServer"), t!("rune.composer.needServer.description"));
                return;
            }
            Route::Session { id, .. } => {
                if self.busy(&id) {
                    let queue = alternate != (self.settings.follow_up == crate::settings::FollowUp::Queue);
                    prompt.delivery = Some(if queue { Delivery::Queue } else { Delivery::Steer });
                }
                let switched = (prompt.delivery != Some(Delivery::Queue)).then(|| prompt.model.clone()).flatten();
                let staged = self.session(&id).is_some_and(opencode_kit::model::SessionInfo::has_revert);
                let w = if staged {
                    Write::SendFromRevert { session: id.clone(), prompt }
                } else {
                    Write::Send { session: id.clone(), prompt }
                };
                if !self.write(w) {
                    return;
                }
                if let Some(model) = switched {
                    self.composer_ext.pickers.note_switched(&id, model);
                }
                if staged {
                    self.commit_staged_revert(&id);
                }
            }
            Route::Draft(_) if self.live() => {
                if !self.write(Write::Start { directory: self.draft_dir().to_owned(), prompt }) {
                    return;
                }
                *self.diag.status = t!("rune.composer.starting").into();
            }
            _ => {
                crate::status_toast::say(self, t!("rune.composer.openSession"), "");
                return;
            }
        }
        if session_view::TimelineHost::smooth_timeline(self) {
            tx.animated();
            tx.motion(opencode_ui::roll::SLIDE);
            tx.follow_edge();
        } else {
            tx.instant();
        }
        let sub_sid = self.active_session_id().map(str::to_owned);
        let sub_dir = self.composer_directory();
        let sub_mode = if alternate { "alternate" } else { "default" };
        crate::plugin_host::composer_submitted(self, sub_sid, sub_dir, sub_mode);
        self.composer.clear();
        let files = std::mem::take(&mut self.composer_ext.attach.files);
        if self.fixture_run.stage.is_some() {
            if !target.is_empty() {
                self.cancel_pending_draft_blobs(&target);
            }
        } else {
            let server = crate::servers::runtime::active(self).clone();
            self.push_pending_exec(req_id, PendingExec { server, target, draft, files, shell: false });
        }
    }

    /// Sends shell mode's command: now, in the open session, never queued. Holds the shell draft
    /// in [`PendingExec`] until server confirmation so auth/network failures restore it cleanly.
    pub fn submit_shell(&mut self, alternate: bool, tx: &mut Tx) {
        let command = self.composer.text.trim().to_owned();
        if command.is_empty() {
            return;
        }
        let Route::Session { id, .. } = (*self.route).clone() else {
            crate::status_toast::say(self, t!("rune.composer.shell.needsSession"), t!("rune.composer.shell.needsSession.description"));
            return;
        };
        if alternate && self.busy(&id) {
            crate::status_toast::say(self, t!("rune.composer.shell.noQueue"), t!("rune.composer.shell.noQueue.description"));
            return;
        }
        if matches!(*self.source, Source::Fixture) {
            crate::status_toast::say(self, t!("rune.composer.shell.needsServer"), t!("rune.composer.needServer.description"));
            return;
        }
        let req_id = opencode_kit::client::message_id();
        let draft = crate::prompt_history::Entry::of(&self.composer);
        let target = id.clone();
        let w = Write::Shell { session: id, id: Some(req_id.clone()), command };
        if self.write(w) {
            if session_view::TimelineHost::smooth_timeline(self) {
                tx.animated();
                tx.motion(opencode_ui::roll::SLIDE);
                tx.follow_edge();
            } else {
                tx.instant();
            }
            if self.fixture_run.stage.is_none() {
                let server = crate::servers::runtime::active(self).clone();
                self.push_pending_exec(req_id, PendingExec { server, target, draft, files: Vec::new(), shell: true });
            }
            self.composer.clear();
            self.exit_shell();
        }
    }

    /// Server confirmed an in-flight `/command` or `!shell` request: settle and drop its
    /// [`PendingExec`] snapshot without touching any newly staged composer files or blobs.
    pub(crate) fn confirm_pending_exec(&mut self, id: &str) -> bool {
        self.take_pending_exec(id).is_some()
    }

    /// Server refused or failed an in-flight `/command` or `!shell` request: restore draft text,
    /// shell mode, and inline attachments ONLY to the owning draft when it is still empty; if the
    /// user has already started a new draft, leave it untouched and keep the failed entry in
    /// prompt recall history so it remains accessible.
    pub(crate) fn fail_pending_exec(&mut self, id: &str, error: &opencode_kit::wire_error::WireError) -> bool {
        let Some(exec) = self.take_pending_exec(id) else {
            return false;
        };
        crate::status_toast::from_wire(self, error.clone());
        if exec.target.is_empty() {
            return true;
        }
        let is_draft = exec.target.starts_with("draft_");
        let same_srv = |other: &opencode_kit::servers::ServerKey| {
            crate::servers::runtime::same_peer_key(other, &exec.server)
        };
        let draft_tab_ok = !self.tabs.iter().any(|t| t.is_draft() && t.id == exec.target && !same_srv(&t.server));
        let (shown_key_matches, shown_srv_matches) = {
            let r = self.kernel.slots.get(&crate::restore::RESTORE);
            let draft_owner_ok = draft_tab_ok && r.draft_owner(&exec.target).is_none_or(same_srv);
            match r.shown.as_deref() {
                Some(shown) if shown == exec.target.as_str() => {
                    let srv_ok = match r.shown_server() {
                        Some(sv) => same_srv(sv) && (!is_draft || draft_owner_ok),
                        None if is_draft => draft_owner_ok,
                        None => matches!(
                            &*self.route,
                            Route::Session { server: route_srv, id }
                                if *id == exec.target && same_srv(route_srv)
                        ),
                    };
                    (true, srv_ok)
                }
                Some(_) => (false, false),
                None => match &*self.route {
                    Route::Session { server: route_srv, id } if *id == exec.target => (true, same_srv(route_srv)),
                    Route::Draft(id) if *id == exec.target => (true, draft_owner_ok),
                    _ => (false, false),
                },
            }
        };
        let mut restored = false;
        if shown_key_matches && shown_srv_matches {
            let composer_empty = self.composer.text.is_empty()
                && !self.composer_ext.attach.any()
                && !self.kernel.slots.get(&crate::restore::RESTORE).has_any_draft_blobs(&exec.target)
                && !self.kernel.slots.get(&crate::quote::QUOTE).any()
                && self.kernel.slots.get(&crate::queue::QUEUE_OPS).edit_any(&exec.target).is_none();
            if composer_empty {
                if exec.shell {
                    self.composer_mode(Event::Shell);
                }
                let caret = exec.draft.text.len();
                exec.draft.put(&mut self.composer, caret);
                for file in exec.files {
                    self.composer_ext.attach.add(file);
                }
                restored = true;
            }
        } else if !shown_key_matches {
            let draft_open = !is_draft
                || (draft_tab_ok
                    && self.tabs.iter().any(|t| t.is_draft() && t.id == exec.target && same_srv(&t.server)));
            let can_park = draft_open
                && {
                    let r = self.kernel.slots.get(&crate::restore::RESTORE);
                    let owner_ok = match r.draft_owner(&exec.target) {
                        Some(owner) => same_srv(owner),
                        None => {
                            !self
                                .tabs
                                .iter()
                                .any(|t| t.is_draft() == is_draft && t.id == exec.target && !same_srv(&t.server))
                                && !matches!(
                                    &*self.route,
                                    Route::Session { server: route_srv, id }
                                        if !is_draft && *id == exec.target && !same_srv(route_srv)
                                )
                        }
                    };
                    owner_ok
                        && r.drafts.get(&exec.target).is_none_or(crate::restore::DraftText::is_empty)
                        && r.parked.get(&exec.target).is_none_or(crate::restore::Parked::is_empty)
                        && !r.has_any_draft_blobs(&exec.target)
                }
                && self.kernel.slots.get(&crate::queue::QUEUE_OPS).edit_any(&exec.target).is_none();
            if can_park {
                if exec.shell {
                    self.kernel.slots.get_mut(&ADD_MENU).park(exec.target.clone(), Mode::Shell);
                }
                let caret = exec.draft.text.len();
                let parked = crate::restore::Parked::from_parts(
                    exec.draft.pills.clone(),
                    Some(caret),
                    exec.files,
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                );
                if !is_draft {
                    self.kernel
                        .slots
                        .get_mut(&crate::restore::RESTORE)
                        .set_draft_owner(exec.target.clone(), exec.server);
                }
                self.park_draft(exec.target, exec.draft.text.clone(), parked);
                restored = true;
            }
        }
        if restored {
            self.kernel.slots.get_mut(&crate::prompt_history::PROMPTS).remove(&exec.draft, exec.shell);
        }
        true
    }
}

/// The + button at the start of the toolbar: `icon-button-v2` ghost-muted at size large
/// (`editor.tsx:977-987`, `icon-button.css:36-39,115-142`), pressed with its icon in
/// `icon-icon-base` while the menu is open. Shell mode fades it out with the pickers
/// ([`shell_hidden`]). The pickers start 4 after it (`ms-1`): the toolbar's 2 pt gap and its
/// own 2.
pub fn trigger(s: &App, p: &Pal) -> El {
    let open = s.kernel.slots.get(&ADD_MENU).open();
    let mut b = el()
        .key("add")
        .role("button")
        .label_static(t!("ui.promptInput.add"))
        .has_popup(rune::HasPopup::Menu)
        .expanded(open)
        .size(28.0, 28.0)
        .mr(2.0)
        .radius(6.0)
        .center()
        .focus_inset(p)
        .hover_motion(session_view::style::INSTANT, session_view::style::INSTANT)
        .child(icon(&ic::PLUS, 16.0).color(if open { p.icon } else { p.icon_muted }))
        .on_press(|s: &mut App, tx: &mut Tx| {
            if s.kernel.slots.get(&ADD_MENU).open() { s.close_add_menu(Close::Outside, tx) } else { s.open_add_menu(tx) }
            crate::popover::motion::toggled(&s.diag.knobs, tx, s.kernel.slots.get(&ADD_MENU).open());
        });
    if crate::popup::PRESS_ON_DOWN {
        b = b.press_on_down();
    }
    if open {
        b = b.fill(p.pressed);
    } else {
        // Tooltip hides while menu is open (`editor.tsx:1011`).
        b = b
            .help(t!("ui.promptInput.add"))
            .help_keys(crate::keymap::Bind::Attach.keycaps())
            .help_above()
            .hover(p.hover)
            .press(p.pressed);
    }
    shell_hidden(s, b)
}

/// The + button and the pickers in shell mode: still in their places, faded out over 200 ms
/// and out of reach of the pointer, Tab and assistive technology (`editor.tsx:178-182`,
/// `aria-hidden` and `inert` at 426-460).
pub fn shell_hidden(s: &App, el: El) -> El {
    let el = el.opacity_motion(rune::Anim::new(rune::Curve::tween(0.2, rune::Easing::EASE)));
    if s.kernel.slots.get(&ADD_MENU).shell() { el.opacity(0.0).inert().a11y_hidden() } else { el.opacity(1.0) }
}

/// "Exit Esc" before Send in shell mode (`editor.tsx:499-516`): `button-v2` ghost-faint at size
/// small (`button.css:46-50,304-326`), 24 tall, 6 in and the word 6 from the keys, 4 pt
/// corners, 12 before Send (`me-3`: the toolbar's 2 pt gap and 10), its ring 2 inside
/// (`editor.css:70-73`). The keys show only in a window at least 640 wide (`hidden sm:block`).
/// It goes back to prompts and the caret to the composer.
pub fn exit_shell_button(p: &Pal, wide: bool) -> El {
    let word = text(t!("ui.promptInput.exitShell")).font(crate::view::UI_MED).color(p.faint);
    row()
        .key("exit-shell")
        .role("button")
        .label_static(t!("ui.promptInput.exitShell"))
        .h(24.0)
        .px(6.0)
        .mr(10.0)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        // It shows and goes at once with all it holds, as Desktop's `<Show>` does.
        .transition(rune::Transition::none())
        .instant_changes()
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.exit_shell();
            if crate::auto_focus_composer(tx) {
                s.composer.focused = true;
            }
        })
        .child(word)
        .children(wide.then(|| opencode_ui::keycap::chord(p, [t!("common.key.esc")], opencode_ui::keycap::Size::Sm, opencode_ui::keycap::Tone::Row)))
}

/// The menu over the + button, and the scrim that closes it as siblings so the anchored menu
/// keeps its overlay paint rank above composer suggestion popovers (`update_layer_paint_order`).
pub fn menu(s: &App, p: &Pal) -> Option<[El; 2]> {
    if !s.kernel.slots.get(&ADD_MENU).open() {
        return None;
    }
    let plugin_add = crate::plugin_host::commands::composer_add_menu_items(s);
    let active_plugin = s.kernel.slots.get(&ADD_MENU).active_plugin.as_deref().filter(|&pk| plugin_add.iter().any(|(k, _, en, _)| *en && k.as_str() == pk));
    // `menu-v2-content` (`menu.css:6-21`): layer 1, 2 pt inset, 6 pt corners, floating elevation.
    // `on_key` runs before `focus_key` so `web_focus` Enter does not hit the backdrop-guard `on_press`.
    let mut menu = col()
        .key("add-menu").role("menu").label_static(t!("ui.common.add"))
        .focusable(true).tab_index(-1).no_focus_ring()
        .above("add", 6.0).min_w(180.0).padding(2.0).radius(6.0).fill(p.layer1).elevate(p.floating)
        .transition(crate::popover::motion::transition(&s.diag.knobs, rune::Side::Top, rune::Align::Start))
        .instant_changes().on_key(App::add_key).on_press(|_: &mut App| {});
    if let Some(pk) = active_plugin {
        menu = menu.active_descendant(format!("add-plugin-{pk}"));
    } else if let Some(active) = s.kernel.slots.get(&ADD_MENU).active() {
        menu = menu.active_descendant(format!("add-{}", active.key()));
    }
    for item in Item::visible(crate::session::meta::flags::env_secrets_for_composer(s)) {
        if item == Item::Commands {
            menu = menu.child(rune::hairline(p.border_muted).key("add-separator").my(4.0).mx(-2.0));
        }
        let active = active_plugin.is_none() && s.kernel.slots.get(&ADD_MENU).active() == Some(item);
        menu = menu.child(
            with_prefixed_key("add-", item.key(), |k| row().key(k)).role("menuitem").label(item.label())
                .h(28.0).w_full().pl(12.0).pr(6.0).gap(8.0).center_y().radius(4.0)
                .fill(if active { p.hover } else { Color::TRANSPARENT }).press(p.pressed)
                .on_hover_change(move |s: &mut App, inside, tx: &mut Tx| {
                    if inside && s.kernel.slots.get(&ADD_MENU).open() { tx.instant(); s.add_menu(MenuEvent::Lit(item), tx); }
                })
                .on_press(move |s: &mut App, tx: &mut Tx| s.choose_add(item, tx))
                .child(text(item.label()).font(UI).color(p.text)).child(spacer())
                .children({
                    let caps = item.keycaps();
                    (!caps.is_empty()).then(|| {
                        let tone = if active { opencode_ui::keycap::Tone::Selected } else { opencode_ui::keycap::Tone::Row };
                        opencode_ui::keycap::chord(p, caps, opencode_ui::keycap::Size::Md, tone).key("shortcut")
                    })
                }),
        );
    }
    if !plugin_add.is_empty() {
        menu = menu.child(rune::hairline(p.border_muted).key("add-plugin-sep").my(4.0).mx(-2.0));
        for (pkey, title, enabled, glyph) in plugin_add {
            let p_active = active_plugin == Some(pkey.as_str());
            let mut r = with_prefixed_key("add-plugin-", &pkey, |k| row().key(k)).role("menuitem").label(title.clone()).disabled(!enabled)
                .h(28.0).w_full().pl(12.0).pr(6.0).gap(8.0).center_y().radius(4.0)
                .fill(if p_active { p.hover } else { Color::TRANSPARENT });
            if enabled {
                let (pkey_hover, pkey_run) = (pkey.clone(), pkey.clone());
                r = r.hover(p.hover).press(p.pressed)
                    .on_hover_change(move |s: &mut App, inside, tx: &mut Tx| {
                        if inside {
                            let sl: &mut AddMenu = &mut *s.kernel.slots.get_mut(&ADD_MENU);
                            if let Menu::Open { active, .. } = &mut sl.menu { tx.instant(); *active = None; sl.active_plugin = Some(pkey_hover.clone()); }
                        }
                    })
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        tx.instant();
                        s.close_add_menu(Close::Picked, tx);
                        crate::plugin_host::run_menu_item(s, &pkey_run, "", tx);
                    });
            } else {
                r = r.layer_opacity(0.5);
            }
            if let Some(g) = glyph {
                r = r.child(icon(g, 16.0).color(p.icon_muted));
            }
            r = r.child(text(title).font(UI).color(if enabled { p.text } else { p.faint }).truncate().grow(1.0).shrink().min_w(0.0));
            menu = menu.child(r);
        }
    }
    let scrim = el().key("add-dismiss").a11y_hidden()
        .transition(rune::Transition::none())
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .focusable(false)
        .on_press(|s: &mut App, tx: &mut Tx| {
            tx.instant();
            s.close_add_menu(Close::Outside, tx);
        });
    let scrim = if crate::popup::PRESS_ON_DOWN { scrim.press_on_down() } else { scrim };
    Some([scrim, menu])
}

