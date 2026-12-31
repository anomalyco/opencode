//! Rewind (Settings › Developer, off by default): anything that just moved wrong. While it's on, Rune
//! records the last minute of the window's frames (`rune::rewind`): each keyed element's rect and
//! opacity, never pixels. ⌘⇧⌥R enables recording if it is off, or freezes the window and lays the
//! scrubber over it, with what moved in each frame outlined and the jumps marked on its track. Send
//! writes the selected stretch as a folder (summary, motion trace, contact sheet) in the app's data
//! folder and sends it to the open session as a message.

mod split;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod story;

use std::any::Any;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::sync::Arc;

use opencode_kernel::KernelBuilder;
#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::prompt::{PathAttachment, Prompt};
use rune::rewind::{Clip, Rewind};
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
use rune::rewind::Scrub;
use rune::{El, Key, KeyEvent, Tx};

use crate::palette::Pal;
use crate::{App, Route};

#[derive(Default)]
enum State {
    #[default]
    Detached,
    /// Attached to the window (`tx.record_rewind(Some(&rewind))`): recording frames.
    Recording { rewind: Rewind },
    /// Attached and frozen while the `devtools` Wasm chunk loads (`clip` captured immediately so
    /// zero glitch frames are lost while the chunk downloads).
    Freezing { rewind: Rewind, clip: Arc<Clip> },
    /// Attached and frozen: scrubber overlays the window over the captured clip.
    /// Type-erased `Box<Scrub>` so `Scrub` and its drop glue stay out of `main.wasm`.
    Scrubbing { rewind: Rewind, scrub: Box<dyn Any> },
}

enum Event {
    Setting(bool),
    Freeze,
    Close,
}

enum Effect {
    Record(Option<Rewind>),
    /// Only closing an open or loading scrubber on detach needs a frame.
    Redraw,
    BlurInputs,
    EnsureLoaded,
    CancelLoad,
}

impl State {
    fn is_attached(&self) -> bool {
        !matches!(self, Self::Detached)
    }

    fn is_frozen(&self) -> bool {
        matches!(self, Self::Freezing { .. } | Self::Scrubbing { .. })
    }

    fn is_freezing(&self) -> bool {
        matches!(self, Self::Freezing { .. })
    }

    fn step(&mut self, event: Event) -> Vec<Effect> {
        match (std::mem::take(self), event) {
            (Self::Detached, Event::Setting(true)) => {
                let rewind = Rewind::new();
                let handle = rewind.clone();
                *self = Self::Recording { rewind };
                vec![Effect::Record(Some(handle))]
            }
            (Self::Recording { .. }, Event::Setting(false)) => {
                *self = Self::Detached;
                vec![Effect::Record(None)]
            }
            (Self::Freezing { .. }, Event::Setting(false)) => {
                *self = Self::Detached;
                vec![Effect::Record(None), Effect::Redraw, Effect::CancelLoad]
            }
            (Self::Scrubbing { .. }, Event::Setting(false)) => {
                *self = Self::Detached;
                // Attaching shows nothing new; only closing an open scrubber needs a frame.
                vec![Effect::Record(None), Effect::Redraw]
            }
            (Self::Recording { rewind }, Event::Freeze) => {
                let clip = rewind.freeze();
                *self = Self::Freezing { rewind, clip };
                vec![Effect::BlurInputs, Effect::EnsureLoaded]
            }
            (Self::Freezing { rewind, clip }, Event::Freeze) => {
                *self = Self::Freezing { rewind, clip };
                vec![Effect::BlurInputs, Effect::EnsureLoaded]
            }
            (Self::Scrubbing { rewind, .. }, Event::Freeze) => {
                rewind.resume();
                let clip = rewind.freeze();
                *self = Self::Freezing { rewind, clip };
                vec![Effect::BlurInputs, Effect::EnsureLoaded]
            }
            (Self::Freezing { rewind, .. }, Event::Close) => {
                rewind.resume();
                *self = Self::Recording { rewind };
                vec![Effect::CancelLoad]
            }
            (Self::Scrubbing { rewind, .. }, Event::Close) => {
                rewind.resume();
                *self = Self::Recording { rewind };
                Vec::new()
            }
            (state, _) => {
                *self = state;
                Vec::new()
            }
        }
    }
}

#[derive(Default)]
pub struct Glitch {
    state: State,
    /// Lazily allocated closed fallback (`Box<Scrub>`) handed to `Scrub::view`'s lens only if a
    /// stale UI callback fires after close; stays `None` until the `devtools` chunk loads.
    closed_scrub: Option<Box<dyn Any>>,
    /// Where the Dev › Rewind story's card sits (`story.rs`).
    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    pub demo_y: f32,
}

