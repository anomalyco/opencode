//! "Jump to latest": the arrow over the timeline's bottom edge while you read more than a screen
//! up (`session/timeline/virtualizer.tsx`, `interaction.ts`). Pressing it glides to the end, and
//! the timeline follows new content again once it lands.
mod bytes;
mod glide;
pub mod styles;
pub use glide::{poll_glide, watch_glide};

use std::collections::{HashMap, HashSet};

use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Live, Tx, col, el, row, spacer};
use rune_kit::ScrollBar;
use rune_knobs::Group;

use crate::TimelineHost;
use crate::follow::{self, Effect, Event, Follow};
use crate::knobs::{JUMP_PLACE, JUMP_STYLE};
use crate::palette::Pal;
use crate::returning::{self, Returning};
use crate::style::DOCK_SIDE;

/// ⌥⇧⌘K › Jump to latest: visual surface/placement style and horizontal position.
pub const GROUP: Group = Group::new("Jump to latest", "jump-latest", &[JUMP_STYLE, JUMP_PLACE])
    .under("Experimental");

/// Where the pills over the composer sit (Settings › Preferences › Background activity,
/// `useComposerLaneAlignment`): at the lane's start, centred, or at its end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
}

/// Desktop's `jumpThreshold` (`interaction.ts:125`): more than the viewport's height, and at
/// least 400 above the end. Desktop's viewport runs under the header and the composer, so its
/// height is the pane's (`TimelineHost::timeline_frame`), not the rows' window above the composer.
const THRESHOLD: f32 = 400.0;
/// At the right, the gap the jump button and the subagent capsule leave above the composer
/// (the pill lane's `pb-2.5`, `composer-lane.tsx:36`).
pub const GAP: f32 = 10.0;
/// A composer pill's height (`[data-composer-pill]`, `composer-lane.css:7`).
pub const CHIP_H: f32 = 32.0;
/// The capsule's lane: its chip and that gap, kept clear under the timeline's last row.
pub fn chip_height() -> f32 { if crate::style::hover_none() { 44.0 } else { CHIP_H } }

/// The room the pills take over the composer: their lane while any shows.
pub fn lane(pills: bool) -> f32 { if pills { chip_height() + GAP } else { 0.0 } }

/// Resting clearance for the last row. While reading history the text can
/// slide behind the floating buttons, right down to the composer.
pub fn fade<S: TimelineHost>(s: &S, lane: f32) -> f32 { lane + s.knobs().get(&crate::knobs::COMPOSER_FADE) }

/// Where each session's timeline stands against its end.
#[derive(Default)]
pub struct Ends {
    /// Each session's follow state; one not listed follows its end ([`Follow::Following`]).
    /// `far` is tracked separately in `far_sessions`/`far_track` so crossing the Jump to latest
    /// threshold while detached never bumps the enclosing `Tracked<Ends>` read by `timeline-fade`.
    follow: HashMap<String, Follow>,
    /// Sessions currently past the Jump to latest threshold (always a subset of non-`Following`).
    far_sessions: std::cell::RefCell<HashSet<String>>,
    /// Dedicated `Tracked` signal touched when `far_sessions` changes behind `&Ends`.
    far_track: rune::Tracked<()>,
    /// Where each timeline was last drawn, for its place when it shows again.
    pub recall: crate::recall::Recall,
    /// The place coming back as its session opens again (`returning`).
    returning: Returning,
    /// Places read in an earlier run, for timelines this run hasn't drawn yet.
    saved: HashMap<String, (String, f32)>,
    /// The place each timeline was last held at through a settle ([`held`]).
    held: std::cell::RefCell<HashMap<String, (String, f32)>>,
    /// Each session's Jump to latest as drawn ([`Look`]), moved without a view.
    looks: std::cell::RefCell<HashMap<String, Look>>,
    /// Active smooth return-to-end glide watch, cleared on landing, reopen, or interruption.
    gliding: std::cell::RefCell<Option<glide::GlideWatch>>,
}

/// Jump to latest's fade and rise for one session. Crossing the threshold moves these alone
/// ([`far`]), so showing or hiding the button builds none of the timeline. A live offset moves
/// on one curve whichever way it goes, so the rise is split over two layers: `rise_in` moves
/// as it shows (the in curve), `rise_out` as it hides (the out curve). At rest they stand at
/// this state's place, `[0, 0]` and `[0, 0]` shown, `[0, 0]` and `[0, rise]` hidden, so
/// crossing again and again never drifts. A crossing while the last move still runs sends that
/// layer back, so the button turns where it is instead of bouncing between two curves.
/// Explicit mounted/unmounted state for a vertical `Live<[f32; 2]>` lift track (`jump-lane`,
/// `jump-centre`), snapping on initial mount or under Reduce Motion and gliding on changes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum LiftSlot {
    #[default]
    Unmounted,
    Mounted(f32),
}

impl LiftSlot {
    fn sync(self, live: &Live<[f32; 2]>, target: Option<f32>, quiet: bool, room: Fit) -> Self {
        let Some(y) = target else {
            return Self::Unmounted;
        };
        if room == Fit::Measuring { return self; }
        if quiet || matches!(self, Self::Unmounted) {
            live.snap([0.0, y]);
        } else if self != Self::Mounted(y) {
            live.set([0.0, y]);
        }
        Self::Mounted(y)
    }
}

