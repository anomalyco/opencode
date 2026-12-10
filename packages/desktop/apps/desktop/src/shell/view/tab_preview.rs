//! Desktop's tab hover preview (`tab-popover.tsx`, `tab-popover-machine.ts`, `tab-popover.css`):
//! resting on a session tab for 750 ms shows a card with its project, its whole title, its
//! folder, and (when multiple servers are listed and the tab isn't on the built-in server) its
//! server name; once one has shown, the next tab's card shows at once while the pointer hops
//! across tabs within 500 ms. It comes and goes without animating, snapped under a top tab
//! (`bottom-start`, 6 away) or beside a side tab (`right-start` / `left-start` in RTL, 6 away,
//! `#63074`). A drag, a press, a rename or the tab's menu keeps it away.
//!
//! Two machines, as in Desktop: [`Card`] is Kobalte's `HoverCard` on the hovered tab with the
//! tab's `popoverOpen` (`tab-nav.tsx:182-185, 535-550`), and [`State`] is the preview shared by
//! every strip (`TabPreviewState`), which hears the card open and close.

use rune::machine::Attempt;

use super::*;

/// The hover before a card first shows (`TAB_PREVIEW_OPEN_DELAY_MS`).
const OPEN_DELAY: f64 = 0.75;
/// After a card closes, the next tab's opens at once within this (`TAB_PREVIEW_SKIP_WINDOW_MS`).
const SKIP_WINDOW: f64 = 0.5;
/// Settle delay after the last tab-strip scroll tick before opening a warm preview card.
const SCROLL_SETTLE_SECS: f64 = 0.14;
const PREVIEW_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7461_6270_7265_7673);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScrollSurface {
    TabGroups = 0,
    Sections = 1,
    Consolidated = 2,
    Customize = 3,
}

#[derive(Default)]
struct ScrollGate {
    until: Option<f64>,
    offsets: [Option<[f32; 2]>; 4],
    /// Keeps slow scrolls across wide tabs suppressed after native scroll claims the wheel gesture
    /// until either the pointer physically moves or the settle window finishes.
    wheel_pointer_still: bool,
    last_pointer: Option<[f32; 2]>,
}
/// The card (`width: 256px; padding: 12px; gap: 4px; border-radius: 6px`).
const W: f32 = 256.0;
// The card's `font-variant-numeric: tabular-nums` reaches every line.
const PROJECT: TextStyle = TextStyle::new(13.0, 440.0).lh(19.5).tracking(-0.04).features("\"tnum\"");
const TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(19.5).tracking(-0.04).features("\"tnum\"");
/// The server's line (`[data-slot="server"]`: 13 at 440 on `--line-height-compact`, 16).
const SERVER: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04).features("\"tnum\"");

/// `TabPreviewState`: `cold` waits the full open delay; `open` and `warm` (just closed) open the
/// next preview at once. `instant` marks a preview opened during such a streak (Desktop's card
/// has no entrance either way, `tab-popover.css:28-45`).
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Cold { attempt: Attempt },
    Open { attempt: Attempt, tab: String, anchor: String, instant: bool },
    /// Closed a moment ago, until `until` on the app's clock (`warm.start`).
    Warm { attempt: Attempt, until: f64, instant: bool },
}

impl Default for State {
    fn default() -> State {
        State::Cold { attempt: Attempt(0) }
    }
}

/// `TabPreviewEvent`. `Closed` is also `owner.disposed`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event<'a> {
    Opened { tab: &'a str, anchor: &'a str },
    Closed(&'a str),
    WarmExpired { attempt: Attempt },
}

/// `transitionTabPreview`. The warm timer is the `until` the state carries, so `warm.start`
/// and `warm.clear` have nothing left to do.
pub fn step(state: &mut State, event: Event<'_>, now: f64) {
    match event {
        Event::Opened { tab, anchor } => {
            if matches!(state, State::Open { tab: t, anchor: a, .. } if t == tab && a == anchor) {
                return;
            }
            let attempt = attempt(state);
            let instant = !matches!(state, State::Cold { .. });
            // Another tab's preview takes over at once and closes the one that was up.
            *state = State::Open { attempt, tab: tab.to_owned(), anchor: anchor.to_owned(), instant };
        }
        Event::Closed(tab) => {
            let State::Open { attempt, tab: t, instant, .. } = state else { return };
            if t != tab {
                return;
            }
            *state = State::Warm { attempt: Attempt(attempt.0 + 1), until: now + SKIP_WINDOW, instant: *instant };
        }
        Event::WarmExpired { attempt: due } => {
            if let State::Warm { attempt, .. } = state
                && *attempt == due
            {
                *state = State::Cold { attempt: due };
            }
        }
    }
}

