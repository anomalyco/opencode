//! Matched flights into the queue tray from Pending and the composer's file card.
//!
//! A steered prompt rests in the timeline as its Pending bubble (`u-{id}/bubble`). Moving it back
//! to the queue mounts the tray row in the same commit that unmounts the bubble, handing single
//! paint ownership of the message words directly across via `El::matched` (`pending-words-{session}-{id}`)
//! while the empty bubble shell collapses and the tray opens around the row.

use opencode_kit::model::Delivery;
use opencode_ui::palette::Pal;
use rune::{El, Transition, Tween, Tx, row};
use std::rc::Rc;
use std::time::Duration;

use super::QueueHost;
use super::machine::{Operation, Queue};

/// Duration (`s`) over which the `El::matched` `SLIDE` (`Spring::new(0.36, 0.0)`) descent reaches rest.
pub const FLIGHT_SETTLE_SECS: f32 = 0.56;
/// Duration (`s`) over which the tray row's actions ease in once the descending face lands.
pub const CHROME_FADE_SECS: f32 = 0.14;

/// Dual wall-clock (`clock()`) and animation-clock (`tx.t()`) deadline window for a descent phase.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClockWindow {
    pub until: f64,
    pub until_t: f64,
    pub last_t: f64,
    pub scale: f32,
}

impl ClockWindow {
    #[inline]
    fn new(now: f64, now_t: f64, secs: f32, scale: f32) -> Self {
        let dur = f64::from(secs);
        Self {
            until: now + dur / wake_scale(scale),
            until_t: now_t + dur,
            last_t: now_t,
            scale,
        }
    }

    fn needs_settle(&self, now: f64, now_t: f64, scale: f32, active: bool) -> bool {
        if active {
            now_t + 1e-6 >= self.until_t
                || (scale - self.scale).abs() > 1e-6
                || (scale > 0.0 && now + 1e-6 >= self.until && now_t > self.last_t + 1e-9)
        } else {
            now + 1e-6 >= self.until
        }
    }

    fn step(&mut self, now: f64, now_t: f64, scale: f32, active: bool) -> bool {
        let denom = wake_scale(scale);
        if active {
            if now_t + 1e-6 >= self.until_t {
                return true;
            }
            if (scale - self.scale).abs() > 1e-6 {
                self.scale = scale;
                self.last_t = now_t;
                self.until = now + (self.until_t - now_t).max(1e-3) / denom;
            } else if scale > 0.0 && now + 1e-6 >= self.until && now_t > self.last_t + 1e-9 {
                self.last_t = now_t;
                self.until = now + (self.until_t - now_t).max(1e-3) / denom;
            }
            false
        } else {
            now + 1e-6 >= self.until
        }
    }
}

/// The match only lives until landing. The source generation outlives the flight so
/// reattaching the same file never reuses a key from a warm composer.
#[derive(Default)]
pub struct CardHandoff {
    generation: u64,
    flights: Vec<CardFlight>,
}

struct CardFlight {
    session: String,
    row: String,
    face: Face,
    window: ClockWindow,
}

enum Face {
    Ink(rune::Live<f32>),
    Card(Rc<CardFace>),
}

impl Face {
    fn card(&self) -> Option<&Rc<CardFace>> {
        match self {
            Self::Card(face) => Some(face),
            Self::Ink(_) => None,
        }
    }

    fn landed(&self) -> bool {
        matches!(self, Self::Ink(gate) if gate.get() > 0.0)
    }
}

/// The line owns the only flying surface. Its two faces share the handoff's lifetime:
/// the composer's two lines soften away as the localized queue label comes into focus.
pub(super) struct CardFace {
    key: String,
    caption: Box<dyn Fn(&Pal) -> El>,
    out: Tween<f32>,
    soften: Tween<f32>,
    shrink: Tween<f32>,
    incoming: Tween<f32>,
    focus: Tween<f32>,
}

impl CardFace {
    fn new(key: String, scale: f32, caption: Box<dyn Fn(&Pal) -> El>) -> Self {
        // Keep the outgoing corners clear of the narrowing clip. The same small
        // Gaussian as Transition::blur_replace stays on Rune's two-pass path at 2×.
        // Live tweens use wall time; the enclosing matched flight uses animation time.
        // Hold the caption for 25 ms; the count starts its fade at 60 ms.
        // Only the last 15 ms of the outgoing ink overlap the incoming ink.
        let exit = Duration::from_secs_f64(0.075 / wake_scale(scale));
        let enter = Duration::from_secs_f64(0.120 / wake_scale(scale));
        Self {
            key,
            caption,
            out: Tween::linear(1.5, 0.0, exit),
            soften: Tween::linear(0.0, 1.5, exit),
            shrink: Tween::linear(1.0, 0.84, exit),
            incoming: Tween::linear(-1.0, 1.0, enter),
            focus: Tween::linear(1.5, 0.0, enter),
        }
    }

