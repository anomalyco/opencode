//! Desktop host adapter for `opencode-feature-dictation` (`features/dictation`).
//!
//! Hex voice dictation drives a local desktop process via `hex-client` and a filesystem watcher,
//! neither of which exists in a browser; on `wasm32` the feature crate is omitted and the host
//! hooks are no-ops.

#[cfg(not(target_arch = "wasm32"))]
pub use opencode_feature_dictation::*;

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;

#[cfg(not(target_arch = "wasm32"))]
use opencode_kernel::{Feature, KernelBuilder, OverlayRegistration, Slot};
#[cfg(not(target_arch = "wasm32"))]
use rune::{Chord, KeyEvent, TextEdit, Tx, Waker};

use crate::App;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) static DICTATION: Slot<Dictation> = Slot::new();

/// Whether a Hex dictation session is currently active (always `false` on `wasm32`).
pub(crate) fn is_active(s: &App) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        s.kernel.slots.get(&DICTATION).active()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        false
    }
}

/// Whether a failed dictation error is still standing (keeps the mic visible and red).
pub(crate) fn has_error(s: &App) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        s.kernel.slots.get(&DICTATION).error().is_some()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        false
    }
}

/// Untracked check for whether `dictation.poll` has active recording, error, or presence work.
pub(crate) fn needs_poll(s: &App) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        s.kernel.slots.try_untracked(&DICTATION).is_some_and(Dictation::needs_poll)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        false
    }
}

#[cfg(target_arch = "wasm32")]
pub const EXPANDED_W: f32 = 28.0;

#[cfg(target_arch = "wasm32")]
pub fn has_mic(_: &App) -> bool {
    false
}

#[cfg(target_arch = "wasm32")]
pub fn toolbar(_: &App, _: &crate::palette::Pal, _: bool) -> Option<rune::El> {
    None
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn takeover_active(_: &App) -> bool {
    false
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn takeover_face(_: &App, _: &crate::palette::Pal) -> Option<Vec<rune::El>> {
    None
}

/// Whether `Full composer` dictation takeover replaces the empty composer right now.
/// Falls back to inline `Dot scope` whenever the draft has text, IME preedit, attachments,
/// quotes, shell mode, a covering question/permission dock, or touch-docked actions.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn takeover_active(s: &App) -> bool {
    use session_view::composer::ComposerHost as _;
    let Some(d) = s.kernel.slots.try_untracked(&DICTATION) else { return false };
    if !can_takeover(d) {
        return false;
    }
    if rune::Tracked::untracked(&s.settings).dictation_feedback() != crate::settings::DictationFeedback::FullComposer {
        return false;
    }
    if !s.has_composer() || s.dock_shown() || s.composer_docked_actions() {
        return false;
    }
    if s.kernel.slots.untracked(&crate::add_menu::ADD_MENU).shell() {
        return false;
    }
    let edit = rune::Tracked::untracked(&s.composer);
    if !edit.text.is_empty() || edit.preedit().is_some() {
        return false;
    }
    let attach = rune::Tracked::untracked(s.composer_ext.attach.queue_tracked());
    if !attach.files.is_empty() || !attach.paths.is_empty() || !attach.context.is_empty() {
        return false;
    }
    !s.kernel.slots.untracked(&crate::quote::QUOTE).any()
}

/// Full-composer dictation face for `ComposerHost::composer_face`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn takeover_face(s: &App, p: &crate::palette::Pal) -> Option<Vec<rune::El>> {
    takeover_active(s).then(|| takeover(s, p)).flatten()
}

#[cfg(target_arch = "wasm32")]
pub fn preview(_: &App, _: &crate::palette::Pal) -> Option<rune::El> {
    None
}

#[cfg(target_arch = "wasm32")]
pub fn overlay(_: &App, _: &crate::palette::Pal) -> Vec<rune::El> {
    Vec::new()
}

#[cfg(target_arch = "wasm32")]
pub fn key(_: &mut App, _: &rune::KeyEvent, _: &mut rune::Tx) -> bool {
    false
}

#[cfg(target_arch = "wasm32")]
pub fn key_up(_: &mut App, _: &rune::KeyEvent, _: &mut rune::Tx) -> bool {
    false
}

