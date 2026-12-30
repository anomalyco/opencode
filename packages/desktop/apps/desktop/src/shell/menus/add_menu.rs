//! The composer's + menu and what it opens, as in Desktop (`composer/editor/editor.tsx`
//! `ComposerEditorAddMenu`, `suggestions/machine.ts`, `composer/submit.ts`): ⌘U's file picker,
//! the `/` command popover, `@` context and `!` shell mode.
//!
//! A `/name` the server knows sends its arguments to `POST …/command`; shell mode sends the
//! composer's text to `POST …/shell` and can't wait in the queue.
//!
//! On split `wasm32` builds, open-popover layout, open-menu keyboard navigation, plugin item
//! assembly, `/command` and `!shell` submission, and `PendingExec` settlement/restore sit behind
//! `#[rune::split("add_menu")]` in [`split`].

// `deny` instead of `forbid`: `split` expands `#[rune::split]` with `#[allow(unsafe_code)]` under
// `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

mod pending;
mod split;

use std::collections::VecDeque;

pub(crate) use self::pending::ExecOrigin;
use self::pending::PendingExec;

use opencode_ui::focus::FocusExt;
use opencode_ui::virtual_key::with_prefixed_key;
use rustc_hash::FxHashMap;

use rune::{Color, El, Key, KeyEvent, Tx, col, el, icon, row, spacer, text};
use rune_theme_opencode::icons;
use session_view::composer::mode::{self, Effect, Event, Mode};

use opencode_kit::client::{Prompt, Write};
use opencode_kit::model::Delivery;

use crate::palette::{Elevate, Pal};
use crate::view::UI;
use crate::slash::Slash;
use crate::{App, Route, Source};
use opencode_i18n::t;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Attach,
    Commands,
    Context,
    Shell,
}

impl Item {
    pub const ALL: [Item; 4] = [Item::Attach, Item::Commands, Item::Context, Item::Shell];