static NEXT_LOOK_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Clone)]
struct Look {
    id: u64,
    fade: Live<f32>,
    rise_in: Live<[f32; 2]>,
    rise_out: Live<[f32; 2]>,
    lane_lift: Live<[f32; 2]>,
    centre_lift: Live<[f32; 2]>,
    footer: crate::fold::Footer,
    moved: std::rc::Rc<std::cell::Cell<Moved>>,
    lifts: std::rc::Rc<std::cell::Cell<(LiftSlot, LiftSlot)>>,
    fit: std::rc::Rc<std::cell::Cell<Fit>>,
}

/// The last move a [`Look`] made.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Moved {
    shown: bool,
    rise: f32,
    /// When it started, on the host's clock (seconds).
    at: f64,
    /// Whether it moved `rise_in`, not `rise_out`.
    by_in: bool,
}

impl Look {
    fn new(shown: bool, rise: f32) -> Self {
        Self {
            id: NEXT_LOOK_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            fade: Live::new(if shown { 1.0 } else { 0.0 }),
            rise_in: Live::new([0.0; 2]),
            rise_out: Live::new([0.0, if shown { 0.0 } else { rise }]),
            lane_lift: Live::new([0.0; 2]),
            centre_lift: Live::new([0.0; 2]),
            footer: crate::fold::Footer::new(),
            moved: std::rc::Rc::new(std::cell::Cell::new(Moved { shown, rise, at: f64::NEG_INFINITY, by_in: false })),
            lifts: std::rc::Rc::new(std::cell::Cell::new((LiftSlot::Unmounted, LiftSlot::Unmounted))),
            fit: std::rc::Rc::new(std::cell::Cell::new(Fit::Measuring)),
        }
    }

    /// Moves to shown or hidden at `now`, `rise` points below where it shows; one already there
    /// stays. `settle`: the seconds the longer curve takes, after which both layers are at rest.
    /// Under reduced motion it lands at once, with no fade and no rise.
    fn show(&self, shown: bool, rise: f32, reduced: bool, now: impl FnOnce() -> f64, settle: f64) {
        let was = self.moved.get();
        if reduced {
            self.fade.snap(if shown { 1.0 } else { 0.0 });
            self.rise_in.snap([0.0; 2]);
            self.rise_out.snap([0.0; 2]);
            self.moved.set(Moved { shown, rise: 0.0, at: f64::NEG_INFINITY, by_in: false });
            return;
        }
        if shown == was.shown && rise == was.rise {
            return;
        }
        let now = now();
        let settled = now - was.at >= settle;
        if shown == was.shown && !settled {
            return;
        }
        if settled && !was.shown {
            // At rest while hidden (`fade == 0`), nothing shows: put both layers back on the hidden
            // place so repeated crossings never drift without snapping `jump-rise` while visible.
            let rest = |live: &Live<[f32; 2]>, at: [f32; 2]| {
                if live.get() != at { live.snap(at); }
            };
            rest(&self.rise_in, [0.0; 2]);
            rest(&self.rise_out, [0.0, rise]);
        }
        if shown == was.shown {
            self.moved.set(Moved { rise, ..was });
            return;
        }
        self.fade.set(if shown { 1.0 } else { 0.0 });
        // The layer that moves lands the pair on this state's offset; the other stays at rest.
        let by_in = if settled { shown } else { was.by_in };
        let (layer, other) = if by_in { (&self.rise_in, &self.rise_out) } else { (&self.rise_out, &self.rise_in) };
        layer.set([0.0, if shown { 0.0 } else { rise } - other.get()[1]]);
        self.moved.set(Moved { shown, rise, at: now, by_in });
    }
}

pub use opencode_ui::scroller::Place;

impl Ends {
    fn sync_far(&self, id: &str, far: bool) -> bool {
        let mut set = self.far_sessions.borrow_mut();
        let changed = if far { set.insert(id.to_owned()) } else { set.remove(id) };
        if changed {
            rune::Tracked::touch(&self.far_track);
        }
        changed
    }

    fn current_follow(&self, id: &str) -> Follow {
        let far = self.far_sessions.borrow().contains(id);
        match self.follow.get(id) {
            None | Some(Follow::Following) => Follow::Following,
            Some(Follow::Detached { .. }) => Follow::Detached { far },
            Some(Follow::Anchored { key, .. }) => Follow::Anchored { key: key.clone(), far },
        }
    }

    /// Whether session `id`'s timeline stands more than a screen up, where Jump to latest shows.
    pub fn far(&self, id: &str) -> bool {
        let _ = &*self.far_track;
        self.far_sessions.borrow().contains(id)
    }

    /// Non-subscribing read of [`Self::far`] for per-frame polls (`line_reveal`) and
    /// per-session memo keys.
    pub fn is_far_untracked(&self, id: &str) -> bool { self.far_sessions.borrow().contains(id) }