#[cfg(target_arch = "wasm32")]
pub fn dismiss_error(_: &mut App) -> bool {
    false
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn submit_mode(_: &mut App, _: crate::send::SubmitMode, _: &mut rune::Tx) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn submit_mode(s: &mut App, mode: crate::send::SubmitMode, tx: &mut Tx) -> bool {
    let kind = match mode {
        crate::send::SubmitMode::Default => SubmitKind::Default,
        crate::send::SubmitMode::Alternate => SubmitKind::Alternate,
        crate::send::SubmitMode::QueueFirst => SubmitKind::QueueFirst,
        crate::send::SubmitMode::InPlace => SubmitKind::InPlace,
    };
    submit(s, kind, tx)
}

/// Resolves the specific `Bind::Dictate` chord (single-stroke alternative or final stroke of a
/// multi-stroke sequence) that matched `ev`, falling back to the first bound chord if fired
/// synthetically through `sequence::with_fired`.
#[cfg(not(target_arch = "wasm32"))]
fn matched_dictate_chord(ev: &KeyEvent, tx: &Tx) -> Option<Chord> {
    if let Some(chord) = crate::keymap::sequence::fired_chord(crate::keymap::Bind::Dictate.id()) {
        return Some(chord);
    }
    if let Some(kb) = crate::keymap::overrides::bindings(crate::keymap::Bind::Dictate.id()) {
        return kb
            .sequences()
            .iter()
            .filter_map(|seq| seq.chords().last().copied())
            .find(|c| c.matches_tx(ev, tx))
            .or_else(|| kb.sequences().first().and_then(|seq| seq.chords().last().copied()));
    }
    let defaults = crate::keymap::Bind::Dictate.default_keybind().chords_on(tx.key_platform());
    defaults
        .iter()
        .copied()
        .find(|c| c.matches_tx(ev, tx))
        .or_else(|| defaults.first().copied())
}

#[cfg(not(target_arch = "wasm32"))]
fn dock_visible(s: &App) -> bool {
    !s.plugins.window_blurred.get() && crate::plugin_host::services::app_meta::window_visible(s)
        && !s.window.is_settings() && !s.settings_open()
        && !crate::servers::connect_screen::should_show(s)
        && (!s.narrow() || s.narrow_view() == crate::narrow::CONVERSATION)
        && !crate::plugin_host::services::ui::any_dialog_open(s)
}

#[cfg(not(target_arch = "wasm32"))]
impl DictationHost for App {
    fn dictation(&self) -> &Dictation {
        self.kernel.slots.get(&DICTATION)
    }

    fn dictation_mut(&mut self) -> &mut Dictation {
        self.kernel.slots.get_mut(&DICTATION)
    }

    fn focus_dictation_prompt(&mut self, tx: &mut Tx) -> bool {
        if !dock_visible(self) || crate::keys::covers_input(self) || self.dock_shown() || !self.composer_mounted() {
            return false;
        }
        (self.composer.focused && tx.focused() == Some("prompt")) || self.focus_composer(tx)
    }

    fn dictation_target(&self) -> Option<DictationTarget<'_>> {
        use opencode_kit::model::Pending;
        use session_view::dock::DockHost as _;

        if !dock_visible(self) || crate::keys::covers_input(self) {
            return None;
        }
        let route = rune::Tracked::version(&self.route);
        // A child session may have a question even though it has no prompt.
        if let Some(request) = self.dock_request() {
            let Pending::Form { id, fields, .. } = request else { return None };
            if self.dock_busy(id) {
                return None;
            }
            let field = self.dock().focused_field(id, fields)?;
            return Some(DictationTarget::Question { route, form: id.as_str().into(), field: field.into() });
        }
        if !self.composer_mounted() || !self.composer_uncovered() {
            return None;
        }
        Some(DictationTarget::Prompt {
            route,
            editing: self.queue_editing().map(Into::into),
            shell: self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell(),
        })
    }

    fn dictation_key_target(&self, tx: &Tx) -> Option<DictationTarget<'_>> {
        self.dictation_target().filter(|target| {
            let key = match target {
                DictationTarget::Prompt { .. } if self.other_editor_active() => return false,
                DictationTarget::Prompt { .. } => "prompt",
                DictationTarget::Question { .. } => "q-input",
            };
            !tx.text_focused() || tx.focused() == Some(key)
        })
    }

    fn dictation_target_valid(&self, target: &DictationTarget<'_>) -> bool {
        use opencode_kit::model::Pending;
        let current = rune::Tracked::version(&self.route);
        match target {
            DictationTarget::Prompt { route, editing, shell } => {
                current == *route && self.has_composer()
                    && self.queue_editing() == editing.as_deref()
                    && self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell() == *shell
            }
            DictationTarget::Question { route, form, field } => {
                current == *route && self.pending.iter().any(|p| {
                    matches!(p, Pending::Form { id, fields, .. }
                        if id.as_str() == form.as_ref() && fields.iter().any(|f|
                            f.key == field.as_ref() && session_view::dock::question::has_custom(f)))
                })
            }
        }
    }

    fn dictation_can_deliver(&self, target: &DictationTarget<'_>) -> bool {
        use session_view::dock::DockHost as _;
        match target {
            DictationTarget::Prompt { .. } => self.dictation_target().as_ref() == Some(target),
            // A question can receive its own answer after focus or the selected tab moved.
            DictationTarget::Question { form, .. } => dock_visible(self)
                && self.dock_face_str() == Some(form.as_ref()) && !self.dock_busy(form),
        }
    }

    fn dictation_editor(&mut self, target: &DictationTarget<'_>) -> Option<&mut TextEdit> {
        match target {
            DictationTarget::Prompt { .. } => Some(&mut self.composer),
            DictationTarget::Question { form, field, .. } => {
                session_view::dock::question::answer_input_mut(self, form, field)
            }
        }
    }

    fn dictate_bind_key(&self, ev: &KeyEvent, tx: &Tx) -> Option<HoldKey> {
        if !crate::keymap::Bind::Dictate.matches_tx(ev, tx) {
            return None;
        }
        let active = self.dictation().active();
        if !active && crate::keys::covers_input(self) { return None; }
        // The browser's device toolbar takes the chord in the channels its plugin offers it in
        // (`App.Channel` dev or local, which every unnamed channel such as `pr-625` maps to).
        if !active && !matches!(crate::updater::build_channel(), "stable" | "prod" | "latest" | "beta") {
            let field = self.plugins.editors.borrow().plugin_focused("browser");
            if self.focused_browser_pane(field).is_some() {
                return None;
            }
        }
        let chord = matched_dictate_chord(ev, tx)?;
        Some(HoldKey { chord: chord.key(), physical: tx.physical_key() })
    }

    fn dictate_keycaps(&self) -> Vec<String> {
        crate::keymap::Bind::Dictate.keycaps()
    }

    fn dictation_notice_anchor(&self) -> &'static str {
        if session_view::dock::question::asking(self).is_some() {
            "q-input"
        } else if self.dock_face_str().is_some() {
            "composer"
        } else {
            "mic"
        }
    }

    fn hex_support_dir(&self) -> Option<PathBuf> {
        crate::dirs::hex_support()
    }

    fn dictation_waker(&self) -> Option<Waker> {
        self.launch.inbox_wake.clone()
    }

    fn dictation_feedback(&self) -> FeedbackStyle {
        match self.settings.dictation_feedback() {
            crate::settings::DictationFeedback::Off => FeedbackStyle::Off,
            crate::settings::DictationFeedback::FullComposer => FeedbackStyle::FullComposer,
            crate::settings::DictationFeedback::DotScope => FeedbackStyle::DotScope,
            crate::settings::DictationFeedback::Wave => FeedbackStyle::Wave,
            crate::settings::DictationFeedback::Compact => FeedbackStyle::Compact,
        }
    }

    fn dictation_takeover(&self) -> bool {
        takeover_active(self)
    }

    fn submit_prompt(&mut self, kind: SubmitKind, launch_from: Option<&str>, tx: &mut Tx) {
        let mode = match kind {
            SubmitKind::Default => crate::send::SubmitMode::Default,
            SubmitKind::Alternate => crate::send::SubmitMode::Alternate,
            SubmitKind::QueueFirst => crate::send::SubmitMode::QueueFirst,
            SubmitKind::InPlace => crate::send::SubmitMode::InPlace,
        };
        self.submit_mode_from(mode, crate::send::PromptOrigin::Dictation(launch_from), tx);
    }
}

