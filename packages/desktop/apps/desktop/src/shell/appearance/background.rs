//! Moving a run's blocking work to the background, as OpenCode Desktop does
//! (`session/requests/steer-background.ts`, `requests/model.ts`, `timeline/message-timeline.tsx`).
//!
//! A steer moves the run's blocking shells and subagents to the background, so the agent reads
//! it at its next step. The move follows admission: the steer already waits in the inbox when
//! the moved work ends the step. It reads the blocking work once admitted, so work that started
//! meanwhile moves too, and makes no call when nothing blocks. Nothing is claimed: the server
//! moves each job once and ignores repeats. A steer's move drops its errors; ⌃B and the "Move
//! to background" hint beside Working report theirs.

use std::collections::HashSet;

use rune::{El, KeyEvent, Tx, row, text};

use opencode_kit::client::Write;
use opencode_kit::model::{Part, ToolStatus};

use crate::palette::Pal;
use crate::view::UI_MED;
use crate::{App, Route, Source};

/// The hint's accessible label: "Press ⌃B to move running work to the background".
pub fn hint_label() -> String {
    opencode_i18n::t!("session.background.moveInline", keybind = crate::keymap::Bind::Background.label())
}
const HINT_H: f32 = 24.0;
/// How long the latest blocking call runs before the hint shows, counted from when the call
/// started, so a quick command never flashes it and one already running shows it at once.
/// Official waits 300 (`message-timeline.tsx`'s `started + 300 - Date.now()`); here the hint
/// fades in over [`FADE_IN`], and a call that ends between 300 and 1000 would flash it for a
/// frame or two half drawn, so it waits 1000.
const HINT_DELAY_MS: i64 = 1000;
/// The hint's fade in and out, in seconds.
const FADE_IN: f32 = 0.18;
const FADE_OUT: f32 = 0.14;

pub struct Background {
    /// Steers sent while their session worked, by session and inbox id, until the server admits
    /// them.
    awaiting: HashSet<(String, String)>,
    /// The sessions the fixture's server moved work for, in order (`served.rs`).
    pub fixture_moves: Vec<String>,
    hint: Hint,
    /// The hint's opacity: 1 while [`Hint::Shown`]. Its own track eases it, as the call that
    /// shows or hides it lands in a commit no input caused, which mounts and unmounts at once.
    opacity: rune::Live<f32>,
}

impl Default for Background {
    fn default() -> Self {
        Self { awaiting: HashSet::default(), fixture_moves: Vec::new(), hint: Hint::default(), opacity: rune::Live::new(0.0) }
    }
}

/// Whether the hint shows for the open session's latest blocking call, as Desktop's
/// `settledBlockingPartID` (`message-timeline.tsx`): it waits for the call to have run
/// [`HINT_DELAY_MS`], then shows until another call is the latest or none blocks. It is
/// mounted, unseen, while it waits, so it fades in, and stays mounted while it fades out.
#[derive(Clone, Default, PartialEq)]
enum Hint {
    #[default]
    Hidden,
    Waiting { session: String, part: String, until: i64 },
    Shown { session: String, part: String },
    /// No call blocks any more: the hint fades out until `until`, then goes.
    Fading { session: String, until: i64 },
}

impl Hint {
    fn session(&self) -> Option<&str> {
        match self {
            Hint::Hidden => None,
            Hint::Waiting { session, .. } | Hint::Shown { session, .. } | Hint::Fading { session, .. } => Some(session),
        }
    }
    fn opacity(&self) -> f32 {
        if matches!(self, Hint::Shown { .. }) { 1.0 } else { 0.0 }
    }
}

/// What a poll saw: the open session (`active`) and its latest blocking call, with when it
/// started when a read said, at `now`. The wake [`step`] asks for comes back as the next
/// poll's `Seen`.
enum HintEvent<'a> {
    Seen { active: Option<&'a str>, latest: Option<(&'a str, &'a str, Option<i64>)>, now: i64 },
}

#[derive(Default)]
struct HintEffects {
    changed: bool,
    wake_ms: Option<i64>,
    /// The opacity to publish, and whether it lands at once (the hint is another session's).
    opacity: Option<(f32, bool)>,
}

