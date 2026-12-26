//! Desktop host adapter for `opencode-feature-voice-call` (`features/voice-call`).
//!
//! A call runs in a program beside the app (`packages/voice`), which a browser can't start; on
//! `wasm32` the feature crate is omitted and the host hooks are no-ops.

#[cfg(not(target_arch = "wasm32"))]
pub use opencode_feature_voice_call::*;

#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_voice_call::protocol::{Server, Start};
#[cfg(not(target_arch = "wasm32"))]
use opencode_i18n::t;
#[cfg(not(target_arch = "wasm32"))]
use opencode_kernel::{Feature, KernelBuilder, OverlayRegistration, Slot};
#[cfg(not(target_arch = "wasm32"))]
use rune::{Tx, Waker};

use crate::App;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) static VOICE_CALL: Slot<VoiceCall> = Slot::new();

/// Whether a call is on, from the press on the button to the hang-up (always `false` on `wasm32`).
pub(crate) fn is_active(s: &App) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        s.kernel.slots.get(&VOICE_CALL).active()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        false
    }
}

/// Untracked check for whether the voice program said something the window hasn't taken yet, or the
/// session that a call waits for won't come.
pub(crate) fn needs_poll(s: &App) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        s.kernel.slots.try_untracked(&VOICE_CALL).is_some_and(VoiceCall::needs_poll) || lost_session(s).is_some()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        false
    }
}

/// What the toolbar shows of the call: 0 for no button, else one more than the button's look.
/// Captions and levels leave it alone, so a call doesn't redraw the composer.
pub(crate) fn toolbar_stamp(s: &App) -> u8 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let call = s.kernel.slots.get(&VOICE_CALL);
        let shown = call.active() || (s.voice_call_enabled() && s.voice_call_possible());
        if shown { 1 + call.button_stamp() } else { 0 }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        0
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn hang_up(_: &mut App) {}

/// The server has session `id`: a call that waited for it starts.
pub(crate) fn session_made(s: &mut App, id: &str) {
    #[cfg(not(target_arch = "wasm32"))]
    session_settled(s, id, true);
    #[cfg(target_arch = "wasm32")]
    let _ = (s, id);
}

/// The session that a call waits for, once its start is gone without having made it: it failed, ran
/// out of time or was cancelled.
#[cfg(not(target_arch = "wasm32"))]
fn lost_session(s: &App) -> Option<&str> {
    let id = s.kernel.slots.try_untracked(&VOICE_CALL)?.opening()?;
    (!rune::Tracked::untracked(&s.queue.starts).has(id)).then_some(id)
}

#[cfg(not(target_arch = "wasm32"))]
fn drop_lost_session(s: &mut App) -> bool {
    let Some(id) = lost_session(s).map(str::to_owned) else { return false };
    session_settled(s, &id, false);
    true
}

#[cfg(target_arch = "wasm32")]
pub fn toolbar(_: &App, _: &crate::palette::Pal) -> Option<rune::El> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn title<'a>(s: &'a App, id: &str) -> Option<&'a str> {
    s.sessions.iter().find(|session| session.id == id).map(|session| &*session.title)
}

/// Whether an approval or a question stands in the message box's place, a subagent's included.
#[cfg(not(target_arch = "wasm32"))]
fn request_shown(s: &App) -> bool {
    let crate::Route::Session { id, .. } = &*s.route else { return false };
    s.dock_shown()
        && !crate::location_missing::replaces_composer(s)
        && crate::session_state::view(s, id) == crate::session_state::View::Session
}

#[cfg(not(target_arch = "wasm32"))]
impl VoiceCallHost for App {
    fn voice_call(&self) -> &VoiceCall {
        self.kernel.slots.get(&VOICE_CALL)
    }

    fn voice_call_mut(&mut self) -> &mut VoiceCall {
        self.kernel.slots.get_mut(&VOICE_CALL)
    }

    fn voice_call_waker(&self) -> Option<Waker> {
        self.launch.inbox_wake.clone()
    }

    fn voice_call_enabled(&self) -> bool {
        self.settings.voice_calls() && available()
    }

    fn voice_call_possible(&self) -> bool {
        match (&*self.source, &*self.route) {
            (crate::Source::Live { .. }, crate::Route::Session { .. }) => true,
            (crate::Source::Live { writes: Some(_), allow_send: true, .. }, crate::Route::Draft(_)) => {
                !self.draft_dir().is_empty()
            }
            _ => false,
        }
    }

