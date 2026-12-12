//! One pending steer's descent into the queue tray (its menu's Move to queue).
//!
//! A steered prompt rests in the timeline as its Pending bubble. Moving it back to the queue is
//! the same handoff the other way: the tray row mounts in the commit that takes the bubble away,
//! so the message face can fly down from the bubble's words into the row's words while the tray
//! opens around it. The write reply and the server's echo are confirmation, not the start: the
//! row is already there, and a refusal dissolves the transfer and brings the bubble back.
//!
//! Only `u-{id}/bubble` leaves; the tray's chrome stays at home.
//! Nothing here stores a `Tx`: a receipt is a record of an admitted state change, drained by the
//! caller that owns this commit's `Tx`.

use opencode_kit::model::Delivery;
use rune::{Anim, Curve, Easing, Live, Tx};

use super::QueueHost;
use super::machine::{Operation, Queue};

/// Duration (`s`) over which the tray row's actions ease in once the descending face lands.
pub const CHROME_FADE_SECS: f32 = 0.14;

/// How far a Pending face has got on its way down into its new tray row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    /// The row is mounted in this commit; the commit that owns a `Tx` still has to ask.
    Waiting,
    /// The launch is in the air (`chrome` held at `0` until Rune releases it on landing).
    Flying,
    /// Landed (`chrome` released to `1`); `chrome_fade` eases the row's actions in until `until_t`
    /// on the active window's animation clock (`until` on `clock()` for parked servers).
    Fading {
        until: f64,
        until_t: f64,
        last_t: f64,
        scale: f32,
    },
}

#[inline]
fn wake_scale(scale: f32) -> f64 {
    f64::from(scale).max(1e-3)
}

/// One Pending face travelling down into its new tray row.
#[derive(Clone, Debug)]
pub struct Descent {
    /// The inbox id whose face is moving.
    pub id: String,
    /// The pending face drawn last commit (`u-{id}/bubble`).
    pub from: String,
    /// The tray row's message-only face, mounted this commit.
    pub to: String,
    /// Held at `0` while the face is airborne; the row's actions follow it in on landing.
    pub chrome: Live<f32>,
    /// The queue attempt that admitted the move, unique per session.
    pub serial: u32,
    /// Where the transfer stands.
    pub phase: Phase,
}

/// Projects `id` into the tray in this commit and records its descent for the next
/// `flush`. Called only once the writer (or a fixture) has accepted the move.
pub(super) fn admit(host: &mut dyn QueueHost, session: &str, id: &str, serial: u32) {
    let is_steer = host
        .inboxes()
        .get(session)
        .and_then(|i| i.items.iter().find(|i| i.id == id))
        .is_some_and(|i| i.delivery == Delivery::Steer);
    if !is_steer {
        return;
    }
    // The tray row mounts this commit: the row set, not the write reply, decides whether it exists.
    if let Some(inbox) = host.inboxes_mut().get_mut(session) {
        inbox.set_delivery(id, Delivery::Queue);
    }
    let to = {
        let rows = super::edit::rows(host, session);
        let Some(row) = rows.iter().find(|r| r.id == id) else { return };
        // With no words or preview there is no text anchor to launch from: the row just appears.
        if row.text.is_empty() && row.preview.is_none() {
            return;
        }
        format!("{}/transfer-face", super::view::row_key(host.queue_ops().get(session), row))
    };
    let Some(queue) = host.queue_ops_mut().get_mut(session) else { return };
    queue.begin_descent(Descent {
        id: id.to_owned(),
        from: format!("u-{id}/bubble"),
        to,
        chrome: Live::new(1.0),
        serial,
        phase: Phase::Waiting,
    });
}