fn step(state: &Hint, event: HintEvent<'_>) -> (Option<Hint>, HintEffects) {
    let HintEvent::Seen { active, latest, now } = event;
    let next = match (state, latest) {
        (Hint::Hidden, None) => return (None, HintEffects::default()),
        // A call that ended before its hint showed, or a hint another session left: nothing
        // shows to fade out.
        (Hint::Waiting { .. }, None) => Hint::Hidden,
        (hint, None) if hint.session() != active => Hint::Hidden,
        (Hint::Fading { until, .. }, None) if now < *until => {
            return (None, HintEffects { wake_ms: Some(until - now), ..HintEffects::default() });
        }
        (Hint::Fading { .. }, None) => Hint::Hidden,
        (Hint::Shown { session, .. }, None) => {
            Hint::Fading { session: session.clone(), until: now + (f64::from(FADE_OUT) * 1000.0).ceil() as i64 }
        }
        (Hint::Shown { session, part }, Some((s, p, _))) if session == s && part == p => {
            return (None, HintEffects::default());
        }
        (Hint::Waiting { session, part, until }, Some((s, p, _))) if session == s && part == p => {
            if now < *until {
                return (None, HintEffects { wake_ms: Some(until - now), ..HintEffects::default() });
            }
            Hint::Shown { session: s.to_owned(), part: p.to_owned() }
        }
        (_, Some((session, part, started))) => {
            let until = started.unwrap_or(now) + HINT_DELAY_MS;
            let (session, part) = (session.to_owned(), part.to_owned());
            if now < until { Hint::Waiting { session, part, until } } else { Hint::Shown { session, part } }
        }
    };
    let wake_ms = match &next {
        Hint::Waiting { until, .. } | Hint::Fading { until, .. } => Some(until - now),
        _ => None,
    };
    let snap = next.session() != state.session();
    let opacity = (snap || next.opacity() != state.opacity()).then_some((next.opacity(), snap));
    let changed = next != *state;
    (changed.then_some(next), HintEffects { changed, wake_ms, opacity })
}

/// After the frame's events: moves the hint's machine on for the open session. True when the
/// hint's visibility changed.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let active = match &*s.route {
        Route::Session { id, .. } => Some(id.as_str()),
        _ => None,
    };
    let latest = active.and_then(|id| last_blocking(s, id).map(|(part, started)| (id, part, started)));
    let (next, fx) = step(&s.appearance_state.background.hint, HintEvent::Seen { active, latest, now: *s.now_ms });
    if let Some(ms) = fx.wake_ms {
        tx.wake_after(std::time::Duration::from_millis(ms.max(0) as u64));
    }
    if let Some((to, other)) = fx.opacity {
        let opacity = &s.appearance_state.background.opacity;
        let _ = if other || *s.appearance_state.reduced_motion { opacity.snap(to) } else { opacity.set(to) };
    }
    if let Some(hint) = next {
        s.appearance_state.background.hint = hint;
    }
    fx.changed
}

/// The session's blocking work: the running shell calls and backgroundable Code Mode scripts
/// (`metadata.background == true`) of its latest unfinished reply, by part id
/// (`requests/background.ts`'s `blocking`, anomalyco/opencode#63391, #64790). Subagents always
/// run in the background, and a subagent's own session has no blocking moves.
pub fn blocking(s: &App, session: &str) -> Vec<String> {
    if s.root_of(session) != session || s.stops.has(session) || !s.session_busy(session) {
        return Vec::new();
    }
    let Some(reply) = s.transcripts.get(session).and_then(|t| t.open_reply()) else { return Vec::new() };
    reply.parts.iter().filter_map(|p| match p {
        Part::Tool(t)
            if t.status == ToolStatus::Running
                && (t.name == "shell" || (t.name == "execute" && t.payload.summary().meta_background == Some(true))) =>
        {
            Some(t.id.to_string())
        }
        _ => None,
    }).collect()
}

/// The session's latest blocking call and when it started running, with no heap allocation.
/// A stopped run, or one that isn't running, blocks on nothing: its aborted shells can still read
/// as running while the stop waits for the server to confirm it.
fn last_blocking<'a>(s: &'a App, session: &str) -> Option<(&'a str, Option<i64>)> {
    if s.root_of(session) != session || s.stops.has(session) || !s.session_busy(session) {
        return None;
    }
    rune::Tracked::untracked(&s.transcripts).get(session)?.open_reply()?.parts.iter().rev().find_map(|p| match p {
        Part::Tool(t)
            if t.status == ToolStatus::Running
                && (t.name == "shell" || (t.name == "execute" && t.payload.summary().meta_background == Some(true))) =>
        {
            Some((&*t.id, t.payload.summary().ran()))
        }
        _ => None,
    })
}

impl App {
    /// Steer `id` went to `session` while it worked: once the server admits it, it moves the
    /// blocking work. The fixture admits at once.
    pub fn steered(&mut self, session: &str, id: &str) {
        match *self.source {
            Source::Fixture => {
                self.move_blocking(session, true);
            }
            Source::Live { .. } => {
                self.appearance_state.background.awaiting.insert((session.to_owned(), id.to_owned()));
            }
        }
    }

    pub fn steer_reverted(&mut self, session: &str, id: &str) {
        self.appearance_state.background.awaiting.remove(&(session.to_owned(), id.to_owned()));
    }