    /// Updates `far` while `id` is already detached without taking `&mut self`, avoiding a write
    /// bump on the outer `Tracked<Ends>`. Returns `None` only when `at_end` must also flip.
    pub fn try_set_far_detached(&self, id: &str, far: bool) -> Option<bool> {
        if self.due(id) { return Some(false); }
        if self.at_end(id) { return (!far).then_some(false); }
        Some(self.sync_far(id, far))
    }

    /// Whether session `id`'s timeline follows its end, where what lands shows.
    pub fn at_end(&self, id: &str) -> bool { self.follow.get(id).is_none_or(Follow::following) }

    /// A window-level launch bypasses the timeline mask. Use it only when
    /// the destination is pinned and the way out of the composer is clear.
    pub fn can_launch_prompt(&self, id: &str) -> bool {
        self.at_end(id) && !self.recall.marks(id).has_activity_lane()
    }

    /// A timeline that mounts afresh starts on its end.
    pub fn forget(&mut self, id: &str) { if self.due(id) { self.returning = Returning::Idle; } self.reset_follow(id); self.recall.forget(id); }

    fn reset_follow(&mut self, id: &str) {
        self.follow.remove(id);
        self.sync_far(id, false);
        self.saved.remove(id);
        self.held.borrow_mut().remove(id);
        self.looks.borrow_mut().remove(id);
        self.clear_glide(id);
    }

    /// Bounds scroll/recall state to active sessions plus up to `max_closed` closed sessions so
    /// Undo Close Tab (⇧⌘T) preserves scroll position without unbounded growth.
    pub fn retain_bounded(&mut self, keep: &dyn Fn(&str) -> bool, max_closed: usize) {
        self.recall.clear_closed_contacts(keep);
        // Every map that holds a session, so a closed one that followed its end (in `looks`,
        // `held` and `recall`, never `follow`) is pruned too.
        let mut closed: Vec<String> = self.follow.keys().chain(self.saved.keys()).filter(|id| !keep(id)).cloned().collect();
        closed.extend(self.looks.borrow().keys().chain(self.held.borrow().keys()).filter(|id| !keep(id)).cloned());
        closed.extend(self.recall.sessions().into_iter().filter(|id| !keep(id)));
        closed.sort();
        closed.dedup();
        if closed.len() <= max_closed {
            return;
        }
        let keep_closed: std::collections::HashSet<&str> = closed[closed.len() - max_closed..].iter().map(String::as_str).collect();
        let kept = |id: &str| keep(id) || keep_closed.contains(id);
        self.follow.retain(|id, _| kept(id));
        let mut far = self.far_sessions.borrow_mut();
        let before = far.len();
        far.retain(|id| kept(id));
        if far.len() != before {
            rune::Tracked::touch(&self.far_track);
        }
        drop(far);
        self.saved.retain(|id, _| kept(id));
        self.held.borrow_mut().retain(|id, _| kept(id));
        self.looks.borrow_mut().retain(|id, _| kept(id));
        self.retain_glide(&kept);
        self.recall.retain(&kept);
    }

    /// Where session `id`'s timeline was read when it last showed, scrolled up: its first row
    /// showing and how far below the top that row's top stood. `None` while it follows its end.
    pub fn place(&self, id: &str) -> Option<(String, f32)> {
        if self.at_end(id) { return None; }
        self.recall.place(id).or_else(|| self.saved.get(id).cloned())
    }

    /// Places from an earlier run (`places`): each timeline stands there, not on its end, until
    /// it's drawn and read again.
    pub fn restore(&mut self, places: Vec<Place>) {
        for p in places {
            self.sync_far(&p.session, p.far);
            self.follow.insert(p.session.clone(), Follow::Detached { far: p.far });
            self.saved.insert(p.session, (p.row, p.at));
        }
    }