impl Glitch {
    pub(super) fn is_attached(&self) -> bool {
        self.state.is_attached()
    }

    pub(super) fn is_frozen(&self) -> bool {
        self.state.is_frozen()
    }

    pub(super) fn is_freezing(&self) -> bool {
        self.state.is_freezing()
    }

    pub(super) fn close_scrubber(&mut self) {
        self.state.step(Event::Close);
    }

    pub(super) fn attach_scrub(&mut self, open: fn(Arc<Clip>) -> Box<dyn Any>) -> bool {
        let State::Freezing { rewind, clip } = std::mem::take(&mut self.state) else {
            return false;
        };
        self.state = State::Scrubbing { rewind, scrub: open(clip) };
        true
    }

    pub(super) fn active_scrub_any_mut(&mut self) -> Option<&mut dyn Any> {
        match &mut self.state {
            State::Scrubbing { scrub, .. } => Some(scrub.as_mut()),
            State::Detached | State::Recording { .. } | State::Freezing { .. } => None,
        }
    }

    pub(super) fn scrub_parts_mut(&mut self) -> (Option<&mut dyn Any>, &mut Option<Box<dyn Any>>) {
        let active = match &mut self.state {
            State::Scrubbing { scrub, .. } => Some(scrub.as_mut()),
            State::Detached | State::Recording { .. } | State::Freezing { .. } => None,
        };
        (active, &mut self.closed_scrub)
    }

    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    pub(super) fn scrub_mut(&mut self) -> Option<&mut Scrub> {
        self.active_scrub_any_mut()?.downcast_mut::<Scrub>()
    }

    /// Approximate heap bytes retained by the attached [`Rewind`] tape (`0` when detached).
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        match &self.state {
            State::Detached => 0,
            State::Recording { rewind }
            | State::Freezing { rewind, .. }
            | State::Scrubbing { rewind, .. } => rewind.bytes(),
        }
    }
}

/// True when `glitch.split` has neither a freeze request nor a pending devtools split load.
#[inline]
pub(crate) fn split_is_idle(s: &App) -> bool {
    !rune::Tracked::untracked(&s.diag.glitch).is_freezing() && !split::split_needs_poll(s)
}

/// Registers the live Rewind recorder poll and lazy `devtools` scrubber split loader.
pub(crate) fn register(b: &mut KernelBuilder<App>) {
    b.register_slot(&split::DEVTOOLS_SPLIT);
    b.add_setup("glitch.split_waker", |s, w| {
        s.kernel.slots.get_or_default_mut_untracked(&split::DEVTOOLS_SPLIT).set_waker(w);
    });
    b.schedule(crate::tick::stage::INGEST_LOCAL, "glitch.poll", |s, _, tx| poll(s, tx)).after("knobs.sync");
    b.schedule(crate::tick::stage::INGEST_LOCAL, "glitch.split", |s, _, tx| split::poll(s, tx)).after("glitch.poll");
}

pub(super) fn close_scrubber_app(s: &mut App) {
    s.diag.glitch.close_scrubber();
    split::on_cancelled(s);
}

/// Attaches the recorder while the setting is on, and lets it go when it's turned off.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let want = s.settings.record_glitches;
    if want == s.diag.glitch.is_attached() {
        return false;
    }
    let mut redraw = false;
    let mut cancel = false;
    for effect in s.diag.glitch.state.step(Event::Setting(want)) {
        match effect {
            Effect::Record(rewind) => tx.record_rewind(rewind.as_ref()),
            Effect::Redraw => redraw = true,
            Effect::CancelLoad => cancel = true,
            Effect::BlurInputs | Effect::EnsureLoaded => {}
        }
    }
    if cancel {
        split::on_cancelled(s);
    }
    redraw
}

fn is_chord(ev: &KeyEvent, tx: &Tx) -> bool {
    crate::keymap::Bind::Rewind.matches_tx(ev, tx)
}