fn attempt(state: &State) -> Attempt {
    match state {
        State::Cold { attempt } | State::Open { attempt, .. } | State::Warm { attempt, .. } => *attempt,
    }
}

/// `selectTabPreviewOpenDelay`: Kobalte reads it as the pointer enters a tab.
fn open_delay(state: &State) -> f64 {
    if matches!(state, State::Cold { .. }) { OPEN_DELAY } else { 0.0 }
}

/// Kobalte's `HoverCard` on the hovered tab, with that tab's `popoverOpen`.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Card {
    /// The pointer is on no tab.
    #[default]
    Away,
    /// The pointer rests on `tab` and its card is closed, refused or shut by its menu: it asks
    /// again only when the pointer comes back (Kobalte opens on `pointerenter`), however often
    /// the tab says the pointer is on it.
    Resting { tab: String, anchor: String },
    /// The pointer entered `tab`: its card asks to open at `at` (`openWithDelay`), unless the
    /// pointer leaves first (`cancelOpening`).
    Waiting { tab: String, anchor: String, at: f64 },
    /// `tab` took the card (`popoverOpen`): it shows while nothing blocks it.
    Asked { tab: String, anchor: String },
}

/// The card, and the preview it feeds. `card` and `scroll` live behind interior mutability so
/// transient hover and scroll transitions (`Away`/`Waiting`/`Resting`) never bump `Tracked<Preview>`;
/// only real `Open`/`Closed` state changes take `&mut self.gestures.tab_preview`.
#[derive(Default)]
pub struct Preview {
    card: std::cell::RefCell<Card>,
    scroll: std::rc::Rc<std::cell::RefCell<ScrollGate>>,
    state: State,
}

/// Observes scroll-offset movement on a sidebar tab scroller so warm tab previews stay suppressed
/// through native scroll ownership and trackpad momentum, settling once scroll stops.
pub(crate) fn watch_scroll(s: &App, surface: ScrollSurface) -> impl Fn(rune::ScrollPos) + 'static {
    let gate = rune::Tracked::untracked(&s.gestures.tab_preview).scroll.clone();
    let idx = surface as usize;
    move |at: rune::ScrollPos| {
        let mut g = gate.borrow_mut();
        let moved = g.offsets[idx].is_some_and(|prev| {
            (prev[0] - at.offset[0]).abs() > 0.01 || (prev[1] - at.offset[1]).abs() > 0.01
        });
        g.offsets[idx] = Some(at.offset);
        if moved
            && matches!(
                at.source,
                rune::ScrollSource::Direct
                    | rune::ScrollSource::Momentum
                    | rune::ScrollSource::EdgeReturn
            )
        {
            let (_, _, now) = rune::scroll_watch_state();
            let next = now + SCROLL_SETTLE_SECS;
            g.until = Some(g.until.map_or(next, |cur| cur.max(next)));
        }
    }
}

impl App {
    /// Records wheel activity over a scrollable tab strip so speculative warm previews defer
    /// until scroll settles without mutating `Tracked<Preview>`.
    pub(crate) fn preview_scroll_wheel(&self, tx: &mut Tx) {
        self.clear_hover_prefetch(tx);
        let settle = tx.clock() + SCROLL_SETTLE_SECS;
        let wake_at = {
            let p = rune::Tracked::untracked(&self.gestures.tab_preview);
            let mut g = p.scroll.borrow_mut();
            let until = g.until.map_or(settle, |cur| cur.max(settle));
            g.until = Some(until);
            g.wheel_pointer_still = true;
            until
        };
        tx.wake_at_key(PREVIEW_WAKE_KEY, wake_at);
    }

    /// Notes physical pointer movement on a `TabStrip` so deliberate hover after scroll settles
    /// is never mistaken for a still-pointer scroll pass.
    pub(crate) fn preview_pointer_moved(&self, at: [f32; 2], tx: &mut Tx) {
        let p = rune::Tracked::untracked(&self.gestures.tab_preview);
        let mut g = p.scroll.borrow_mut();
        if g.last_pointer.is_some_and(|prev| (prev[0] - at[0]).abs() > 0.5 || (prev[1] - at[1]).abs() > 0.5) {
            g.wheel_pointer_still = false;
        }
        g.last_pointer = Some(at);
        tx.live_only();
    }