    /// Where each of `sessions` stands, for those not on their end.
    pub fn places<'a>(&self, sessions: impl Iterator<Item = &'a str>) -> Vec<Place> {
        sessions.filter_map(|id| self.place(id).map(|(row, at)| Place { session: id.to_owned(), row, at, far: self.far(id) })).collect()
    }

    /// Whether session `id`'s place is coming back, waiting for its row (`returning`).
    pub fn due(&self, id: &str) -> bool { self.due_row(id).is_some() }
    /// The row session `id`'s coming place waits for.
    pub fn due_row(&self, id: &str) -> Option<&str> { self.returning.due().filter(|(due, _)| *due == id).map(|(_, row)| row) }

    /// A poll at `now` found session `id`'s row missing: true while its place waits on (read the
    /// page above, and poll again soon), false once it's given up and the timeline follows its end.
    pub fn wait(&mut self, id: &str, now: f64) -> bool {
        match returning::step(&mut self.returning, returning::Event::Missing { session: id, now }) {
            Some(returning::Effect::ReadOn) => true,
            Some(returning::Effect::GiveUp) => { self.forget(id); false }
            _ => false,
        }
    }

    /// A page came for session `id` without its place's row: the place waits again from the next
    /// poll, as pages read on up to it.
    pub fn progress(&mut self, id: &str) { returning::step(&mut self.returning, returning::Event::Page { session: id }); }

    /// Session `id` is opened again. Read scrolled up, it comes back to its place once its
    /// transcript has the place's row ([`Ends::land`]), with Jump to latest as it was; otherwise
    /// its timeline mounts afresh on its end and follows it.
    pub fn reopen(&mut self, id: &str) {
        self.clear_glide(id);
        let place = self.place(id);
        returning::step(&mut self.returning, returning::Event::Reopen { session: id, place: place.as_ref().map(|(row, at)| (row.as_str(), *at)) });
        if place.is_none() {
            // Reuse row measurements, but never page against the last visit’s viewport.
            self.recall.clear_viewport(id);
            self.reset_follow(id);
        }
    }

    /// Reopens `id` without taking `&mut self` (avoiding a write bump on `Tracked<Ends>`) when
    /// `returning` is `Idle` and `id` already has no `follow` or `saved` entry to remove.
    pub fn try_reopen_at_end(&self, id: &str) -> bool {
        if self.returning.due().is_some() || self.follow.contains_key(id) || self.saved.contains_key(id) {
            return false;
        }
        self.recall.clear_viewport(id);
        self.sync_far(id, false);
        self.held.borrow_mut().remove(id);
        self.looks.borrow_mut().remove(id);
        self.clear_glide(id);
        true
    }

    /// Session `id`'s transcript has its coming place's row: put the place back in this commit,
    /// so the frame that first draws its rows draws them there, a virtual row out of the mounted
    /// window included (`Tx::scroll_key_to`).
    pub fn land(&mut self, id: &str, tx: &mut Tx) {
        let Some(returning::Effect::Land { row, at }) = returning::step(&mut self.returning, returning::Event::Here { session: id }) else { return };
        self.held.borrow_mut().insert(id.to_owned(), (row.clone(), at));
        tx.instant();
        tx.scroll_key_to(row, at);
    }

    /// Steps session `id`'s follow state (`follow::step`); `None` steps a timeline that belongs
    /// to no session as a detached one. Returns the hold to make.
    pub fn step(&mut self, id: Option<&str>, event: Event) -> Option<Effect> {
        let Some(id) = id else { return follow::step(Follow::Detached { far: false }, event).1 };
        let cur = self.current_follow(id);
        self.follow.remove(id);
        let (next, effect) = follow::step(cur, event);
        self.sync_far(id, next.far());
        self.clear_glide(id);
        if next == Follow::Following {
            self.saved.remove(id);
            self.held.borrow_mut().remove(id);
            if self.due(id) { self.returning = Returning::Idle; }
        } else {
            self.follow.insert(id.to_owned(), next);
        }
        effect
    }

    /// Whether `event` would change session `id`'s follow state. A viewport reports where it
    /// stands after every scroll; a report that changes nothing mustn't write the state the
    /// timeline's region reads, which would build every row again.
    /// A place coming back (`returning`) changes nothing: while it waits, the viewport stands on
    /// its loading look's end, which says nothing about where its reader is.
    pub fn moves(&self, id: &str, event: Event) -> bool {
        if self.due(id) {
            return false;
        }
        let now = self.current_follow(id);
        follow::step(now.clone(), event).0 != now
    }

    pub fn set_far(&mut self, id: &str, far: bool) { self.step(Some(id), Event::Far(far)); }
    pub fn set_at_end(&mut self, id: &str, at: bool) { self.step(Some(id), Event::AtEnd(at)); }
}

/// `Tx::settle` for a change that lands what's moving, which also carries every stick-to-bottom
/// viewport to its end. The open timeline read up from its end (its reader's place, or one kept
/// from the last run) isn't settled: the change applies at once (`Tx::instant`) and the place is
/// put back in the same commit, so neither the carry nor a row the commit hasn't laid out yet can
/// take it to its end. Motion has a cause: the reader, never a change landing.
pub fn settle<S: TimelineHost>(s: &S, tx: &mut Tx) {
    settle_held(tx, held(s).as_ref());
}

/// The displayed timeline's place a settle must keep: its session, its first row showing and where.
/// A place read again within a point of the one kept last is that one, so holding it twice puts
/// it on the same pixel (the drawn rect it's read from is snapped to pixels; the offset isn't).
pub fn held<S: TimelineHost>(s: &S) -> Option<(String, String, f32)> {
    let id = s.displayed_session_id()?;
    let (row, at) = s.ends().place(id)?;
    let mut last = s.ends().held.borrow_mut();
    let at = match last.get(id) {
        Some((r, a)) if *r == row && (a - at).abs() < 1.0 => *a,
        _ => at,
    };
    last.insert(id.to_owned(), (row.clone(), at));
    Some((id.to_owned(), row, at))
}

/// [`settle`] with the place already read ([`held`]).
pub fn settle_held(tx: &mut Tx, held: Option<&(String, String, f32)>) {
    let Some((_, row, at)) = held else {
        tx.settle();
        return;
    };
    tx.instant();
    tx.scroll_key_to(row.clone(), *at);
}

/// How far below its place the button stands while hidden (`translate-y-1`); none under
/// reduced motion.
fn rise<S: TimelineHost>(s: &S) -> f32 {
    if quiet(s) { 0.0 } else { s.knobs().get(&crate::knobs::JUMP_RISE) }
}

fn quiet<S: TimelineHost>(s: &S) -> bool {
    s.reduced_motion() || s.software_decorative_reduced()
}