    pub(super) fn count(&self, ink: El) -> El {
        ink.live_opacity(&self.incoming).live_blur(&self.focus)
    }

    pub(super) fn carry(&self, p: &Pal, line: El) -> El {
        // A pinned overlay keeps the original title and subtitle out of the count's
        // measurement, hit testing and accessible name. Its surface is already carried by the match.
        let caption = (self.caption)(p).key("file-caption").shrink_by(0.0)
            .live_opacity(&self.out).live_blur(&self.soften).live_scale(&self.shrink);
        let overlay = row().key("file-face").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center().inert().a11y_hidden().transition(Transition::none()).child(caption);
        line.child(overlay).matched(self.key.as_str()).matched_crop_centered().matched_motion(opencode_ui::roll::SLIDE)
    }
}

impl CardHandoff {
    pub fn generation(&self) -> u64 { self.generation }

    pub fn next_key(&self, file: &str) -> String {
        format!("queue-card:{}:{file}", self.generation)
    }

    pub fn is_flying(&self) -> bool { !self.flights.is_empty() }

    pub(super) fn face_for(&self, session: &str, row: &str) -> Option<Rc<CardFace>> {
        self.flights.iter().find(|f| f.session == session && f.row == row).and_then(|f| f.face.card()).cloned()
    }

    pub(super) fn ink_flying(&self, session: &str, row: &str) -> bool {
        self.flights.iter().any(|f| f.session == session && f.row == row && matches!(f.face, Face::Ink(_)))
    }

    pub(super) fn wake_due(&self, now: f64, scale: f32) -> Option<f64> {
        self.flights.iter().map(|f| f.window.until)
            .filter(|&until| scale > 0.0 && until > now + 1e-6).reduce(f64::min)
    }
}

/// Keep one face in charge until the ink lands. The normal queue wake also
/// retires interrupted launches that never get a paint.
fn carry(host: &mut dyn QueueHost, session: &str, row: String, face: Face, tx: &mut Tx) {
    let now = host.clock();
    let scale = animation_scale(host);
    let window = ClockWindow::new(now, tx.t(), FLIGHT_SETTLE_SECS, scale);
    let flights = &mut host.queue_card_mut().flights;
    flights.retain(|f| f.session != session || f.row != row);
    flights.push(CardFlight { session: session.to_owned(), row, face, window });
    #[cfg(target_arch = "wasm32")]
    crate::ui_split_bridge::arm_timers_wake(host, now, scale, tx);
    #[cfg(not(target_arch = "wasm32"))]
    super::arm_timers_wake(host, now, scale, tx);
}

pub(super) fn enqueue_ink(host: &mut dyn QueueHost, session: &str, row: String, tx: &mut Tx) -> rune::Live<f32> {
    let landed = rune::Live::new(0.0);
    carry(host, session, row, Face::Ink(landed.clone()), tx);
    landed
}

/// Hand the current source key to the count and arm the shared queue wake immediately.
pub fn enqueue_card(host: &mut dyn QueueHost, session: &str, prompt: &str, file: &str, caption: impl Fn(&Pal) -> El + 'static, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    crate::ui_split_bridge::enqueue_card(host, session, prompt, file, Box::new(caption), tx);
    #[cfg(not(target_arch = "wasm32"))]
    enqueue_card_boxed(host, session, prompt, file, Box::new(caption), tx);
}

#[inline(never)]
pub(crate) fn enqueue_card_boxed(host: &mut dyn QueueHost, session: &str, prompt: &str, file: &str, caption: Box<dyn Fn(&Pal) -> El>, tx: &mut Tx) {
    // Waiting outbox items can already have a visible row. Only the tray projection decides.
    let row = super::row_key_id(host.queue_ops().get(session), prompt);
    if !super::view::flight_targets_impl(host, session).iter().any(|(key, card)| *card && *key == row) { return; }
    let scale = animation_scale(host);
    let card = host.queue_card_mut();
    let face = Rc::new(CardFace::new(card.next_key(file), scale, caption));
    card.generation = card.generation.wrapping_add(1);
    tx.unclipped_flights();
    carry(host, session, row, Face::Card(face), tx);
}