/// Kernel feature registration for Hex voice dictation.
#[cfg(not(target_arch = "wasm32"))]
pub struct DictationFeature;

#[cfg(not(target_arch = "wasm32"))]
impl Feature<App> for DictationFeature {
    fn id(&self) -> &'static str {
        "feature.dictation"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&DICTATION);
        builder.add_visibility("dictation.visibility", |s, shown, tx| {
            if !shown { window_left(s, true, tx); }
        });
        builder.register_overlay(
            OverlayRegistration::<App>::new("overlay.dictation")
                .with_is_open(|s| {
                    let d = s.kernel.slots.get(&DICTATION);
                    d.recording() || d.error().is_some()
                })
                .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                    let p = crate::shell::focus_mode::enter_overlay_palette(s, cx);
                    crate::dictation::overlay(s, &p)
                })
                .above("overlay.add_menu"),
        );
        builder.register_escape_layer(
            opencode_kernel::EscapeLayer::<App>::new(
                "escape.dictation_error",
                crate::overlays::escape_band::FALLBACK,
                |s| s.kernel.slots.get(&DICTATION).error().is_some(),
                |s, _, tx| {
                    if escape_error(s) {
                        tx.follow_edge();
                    }
                },
            )
            .after("escape.toast"),
        );
        // Precaution: dictation can call `App::submit`, mutating `route`/`tabs`/`sessions`/`projects`
        // read by `projects.home` and `project_switcher.poll`.
        builder
            .schedule(crate::tick::stage::INGEST_SERVERS, "dictation.poll", |s, now, tx| {
                poll(s, now, tx)
            })
            .after("project_switcher.poll");
    }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod stories {
    //! The storybook's "Composer › Dictation", on the fake Hex.

    use super::{Dictation, Fix, Heard, Problem, cancel, start, stop};
    use crate::App;
    use crate::stories::{Story, Trigger, replay};

    const STORY_KEYS: &[Trigger] = &[
        replay(story_open),
        Trigger {
            key: 's',
            label: "Start",
            run: |s, tx| {
                tx.instant();
                s.kernel.slots.get_mut(&super::DICTATION).set_fake_prepare(0.0);
                start(s, tx);
            },
        },
        Trigger {
            key: 'p',
            label: "Slow start",
            run: |s, tx| {
                tx.instant();
                cancel(s);
                s.kernel.slots.get_mut(&super::DICTATION).slow_fake();
                start(s, tx);
            },
        },
        Trigger {
            key: 'w',
            label: "Words so far",
            run: |s, tx| {
                tx.instant();
                if !s.kernel.slots.get(&super::DICTATION).recording() {
                    s.kernel.slots.get_mut(&super::DICTATION).set_fake_prepare(0.0);
                    start(s, tx);
                }
                s.kernel.slots.get_mut(&super::DICTATION).push_fake_heard([
                    Heard::Ready,
                    Heard::Partial {
                        stable: "keep the retry budget as it is".into(),
                        tentative: " and add a".into(),
                    },
                ]);
            },
        },
        Trigger {
            key: 'f',
            label: "Finish",
            run: |s, tx| {
                tx.instant();
                stop(s);
            },
        },
        Trigger {
            key: 'n',
            label: "Finish, words never come",
            run: |s, tx| {
                tx.instant();
                s.kernel.slots.get_mut(&super::DICTATION).set_fake_stall(true);
                stop(s);
            },
        },
        Trigger {
            key: 'e',
            label: "Next error",
            run: |s, tx| {
                tx.instant();
                let next = match s.kernel.slots.get(&super::DICTATION).error() {
                    Some(hex_client::NOT_RUNNING) => hex_client::BUSY,
                    Some(hex_client::BUSY) => hex_client::OUTDATED,
                    Some(hex_client::OUTDATED) => hex_client::NOT_INSTALLED,
                    Some(hex_client::NOT_INSTALLED) => hex_client::MIC_BLOCKED,
                    _ => hex_client::NOT_RUNNING,
                };
                cancel(s);
                let now = tx.clock();
                s.kernel.slots.get_mut(&super::DICTATION).fail(Problem::of(next), now);
            },
        },
        Trigger {
            key: 't',
            label: "Error without a fix",
            run: |s, tx| {
                tx.instant();
                cancel(s);
                let now = tx.clock();
                s.kernel.slots.get_mut(&super::DICTATION).fail(Problem { says: "Hex heard nothing".into(), fix: None }, now);
            },
        },
        Trigger {
            key: 'l',
            label: "Long error",
            run: |s, tx| {
                tx.instant();
                cancel(s);
                let now = tx.clock();
                s.kernel.slots.get_mut(&super::DICTATION).fail(
                    Problem {
                        says: "Dictation didn't finish, and no words were heard. Try again, or open Microphone settings to check that Windows is allowing desktop apps to use the microphone.".into(),
                        fix: Some(Fix::MicSettings),
                    },
                    now,
                );
            },
        },
    ];

    /// A draft with the caret after it, then the loop iOS shows: the stop while it listens, the
    /// spinner while the words come, the words at the caret.
    fn story_open(s: &mut App, tx: &mut rune::Play<App>) {
        *s.kernel.slots.get_mut(&super::DICTATION) = Dictation::fake();
        *s.composer = rune::TextEdit::new("Looks right. Before you merge,");
        start(s, tx);
        tx.after(1.6, |s, tx| {
            tx.instant();
            stop(s);
        });
    }

    rune_register::register!(crate::stories::STORY_LIST: Story = [
        Story::composer("Composer/Dictation", STORY_KEYS),
    ]);
}