    /// ⌃B and the hint: moves the open session's blocking work, reporting a failure.
    pub fn move_to_background(&mut self, tx: &mut Tx) -> bool {
        let Route::Session { id, .. } = (*self.route).clone() else { return false };
        tx.instant();
        self.move_blocking(&id, false)
    }

    fn move_blocking(&mut self, session: &str, quiet: bool) -> bool {
        let parts = blocking(self, session);
        if parts.is_empty() {
            return false;
        }
        match *self.source {
            Source::Fixture => {
                self.fixture_background(session, &parts);
                true
            }
            Source::Live { .. } => self.write(Write::Background { session: session.to_owned(), quiet }),
        }
    }
}

/// `session.inbox.*`: the server admitted a steer this app sent (`enqueued`, or a queued prompt
/// turned into a steer), so its move runs now.
pub fn admitted(s: &mut App, ty: &str, data: &serde_json::Value, sid: &str) {
    let Some(id) = data["inboxID"].as_str() else { return };
    let key = (sid.to_owned(), id.to_owned());
    match ty {
        "session.inbox.enqueued" | "session.inbox.delivery.changed" if data["delivery"].as_str() != Some("queue") && data["item"]["delivery"].as_str() != Some("queue") => {
            if s.appearance_state.background.awaiting.remove(&key) {
                s.move_blocking(sid, true);
            }
        }
        "session.inbox.delivered" | "session.inbox.cancelled" => {
            s.appearance_state.background.awaiting.remove(&key);
        }
        _ => {}
    }
}

/// ⌃B, Desktop's `session.background` keybind, while the open session has blocking work. With
/// none it passes on, so a text field's ⌃B still moves the caret back.
pub fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !crate::keymap::Bind::Background.matches_tx(ev, tx) {
        return false;
    }
    let Route::Session { id, .. } = (*s.route).clone() else { return false };
    if last_blocking(s, &id).is_none() {
        return false;
    }
    s.move_to_background(tx);
    true
}

/// "Move to background ⌃B" beside Working once the open run's latest blocking call has run a
/// moment ([`Hint`]), fading in and out as Desktop's does, on its own track. `lane`: the lane
/// is the run's, or the open session's last (where a hint fades out once the run ends). The lane's row places it, 8 after
/// Working's words and centred on them, or at its start while a thought stands in for them
/// (`session_view::timeline::tail::status_row`). Desktop's small ghost-faint
/// `Button` (`message-timeline.tsx:57-68`, `button.css:6-26,46-50,304-322`): 24 tall, 9 a side,
/// 4 corners, 6 between its words and keys, 13 px at 530 in `text-faint`, `overlay-hover` under
/// the pointer and `overlay-pressed` held, with no fade; its keys the neutral `Keybind`.
pub fn hint_version(s: &App, session: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let bg = &s.appearance_state.background;
    let mounted = match &bg.hint {
        Hint::Waiting { session: at, part, .. } | Hint::Shown { session: at, part } => {
            at == session && last_blocking(s, session).is_some_and(|(id, _)| id == part)
        }
        Hint::Fading { session: at, .. } => at == session,
        Hint::Hidden => return 0,
    };
    if !mounted {
        return 0;
    }
    let mut h = std::hash::DefaultHasher::new();
    (1u8, matches!(bg.hint, Hint::Shown { .. }), crate::keymap::overrides::version()).hash(&mut h);
    h.finish().max(1)
}

pub fn hint(s: &App, p: &Pal, session: &str, lane: bool) -> Option<El> {
    let bg = &s.appearance_state.background;
    let mounted = match &bg.hint {
        Hint::Waiting { session: at, part, .. } | Hint::Shown { session: at, part } => at == session && last_blocking(s, session).is_some_and(|(id, _)| id == part),
        Hint::Fading { session: at, .. } => at == session,
        Hint::Hidden => false,
    };
    if !lane || !mounted {
        return None;
    }
    let hint = row()
        .key("background-hint")
        .role("button")
        .label(hint_label())
        .h(HINT_H)
        .px(9.0)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
        .live_opacity(bg.opacity.smooth_with(rune::Curve::tween(FADE_IN, rune::Easing::EASE_OUT)).rest_with(rune::Curve::tween(FADE_OUT, rune::Easing::EASE_IN)))
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.move_to_background(tx);
        })
        .child(text(opencode_i18n::t!("session.background.moveRunning")).font(UI_MED).color(p.faint))
        .child(opencode_ui::keycap::chord(p, crate::keymap::Bind::Background.keycaps(), opencode_ui::keycap::Size::Sm, opencode_ui::keycap::Tone::Row));
    Some(if matches!(bg.hint, Hint::Shown { .. }) { hint } else { hint.inert().a11y_hidden() })
}