    /// The pointer came onto (`inside`) or left a `TabStrip` tab `id` (anchored at `t-{id}`).
    pub(crate) fn preview_hover(&mut self, id: &str, inside: bool, tx: &mut Tx) {
        let anchor = format!("t-{id}");
        self.preview_hover_at(id, &anchor, inside, tx);
    }

    /// The pointer came onto (`inside`) or left tab `id`, whose row element is keyed `anchor`.
    pub(crate) fn preview_hover_at(&mut self, id: &str, anchor: &str, inside: bool, tx: &mut Tx) {
        let now = tx.clock();
        self.expire_preview(now);
        let shown = self.previewed().map(|(t, a)| (t.to_owned(), a.to_owned()));
        let scroll_until = {
            let p = rune::Tracked::untracked(&self.gestures.tab_preview);
            let mut g = p.scroll.borrow_mut();
            let active = g.until.is_some_and(|u| now + 1e-6 < u);
            if active || (inside && g.wheel_pointer_still) {
                let next = now + SCROLL_SETTLE_SECS;
                let until = g.until.map_or(next, |cur| cur.max(next));
                g.until = Some(until);
                Some(until)
            } else {
                g.until = None;
                None
            }
        };
        // A draft has no session, so it never takes the card (`!props.session`).
        let draft = self.tab(id).is_some_and(crate::tabs::Tab::is_draft);
        {
            let p = rune::Tracked::untracked(&self.gestures.tab_preview);
            let mut card = p.card.borrow_mut();
            if !inside {
                // Leaving the tab cancels its opening, and the pointer off the tab and its card
                // closes it (`onHoverOutside`, `closeDelay` 0).
                if matches!(&*card, Card::Waiting { tab, .. } | Card::Asked { tab, .. } | Card::Resting { tab, .. } if tab == id) {
                    *card = Card::Away;
                }
            } else if !matches!(&*card, Card::Waiting { tab, anchor: a, .. } | Card::Asked { tab, anchor: a } | Card::Resting { tab, anchor: a } if tab == id && a == anchor) {
                *card = if draft {
                    Card::Resting { tab: id.to_owned(), anchor: anchor.to_owned() }
                } else {
                    let at = (now + open_delay(&p.state)).max(scroll_until.unwrap_or(now));
                    Card::Waiting { tab: id.to_owned(), anchor: anchor.to_owned(), at }
                };
            }
        }
        self.settle_preview(now, tx);
        // The strip draws its hover by hover groups, so only the card opening or closing changes
        // what the view draws; a hover that doesn't runs no view.
        let now_shown = self.previewed().map(|(t, a)| (t.to_owned(), a.to_owned()));
        if now_shown != shown {
            tx.instant();
        } else {
            tx.live_only();
        }
    }

    /// Dismisses any pending or open tab hover card (e.g. on window blur).
    pub(crate) fn clear_preview(&mut self, tx: &mut Tx) {
        let p = rune::Tracked::untracked(&self.gestures.tab_preview);
        {
            let mut g = p.scroll.borrow_mut();
            if g.until.take().is_some() {
                tx.cancel_wake(PREVIEW_WAKE_KEY);
            }
            g.wheel_pointer_still = false;
        }
        if matches!(&*p.card.borrow(), Card::Away) && !matches!(p.state, State::Open { .. }) {
            return;
        }
        let now = tx.clock();
        let shown = self.previewed().is_some();
        *rune::Tracked::untracked(&self.gestures.tab_preview).card.borrow_mut() = Card::Away;
        self.settle_preview(now, tx);
        if shown {
            tx.instant();
        }
    }

    /// What keeps tab `id`'s card away (`previewBlocked`): a drag or press in the strip or tab
    /// groups, its rename, its menu.
    fn preview_blocked(&self, id: &str) -> bool {
        self.gestures.tab_drag.phase() != rune_kit::shell::TabDragPhase::Idle
            || !matches!(crate::tabs::groups::state(self).drag, crate::tabs::groups::drag::State::Idle)
            || crate::tabs::sections::state(self).drag.is_gesture()
            || crate::tabs::sections::state(self).naming.editing().is_some()
            || !crate::tabs::sections::state(self).selection.is_empty()
            || crate::view::sidebar::selection::count(self) > 1
            || self.kernel.slots.get(&crate::session_menu::MENUS).renaming().is_some_and(|t| self.names(&t, id))
            || self.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref().is_some_and(|t| self.names(t, id))
    }