/// Rewrites replace inbox ids. Compare the same origin keys as the tray, even
/// when it keeps the old rows mounted until a reorder is acknowledged.
fn reconcile_cards(host: &mut dyn QueueHost) -> bool {
    let flights = &host.queue_card().flights;
    if flights.is_empty() { return false; }
    let active = host.active_session_id().filter(|id| host.tray_flights(id));
    let targets = active.map(|id| super::view::flight_targets(host, id)).unwrap_or_default();
    let active = active.map(str::to_owned);
    let keep = |f: &CardFlight| Some(&f.session) == active.as_ref() && !f.face.landed()
        && targets.iter().any(|(key, card)| key == &f.row && *card == f.face.card().is_some());
    if flights.iter().all(keep) { return false; }
    host.queue_card_mut().flights.retain(keep);
    true
}

pub(super) fn settle_card(host: &mut dyn QueueHost, now: f64, now_t: f64, scale: f32) -> bool {
    // Editing, a covered tray or an optimistic action can retire a match without an inbox event.
    let changed = reconcile_cards(host);
    // Avoid touching the tracked queue slot on every frame of travel.
    if !host.queue_card().flights.iter().any(|f| f.window.needs_settle(now, now_t, scale, true)) { return changed; }
    let flights = &mut host.queue_card_mut().flights;
    let before = flights.len();
    flights.retain_mut(|f| !f.window.step(now, now_t, scale, true));
    changed || before != flights.len()
}

#[inline]
pub(super) fn animation_scale(host: &dyn QueueHost) -> f32 {
    let scale = host.time_scale();
    if scale.is_finite() { scale.max(0.0) } else { 1.0 }
}

/// How far a Pending face has got on its way down into its new tray row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    /// The row is mounted in this commit; the commit that owns a `Tx` still has to ask.
    Waiting,
    /// The `El::matched` flight is airborne (`RowReveal` holds `actions` at `0.0` until `until_t`).
    Flying(ClockWindow),
    /// Landed (`RowReveal` eases the row's actions in over `CHROME_FADE_SECS` until `until_t`).
    Fading(ClockWindow),
}

#[inline]
fn wake_scale(scale: f32) -> f64 {
    f64::from(scale).max(1e-3)
}

/// One Pending face travelling down into its new tray row.
#[derive(Clone, Debug, PartialEq)]
pub struct Descent {
    /// The inbox id whose face is moving.
    pub id: String,
    /// The queue attempt that admitted the move, unique per session.
    pub serial: u32,
    /// Where the transfer stands.
    pub phase: Phase,
}

impl Descent {
    /// True while the descending words still own the airborne `El::matched` handover and hold
    /// the tray row's action controls at `0.0`.
    #[inline]
    pub fn is_flying(&self) -> bool {
        matches!(self.phase, Phase::Waiting | Phase::Flying { .. })
    }
}

/// Projects `id` into the tray in this commit, records its descent for the next `flush`, and
/// returns the new `item_revision(id)` recorded on `inbox`. Called only once the writer (or a
/// fixture) has accepted the move.
pub(super) fn admit(host: &mut dyn QueueHost, session: &str, id: &str, serial: u32) -> Option<u64> {
    let is_steer = host
        .inboxes()
        .get(session)
        .and_then(|i| i.items.iter().find(|i| i.id == id))
        .is_some_and(|i| i.delivery == Delivery::Steer);
    if !is_steer {
        return None;
    }
    let rev = host.inboxes_mut().get_mut(session).and_then(|inbox| {
        inbox.set_delivery(id, Delivery::Queue);
        inbox.item_revision(id)
    });
    let has_text = {
        let rows = super::edit::rows(host, session);
        super::view::fits(rows.len()) && rows.iter().any(|r| r.id == id && (!r.text.is_empty() || r.preview.is_some()))
    };
    if !has_text {
        return rev;
    }
    if let Some(queue) = host.queue_ops_mut().get_mut(session) {
        queue.begin_descent(Descent {
            id: id.to_owned(),
            serial,
            phase: Phase::Waiting,
        });
    }
    rev
}

