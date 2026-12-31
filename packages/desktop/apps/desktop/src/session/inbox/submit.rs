//! The composer's submit, as far as Rune's needs a lifecycle (`composer/machine.ts`
//! `ComposerSubmitState`): a send pressed while a session opens or a fresh draft's choices
//! load is held rather than dropped. A change of draft or destination cancels the send.

use std::cell::Cell;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::servers::ServerKey;
use rune::{Tx, WakeKey};
use rune::machine::{Attempt, Effects, Seq};

use crate::connect::ConnectHost;
use crate::connect::picker_reads::DraftChoices;
use crate::send::SubmitMode;
use crate::{App, Route};

/// Non-text composer payload snapshot used to cancel a held submit if attachments, quotes,
/// or shell mode changed while waiting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ComposerStamp {
    attach_files_len: usize,
    attach_paths_len: usize,
    context_len: usize,
    attachments_hash: u64,
    quote_hash: u64,
    shell_mode: bool,
}

impl ComposerStamp {
    pub(crate) fn of(s: &App) -> Self {
        let attach = rune::Tracked::untracked(s.composer_ext.attach.queue_tracked());
        let mut ah = DefaultHasher::new();
        attach.files.len().hash(&mut ah);
        for file in &attach.files {
            (&file.name, &file.mime, &file.media, file.bytes.len(), file.bytes.as_ptr()).hash(&mut ah);
        }
        attach.paths.len().hash(&mut ah);
        for path in &attach.paths {
            (&path.name, &path.mime, &path.path).hash(&mut ah);
        }
        attach.context.hash(&mut ah);

        let mut qh = DefaultHasher::new();
        if let Some(quotes) = s.kernel.slots.try_untracked(&crate::quote::QUOTE) {
            let snapshot = quotes.quotes();
            snapshot.len().hash(&mut qh);
            for (item, comment) in quotes.items.iter().zip(&snapshot) {
                item.key.hash(&mut qh);
                comment.json().hash(&mut qh);
            }
        }

        let shell_mode = s
            .kernel
            .slots
            .try_untracked(&crate::add_menu::ADD_MENU)
            .is_some_and(|m| m.shell());

        Self {
            attach_files_len: attach.files.len(),
            attach_paths_len: attach.paths.len(),
            context_len: attach.context.len(),
            attachments_hash: ah.finish(),
            quote_hash: qh.finish(),
            shell_mode,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Idle,
    /// Enter (or ⌘⏎ / Alt+⏎) on `draft` in `route`'s composer while it opened.
    Held { attempt: Attempt, mode: SubmitMode, draft: String, route: Route, stamp: ComposerStamp },
    /// A draft tab can change folder or server without changing its route.
    Catalog { mode: SubmitMode, draft: String, route: Route, server: ServerKey, directory: String, deadline: f64, stamp: ComposerStamp },
    /// A leading-`/` submit waiting for `GET /api/command` so typed server commands are not sent
    /// as plain prompt text before the command catalog loads or after a failed prefetch.
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    Commands { mode: SubmitMode, draft: String, route: Route, server: ServerKey, directory: String, deadline: f64, stamp: ComposerStamp },
}

/// Unique even ASCII `WakeKey` (`b"inb_sub0"`, LSB `0`) for deferred draft-catalog submit watchdogs.
const INBOX_SUBMIT_WAKE_KEY: WakeKey = WakeKey::new(0x696e_625f_7375_6230);

#[derive(Default)]
pub struct Submit {
    pub state: State,
    seq: Seq,
    /// Bits of the logical-clock deadline currently armed under [`INBOX_SUBMIT_WAKE_KEY`].
    wake_due: Cell<Option<u64>>,
}

fn cancel_wake(s: &App, tx: &mut Tx) {
    if rune::Tracked::untracked(&s.queue.submit).wake_due.take().is_some() {
        tx.cancel_wake(INBOX_SUBMIT_WAKE_KEY);
    }
}

/// Reconciles the window's single held-submit watchdog against the active catalog/command deadline
/// without pushing back an earlier submission's deadline when a duplicate hold is ignored.
fn sync_wake(s: &App, tx: &mut Tx) {
    let submit = rune::Tracked::untracked(&s.queue.submit);
    let deadline = match &submit.state {
        State::Catalog { deadline, .. } => *deadline,
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        State::Commands { deadline, .. } => *deadline,
        _ => {
            cancel_wake(s, tx);
            return;
        }
    };
    if !deadline.is_finite() {
        cancel_wake(s, tx);
        return;
    }
    let (bits, clock) = (deadline.to_bits(), tx.clock());
    if submit.wake_due.get() == Some(bits) && clock.is_finite() && clock < deadline {
        return;
    }
    submit.wake_due.set(Some(bits));
    tx.wake_at_key(INBOX_SUBMIT_WAKE_KEY, deadline);
}

pub enum Event<'a> {
    Pressed { mode: SubmitMode, draft: String, route: Route, stamp: ComposerStamp },
    WaitingForCatalog { mode: SubmitMode, server: ServerKey, directory: String, draft: String, route: Route, deadline: f64, stamp: ComposerStamp },
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    WaitingForCommands { mode: SubmitMode, server: ServerKey, directory: String, draft: String, route: Route, deadline: f64, stamp: ComposerStamp },
    Cancel,
    /// What the window shows now, after a frame: the draft, the route, its composer stamp, and
    /// whether the session still opens.
    Settled { draft: &'a str, route: &'a Route, stamp: ComposerStamp, opening: bool },
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    Submit { mode: SubmitMode },
}

impl Submit {
    pub fn step(&mut self, event: Event<'_>) -> Effects<Effect> {
        match (&self.state, event) {
            (State::Idle, Event::Pressed { mode, draft, route, stamp }) => {
                self.state = State::Held { attempt: self.seq.next(), mode, draft, route, stamp };
                Effects::none()
            }
            (State::Idle, Event::WaitingForCatalog { mode, draft, route, server, directory, deadline, stamp }) => {
                self.state = State::Catalog { mode, draft, route, server, directory, deadline, stamp };
                Effects::none()
            }
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            (State::Idle, Event::WaitingForCommands { mode, draft, route, server, directory, deadline, stamp }) => {
                self.state = State::Commands { mode, draft, route, server, directory, deadline, stamp };
                Effects::none()
            }
            (_, Event::Cancel) => {
                self.state = State::Idle;
                Effects::none()
            }
            (
                State::Held { mode, draft, route, stamp, .. }
                | State::Catalog { mode, draft, route, stamp, .. },
                Event::Settled { draft: now, route: at, stamp: now_stamp, opening },
            ) => {
                if draft != now || route != at || *stamp != now_stamp {
                    self.state = State::Idle;
                    return Effects::none();
                }
                if opening {
                    return Effects::none();
                }
                let mode = *mode;
                self.state = State::Idle;
                Effects::one(Effect::Submit { mode })
            }
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            (
                State::Commands { mode, draft, route, stamp, .. },
                Event::Settled { draft: now, route: at, stamp: now_stamp, opening },
            ) => {
                if draft != now || route != at || *stamp != now_stamp {
                    self.state = State::Idle;
                    return Effects::none();
                }
                if opening {
                    return Effects::none();
                }
                let mode = *mode;
                self.state = State::Idle;
                Effects::one(Effect::Submit { mode })
            }
            _ => Effects::none(),
        }
    }
}

impl App {
    pub(crate) fn hold_for_catalog(&mut self, mode: SubmitMode, tx: &mut Tx) {
        // Network retries can run indefinitely. Never send an old draft on a later reconnect.
        const LIMIT: std::time::Duration = std::time::Duration::from_secs(2);
        let event = Event::WaitingForCatalog {
            mode,
            deadline: *self.clock + LIMIT.as_secs_f64(),
            draft: self.composer.text.clone(),
            route: (*self.route).clone(),
            directory: self.draft_dir().to_owned(),
            server: crate::servers::runtime::active(self).clone(),
            stamp: ComposerStamp::of(self),
        };
        self.queue.submit.step(event);
        sync_wake(self, tx);
    }