    /// Whether a menu or rename target is tab `id` (`Tab::uid`).
    fn names(&self, target: &crate::session_menu::Target, id: &str) -> bool {
        target.tab(self).is_some_and(|t| t.uid == id)
    }

    /// Whether tab `id`'s card shows once it has it (`open() && !previewBlocked()`): a narrow
    /// window's tabs show none (`tab-popover.tsx:61`).
    fn preview_open(&self, id: &str) -> bool {
        !self.preview_blocked(id) && !self.narrow()
    }

    /// The tab uid whose hover card is currently open (kept built in virtualized strips).
    pub(crate) fn previewed_tab(&self) -> Option<&str> {
        self.previewed().map(|(tab, _)| tab)
    }

    /// The tab and its row anchor key whose card shows now.
    fn previewed(&self) -> Option<(&str, &str)> {
        let State::Open { tab, anchor, .. } = &self.gestures.tab_preview.state else { return None };
        (self.preview_open(tab) && self.tab_layout() != crate::layout_state::TabLayout::Inbox)
            .then_some((tab.as_str(), anchor.as_str()))
    }

    fn expire_preview(&mut self, now: f64) {
        let expired = match &rune::Tracked::untracked(&self.gestures.tab_preview).state {
            State::Warm { attempt, until, .. } if now + 1e-9 >= *until => Some(*attempt),
            _ => None,
        };
        if let Some(attempt) = expired {
            step(&mut self.gestures.tab_preview.state, Event::WarmExpired { attempt }, now);
        }
    }

    /// The card's opening comes due, a menu takes the tab, and the preview hears whether the
    /// card is open (`createComputed` over `open() && !previewBlocked()`).
    fn settle_preview(&mut self, now: f64, tx: &mut Tx) {
        let (scroll_until, scroll_expired) = {
            let p = rune::Tracked::untracked(&self.gestures.tab_preview);
            let mut g = p.scroll.borrow_mut();
            match g.until {
                Some(u) if now + 1e-6 < u => (Some(u), false),
                Some(_) => {
                    g.until = None;
                    (None, true)
                }
                None => (None, false),
            }
        };
        if let Some(until) = scroll_until {
            let p = rune::Tracked::untracked(&self.gestures.tab_preview);
            let mut card = p.card.borrow_mut();
            if let Card::Asked { tab, anchor } = &*card {
                *card = Card::Waiting { tab: tab.clone(), anchor: anchor.clone(), at: until };
            }
        }
        let waiting = match &*rune::Tracked::untracked(&self.gestures.tab_preview).card.borrow() {
            Card::Waiting { tab, anchor, at } => Some((tab.clone(), anchor.clone(), *at)),
            _ => None,
        };
        if let Some((tab, anchor, at)) = waiting {
            let effective_at = scroll_until.map_or(at, |u| at.max(u));
            if now + 1e-3 < effective_at {
                tx.wake_at_key(PREVIEW_WAKE_KEY, effective_at);
            } else {
                tx.cancel_wake(PREVIEW_WAKE_KEY);
                // The card asks to open; a blocked tab refuses, and the card doesn't ask again
                // until the pointer comes back (`if (value && previewBlocked()) return`).
                let next = if self.preview_blocked(&tab) {
                    Card::Resting { tab, anchor }
                } else {
                    Card::Asked { tab, anchor }
                };
                *rune::Tracked::untracked(&self.gestures.tab_preview).card.borrow_mut() = next;
            }
        } else if let Some(until) = scroll_until {
            tx.wake_at_key(PREVIEW_WAKE_KEY, until);
        } else if scroll_expired {
            tx.cancel_wake(PREVIEW_WAKE_KEY);
        }
        // Its menu opening closes the tab's card (`if (open) setPopoverOpen(false)`).
        let asked_menu = match &*rune::Tracked::untracked(&self.gestures.tab_preview).card.borrow() {
            Card::Asked { tab, anchor }
                if self.kernel.slots.untracked(&crate::session_menu::MENUS).on.as_ref().is_some_and(|t| self.names(t, tab)) =>
            {
                Some((tab.clone(), anchor.clone()))
            }
            _ => None,
        };
        if let Some((tab, anchor)) = asked_menu {
            *rune::Tracked::untracked(&self.gestures.tab_preview).card.borrow_mut() = Card::Resting { tab, anchor };
        }
        let asked = match &*rune::Tracked::untracked(&self.gestures.tab_preview).card.borrow() {
            Card::Asked { tab, anchor } => Some((tab.clone(), anchor.clone())),
            _ => None,
        };
        let open = asked.filter(|(tab, _)| self.preview_open(tab));
        // Every poll comes here: the tracked preview is written only when the card opens or closes.
        let closed_tab = match (&rune::Tracked::untracked(&self.gestures.tab_preview).state, &open) {
            (State::Open { tab, .. }, None) => Some(tab.clone()),
            _ => None,
        };
        if let Some(tab) = closed_tab {
            step(&mut self.gestures.tab_preview.state, Event::Closed(&tab), now);
        } else if let Some((tab, anchor)) = open {
            let same = matches!(
                &rune::Tracked::untracked(&self.gestures.tab_preview).state,
                State::Open { tab: shown, anchor: shown_a, .. } if *shown == tab && *shown_a == anchor
            );
            if !same {
                step(&mut self.gestures.tab_preview.state, Event::Opened { tab: &tab, anchor: &anchor }, now);
            }
        }
    }
}