/// Asks this commit's `Tx` to fly every admitted descent whose source and target both exist and
/// the timeline is in a state to show it. Call from the handler or poll that owns the commit.
pub fn flush(host: &mut dyn QueueHost, tx: &mut Tx) -> bool {
    #[cfg(target_arch = "wasm32")]
    { crate::ui_split_bridge::flush_descents(host, tx) }
    #[cfg(not(target_arch = "wasm32"))]
    { flush_impl(host, tx) }
}

#[inline(never)]
pub(crate) fn flush_impl(host: &mut dyn QueueHost, tx: &mut Tx) -> bool {
    if !host.queue_ops().values().any(Queue::has_unsettled_descent) {
        return false;
    }
    let armed: Vec<(String, Descent)> = host
        .queue_ops()
        .iter()
        .flat_map(|(session, queue)| {
            queue
                .descents()
                .filter(|d| d.phase == Phase::Waiting)
                .map(|d| (session.clone(), d.clone()))
        })
        .collect();
    let now = host.clock();
    let scale = animation_scale(host);
    let mut begun = false;
    for (session, d) in armed {
        if !host.queue_flights(&session) || host.dock_shown() {
            if host.active_session_id() == Some(session.as_str()) {
                tx.instant();
            }
            #[cfg(target_arch = "wasm32")]
            crate::ui_split_bridge::release_descent(host, &session, d.serial);
            #[cfg(not(target_arch = "wasm32"))]
            release(host, &session, d.serial);
            continue;
        }
        if let Some(queue) = host.queue_ops_mut().get_mut(&session) {
            queue.fly_descent(d.serial, now, tx.t(), scale);
        }
        begun = true;
        tx.animated();
        tx.motion(opencode_ui::roll::SLIDE);
        tx.follow_edge();
        tx.unclipped_flights();
    }
    begun
}

/// Drops descents whose admission commit has passed without a `Tx` (a boot read or a sibling
/// event started the move).
pub fn expire(host: &mut dyn QueueHost) -> bool {
    if !host.queue_ops().values().any(Queue::has_waiting_descent) {
        return false;
    }
    let stale: Vec<(String, u32)> = host
        .queue_ops()
        .iter()
        .flat_map(|(session, queue)| {
            queue
                .descents()
                .filter(|d| d.phase == Phase::Waiting)
                .map(|d| (session.clone(), d.serial))
        })
        .collect();
    for (session, serial) in &stale {
        release(host, session, *serial);
    }
    !stale.is_empty()
}

/// Transitions landed `El::matched` descents into their `0.14 s` action fade-in, then retires
/// completed fades cleanly at `0 Hz`.
pub fn settle(host: &mut dyn QueueHost, now: f64, now_t: f64, scale: f32, active: bool) -> bool {
    if !host
        .queue_ops()
        .values()
        .any(|q| q.descent_needs_settle(now, now_t, scale, active))
    {
        return false;
    }
    let sessions: Vec<String> = host.queue_ops().keys().cloned().collect();
    let mut changed = false;
    let mut ended = Vec::new();
    for session in sessions {
        let Some(queue) = host.queue_ops_mut().get_mut(&session) else { continue };
        let (advanced, done) = queue.settle_phase(now, now_t, scale, active);
        changed |= advanced;
        ended.extend(done.into_iter().map(|serial| (session.clone(), serial)));
    }
    for (session, serial) in &ended {
        release(host, session, *serial);
    }
    changed || !ended.is_empty()
}

/// Drops a descent whose row or bubble no longer stands as the move left it (a server delivery,
/// a shipped echo, a refused write).
pub fn reconcile(host: &mut dyn QueueHost, session: &str) {
    // Parked servers also reconcile inbox events, but never own the visible tray.
    if host.queue_card().is_flying() && host.tray_flights(session) { reconcile_cards(host); }
    let Some(queue) = host.queue_ops().get(session) else { return };
    if queue.descents.is_empty() {
        return;
    }
    let stale: Vec<u32> = queue
        .descents()
        .filter(|d| {
            let item = host.inboxes().get(session).and_then(|inbox| inbox.items.iter().find(|i| i.id == d.id));
            let delivered = host.transcripts().get(session).is_some_and(|t| t.contains_id(&d.id));
            delivered || item.is_none_or(|i| i.delivery != Delivery::Queue)
        })
        .map(|d| d.serial)
        .collect();
    for serial in stale {
        release(host, session, serial);
    }
}