/// ⌘⇧⌥R enables recording if it is off, or freezes the window (and closes the scrubber again); while it's open, it takes every key.
pub fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.diag.glitch.is_frozen() {
        if is_chord(ev, tx) {
            close_scrubber_app(s);
            return true;
        }
        if s.diag.glitch.is_freezing() {
            if ev.key == Key::Escape {
                close_scrubber_app(s);
                return true;
            }
            if split::is_failed(s) {
                split::handle_failed_key(s, ev, tx);
            }
            return true;
        }
        split::key_scrub(s, ev, tx);
        return true;
    }
    if crate::keys::is_bare_escape(ev, tx) || !is_chord(ev, tx) {
        return false;
    }
    if !s.diag.glitch.is_attached() {
        if !s.settings.record_glitches {
            s.change_settings(|st| st.record_glitches = true);
        }
        let _ = poll(s, tx);
        crate::status_toast::say(
            s,
            opencode_i18n::t!("rune.rewind.enabled.title"),
            opencode_i18n::t!("rune.rewind.enabled.description", keybind = crate::keymap::Bind::Rewind.label()),
        );
        return true;
    }
    freeze_with_tx(s, Some(tx));
    true
}

/// Stops recording and opens the scrubber on the last frame.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub fn freeze(s: &mut App) {
    freeze_with_tx(s, None);
}

fn freeze_with_tx(s: &mut App, tx: Option<&mut Tx>) {
    if !s.diag.glitch.is_attached() {
        return;
    }
    let mut ensure = false;
    for effect in s.diag.glitch.state.step(Event::Freeze) {
        match effect {
            Effect::BlurInputs => {
                s.composer.focused = false;
                s.search.focused = false;
            }
            Effect::EnsureLoaded => ensure = true,
            Effect::Record(_) | Effect::Redraw | Effect::CancelLoad => {}
        }
    }
    if ensure {
        split::ensure_loaded(s, tx);
    }
}

/// The app's view, paused while the scrubber shows, with the scrubber over it. The app is wrapped
/// the same way either way, so nothing in it changes path when the scrubber opens.
pub fn wrap(s: &App, app: El) -> El {
    let (scale, overlay) = match &s.diag.glitch.state {
        State::Scrubbing { scrub, .. } => (0.0, split::view_scrub(s, scrub.as_ref())),
        State::Freezing { .. } => (0.0, split::render_loading_overlay(s)),
        State::Detached | State::Recording { .. } => (1.0, rune::el()),
    };
    rune::el()
        .w_full()
        .h_full()
        .center()
        .child(app.time_scale(scale))
        .child(overlay)
}

/// The session the bundle goes to: the open one, or the last tab from Home.
pub(super) fn target(s: &App) -> Option<String> {
    match &*s.route {
        Route::Session { id, .. } => Some(id.clone()),
        _ => s.tabs.iter().rev().find(|t| !t.is_draft()).map(|t| t.id.clone()),
    }
}

/// The message a bundle sends: its summary to read, with the trace and contact sheet attached
/// by path.
#[cfg(not(target_arch = "wasm32"))]
pub fn prompt(bundle: &rune::rewind::Bundle) -> Prompt {
    let [_, trace, contact] = bundle.files();
    let path = |p: PathBuf| p.to_string_lossy().into_owned();
    let attachments = vec![
        PathAttachment { name: "contact.png".into(), mime: "image/png".into(), path: path(contact), mentions: Vec::new() },
        PathAttachment { name: "trace.jsonl".into(), mime: "application/x-ndjson".into(), path: path(trace), mentions: Vec::new() },
    ];
    let summary = bundle.summary().trim_end().to_owned();
    Prompt {
        id: Some(opencode_kit::client::message_id()),
        text: crate::attachments::path_lines(&summary, &attachments),
        display_text: Some(summary),
        attachments,
        ..Default::default()
    }
}

pub(super) fn close(s: &mut App, session: &str) {
    close_scrubber_app(s);
    let title = s.sessions.iter().find(|i| i.id == session).map(|i| i.title.clone()).filter(|t| !t.is_empty());
    *s.diag.status = format!("Sent to {}", title.as_deref().unwrap_or("the session"));
}

/// Settings › Developer.
pub fn settings_section(s: &App, p: &Pal) -> El {
    let on = s.settings.record_glitches;
    let keybind = crate::keymap::Bind::Rewind.label();
    crate::settings::section(
        p,
        opencode_i18n::t!("rune.settings.developer.title"),
        crate::settings::settings_card(
            p,
            "developer-list",
            [(
                "record-glitches",
                opencode_i18n::t!("rune.settings.developer.rewind.title"),
                opencode_i18n::t!("rune.settings.developer.rewind.description", keybind = keybind),
                crate::settings::switch(p, "record-glitches-switch", on)
                    .on_press(|s: &mut App| s.change_settings(|st| st.record_glitches = !st.record_glitches)),
            )],
        ),
    )
}