/// `poll`: the warm streak ends, a card's opening comes due, and blocks come and go.
pub(crate) fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    s.expire_preview(now);
    let shown = s.previewed().map(|(t, a)| (t.to_owned(), a.to_owned()));
    s.settle_preview(now, tx);
    let changed = s.previewed().map(|(t, a)| (t.to_owned(), a.to_owned())) != shown;
    if changed {
        tx.instant();
    }
    changed
}

/// The card, at the window's root (`tab-popover.tsx`, `tab-popover.css`).
pub(crate) fn view(s: &App, p: &Pal) -> Option<El> {
    let (id, anchor) = s.previewed()?;
    let tab = s.tab(id)?;
    // Its session, on its own server (`props.session`): none, no card.
    let face = super::tab_strip::face(s, tab);
    let title = face.session_title?;
    let dir = if face.dir.is_empty() { tab.directory.as_str() } else { face.dir };
    let vertical = s.tab_layout().has_sidebar();
    let side = if vertical { Side::Right } else { Side::Bottom };
    let project = project_or_dir(face.project, dir);
    // Paths break after their separators, not inside a folder's name (`<wbr>`).
    let detail = breakable(&s.tilde(&tab.server, dir));
    // The server, only while several are listed in the registry and it isn't the app's own (`servers.tag`, `tab-nav.tsx:202-207`).
    let server = crate::servers::registry::tag_of(s, &tab.server);
    let max_w = rune::memo::layout_with("zoom", |r| (r[2] - 24.0).max(0.0)).unwrap_or(W);
    // Beside a side tab, its top is the row's as drawn (`right-start` of the 28 tall trigger),
    // not the top of the slot that reaches half the gap above it.
    let anchor = if vertical && anchor == format!("t-{id}") { format!("{anchor}-pill") } else { anchor.to_owned() };
    let card = col()
        .key("tab-preview")
        .a11y_hidden()
        .anchored(anchor, side, Align::Start, 6.0)
        .anchored_round()
        .w(W)
        .max_w(max_w)
        .padding(PAD)
        .gap(GAP)
        .radius(6.0)
        .fill(p.bg_base)
        .elevate(p.floating)
        .transition(rune::Transition::none())
        .motion(Spring::NONE)
        .child(
            col().key("header").w_full().gap(GAP)
                .children((!project.is_empty()).then(|| text(project).key("project-name").font(PROJECT).color(p.muted)))
                .children((!title.is_empty()).then(|| text(title.to_owned()).key("title").font(TITLE).color(p.text).wrap())),
        )
        .children((!detail.is_empty()).then(|| {
            row().key("row").w_full().min_w(0.0).child(text(detail).key("detail").font(PROJECT).color(p.muted).wrap().grow(1.0).shrink().min_w(0.0))
        }))
        .children(server.map(|name| text(name).key("server").font(SERVER).color(p.muted).w_full().truncate()));
    Some(card)
}

/// The card's padding and the gap between its lines.
const PAD: f32 = 12.0;
const GAP: f32 = 4.0;

/// `path` with a break allowed after each separator.
fn breakable(path: &str) -> String {
    path.chars().flat_map(|c| if c == '/' || c == '\\' { vec![c, '\u{200B}'] } else { vec![c] }).collect()
}