/// Moves session `id`'s button to `shown` through its [`Look`], if it's drawn.
fn show_look<S: TimelineHost>(s: &S, id: &str, shown: bool) {
    let settle = s.knobs().get(&crate::knobs::JUMP_IN).max(s.knobs().get(&crate::knobs::JUMP_OUT)) as f64;
    if let Some(look) = s.ends().looks.borrow().get(id) {
        look.show(shown, rise(s), quiet(s), || s.clock(), settle);
    }
}

/// Returns `session` to following its end, clearing any saved or returning place, hiding
/// Jump to latest, and invalidating its retained overlay region.
pub fn return_to_end<S: TimelineHost>(s: &mut S, session: &str) {
    s.ends_mut().set_at_end(session, true);
    show_look(s, session, false);
    let _ = s.invalidate_jump_controls(session);
}

/// Records whether session `id`'s timeline stands far enough up to show the button, and shows
/// or hides it through its [`Look`]. Showing or hiding builds the view around the timeline
/// again, so the button's Tab stop and accessibility follow at once ([`over_scroll`]); the
/// timeline's own region reads no `far` and is reused. A report that stops the timeline
/// following its end builds too, for the composer and disclosures that read [`Ends::at_end`].
fn far<S: TimelineHost>(id: &str) -> impl Fn(&mut S, bool) -> bool + 'static {
    let id = id.to_owned();
    move |s: &mut S, far| {
        if let Some(changed) = s.ends().try_set_far_detached(&id, far) {
            if changed {
                show_look(s, &id, far);
                return !s.invalidate_jump_controls(&id);
            }
            return false;
        }
        let (was_at_end, was_far) = (s.ends().at_end(&id), s.ends().far(&id));
        s.ends_mut().set_far(&id, far);
        let shown = s.ends().far(&id);
        show_look(s, &id, shown);
        if s.ends().at_end(&id) != was_at_end {
            return true;
        }
        shown != was_far && !s.invalidate_jump_controls(&id)
    }
}

/// Records whether session `id`'s timeline shows its end; skips rebuild when view state ignores it.
fn at_end<S: TimelineHost>(id: &str) -> impl Fn(&mut S, bool) -> bool + 'static {
    let id = id.to_owned();
    move |s: &mut S, at| {
        if at { s.ends().clear_glide(&id); }
        if !s.ends().moves(&id, Event::AtEnd(at)) { return false; }
        let was_far = s.ends().is_far_untracked(&id);
        s.ends_mut().set_at_end(&id, at);
        let outer = s.loading_older(&id)
            || s.is_session_live(&id)
            || !crate::timeline::is_fully_projected(s, &id)
            || s.working_state().settling_row_key(&id).is_some();
        outer || (s.ends().is_far_untracked(&id) != was_far && !s.invalidate_jump_controls(&id))
    }
}

/// The default arrow shares the activity capsule's surface and height.
pub fn face(p: &Pal, knobs: &rune_knobs::Knobs) -> El {
    styles::face_today(p, knobs)
}

/// Measure both controls and the lane in the same layout pass. A cold read is
/// provisional: never spring from the estimate into the first painted frame.
#[derive(Clone, Copy, PartialEq)]
enum Fit { Measuring, Beside, Above }

fn fit(pills_key: &str, style: styles::JumpStyle, last: &std::cell::Cell<Fit>, required: impl FnOnce(f32, f32) -> f32) -> Fit {
    if crate::timeline::hold_layout_rects(&[pills_key, "activity-lane"]) {
        if style.fixed_width().is_none() { let _ = crate::timeline::keep_layout_rect("jump-latest"); }
        return last.get();
    }
    let quant4 = |r: [f32; 4]| (r[2] * 0.25).ceil() * 4.0;
    let pills = rune::memo::layout_with(pills_key, quant4);
    let button = style.fixed_width()
        .map(|w| (w * 0.25).ceil() * 4.0)
        .or_else(|| rune::memo::layout_with("jump-latest", quant4));
    let need = pills.zip(button).map(|(p, b)| required(p, b));
    let crowded = rune::memo::layout_with("activity-lane", move |r| need.is_some_and(|w| w > quant4(r)));
    let out = match (need, crowded) {
        (Some(_), Some(false)) => Fit::Beside,
        (Some(_), Some(true)) => Fit::Above,
        _ => Fit::Measuring,
    };
    last.set(out);
    out
}

/// `None` puts the button in the activity row; otherwise centre it at this lift.
fn floating_fit<S: TimelineHost>(s: &S, pills_key: Option<&str>, style: styles::JumpStyle, lift: f32, last: &std::cell::Cell<Fit>) -> (Option<f32>, Fit) {
    let align = s.lane_align();
    let centre = s.knobs().get(&JUMP_PLACE) as usize == 1 || align == Align::End;
    let room = match pills_key {
        None => Fit::Beside,
        Some(_) if centre && align == Align::Center => Fit::Above,
        Some(key) => fit(key, style, last, |pills, button| {
            if centre {
                2.0 * (pills + GAP) + button
            } else if align == Align::Center {
                pills + 2.0 * (GAP + button)
            } else {
                pills + GAP + button
            }
        }),
    };
    let offset = if room == Fit::Beside { centre.then_some(lift) } else { Some(lift.max(styles::crowded_lift())) };
    (offset, room)
}