    fn voice_call_target(&mut self, tx: &mut Tx) -> Option<Target> {
        if matches!(*self.route, crate::Route::Draft(_)) {
            self.start_empty(tx)?;
        }
        let crate::Source::Live { server, .. } = &*self.source else { return None };
        let id = self.active_session_id()?;
        let title = title(self, id).unwrap_or_default();
        Some(Target {
            server: Server { base: server.base.clone(), auth: server.auth_header().map(Into::into) },
            session: id.to_owned(),
            title: title.to_owned(),
            ready: !self.queue.starts.has(id),
        })
    }

    fn voice_call_composer_shown(&self) -> bool {
        !self.window.is_settings()
            && !self.settings_open()
            && !crate::servers::connect_screen::should_show(self)
            && (!self.narrow() || self.narrow_view() == crate::narrow::CONVERSATION)
            && (self.composer_mounted() || request_shown(self))
    }

    fn voice_call_title(&self, session: &str) -> Option<&str> {
        title(self, session)
    }

    fn voice_call_can_show(&self, start: &Start) -> bool {
        let base = match &*self.source {
            crate::Source::Live { server, .. } => &*server.base,
            _ => "",
        };
        base == start.server.base && self.active_session_id() != Some(&start.session)
    }

    fn show_voice_call_session(&mut self, session: &str, tx: &mut Tx) {
        self.open(session, tx);
    }

    fn before_voice_call(&mut self, _: &mut Tx) {
        crate::dictation::cancel(self);
    }

    fn voice_models_removed(&mut self, result: Result<(), Box<str>>) {
        match result {
            Ok(()) => crate::status_toast::succeed(self, t!("rune.settings.voiceModels.removed"), ""),
            Err(problem) => crate::status_toast::fail(self, t!("rune.settings.voiceModels.failed"), &*problem),
        }
    }
}

/// Kernel feature registration for voice calls.
#[cfg(not(target_arch = "wasm32"))]
pub struct VoiceCallFeature;

#[cfg(not(target_arch = "wasm32"))]
impl Feature<App> for VoiceCallFeature {
    fn id(&self) -> &'static str {
        "feature.voice_call"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&VOICE_CALL);
        builder.register_overlay(
            OverlayRegistration::<App>::new("overlay.voice_call")
                .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    crate::voice_call::overlay(s, p)
                })
                .above("overlay.dictation"),
        );
        builder
            .schedule(crate::tick::stage::INGEST_SERVERS, "voice_call.poll", |s, _, _| drop_lost_session(s) | poll(s))
            .after("dictation.poll");
    }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod stories {
    //! The storybook's "Composer › Voice call": a call with the voice program's part played.

    use super::protocol::{Out, Phase, Who};
    use super::{VOICE_CALL, VoiceCall};
    use crate::App;
    use crate::stories::{Story, Trigger, replay};

    fn say(s: &mut App, tx: &mut rune::Tx, lines: impl IntoIterator<Item = Out>) {
        tx.animated();
        for line in lines {
            s.kernel.slots.get_mut(&VOICE_CALL).replay(line);
        }
    }

    fn caption(id: u64, who: Who, text: &str) -> Out {
        Out::Caption { id, who, text: text.into() }
    }

    const STORY_KEYS: &[Trigger] = &[
        replay(story_open),
        Trigger {
            key: 'd',
            label: "Needs a decision",
            run: |s, tx| say(s, tx, [Out::NeedsDecision { waiting: true }]),
        },
        Trigger {
            key: 'm',
            label: "Voice models missing",
            run: |s, tx| {
                *s.kernel.slots.get_mut(&VOICE_CALL) = VoiceCall::staged("Retry budget");
                say(s, tx, [Out::NeedsModels { bytes: 307_000_000 }]);
            },
        },
        Trigger {
            key: 'e',
            label: "Failed",
            run: |s, tx| {
                *s.kernel.slots.get_mut(&VOICE_CALL) = VoiceCall::staged("Retry budget");
                say(s, tx, [Out::Error { message: "No microphone was found.".into() }]);
            },
        },
    ];

    fn story_open(s: &mut App, tx: &mut rune::Play<App>) {
        *s.kernel.slots.get_mut(&VOICE_CALL) = VoiceCall::staged("Retry budget");
        tx.after(0.8, |s, tx| {
            say(
                s,
                tx,
                [
                    Out::State { phase: Phase::Listening, muted: false },
                    caption(1, Who::User, "Run the tests and tell me what fails."),
                    Out::Level { value: 0.5 },
                ],
            );
        });
        tx.after(2.0, |s, tx| {
            say(
                s,
                tx,
                [
                    Out::Level { value: 0.0 },
                    Out::State { phase: Phase::Speaking, muted: false },
                    caption(2, Who::Agent, "On it. I'm running the tests now, ask me how it's going at any time."),
                ],
            );
        });
    }

    rune_register::register!(crate::stories::STORY_LIST: Story = [
        Story::composer("Composer/Voice call", STORY_KEYS),
    ]);
}