/// Asks this commit's `Tx` to fly every admitted descent whose source and target both exist and
/// the timeline is in a state to show it. Call from the handler or poll that owns the commit.
pub fn flush(host: &mut dyn QueueHost, tx: &mut Tx) -> bool {
    if !host.queue_ops().values().any(Queue::has_waiting_descent) {
        return false;
    }
    let armed: Vec<(String, Descent)> = host
        .queue_ops()
        .iter()
        .flat_map(|(session, queue)| queue.descents().filter(|d| d.phase == Phase::Waiting).map(|d| (session.clone(), d.clone())))
        .collect();
    let mut begun = false;
    for (session, d) in armed {
        // Wrong route/server/subagent view, scrolled away from the tail, reduced motion, Smooth
        // off, or a dock covering the tray (its rows unmount): snap straight to the final pose.
        if !host.queue_flights(&session) || host.dock_shown() {
            if host.active_session_id() == Some(session.as_str()) {
                tx.instant();
            }
            release(host, &session, d.serial);
            continue;
        }
        d.chrome.set(0.0);
        if let Some(queue) = host.queue_ops_mut().get_mut(&session) {
            queue.fly_descent(d.serial);
        }
        begun = true;
        tx.animated();
        tx.motion(opencode_ui::roll::SLIDE);
        tx.follow_edge();
        tx.launch_gated(d.from, d.to, d.chrome);
    }
    begun
}

/// Drops descents whose admission commit has passed without a `Tx` (a boot read or a sibling
/// event started the move). Asking for a launch now would find the tray row already mounted, so
/// the row stays put and only the face's travel is lost.
pub fn expire(host: &mut dyn QueueHost) -> bool {
    if !host.queue_ops().values().any(Queue::has_waiting_descent) {
        return false;
    }
    let stale: Vec<(String, u32)> = host
        .queue_ops()
        .iter()
        .flat_map(|(session, queue)| queue.descents().filter(|d| d.phase == Phase::Waiting).map(|d| (session.clone(), d.serial)))
        .collect();
    for (session, serial) in &stale {
        release(host, session, *serial);
    }
    !stale.is_empty()
}

/// Transitions landed flights (`chrome >= 1.0`) into their `0.14 s` action fade-in, then retires
/// completed fades cleanly at `0 Hz` without snapping `.live_opacity` early.
pub fn settle(host: &mut dyn QueueHost, now: f64, now_t: f64, scale: f32, active: bool) -> bool {
    if !host
        .queue_ops()
        .values()
        .any(|q| q.descent_needs_settle(now, now_t, scale, active))
    {
        return false;
    }
    let sessions: Vec<String> = host.queue_ops().keys().cloned().collect();
    let mut ended = Vec::new();
    for session in sessions {
        let Some(queue) = host.queue_ops_mut().get_mut(&session) else { continue };
        ended.extend(
            queue
                .settle_phase(now, now_t, scale, active)
                .into_iter()
                .map(|serial| (session.clone(), serial)),
        );
    }
    for (session, serial) in &ended {
        release(host, session, *serial);
    }
    !ended.is_empty()
}