/// Eager timelines build the prompt before the overlay; virtual rows can build it after.
pub(crate) fn footer<S: TimelineHost>(s: &S, id: &str) -> crate::fold::Footer {
    let ends = s.ends();
    let mut looks = ends.looks.borrow_mut();
    if let Some(look) = looks.get(id) { return look.footer.clone(); }
    looks.entry(id.to_owned()).or_insert_with(|| Look::new(ends.is_far_untracked(id), rise(s))).footer.clone()
}

/// The opaque skirt must reach the composer even with stacked controls.
pub(crate) fn prompt_cover() -> f32 { styles::crowded_lift() + chip_height() + 8.0 }

/// Height of the linear top fade below the stationary session header (`session-identity-header.tsx:61-64`).
pub(crate) const TOP_FADE_HEIGHT: f32 = 16.0;

/// Reserve `top` points above the scroll for the stationary session header,
/// its 16 pt gradient (`session-identity-header.tsx:61-64`) and the scrollbar.
pub fn timeline_scroll_with_top<S: TimelineHost>(
    s: &S,
    p: &Pal,
    id: &str,
    scroll: El,
    top: f32,
) -> El {
    let edge = s.knobs().get(&crate::knobs::COMPOSER_FADE);
    let mut scroll = scroll
        .on_far_from_bottom_if(THRESHOLD, s.timeline_frame(), far::<S>(id))
        .on_at_bottom_if(at_end::<S>(id));
    if !crate::timeline::EAGER_ROWS.get()
        && let Some(layer_id) = s.timeline_pose_layer_id(p, id)
    {
        scroll = scroll.retained_layer(
            rune::present::RetainedLayerSpec::new(layer_id).with_scroll(
                rune::present::ScrollConfig::vertical(rune::present::PopulatedRange::default(), 0.0),
            ),
        );
    }
    scroll = scroll.scroll_bar_styled(crate::palette::scroll_bar(p).track_offset(top, 0.0).hover_target());
    // `session-identity-header.tsx:61-64`: 16 pt linear ramp below the header. Only when a sticky
    // disclosure header is physically clamped at the top edge does `timeline_with_top` swap to a
    // sticky-exempt `ScrollFade::below_sticky()` inside `scroll-{id}`; otherwise this stationary
    // sibling overlay stays `PoseOnly`-safe while offscreen disclosures remain expanded.
    let fade_top = top > 0.0 && !s.ends().recall.marks(id).has_clamped_sticky();
    // A lifted image paints above the overlay. Let it inherit the ramp until it lands,
    // then return to the fixed overlay so scrolling can reuse the retained layer.
    let landing = fade_top && matches!(*s.media_store().header_fade, crate::images::viewer::HeaderFade::ImageLanding);
    let top_fade = (fade_top && !landing).then(|| {
        el().key("timeline-top-fade")
            .transition(rune::Transition::none())
            .pin(Some(10.0), Some(top), Some(10.0), None)
            .h(TOP_FADE_HEIGHT)
            .linear_gradient(std::f32::consts::PI, [(0.0, p.bg_base), (1.0, p.bg_base.alpha(0.0))])
            .inert()
            .a11y_hidden()
    });
    // The floating controls cover only their own footprints. The fade ends
    // at the composer, independent of which controls are currently visible.
    let bottom_fade = (edge > 0.0).then(|| {
        let bg = p.bg_base;
        let stops = [
            (0.0, bg),
            (0.25, bg.alpha(0.84)),
            (0.50, bg.alpha(0.50)),
            (0.75, bg.alpha(0.16)),
            (1.0, bg.alpha(0.0)),
        ];
        el().key("timeline-bottom-fade")
            .pin(Some(10.0), None, Some(10.0), Some(0.0))
            .h(edge)
            .linear_gradient(0.0, stops)
            .inert()
            .a11y_hidden()
    });
    // Matched images inherit the stage clip as they lift and land. Keep the scrollport
    // full-height so its header spacer, scroll anchors and scrollbar stay in place.
    let stage = with_prefixed_key("timeline-stage-", id, |k| col().key(k))
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .mt(top)
        .clip_fade_linear(0.0, if landing { TOP_FADE_HEIGHT } else { 0.0 }, 0.0, 0.0)
        .child(scroll.mt(-top));
    let fade = with_prefixed_key("timeline-fade-", id, |k| col().key(k))
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .w_full()
        .fill(p.bg_base)
        .clip_soft(0.0);
    let fade = if top > 0.0 { fade.corners([10.0, 10.0, 0.0, 0.0]) } else { fade };
    fade.child(stage).children(top_fade).children(bottom_fade)
}

/// The timeline `scroll` with the button and the `pills` (the subagent capsule, the todo pill)
/// floating over its bottom edge. The timeline runs down to the composer and fades out into its
/// top edge, under the pills (p248); at its end its last row stands clear over them (t1129), and
/// they ride up as the docks under it grow. At the right (the ⌥⇧⌘K Composer default) the button
/// ends where the composer ends, on the capsule's row; centred, it's Desktop's.
///
/// `top`: the height of the session header stuck over the timeline's top, which the
/// older-history ring sits under.
pub fn over<S: TimelineHost>(s: &S, p: &Pal, id: &str, scroll: El, pills: Vec<El>, top: f32) -> El {
    let scroll_fade = timeline_scroll_with_top(s, p, id, scroll, top);
    over_scroll(s, p, id, scroll_fade, pills, top).scroll_bar_hover(&format!("scroll-{id}"))
}