/// Clears one descent.
pub(crate) fn release(host: &mut dyn QueueHost, session: &str, serial: u32) {
    let Some(queue) = host.queue_ops_mut().get_mut(session) else { return };
    queue.clear_descent(serial);
}

fn phase_due(phase: &Phase) -> Option<f64> {
    match phase {
        Phase::Flying(w) | Phase::Fading(w) => Some(w.until),
        Phase::Waiting => None,
    }
}

impl Queue {
    /// Every descent this session still owns.
    pub fn descents(&self) -> impl Iterator<Item = &Descent> { self.descents.iter() }

    /// The descent with `serial`, if it is still this session's.
    pub fn descent(&self, serial: u32) -> Option<&Descent> {
        self.descents.iter().find(|d| d.serial == serial)
    }

    /// The descent carrying `id`'s face.
    pub fn descent_for(&self, id: &str) -> Option<&Descent> {
        self.descents.iter().rev().find(|d| d.id == id)
    }

    /// True when any descent is waiting for a `Tx`.
    pub fn has_unsettled_descent(&self) -> bool {
        self.descents.iter().any(|d| d.phase == Phase::Waiting)
    }

    /// Earliest flight-settle or post-landing action-fade `clock()` deadline across active descents.
    pub fn fading_due(&self) -> Option<f64> {
        self.descents.iter().filter_map(|d| phase_due(&d.phase)).reduce(f64::min)
    }

    /// Earliest active-window flight-settle or action-fade wake deadline (`None` while paused at `0×`).
    pub fn active_fading_due(&self, now: f64, scale: f32) -> Option<f64> {
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        self.descents
            .iter()
            .filter_map(|d| phase_due(&d.phase))
            .filter(|&until| until.is_finite() && until > now + 1e-6)
            .reduce(f64::min)
    }

    /// Earliest timer or descent deadline on `clock()` (used for parked servers).
    pub fn wake_due(&self) -> Option<f64> {
        self.due().into_iter().chain(self.fading_due()).reduce(f64::min)
    }

    /// Earliest timer or descent deadline on the active window.
    pub fn active_wake_due(&self, now: f64, scale: f32) -> Option<f64> {
        self.due().into_iter().chain(self.active_fading_due(now, scale)).reduce(f64::min)
    }

    /// The id an optimistic Requeue has put in the tray while the write is out.
    pub(super) fn requeueing(&self) -> Option<&str> {
        match self.running() {
            Some((_, Operation::Requeue { id })) => Some(id),
            _ => None,
        }
    }

    pub(super) fn has_waiting_descent(&self) -> bool {
        self.descents.iter().any(|d| d.phase == Phase::Waiting)
    }

    pub(super) fn descent_needs_settle(&self, now: f64, now_t: f64, scale: f32, active: bool) -> bool {
        self.descents.iter().any(|d| match &d.phase {
            Phase::Waiting => false,
            Phase::Flying(w) | Phase::Fading(w) => w.needs_settle(now, now_t, scale, active),
        })
    }

    pub(super) fn begin_descent(&mut self, descent: Descent) {
        self.descents.retain(|d| d.id != descent.id);
        self.descents.push(descent);
    }

    pub(super) fn fly_descent(&mut self, serial: u32, now: f64, now_t: f64, scale: f32) {
        if let Some(d) = self.descents.iter_mut().find(|d| d.serial == serial) {
            d.phase = Phase::Flying(ClockWindow::new(now, now_t, FLIGHT_SETTLE_SECS, scale));
        }
    }

    /// Advances settled [`Phase::Flying`] descents into [`Phase::Fading`] and returns serials whose
    /// `0.14 s` action fade has completed.
    pub(super) fn settle_phase(&mut self, now: f64, now_t: f64, scale: f32, active: bool) -> (bool, Vec<u32>) {
        let mut advanced = false;
        let mut ended = Vec::new();
        for d in &mut self.descents {
            match &mut d.phase {
                Phase::Flying(w) => {
                    if w.step(now, now_t, scale, active) {
                        d.phase = Phase::Fading(ClockWindow::new(now, now_t, CHROME_FADE_SECS, scale));
                        advanced = true;
                    }
                }
                Phase::Fading(w) => {
                    if w.step(now, now_t, scale, active) {
                        ended.push(d.serial);
                    }
                }
                Phase::Waiting => {}
            }
        }
        (advanced, ended)
    }

    pub(super) fn clear_descent(&mut self, serial: u32) {
        self.descents.retain(|d| d.serial != serial);
    }
}