    fn key(self) -> &'static str {
        match self {
            Item::Attach => "attach",
            Item::Commands => "commands",
            Item::Context => "context",
            Item::Shell => "shell",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Item::Attach => t!("ui.promptInput.attachments"),
            Item::Commands => t!("ui.promptInput.commands"),
            Item::Context => t!("ui.promptInput.context"),
            Item::Shell => t!("ui.promptInput.shell"),
        }
    }

    fn keycaps(self) -> Vec<String> {
        match self {
            Item::Attach => crate::keymap::Bind::Attach.keycaps(),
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

pub fn step_menu(menu: &mut Menu, event: MenuEvent) -> Option<MenuEffect> {
    match (*menu, event) {
        (Menu::Closed, MenuEvent::Opened { keyboard }) => {
            *menu = Menu::Open { active: keyboard.then(|| Item::ALL.first().copied()).flatten(), keyboard };
            None
        }
        (Menu::Open { keyboard, .. }, MenuEvent::Lit(item)) => {
            *menu = Menu::Open { active: Some(item), keyboard };
            None
        }
        (Menu::Open { active, keyboard }, MenuEvent::Step(d)) => {
            let n = Item::ALL.len() as i64;
            let at = active.and_then(|i| Item::ALL.iter().position(|x| *x == i)).map_or(if d > 0 { -1 } else { 0 }, |p| p as i64);
            *menu = Menu::Open { active: Some(Item::ALL[(at + d).rem_euclid(n) as usize]), keyboard };
            None
        }
        (Menu::Open { keyboard, .. }, MenuEvent::Closed(why)) => {
            *menu = Menu::Closed;
            (why == Close::Keys).then_some(MenuEffect::FocusTrigger { ring: keyboard })
        }
        _ => None,
    }
}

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
    /// Monotonic generation bumped on `park`, `swap_draft`, and popover-closing mode transitions so
    /// deferred split-chunk requests captured before the draft change never replay afterwards.
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pending_gen: u64,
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

    #[inline]
    fn bump_pending_gen(&mut self) {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            self.pending_gen = self.pending_gen.wrapping_add(1);
        }
    }

    /// Draft `key` keeps `mode` until it shows: the saved drafts at launch.
    pub fn park(&mut self, key: String, mode: Mode) {
        if mode == Mode::Shell { self.parked.insert(key, mode); } else { self.parked.remove(&key); }
        self.bump_pending_gen();
    }

    /// The composer moves from draft `from` to draft `to`: each keeps its own mode.
    pub fn swap_draft(&mut self, from: Option<&str>, to: Option<&str>) {
        if let Some(from) = from {
            if self.shell() { self.parked.insert(from.to_owned(), Mode::Shell); } else { self.parked.remove(from); }
        }
        let next = to.and_then(|k| self.parked.remove(k)).unwrap_or_default();
        mode::step(&mut self.mode, Event::Synced(next));
        self.bump_pending_gen();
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
        for (_, exec) in &self.pending_exec {
            total = total.saturating_add(exec.comments_bytes());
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
        split::add_menu(self, event, tx);
    }

    fn add_menu_impl(&mut self, event: MenuEvent, tx: &mut Tx) {
        let slot: &mut AddMenu = &mut *self.kernel.slots.get_mut(&ADD_MENU);
        slot.active_plugin = None;
        if let Some(MenuEffect::FocusTrigger { ring }) = step_menu(&mut slot.menu, event) {
            self.composer.focused = false;
            tx.focus("add", ring);
        }
    }

    pub fn open_add_menu(&mut self, tx: &mut Tx) {
        if self.kernel.slots.get(&ADD_MENU).shell() {
            return;
        }
        let keyboard = !(!tx.by_keys() && !tx.focus_visible() && tx.focused() == Some("add"));
        split::open_add_menu(self, keyboard, tx);
    }

    fn open_add_menu_impl(&mut self, keyboard: bool, tx: &mut Tx) {
        if self.kernel.slots.get(&ADD_MENU).shell() {
            return;
        }
        self.composer.focused = false;
        self.add_menu_impl(MenuEvent::Opened { keyboard }, tx);
        if self.kernel.slots.get(&ADD_MENU).open() { tx.focus_when_shown("add-menu", false); }
    }

    pub fn close_add_menu(&mut self, why: Close, tx: &mut Tx) {
        split::close_add_menu(self, why, tx);
    }

    fn close_add_menu_impl(&mut self, why: Close, tx: &mut Tx) {
        self.add_menu_impl(MenuEvent::Closed(why), tx);
    }

    pub fn choose_add(&mut self, item: Item, tx: &mut Tx) {
        crate::popover::motion::closing(&self.diag.knobs, tx);
        self.close_add_menu(Close::Picked, tx);
        match item {
            Item::Attach => self.pick_attachment(tx),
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
                Effect::ClosePopovers => {
                    {
                        let slot = self.kernel.slots.get_mut(&ADD_MENU);
                        slot.menu = Menu::Closed;
                        slot.bump_pending_gen();
                    }
                    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                    split::discard_pending_open(self);
                }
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
            return split::open_menu_key(self, active, ev, tx);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if crate::keys::is_bare_escape(ev, tx) && split::cancel_on_escape(self, tx) {
            return true;
        }
        if !crate::keys::is_bare_escape(ev, tx)
            && crate::keymap::Bind::Attach.matches_tx(ev, tx)
            && self.has_composer()
        {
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

    fn open_menu_key_impl(&mut self, active: Option<Item>, ev: &KeyEvent, tx: &mut Tx) -> bool {
        match ev.key {
            Key::Escape => {
                crate::popover::motion::closing(&self.diag.knobs, tx);
                self.close_add_menu(Close::Keys, tx);
            }
            Key::Down => self.move_add_active(Some(1), false),
            Key::Up => self.move_add_active(Some(-1), false),
            Key::Home | Key::End => self.move_add_active(None, ev.key == Key::End),
            Key::Enter => {
                if let Some(pkey) = self.kernel.slots.get_mut(&ADD_MENU).active_plugin.take() {
                    if crate::plugin_host::commands::composer_add_menu_items(self).iter().any(|(k, _, en, _)| *en && k == &pkey) {
                        crate::popover::motion::closing(&self.diag.knobs, tx);
                        self.close_add_menu(Close::Picked, tx);
                        crate::plugin_host::run_menu_item(self, &pkey, "", tx);
                    }
                } else if let Some(item) = active {
                    self.choose_add(item, tx);
                }
            }
            _ => {}
        }
        true
    }

    fn move_add_active(&mut self, step: Option<i64>, end: bool) {
        let items = Item::ALL;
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

    /// Runs a `/command` prompt: in the open session (steered or queued while it works, by
    /// the server), or in a new one from a draft. Moves inline and path attachments, and the
    /// quotes `prompt` carries, into [`PendingExec`] immediately on send so they never leak into
    /// subsequent prompts and restore cleanly if the server rejects or fails the command.
    ///
    /// Returns the request id it went out (or waits for its split chunk) under; `None` when it
    /// couldn't go.
    pub(crate) fn send_command(&mut self, mut prompt: Prompt, origin: ExecOrigin, alternate: bool, tx: &mut Tx) -> Option<String> {
        prompt.id.get_or_insert_with(opencode_kit::client::message_id);
        split::send_command(self, prompt, origin, alternate, tx)
    }

    fn send_command_impl(&mut self, mut prompt: Prompt, origin: ExecOrigin, alternate: bool, tx: &mut Tx) -> Option<String> {
        let req_id = prompt.id.get_or_insert_with(opencode_kit::client::message_id).clone();
        let target = crate::restore::draft_key(&self.route).unwrap_or_default();
        let had_comments = !prompt.comments.is_empty();
        let draft = if origin == ExecOrigin::Comment {
            crate::prompt_history::Entry::default()
        } else {
            crate::prompt_history::Entry::of(&self.composer)
        };
        match (*self.route).clone() {
            Route::Session { .. } if matches!(*self.source, Source::Fixture) => {
                crate::status_toast::say(self, t!("rune.composer.commandsNeedServer"), t!("rune.composer.needServer.description"));
                return None;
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
                    return None;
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
                    return None;
                }
                *self.diag.status = t!("rune.composer.starting").into();
            }
            _ => {
                crate::status_toast::say(self, t!("rune.composer.openSession"), "");
                return None;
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
        let server = crate::servers::runtime::active(self).clone();
        let mut exec = PendingExec::new(server, target, draft, origin);
        // A comment's command leaves the composer alone: replayed after its split chunk loads,
        // the composer holds the user's own draft again.
        if origin != ExecOrigin::Comment {
            self.composer.clear();
            exec.files = std::mem::take(&mut self.composer_ext.attach.files);
            exec.paths = std::mem::take(&mut self.composer_ext.attach.paths);
            if had_comments {
                exec.quotes = self.kernel.slots.get_mut(&crate::quote::QUOTE).take();
                exec.line_comments = self.take_line_comments();
            }
            if self.fixture_run.stage.is_some() && !exec.target.is_empty() {
                self.cancel_pending_draft_blobs(&exec.target);
            }
        }
        if self.fixture_run.stage.is_none() {
            self.push_pending_exec(req_id.clone(), exec);
        }
        Some(req_id)
    }

    /// Sends shell mode's command: now, in the open session, never queued. Holds the shell draft
    /// in [`PendingExec`] until server confirmation so auth/network failures restore it cleanly.
    pub fn submit_shell(&mut self, alternate: bool, tx: &mut Tx) {
        if self.composer.text.trim().is_empty() {
            return;
        }
        split::submit_shell(self, alternate, tx);
    }

    fn submit_shell_impl(&mut self, alternate: bool, tx: &mut Tx) {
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
                self.push_pending_exec(req_id, PendingExec::new(server, target, draft, ExecOrigin::Shell));
            }
            self.composer.clear();
            self.exit_shell();
        }
    }

}

/// The + button at the start of the toolbar: `icon-button-v2` ghost-muted at size large
/// (`editor.tsx:977-987`, `icon-button.css:36-39,115-142`), pressed with its icon in
/// `icon-icon-base` while the menu is open. Shell mode fades it out with the pickers
/// ([`shell_hidden`]). The pickers start 4 after it (`ms-1`): the toolbar's 2 pt gap and its
/// own 2.
pub fn trigger(s: &App, p: &Pal) -> El {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    split::observe_trigger(s);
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
        .child(icon(&icons::PLUS, 16.0).color(if open { p.icon } else { p.icon_muted }))
        .on_press(|s: &mut App, tx: &mut Tx| {
            if s.kernel.slots.get(&ADD_MENU).open() { s.close_add_menu(Close::Outside, tx) } else { s.open_add_menu(tx) }
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            if split::has_pending_open(s) {
                return;
            }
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
    split::menu(s, p)
}

fn menu_impl(s: &App, p: &Pal) -> Option<[El; 2]> {
    if !s.kernel.slots.get(&ADD_MENU).open() {
        return None;
    }
    let plugin_add = crate::plugin_host::commands::composer_add_menu_items(s);
    let active_plugin = s.kernel.slots.get(&ADD_MENU).active_plugin.as_deref().filter(|&pk| plugin_add.iter().any(|(k, _, en, _)| *en && k.as_str() == pk));
    // `menu-v2-content` (`menu.css:6-21`): layer 1, 2 pt inset, 6 pt corners, floating elevation.
    // `on_key` runs before `focus_key` so `web_focus` Enter does not hit the backdrop-guard `on_press`.
    let base_menu = col()
        .key("add-menu").role("menu").label_static(t!("ui.common.add"))
        .focusable(true).tab_index(-1).no_focus_ring()
        .above("add", 6.0).min_w(180.0).padding(2.0).radius(6.0);
    let mut menu = (if opencode_ui::glass::is_active() {
        opencode_ui::glass::apply_menu(base_menu)
    } else {
        base_menu.fill(p.layer1).elevate(p.floating)
    })
        .transition(crate::popover::motion::transition(&s.diag.knobs, rune::Side::Top, rune::Align::Start))
        .instant_changes().on_key(App::add_key).on_press(|_: &mut App| {});
    if let Some(pk) = active_plugin {
        menu = menu.active_descendant(format!("add-plugin-{pk}"));
    } else if let Some(active) = s.kernel.slots.get(&ADD_MENU).active() {
        menu = menu.active_descendant(format!("add-{}", active.key()));
    }
    for item in Item::ALL {
        if item == Item::Commands {
            menu = menu.child(rune::hairline(p.border_muted).key("add-separator").my(4.0).mx(-2.0));
        }
        let active = active_plugin.is_none() && s.kernel.slots.get(&ADD_MENU).active() == Some(item);
        menu = menu.child(
            with_prefixed_key("add-", item.key(), |k| row().key(k)).role("menuitem").label(item.label())
                .h(28.0).w_full().pl(12.0).pr(6.0).gap(8.0).center_y().radius(4.0)
                .fill(if active { p.hover } else { Color::TRANSPARENT }).press(p.pressed)
                .on_hover_change(move |s: &mut App, inside, tx: &mut Tx| {
                    if inside && s.kernel.slots.get(&ADD_MENU).open() { tx.color_motion(rune::Spring::NONE); s.add_menu(MenuEvent::Lit(item), tx); }
                })
                .on_press(move |s: &mut App, tx: &mut Tx| s.choose_add(item, tx))
                .child(text(item.label()).font(UI).color(p.text)).child(spacer())
                .child({
                    let tone = if active { opencode_ui::keycap::Tone::Selected } else { opencode_ui::keycap::Tone::Row };
                    opencode_ui::keycap::chord(p, item.keycaps(), opencode_ui::keycap::Size::Md, tone).key("shortcut")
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
                r = r.press(p.pressed)
                    .on_hover_change(move |s: &mut App, inside, tx: &mut Tx| {
                        if inside {
                            let sl: &mut AddMenu = &mut *s.kernel.slots.get_mut(&ADD_MENU);
                            if let Menu::Open { active, .. } = &mut sl.menu { tx.color_motion(rune::Spring::NONE); *active = None; sl.active_plugin = Some(pkey_hover.clone()); }
                        }
                    })
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        crate::popover::motion::closing(&s.diag.knobs, tx);
                        s.close_add_menu(Close::Picked, tx);
                        crate::plugin_host::run_menu_item(s, &pkey_run, "", tx);
                    });
            } else {
                r = r.layer_opacity(0.5);
            }
            if let Some(g) = glyph {
                r = r.child(icon(g, 16.0).color(p.icon_muted));
            }
            r = r.child(text(title).font(UI).color(p.text).truncate().grow(1.0).shrink().min_w(0.0));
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
            crate::popover::motion::closing(&s.diag.knobs, tx);
            s.close_add_menu(Close::Outside, tx);
        });
    let scrim = if crate::popup::PRESS_ON_DOWN { scrim.press_on_down() } else { scrim };
    Some([scrim, menu])
}