/// [`over`] taking an already-built `timeline-fade` subtree from [`timeline_scroll_with_top`].
pub fn over_scroll<S: TimelineHost>(s: &S, p: &Pal, id: &str, scroll_fade: El, pills: Vec<El>, top: f32) -> El {
    let pill_count = pills.len();
    over_scroll_counted(s, p, id, scroll_fade, pill_count, pills, top)
}

/// Like [`over_scroll`], taking an explicit logical `pill_count` when `pills` is wrapped inside
/// a single cached region element that may itself be empty.
pub fn over_scroll_counted<S: TimelineHost>(s: &S, p: &Pal, id: &str, scroll_fade: El, pill_count: usize, pills: Vec<El>, top: f32) -> El {
    let (jump_lane, overlay) = controls_counted(s, p, id, pill_count, pills);
    scroll_area(s, p, id, scroll_fade, top).child(jump_lane).children(overlay)
}

/// The `"timeline-area"` wrapper holding `scroll_fade` and the top `"older-loading"` indicator,
/// keeping the bottom overlays separate so callers can mount [`controls_counted`] outside a
/// cached timeline region.
pub fn scroll_area<S: TimelineHost>(s: &S, p: &Pal, id: &str, scroll_fade: El, top: f32) -> El {
    col().key("timeline-area").grow(1.0).shrink().min_h(0.0).w_full().child(scroll_fade)
        .children((s.loading_older(id) && !s.ends().at_end(id) && !s.ends().due(id)).then(|| {
            row().key("older-loading").pin(Some(0.0), Some(top + 12.0), Some(0.0), None)
                .center().inert().child(styles::older_loading_pill(p, s.software_decorative_reduced()))
        }))
}