    /// Holds a leading-`/` submit while `GET /api/command` is in flight for the active composer.
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub(crate) fn hold_for_commands(&mut self, mode: SubmitMode, tx: &mut Tx) {
        // Matches `get_ready_json_with`'s 15 s timeout (and covers startup 503 backoff).
        const LIMIT: std::time::Duration = std::time::Duration::from_secs(15);
        let event = Event::WaitingForCommands {
            mode,
            deadline: *self.clock + LIMIT.as_secs_f64(),
            draft: self.composer.text.clone(),
            route: (*self.route).clone(),
            directory: self.composer_directory(),
            server: crate::servers::runtime::active(self).clone(),
            stamp: ComposerStamp::of(self),
        };
        self.queue.submit.step(event);
        sync_wake(self, tx);
    }

    /// Holds a send pressed while the session opens. True when it was held.
    pub(crate) fn hold_submit(&mut self, mode: SubmitMode) -> bool {
        if self.opening.is_none() {
            return false;
        }
        let event = Event::Pressed {
            mode,
            draft: self.composer.text.clone(),
            route: (*self.route).clone(),
            stamp: ComposerStamp::of(self),
        };
        self.queue.submit.step(event);
        true
    }
}

pub(crate) fn choices_failed(s: &mut App) {
    crate::status_toast::say(s, opencode_i18n::t!("rune.send.failed"), opencode_i18n::t!("rune.send.choicesFailed"));
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
fn poll_commands_hold(s: &mut App, current_stamp: ComposerStamp, tx: &mut Tx) -> Option<bool> {
    let (valid, server, directory, deadline) = match &rune::Tracked::untracked(&s.queue.submit).state {
        State::Commands { server, directory, route, draft, deadline, stamp, .. } => {
            let valid = server == crate::servers::runtime::active(s)
                && *directory == s.composer_directory()
                && route == rune::Tracked::untracked(&s.route)
                && draft == &rune::Tracked::untracked(&s.composer).text
                && *stamp == current_stamp;
            (valid, server.clone(), directory.clone(), *deadline)
        }
        _ => return None,
    };
    if !valid {
        s.queue.submit.step(Event::Cancel);
        cancel_wake(s, tx);
        return Some(false);
    }
    // `tick.submit` runs before `DERIVE_COMPOSER`, so drain a landed `/api/command` answer here
    // (including failures, which do not otherwise request a follow-up redraw).
    let _ = s.poll_commands_for_submit(tx);
    let (loaded, pending) = {
        let slash = crate::slash::SlashHost::slash(s);
        match slash.command_read(&server, &directory) {
            crate::slash::CommandRead::Loaded(_) => (true, false),
            crate::slash::CommandRead::Pending => (false, slash.has_pending_fetch()),
            crate::slash::CommandRead::Failed => (false, false),
        }
    };
    if loaded {
        if rune::Tracked::untracked(&s.opening).is_some() {
            sync_wake(s, tx);
            return Some(false);
        }
        return None;
    }
    if !pending || *s.clock >= deadline || !s.server_connected() {
        s.queue.submit.step(Event::Cancel);
        cancel_wake(s, tx);
        crate::status_toast::fail(s, opencode_i18n::t!("rune.send.failed"), opencode_i18n::t!("common.requestFailed"));
        return Some(true);
    }
    sync_wake(s, tx);
    Some(false)
}

/// Each frame: a held send goes through once the session has opened, or ends when its draft,
/// route, or composer payload changed. True when it went.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if rune::Tracked::untracked(&s.queue.submit).state == State::Idle {
        cancel_wake(s, tx);
        return false;
    }
    if crate::location_missing::replaces_composer(s) {
        s.queue.submit.step(Event::Cancel);
        cancel_wake(s, tx);
        return false;
    }
    let current_stamp = ComposerStamp::of(s);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    if let Some(done) = poll_commands_hold(s, current_stamp, tx) {
        return done;
    }
    match &rune::Tracked::untracked(&s.queue.submit).state {
        State::Idle => return false,
        State::Held { draft, route, stamp, .. } => {
            cancel_wake(s, tx);
            if draft == &rune::Tracked::untracked(&s.composer).text
                && route == rune::Tracked::untracked(&s.route)
                && *stamp == current_stamp
                && rune::Tracked::untracked(&s.opening).is_some()
            {
                return false;
            }
        }
        State::Catalog { server, directory, route, draft, deadline, stamp, .. } => {
            if !crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s))
                || directory != s.draft_dir()
                || route != rune::Tracked::untracked(&s.route)
                || draft != &rune::Tracked::untracked(&s.composer).text
                || *stamp != current_stamp
            {
                s.queue.submit.step(Event::Cancel);
                cancel_wake(s, tx);
                return false;
            }
            let choices = s.picker_reads().draft_choices(directory);
            if *s.clock >= *deadline || !s.server_connected() || choices == DraftChoices::Unavailable {
                s.queue.submit.step(Event::Cancel);
                cancel_wake(s, tx);
                choices_failed(s);
                return true;
            }
            if choices == DraftChoices::Loading || rune::Tracked::untracked(&s.opening).is_some() {
                sync_wake(s, tx);
                return false;
            }
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        State::Commands { .. } => {}
    }
    let event = Event::Settled { draft: &s.composer.text, route: &s.route, stamp: current_stamp, opening: s.opening.is_some() };
    let mut sent = false;
    for effect in s.queue.submit.step(event) {
        let Effect::Submit { mode } = effect;
        s.submit_mode_from(mode, crate::send::PromptOrigin::Deferred, tx);
        sent = true;
    }
    sync_wake(s, tx);
    sent
}