/// Drops a descent whose row or bubble no longer stands as the move left it (a server delivery,
/// a shipped echo, a refused write). Leaves `chrome` at rest so the row is usable at once.
pub fn reconcile(host: &mut dyn QueueHost, session: &str) {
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

/// Clears one descent and releases its chrome.
pub(super) fn release(host: &mut dyn QueueHost, session: &str, serial: u32) {
    let Some(queue) = host.queue_ops_mut().get_mut(session) else { return };
    if let Some(d) = queue.descent(serial) {
        d.chrome.set(1.0);
    }
    queue.clear_descent(serial);
}

/// The fade the tray's actions take once the face has landed (`chrome` is held at 0 while it
/// flies, then set to 1 by Rune on the landing frame).
pub fn chrome_fade(chrome: &Live<f32>) -> rune::live::Binding<f32> {
    chrome
        .smooth_with(Anim::from(Curve::tween(CHROME_FADE_SECS, Easing::EASE_OUT)))
        .rest_with(Anim::from(Curve::tween(0.07, Easing::EXIT)))
}

impl Queue {
    /// Every descent this session still owns.
    pub fn descents(&self) -> impl Iterator<Item = &Descent> { self.descents.iter() }

    /// The descent with `serial`, if it is still this session's.
    pub fn descent(&self, serial: u32) -> Option<&Descent> {
        self.descents.iter().find(|d| d.serial == serial)
    }

    /// The descent carrying `id`'s face, which the tray draws in place of its words.
    pub fn descent_for(&self, id: &str) -> Option<&Descent> {
        self.descents.iter().rev().find(|d| d.id == id)
    }

    /// True when any descent is waiting for a `Tx` or has landed and needs its fade window armed.
    pub fn has_unsettled_descent(&self) -> bool {
        self.descents.iter().any(|d| match d.phase {
            Phase::Waiting => true,
            Phase::Flying => d.chrome.get() >= 1.0,
            Phase::Fading { .. } => false,
        })
    }

    /// Earliest post-landing `chrome_fade` `clock()` deadline across active descents.
    pub fn fading_due(&self) -> Option<f64> {
        self.descents
            .iter()
            .filter_map(|d| match d.phase {
                Phase::Fading { until, .. } => Some(until),
                _ => None,
            })
            .reduce(f64::min)
    }

    /// Earliest active-window `chrome_fade` wake deadline (`None` while paused at `0×` so a
    /// stopped animation clock never arms a spurious wake).
    pub fn active_fading_due(&self, now: f64, scale: f32) -> Option<f64> {
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        self.descents
            .iter()
            .filter_map(|d| match d.phase {
                Phase::Fading { until, .. } if until.is_finite() && until > now + 1e-6 => Some(until),
                _ => None,
            })
            .reduce(f64::min)
    }

    /// Earliest timer or post-landing `chrome_fade` deadline on `clock()` (used for parked servers).
    pub fn wake_due(&self) -> Option<f64> {
        self.due().into_iter().chain(self.fading_due()).reduce(f64::min)
    }

    /// Earliest timer or post-landing `chrome_fade` deadline on the active window (`None` for
    /// paused `0×` fades while preserving `clock()` operation bounds in [`Self::due`]).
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
        self.descents.iter().any(|d| match d.phase {
            Phase::Waiting => false,
            Phase::Flying => d.chrome.get() >= 1.0,
            Phase::Fading { until, until_t, last_t, scale: prev_scale } if active => {
                now_t + 1e-6 >= until_t
                    || (scale - prev_scale).abs() > 1e-6
                    || (scale > 0.0 && now + 1e-6 >= until && now_t > last_t + 1e-9)
            }
            Phase::Fading { until, .. } => now + 1e-6 >= until,
        })
    }

    pub(super) fn begin_descent(&mut self, descent: Descent) {
        self.descents.retain(|d| d.id != descent.id);
        self.descents.push(descent);
    }

    pub(super) fn fly_descent(&mut self, serial: u32) {
        if let Some(d) = self.descents.iter_mut().find(|d| d.serial == serial) {
            d.phase = Phase::Flying;
        }
    }

    /// Advances landed flights into [`Phase::Fading`] and returns serials whose `0.14 s` fade has
    /// completed (`tx.t() >= until_t` on the active server, `clock() >= until` when parked) so
    /// `.live_opacity` detaches only after reaching `1.0`.
    pub(super) fn settle_phase(&mut self, now: f64, now_t: f64, scale: f32, active: bool) -> Vec<u32> {
        let fade = f64::from(CHROME_FADE_SECS);
        let denom = wake_scale(scale);
        let mut ended = Vec::new();
        for d in &mut self.descents {
            match &mut d.phase {
                Phase::Flying if d.chrome.get() >= 1.0 => {
                    d.phase = Phase::Fading {
                        until: now + fade / denom,
                        until_t: now_t + fade,
                        last_t: now_t,
                        scale,
                    };
                }
                Phase::Fading { until, until_t, last_t, scale: prev_scale } if active => {
                    if now_t + 1e-6 >= *until_t {
                        ended.push(d.serial);
                    } else if (scale - *prev_scale).abs() > 1e-6 {
                        *prev_scale = scale;
                        *last_t = now_t;
                        *until = now + (*until_t - now_t).max(1e-3) / denom;
                    } else if scale > 0.0 && now + 1e-6 >= *until && now_t > *last_t + 1e-9 {
                        *last_t = now_t;
                        *until = now + (*until_t - now_t).max(1e-3) / denom;
                    }
                }
                Phase::Fading { until, .. } if !active && now + 1e-6 >= *until => {
                    ended.push(d.serial);
                }
                _ => {}
            }
        }
        ended
    }

    pub(super) fn clear_descent(&mut self, serial: u32) {
        self.descents.retain(|d| d.serial != serial);
    }
}