/// Bottom-pinned `"jump-lane"` (`"activity-lane"` + `pills`) and any stacked or composer-rim
/// `"jump-latest"` overlay (`"jump-centre"` / `"jump-dock-tab"`).
pub fn controls_counted<S: TimelineHost>(s: &S, p: &Pal, id: &str, pill_count: usize, pills: Vec<El>) -> (El, Option<El>) {
    let (ends, knobs, quiet) = (s.ends(), s.knobs(), quiet(s));
    let shown = ends.is_far_untracked(id) && !ends.due(id);
    let init_rise = if quiet { 0.0 } else { knobs.get(&crate::knobs::JUMP_RISE) };
    let look = {
        let mut looks = ends.looks.borrow_mut();
        if let Some(l) = looks.get(id) { l.clone() } else { let l = Look::new(shown, init_rise); looks.insert(id.to_owned(), l.clone()); l }
    };
    let settle = knobs.get(&crate::knobs::JUMP_IN).max(knobs.get(&crate::knobs::JUMP_OUT)) as f64;
    look.show(shown, init_rise, quiet, || s.clock(), settle);
    let style = styles::JumpStyle::from_knob(knobs.get(&JUMP_STYLE));
    let placement = styles::placement(style);
    let executing = style == styles::JumpStyle::LatestPill && s.is_session_executing(id);
    let rim_attached = matches!(placement, styles::Placement::ComposerRim { .. }) && s.composer_rim_card();
    let (has_pills, align) = (pill_count > 0 && !pills.is_empty(), s.lane_align());
    let (knob_stamp, hover_none, dock_w) = (crate::knobs::jump_knobs_stamp(knobs), crate::style::hover_none(), crate::style::dock_w());
    let settled_sw = crate::style::settled_software();
    let pal_key = (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp());
    let btn_key = (id, look.id, (shown, executing, rim_attached, quiet, hover_none, settled_sw), opencode_i18n::locale().id(), (crate::scroller::device_scale().to_bits(), rune::text::font_epoch()), knob_stamp, pal_key);
    let (offset, pills_bottom, centre_dy, room) = match placement {
        styles::Placement::Floating { lift } => {
            let (offset, room) = if has_pills { with_prefixed_key("activity-pills-", id, |k| floating_fit(s, Some(k), style, lift, &look.fit)) }
                else { floating_fit(s, None, style, lift, &look.fit) };
            (offset, GAP, offset.map(|y| styles::LIFT_DEFAULT - y), room)
        }
        styles::Placement::ComposerRim { end_inset } => {
            let room = if !shown || !has_pills { Fit::Beside } else if align == Align::End { Fit::Above } else {
                with_prefixed_key("activity-pills-", id, |k| fit(k, style, &look.fit, |pills, button| {
                    pills + (if align == Align::Center { 2.0 } else { 1.0 }) * (end_inset + button + GAP)
                }))
            };
            let base = if rim_attached { 0.0 } else { styles::TAB_DETACHED_LIFT };
            (None, if room == Fit::Beside { GAP } else { base + styles::TAB_H + 6.0 }, None, room)
        }
    };
    let (was_lane, was_centre) = look.lifts.get();
    // Keep the exit at its last position; while hidden, snap before the next entrance.
    look.lifts.set((
        was_lane.sync(&look.lane_lift, Some(GAP - pills_bottom), quiet, room),
        was_centre.sync(&look.centre_lift, centre_dy.filter(|_| shown), quiet, room),
    ));
    // Even while measuring, controls occupy their current lift targets (Rune snaps first read).
    let pills_h = if has_pills { GAP - look.lane_lift.get()[1] + chip_height() } else { 0.0 };
    let jump_h = match placement {
        _ if !shown => 0.0,
        styles::Placement::ComposerRim { .. } => styles::TAB_H + if rim_attached { 0.0 } else { styles::TAB_DETACHED_LIFT },
        _ if centre_dy.is_some() => styles::LIFT_DEFAULT - look.centre_lift.get()[1] + chip_height(),
        _ => lane(true),
    };
    let controls = pills_h.max(jump_h);
    let landing = room != Fit::Measuring && was_lane == LiftSlot::Unmounted;
    look.footer.sync(fade(s, 0.0).max(if controls > 0.0 { controls + 8.0 } else { 0.0 }), quiet || landing);
    let build_button = || rune::region_with("jump-rise", btn_key, || {
        // Timeline knobs: 0.15 s in, 0.11 s out, rising 4 pt as it shows (`translate-y-1`).
        let (enter, leave) = (crate::knobs::jump(knobs, true), crate::knobs::jump(knobs, false));
        let mut button = styles::face_styled(p, style, knobs, executing, quiet, shown, rim_attached)
            .live_offset(look.rise_out.smooth_with(leave));
        // Stay mounted while hidden for smooth live fades, but `inert` with no `on_press` allocs.
        if shown {
            let (target, session) = (format!("scroll-{id}"), id.to_owned());
            button = button.on_press(move |s: &mut S, tx: &mut Tx| {
                if !s.ends().far(&session) { return; }
                return_to_end(s, &session);
                if s.reduced_motion() {
                    tx.instant();
                    tx.scroll_to_y(target.clone(), f32::MAX);
                } else { watch_glide(s, &session, tx); tx.scroll_to_bottom(target.clone()); }
                if tx.by_keys() { s.focus_composer(tx); }
            });
        } else { button = button.inert(); }
        el().shrink_by(0.0).live_opacity(look.fade.smooth_with(enter).rest_with(leave)).live_offset(look.rise_in.smooth_with(enter)).child(button)
    });
    let inline_btn = matches!(placement, styles::Placement::Floating { .. }) && offset.is_none();
    let build_lane = |pill_group: Option<El>| {
        let mut activity = row().key("activity-lane").w_full().max_w(dock_w).min_h(chip_height()).center_y();
        if !quiet { activity = activity.animate_layout().animated_changes().motion(opencode_ui::roll::SLIDE); }
        let mut activity = match align {
            Align::Start => activity.children(pill_group).child(spacer()),
            Align::End => activity.child(spacer()).children(pill_group),
            Align::Center => activity.child(spacer()).children(pill_group.map(|grp| {
                row().key("activity-centre").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center().child(grp)
            })),
        };
        if inline_btn { activity = activity.child(build_button()); }
        row().pin(Some(0.0), None, Some(0.0), Some(GAP)).px(DOCK_SIDE).center()
            .live_offset(look.lane_lift.smooth_with(opencode_ui::roll::SLIDE)).child(activity)
    };
    let jump_lane = if has_pills {
        let grp = with_prefixed_key("activity-pills-", id, |k| row().key(k).shrink().min_w(0.0).center_y().children(pills));
        build_lane(Some(grp)).key("jump-lane")
    } else {
        rune::region_with("jump-lane", (id, look.id, quiet, align, dock_w.to_bits(), hover_none, inline_btn, inline_btn.then_some(btn_key)), || build_lane(None))
    };
    let overlay = match placement {
        styles::Placement::Floating { .. } => offset.map(|_| rune::region_with("jump-centre", btn_key, || {
            row().pin(Some(0.0), None, Some(0.0), Some(styles::LIFT_DEFAULT))
                .center().live_offset(look.centre_lift.smooth_with(opencode_ui::roll::SLIDE)).child(build_button())
        })),
        styles::Placement::ComposerRim { end_inset } => Some(rune::region_with("jump-dock-tab", (btn_key, dock_w.to_bits()), || {
            let (tab_slot, tab_bottom) = if rim_attached {
                let pad_x = 8.0_f32.min(end_inset);
                (el().key("jump-tab-clip").pt(12.0).px(pad_x).mr((end_inset - pad_x).max(0.0)).clip_soft(0.0).child(build_button()), 0.0)
            } else { (el().key("jump-tab-slot").mr(end_inset).child(build_button()), styles::TAB_DETACHED_LIFT) };
            row().pin(Some(0.0), None, Some(0.0), Some(tab_bottom)).px(DOCK_SIDE).justify_center().items_end()
                .child(row().w_full().max_w(dock_w).items_end().child(spacer()).child(tab_slot))
        })),
    };
    (jump_lane, overlay)
}
