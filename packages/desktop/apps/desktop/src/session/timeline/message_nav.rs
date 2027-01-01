//! Desktop host adapter for `opencode-feature-history::message_nav` (`features/history`) and
//! kernel feature registration for `HistoryFeature`.

pub use opencode_feature_history::message_nav::{Cursor, JUMP_OVERLAY_ID, JumpState, MessageNav, Seek};

use std::rc::Rc;

use opencode_feature_history::message_nav::{MessageNavHost, jump};
use opencode_kernel::{CommandEntry, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::model::Transcript;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::Key;
use rune::{KeyEvent, LiveRegion, Tx};
use session_view::timeline::Projection;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::fork::split::PendingAction;
use crate::fork::split::{self, HISTORY_SPLIT, HistoryOverlay};
use crate::keymap::Bind;
use crate::pickers::PickerHost as _;
use crate::{App, Route, Source};

pub(crate) static MESSAGE_NAV: Slot<MessageNav> = Slot::new();
pub(crate) static JUMP: Slot<JumpState> = Slot::new();

pub(crate) fn displayed_session_id(s: &App) -> Option<&str> {
    let id = App::active_session_id(s)?;
    s.displayed_session(id)
}

pub(crate) fn before_jump_open_app(s: &mut App) -> bool {
    // Replacing an open or dispatching palette inherits its focus-return origin
    // (`packages/ui/src/context/dialog-machine.ts:5-8,166-181`,
    // `packages/app/src/session/commands/use-session-commands.tsx:286-292`).
    let restore = s.composer.focused || s.kernel.slots.get(&crate::switcher::SWITCHER).restore_composer();
    s.close_fork_dialog(false);
    s.close_picker(false);
    s.close_switcher(false);
    s.close_project_switcher(false);
    s.close_message_menu();
    s.composer.focused = false;
    restore
}

/// Jumps the timeline to prompt `prompt` when the split `history` chunk is loaded.
///
/// Returns `false` when unloaded on split `wasm32` so callers fall back synchronously to direct
/// row placement without pulling `history` into Frame 0.
pub fn jump_to(s: &mut App, sid: &str, prompt: &str, tx: &mut Tx) -> bool {
    split::ready_module(s).is_some_and(|m| (m.nav_jump_to)(s, sid, prompt, tx))
}

impl MessageNavHost for App {
    fn message_nav(&self) -> &MessageNav {
        self.kernel.slots.get(&MESSAGE_NAV)
    }

    fn message_nav_mut(&mut self) -> &mut MessageNav {
        self.kernel.slots.get_mut(&MESSAGE_NAV)
    }

    fn jump(&self) -> &JumpState {
        self.kernel.slots.get(&JUMP)
    }

    fn jump_mut(&mut self) -> &mut JumpState {
        self.kernel.slots.get_mut(&JUMP)
    }

    fn displayed_session_id(&self) -> Option<&str> {
        displayed_session_id(self)
    }

    fn is_session_open(&self, session: &str) -> bool {
        let Route::Session { server, id } = rune::Tracked::untracked(&self.route) else {
            return false;
        };
        if id.as_str() != session {
            return false;
        }
        !matches!(rune::Tracked::untracked(&self.source), Source::Live { .. })
            || crate::servers::runtime::same_peer_key(server, self.checkout.active_untracked())
    }

    fn transcript(&self, session: &str) -> Option<&Transcript> {
        self.transcripts.get(session)
    }

    fn transcript_summary_version(&self, session: &str) -> Option<u64> {
        Some(self.own_transcript_summary_version(session))
    }

    fn timeline_rows(&self, session: &str) -> Option<Rc<Projection>> {
        self.transcripts.get(session).map(|t| session_view::timeline::rows(self, t))
    }

    fn session_revert(&self, session: &str) -> Option<&str> {
        self.session(session).and_then(opencode_kit::model::SessionInfo::revert)
    }

    fn timeline_at_end(&self, session: &str) -> bool {
        self.timeline_fx.ends.at_end(session)
    }

    fn return_timeline_to_end(&mut self, session: &str) {
        session_view::jump::return_to_end(self, session);
    }

    fn timeline_scroll_offset(&self, session: &str) -> f32 {
        self.timeline_fx.ends.recall.scroll_offset(session).unwrap_or(0.0)
    }

    fn more_above(&self, session: &str) -> bool {
        session_view::TimelineHost::more_above(self, session)
    }

    fn all_pages_loaded(&self, session: &str) -> bool {
        self.pages.first_read_done(session)
            && !self.pages.more_above(session)
            && !self.transcripts.get(session).is_some_and(Transcript::has_cold)
    }

    fn read_toward_place(&mut self, session: &str, tx: &mut Tx) {
        App::read_toward_place(self, session, tx);
    }

    fn active_server(&self) -> opencode_kit::servers::ServerKey {
        crate::servers::runtime::active(self).clone()
    }

    fn spawn_history_load(&mut self, request: jump::HistoryRequest) -> bool {
        let Source::Live { server, .. } = &*self.source else { return false };
        let server = server.clone();
        let expected_server = request.server.clone();
        let expected_base = server.base.clone();
        let deliver = self.deliverer();
        opencode_kit::async_task::spawn_async("jump-history", async move {
            let reply = jump::fetch_history(&server, &request).await;
            deliver(Box::new(move |s: &mut App, tx: &mut Tx| {
                let same_source = matches!(&*s.source, Source::Live { server, .. } if server.base == expected_base);
                if same_source && *crate::servers::runtime::active(s) == expected_server {
                    jump::apply_history_reply(s, reply, tx);
                }
            }));
        })
        .is_ok()
    }

    fn announce(&mut self, words: String, region: LiveRegion) {
        let now = *self.clock;
        self.kernel.slots.get_mut(&crate::speech::SPEECH).say(words, region, now);
    }

    fn is_narrow(&self) -> bool {
        self.narrow()
    }

    fn before_jump_open(&mut self) -> bool {
        before_jump_open_app(self)
    }

    fn restore_composer_focus(&mut self, focused: bool) {
        self.composer.focused = focused && self.has_composer();
    }

    fn handle_shortcut(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        self.shortcut(ev, tx)
    }
}

impl App {
    pub fn navigate_message(&mut self, offset: i32, tx: &mut Tx) {
        if let Some(m) = split::ready_module(self) {
            if offset < 0 {
                let id = displayed_session_id(self).map(str::to_owned);
                split::unpack_if(self, id);
            }
            (m.nav_navigate)(self, offset, tx);
            return;
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if displayed_session_id(self).is_some() {
            split::enqueue_explicit(self, None, PendingAction::NavigateMessage { offset }, tx);
        }
    }

    pub fn open_jump_dialog(&mut self, tx: &mut Tx) -> bool {
        if let Some(m) = split::ready_module(self) {
            let id = displayed_session_id(self).map(str::to_owned);
            split::unpack_if(self, id);
            return (m.jump_open)(self, tx);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            if displayed_session_id(self).or_else(|| self.active_session_id()).is_none() {
                return false;
            }
            split::open_pending_modal(self, HistoryOverlay::Jump, tx);
            true
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        false
    }

    pub fn close_jump_dialog(&mut self, restore_focus: bool) {
        if let Some(m) = split::ready_module(self) {
            (m.jump_close)(self, restore_focus);
            return;
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            let _closed = split::cancel_pending_modal(self, HistoryOverlay::Jump, restore_focus);
        }
    }

    pub fn jump_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if let Some(m) = split::ready_module(self) {
            return (m.jump_key)(self, ev, tx);
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if ev.key == Key::Escape && split::cancel_pending_modal(self, HistoryOverlay::Jump, true) {
            tx.instant();
            return true;
        }
        false
    }
}

/// Kernel feature registration for session timeline message navigation, Jump to message, Rewind, and Fork.
pub struct HistoryFeature;

impl Feature<App> for HistoryFeature {
    fn id(&self) -> &'static str {
        "feature.history"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&HISTORY_SPLIT);
        // Keep the four empty state slots registered across all builds (matching `CONNECT` and
        // `SETTINGS_SCREEN`/`SETTINGS_PAGES`) because unmodified callers outside this module call
        // `StateSlots::get` / `untracked` / `version` directly on them.
        builder.register_slot(&MESSAGE_NAV);
        builder.register_slot(&JUMP);
        builder.register_slot(&crate::fork::FORK);
        builder.register_slot(&crate::rewind::REWIND);
        builder.add_setup("history.split_waker", |s, w| {
            rune::split::set_stale_build_waker(w.clone());
            s.kernel.slots.get_or_default_mut_untracked(&HISTORY_SPLIT).set_waker(w);
            #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
            opencode_kit::client::install_rewind_write_hook();
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            split::init_eager(s);
        });
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.undo",
                opencode_i18n::key!("command.session.undo"),
                crate::commands::order::UNDO,
                |s, tx| {
                    let _undone = s.undo_last(tx);
                },
            )
            .describe(opencode_i18n::key!("command.session.undo.description"))
            .slash("undo")
            .section("session")
            .when(App::can_undo_session),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.redo",
                opencode_i18n::key!("command.session.redo"),
                crate::commands::order::REDO,
                |s, tx| {
                    let _redone = s.redo_revert(tx);
                },
            )
            .describe(opencode_i18n::key!("command.session.redo.description"))
            .slash("redo")
            .section("session")
            .when(App::can_redo_session),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.fork",
                opencode_i18n::key!("command.session.fork"),
                crate::commands::order::FORK,
                |s, tx| {
                    let _opened = s.open_fork_dialog(tx);
                },
            )
            .describe(opencode_i18n::key!("command.session.fork.description"))
            .slash("fork")
            .section("session")
            .when(App::can_fork_session),
        );
        // `use-session-commands.tsx:674-681`, before the message keys as Desktop registers it.
        builder.add_command(
            CommandEntry::<App>::from_key(
                "session.jumpToMessage",
                opencode_i18n::key!("dialog.jump.title"),
                crate::commands::order::SESSION_JUMP_TO_MESSAGE,
                |s, tx| {
                    let _opened = s.open_jump_dialog(tx);
                },
            )
            .describe(opencode_i18n::key!("command.session.jumpToMessage.description"))
            .bind_id(Bind::JumpToMessage.id())
            .when(|s| s.active_session_id().is_some()),
        );
        // `use-session-commands.tsx:636-653`: offered over any open session.
        builder.add_command(
            CommandEntry::<App>::from_key(
                "message.previous",
                opencode_i18n::key!("command.message.previous"),
                crate::commands::order::MESSAGE_PREVIOUS,
                |s, tx| s.navigate_message(-1, tx),
            )
            .describe(opencode_i18n::key!("command.message.previous.description"))
            .bind_id(Bind::MessagePrev.id())
            .when(|s| s.active_session_id().is_some()),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "message.next",
                opencode_i18n::key!("command.message.next"),
                crate::commands::order::MESSAGE_NEXT,
                |s, tx| s.navigate_message(1, tx),
            )
            .describe(opencode_i18n::key!("command.message.next.description"))
            .bind_id(Bind::MessageNext.id())
            .when(|s| s.active_session_id().is_some()),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(crate::fork::FORK_OVERLAY_ID)
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    split::render_overlay(s, cx, HistoryOverlay::Fork)
                })
                // Visually in DIALOG (above `overlay.diagram`), kept in `key_band::MID` after
                // `glitch`/`demo`/`overlay.diagram` to preserve existing key precedence.
                .with_key_in(crate::overlays::key_band::MID, |s, ev, tx| s.fork_key(ev, tx))
                .after_key("overlay.diagram")
                .with_dismiss(|s, _| s.close_fork_dialog(true)),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(JUMP_OVERLAY_ID)
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    split::render_overlay(s, cx, HistoryOverlay::Jump)
                })
                .above(crate::fork::FORK_OVERLAY_ID)
                // Visually above `history.fork`, kept in `key_band::MID` after `history.fork` to
                // preserve existing key order (mutually exclusive in practice).
                .with_key_in(crate::overlays::key_band::MID, |s, ev, tx| s.jump_key(ev, tx))
                .after_key(crate::fork::FORK_OVERLAY_ID)
                .with_dismiss(|s, _| s.close_jump_dialog(true)),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(opencode_feature_history::ASK_OVERLAY_ID)
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    split::ready_module(s).map_or_else(Vec::new, |m| (m.rewind_ask_view)(s, &crate::palette::pal(s.dark(cx)), cx))
                })
                .with_dismiss(|s, tx| if let Some(m) = split::ready_module(s) { (m.rewind_cancel_ask)(s, tx) }),
        );
        builder.schedule(crate::tick::stage::INGEST_SESSION_PRE, "history.message_nav", |s, _, tx| {
            split::ready_module(s).is_some_and(|m| (m.nav_poll)(s, tx))
        });
        // Known: `tick.stream` delivers revert settlements/events before timeout checks.
        builder
            .schedule(crate::tick::stage::INGEST_STREAM, "history.rewind", |s, _, tx| {
                split::poll_rewind(s, tx)
            })
            .after("tick.stream");
        // Known: runs after `tick.stream` for fork settlements; precaution: shares `sessions` and
        // `App::toast` with `history.rewind`.
        builder
            .schedule(crate::tick::stage::INGEST_STREAM, "history.fork", |s, _, tx| {
                split::ready_module(s).is_some_and(|m| (m.fork_poll)(s, tx))
            })
            .after("history.rewind");
        // Known: reads `prompt_ids` (depends on `session.revert` from `history.rewind`) and
        // `displayed_session_id` (which `history.fork` can update).
        builder
            .schedule(crate::tick::stage::INGEST_STREAM, "history.jump", |s, _, tx| {
                split::ready_module(s).is_some_and(|m| (m.jump_poll)(s, tx))
            })
            .after("history.fork");
    }
}
