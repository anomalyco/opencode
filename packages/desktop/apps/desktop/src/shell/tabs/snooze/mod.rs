//! Snooze tabs (Settings › Experimental › Snooze tabs, off by default; Rune's own, official has
//! none). A session tab's menu offers Snooze › 30 minutes, 1 hour, 3 hours, Tomorrow morning or Next week:
//! the tab closes as Close tab closes it (focus moves the same way), a toast says until when and
//! offers Undo, and when the time comes the tab comes back at the end of the strip without being
//! shown. The same submenu, and `+`'s Recently closed menu, list the snoozed tabs: picking one
//! brings it back now and shows it.
//!
//! Snoozed tabs live with the window's tabs (`opencode.window.<id>.dat`'s `rune.snoozedTabs`), so
//! they survive a restart and one whose time passed while the app was closed returns at launch.
//! A snoozed session opened again by hand is no longer snoozed, and turning the Lab off brings
//! every snoozed tab back.

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub mod story;

use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::servers::ServerKey;
use opencode_servers::tabs as doc;
use rune::{LocalTime, Tx};
use serde_json::{Value, json};

use crate::App;
use crate::popup::{Item, Menu};
use crate::session_menu::Line;
use crate::tabs::{Tab, tab_title};

pub static SNOOZE: Slot<Snoozed> = Slot::new();

/// The window's row for its snoozed tabs.
pub const KEY: &str = "rune.snoozedTabs";

/// How long a tab sleeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum For {
    HalfHour,
    Hour,
    ThreeHours,
    /// 9:00 the next morning, local time.
    TomorrowMorning,
    /// 9:00 next Monday, local time.
    NextWeek,
}

impl For {
    pub const ALL: [For; 5] = [For::HalfHour, For::Hour, For::ThreeHours, For::TomorrowMorning, For::NextWeek];

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.id() == id)
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            For::HalfHour => "snooze:30m",
            For::Hour => "snooze:1h",
            For::ThreeHours => "snooze:3h",
            For::TomorrowMorning => "snooze:tomorrow",
            For::NextWeek => "snooze:next-week",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            For::HalfHour => opencode_i18n::t!("rune.tabs.snooze.halfHour"),
            For::Hour => opencode_i18n::t!("rune.tabs.snooze.hour"),
            For::ThreeHours => opencode_i18n::t!("rune.tabs.snooze.threeHours"),
            For::TomorrowMorning => opencode_i18n::t!("rune.tabs.snooze.tomorrow"),
            For::NextWeek => opencode_i18n::t!("rune.tabs.snooze.nextWeek"),
        }
    }

    /// When a tab snoozed at `now_ms` (epoch ms) comes back.
    pub fn until(self, now_ms: i64) -> i64 {
        const MIN: i64 = 60_000;
        match self {
            For::HalfHour => now_ms + 30 * MIN,
            For::Hour => now_ms + 60 * MIN,
            For::ThreeHours => now_ms + 180 * MIN,
            For::TomorrowMorning => local_morning(now_ms, 1),
            For::NextWeek => {
                let wd = opencode_ui::style::moment(LocalTime::at(now_ms)).weekday();
                let delta = (8 - i64::from(wd)) % 7;
                local_morning(now_ms, if delta == 0 { 7 } else { delta })
            }
        }
    }
}

/// 09:00 local time. Correct the first guess for any DST change since today.
fn local_morning(now_ms: i64, days_ahead: i64) -> i64 {
    let t = LocalTime::at(now_ms);
    let into_day = (i64::from(t.hour) * 3600 + i64::from(t.minute) * 60 + i64::from(t.second)) * 1000 + now_ms.rem_euclid(1000);
    let guess = now_ms - into_day + (days_ahead * 24 + 9) * 3_600_000;
    guess + i64::from(t.offset - LocalTime::at(guess).offset) * 1000
}

/// One snoozed tab: away until `until_ms` (epoch ms), from place `index` on the strip.
#[derive(Clone, Debug, PartialEq)]
pub struct Away {
    pub tab: Tab,
    pub index: usize,
    pub until_ms: i64,
}

/// How a snoozed tab comes back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// Its time came: at the end of the strip, the page left where it is.
    Due,
    /// Picked from a Snoozed list: at the end of the strip, shown.
    Picked,
    /// Its toast's Undo: back in its old place, shown again if it was shown.
    Undone { shown: bool },
}

/// The wake the window has asked for, so a poll asks once per deadline: for the tab due at
/// `due_ms` (wall clock), at `at` on the window's own clock. That clock stops while the machine
/// sleeps and the wall clock doesn't, so when they drift apart by more than [`DRIFT_SECS`] the wake
/// is asked for again.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Wake {
    #[default]
    Idle,
    Armed { due_ms: i64, at: f64 },
}

/// How far the asked-for wake may stray from the wall clock's deadline before it's asked again.
const DRIFT_SECS: f64 = 1.0;

/// What the window shows: its tabs, and in the Inbox layout (which keeps no session tabs) the
/// session its page shows. A snoozed session shown again by hand is no longer snoozed.
#[derive(Clone, Copy)]
pub struct Shown<'a> {
    pub tabs: &'a [Tab],
    pub routed: Option<(&'a ServerKey, &'a str)>,
}

impl Shown<'_> {
    fn holds(&self, tab: &Tab) -> bool {
        is_open(self.tabs, tab) || self.routed.is_some_and(|(server, id)| !tab.is_draft() && *server == tab.server && id == tab.id)
    }
}

/// The window's snoozed tabs, oldest first.
#[derive(Default)]
pub struct Snoozed {
    away: Vec<Away>,
    /// Entries of `rune.snoozedTabs` that don't decode (another build's entry, a damaged entry),
    /// kept verbatim so the next save writes them back.
    unread: Vec<Value>,
    wake: Wake,
}

pub enum Event<'a> {
    /// The window's saved list, read at launch.
    Restored(Vec<Away>),
    /// A tab was put away.
    Snoozed(Away),
    /// Tab `uid` was asked back now.
    Wake { uid: String, how: How },
    /// Sessions `ids` on `server` were deleted.
    Forget { server: &'a ServerKey, ids: &'a [String] },
    /// A poll at `now_ms` (wall clock) and `clock` (the window's clock, seconds), with what the
    /// window shows and whether the Lab is on.
    Tick { now_ms: i64, clock: f64, shown: Shown<'a>, on: bool },
}

pub enum Effect {
    /// Put this tab back on the strip.
    Back(Away, How),
    /// Write the list to the window's row.
    Save,
    /// Wake the window's poll at `at` on its own clock (seconds).
    WakeAt(f64),
}

fn is_open(open: &[Tab], tab: &Tab) -> bool {
    open.iter().any(|t| t.kind == tab.kind && t.is(&tab.server, &tab.id))
}

impl Snoozed {
    pub fn step(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Restored(away) => {
                self.away = away;
                self.wake = Wake::Idle;
                Vec::new()
            }
            Event::Snoozed(away) => {
                let uid = away.tab.uid();
                self.away.retain(|a| a.tab.uid() != uid);
                self.away.push(away);
                self.wake = Wake::Idle;
                vec![Effect::Save]
            }
            Event::Wake { uid, how } => {
                let Some(at) = self.away.iter().position(|a| a.tab.uid() == uid) else { return Vec::new() };
                let away = self.away.remove(at);
                self.wake = Wake::Idle;
                vec![Effect::Back(away, how), Effect::Save]
            }
            Event::Forget { server, ids } => {
                let before = self.away.len();
                self.away.retain(|a| a.tab.is_draft() || a.tab.server != *server || !ids.contains(&a.tab.id));
                if self.away.len() == before { Vec::new() } else { vec![Effect::Save] }
            }
            Event::Tick { now_ms, clock, shown, on } => {
                if self.away.is_empty() {
                    self.wake = Wake::Idle;
                    return Vec::new();
                }
                let before = self.away.len();
                // Opened again by hand: no longer snoozed.
                self.away.retain(|a| !shown.holds(&a.tab));
                let mut due: Vec<(usize, Away)> = Vec::new();
                let mut away: Vec<Away> = Vec::new();
                for (seq, item) in std::mem::take(&mut self.away).into_iter().enumerate() {
                    if !on || item.until_ms <= now_ms {
                        due.push((seq, item));
                    } else {
                        away.push(item);
                    }
                }
                self.away = away;
                due.sort_unstable_by_key(|(seq, a)| (a.until_ms, *seq));
                let mut out: Vec<Effect> = due.into_iter().map(|(_, a)| Effect::Back(a, How::Due)).collect();
                if self.away.len() != before {
                    out.push(Effect::Save);
                }
                match self.wanted(now_ms, clock) {
                    None => self.wake = Wake::Idle,
                    Some(_) if self.armed(now_ms, clock) => {}
                    Some((due_ms, at)) => {
                        self.wake = Wake::Armed { due_ms, at };
                        out.push(Effect::WakeAt(at));
                    }
                }
                out
            }
        }
    }

    /// The next tab's deadline on the wall clock, and when that is on the window's clock now.
    fn wanted(&self, now_ms: i64, clock: f64) -> Option<(i64, f64)> {
        let next = self.away.iter().map(|a| a.until_ms).min()?;
        Some((next, clock + (next - now_ms).max(0) as f64 / 1000.0))
    }

    /// Whether the wake asked for still lands on the next deadline: not yet spent (Rune drains every
    /// wake at or before the clock before the poll, so one the wall clock reaches a few ms later
    /// is asked for again), the same tab, and the two clocks not drifted apart since (a sleep
    /// stops the window's clock, not the wall's).
    fn armed(&self, now_ms: i64, clock: f64) -> bool {
        match (self.wake, self.wanted(now_ms, clock)) {
            (Wake::Armed { due_ms, at }, Some((next, want))) => clock < at && due_ms == next && (at - want).abs() <= DRIFT_SECS,
            _ => false,
        }
    }

    /// Whether a [`Event::Tick`] with these would change nothing: none due or shown again, and the
    /// wake for the next one already asked for. The poll asks first, so a quiet frame writes nothing.
    fn quiet(&self, now_ms: i64, clock: f64, shown: Shown, on: bool) -> bool {
        let waiting = self.away.iter().all(|a| on && a.until_ms > now_ms && !shown.holds(&a.tab));
        waiting && self.armed(now_ms, clock)
    }

    /// Whether session `id` on `server` is snoozed.
    fn holds(&self, server: &ServerKey, id: &str) -> bool {
        self.away.iter().any(|a| !a.tab.is_draft() && a.tab.server == *server && a.tab.id == id)
    }

    /// The snoozed tabs, soonest back first.
    pub fn list(&self) -> Vec<&Away> {
        let mut list: Vec<&Away> = self.away.iter().collect();
        list.sort_unstable_by_key(|&a| (a.until_ms, std::ptr::from_ref(a).addr()));
        list
    }

    fn to_json(&self) -> Value {
        self.away
            .iter()
            .map(|a| {
                let (tab, info) = a.tab.to_doc();
                json!({ "tab": tab.to_json(), "info": info.to_json(), "index": a.index, "until": a.until_ms })
            })
            .chain(self.unread.iter().cloned())
            .collect()
    }

    fn from_json(v: &Value) -> (Vec<Away>, Vec<Value>) {
        let (mut away, mut unread) = (Vec::new(), Vec::new());
        for e in v.as_array().into_iter().flatten() {
            let (Some(tab), Some(until_ms)) = (doc::Tab::from_json(&e["tab"]), e["until"].as_i64()) else {
                unread.push(e.clone());
                continue;
            };
            let info = doc::TabInfo::from_json(&e["info"]);
            away.push(Away { tab: Tab::from_doc(&tab, Some(&info)), index: e["index"].as_u64().unwrap_or(0) as usize, until_ms });
        }
        (away, unread)
    }
}

pub struct SnoozeFeature;

impl Feature<App> for SnoozeFeature {
    fn id(&self) -> &'static str {
        "feature.snooze-tabs"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&SNOOZE);
        builder.schedule(crate::tick::stage::REACT_SHELL, "snooze-tabs.poll", |s, _, tx| poll(s, tx));
    }
}

fn state(s: &App) -> &Snoozed {
    s.kernel.slots.get(&SNOOZE)
}

/// Whether the Lab is on.
pub fn on(s: &App) -> bool {
    s.settings.snooze_tabs()
}

/// Reads the window's snoozed tabs at launch; the first poll brings back those whose time passed.
pub fn restore(s: &mut App) {
    let row = crate::storage::json(&opencode_storage::window_namespace(&s.window.id), KEY);
    let (away, unread) = row.as_ref().map(Snoozed::from_json).unwrap_or_default();
    if !away.is_empty() || !unread.is_empty() {
        let slot = s.kernel.slots.get_mut(&SNOOZE);
        slot.unread = unread;
        let effects = slot.step(Event::Restored(away));
        run(s, effects, &mut Tx::default());
    }
}

/// Brings back the tabs whose time came; `true` when one did.
fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if s.kernel.slots.untracked(&SNOOZE).away.is_empty() {
        return false;
    }
    let (now_ms, clock, on) = (*s.now_ms, *s.clock, on(s));
    let routed = match &*s.route {
        crate::Route::Session { id, server } if s.tab_layout() == crate::layout_state::TabLayout::Inbox => Some((server.clone(), s.root_of(id).to_owned())),
        _ => None,
    };
    let shown = Shown { tabs: &s.tabs, routed: routed.as_ref().map(|(server, id)| (server, id.as_str())) };
    if s.kernel.slots.untracked(&SNOOZE).quiet(now_ms, clock, shown, on) {
        return false;
    }
    let effects = s.kernel.slots.get_mut(&SNOOZE).step(Event::Tick { now_ms, clock, shown, on });
    let back = effects.iter().any(|e| matches!(e, Effect::Back(..)));
    run(s, effects, tx);
    back
}

fn run(s: &mut App, effects: Vec<Effect>, tx: &mut Tx) {
    for effect in effects {
        match effect {
            Effect::Back(away, how) => back(s, away, how, tx),
            Effect::Save => save(s),
            Effect::WakeAt(at) => tx.wake_at(at),
        }
    }
}

fn save(s: &App) {
    if s.persists() {
        let list = state(s).to_json();
        let value = if list.as_array().is_some_and(Vec::is_empty) { Value::Null } else { list };
        crate::windows::store::save(&s.window, KEY, &value);
    }
}

/// Puts `away` back on the strip, unless its session has a tab again.
fn back(s: &mut App, away: Away, how: How, tx: &mut Tx) {
    if is_open(&s.tabs, &away.tab) {
        return;
    }
    let uid = away.tab.uid();
    // A tab on a hidden server comes back to the list but isn't shown (`tabs.visible`).
    let visible = s.tab_visible(&away.tab);
    let at = match how {
        How::Due | How::Picked => s.tabs.len(),
        How::Undone { .. } => away.index.min(s.tabs.len()),
    };
    s.tabs.insert(at, away.tab);
    s.save_tabs();
    if visible && matches!(how, How::Picked | How::Undone { shown: true }) {
        s.select_tab(&uid, tx);
    }
}

/// Snoozes session tab `uid` until `until_ms`: it closes as Close tab closes it, without joining
/// Recently closed, and a toast offers it back.
pub fn snooze(s: &mut App, uid: &str, until_ms: i64, tx: &mut Tx) {
    let Some(index) = s.tab_at(uid) else { return };
    let tab = s.tabs[index].clone();
    if tab.is_draft() {
        return;
    }
    let shown = s.current_tab().as_deref() == Some(uid);
    let closed_ms = *s.gestures.tab_closed_ms;
    s.close_tab(uid, tx);
    // Snoozed, not closed: ⇧⌘T and Recently closed leave it alone.
    let _ = s.gestures.closed.take(&s.tabs, Some(tab.uid_str()));
    *s.gestures.tab_closed_ms = closed_ms;
    let effects = s.kernel.slots.get_mut(&SNOOZE).step(Event::Snoozed(Away { tab, index, until_ms }));
    run(s, effects, tx);
    let title = opencode_i18n::t!("rune.tabs.snooze.until", time = when(until_ms, s.now_minute_ms()));
    crate::undo::offer_now(s, &title, crate::undo::Undoable::Snoozed { uid: uid.to_owned(), shown });
}

/// Whether session `id` on `server` is snoozed in this window.
pub fn holds(s: &App, server: &ServerKey, id: &str) -> bool {
    state(s).holds(server, id)
}

/// Whether this window holds snoozed tabs: a window closed with only those still holds something.
pub fn any(s: &App) -> bool {
    !state(s).away.is_empty()
}

/// How many snoozed tabs a window's saved row (`rune.snoozedTabs`, JSON text) holds.
pub fn count_row(text: &str) -> usize {
    serde_json::from_str::<Vec<Value>>(text).map_or(0, |list| list.len())
}

/// Sessions `ids` on `server` were deleted: their snoozed tabs go, never to come back broken.
pub fn forget(s: &mut App, server: &ServerKey, ids: &[String]) {
    if !state(s).away.iter().any(|a| a.tab.server == *server && ids.contains(&a.tab.id)) {
        return;
    }
    let effects = s.kernel.slots.get_mut(&SNOOZE).step(Event::Forget { server, ids });
    run(s, effects, &mut Tx::default());
}

/// The machine woke: the window's clock stood still while it slept, so the wake it asked for is
/// late by as long. Wake the window now: its next frame reads both clocks fresh, brings back a tab
/// whose time passed, and asks for the next wake again.
pub fn on_power(s: &mut App, event: rune::PowerEvent, tx: &mut Tx) {
    if matches!(event, rune::PowerEvent::DidWake { .. }) && any(s) {
        tx.wake_after(std::time::Duration::ZERO);
    }
}

/// Brings snoozed tab `uid` back now.
pub fn wake(s: &mut App, uid: &str, how: How, tx: &mut Tx) {
    let effects = s.kernel.slots.get_mut(&SNOOZE).step(Event::Wake { uid: uid.to_owned(), how });
    run(s, effects, tx);
}

/// `3:40 PM` today, `Dec 4, 9:00 AM` past it.
pub(crate) fn when(at_ms: i64, now_ms: i64) -> String {
    let (at, now) = (LocalTime::at(at_ms), LocalTime::at(now_ms));
    let today = (at.year, at.month, at.day) == (now.year, now.month, now.day);
    let style = if today { opencode_i18n::date::Style::Time } else { opencode_i18n::date::Style::MonthDayTime };
    opencode_i18n::date::format(style, opencode_ui::style::moment(at))
}

/// A snoozed tab's row: its title and project, when it comes back at its end. Picking it brings
/// it back now (`wake:<uid>`).
fn row(s: &App, away: &Away) -> Item {
    let (title, dir) = title(s, away);
    Item::new(format!("wake:{}", away.tab.uid()), tab_title(&title)).project(dir).note(when(away.until_ms, s.now_minute_ms()))
}

/// The Snoozed group's rows whose title `keep` keeps, soonest back first.
pub fn rows(s: &App, keep: impl Fn(&str) -> bool) -> Vec<Item> {
    if !on(s) {
        return Vec::new();
    }
    state(s)
        .list()
        .into_iter()
        .filter(|a| !crate::servers::registry::is_hidden(s, &a.tab.server))
        .filter(|a| keep(&title(s, a).0))
        .map(|a| row(s, a))
        .collect()
}

/// A snoozed tab's title and folder, read as its tab would.
fn title(s: &App, away: &Away) -> (String, String) {
    let info = (away.tab.server == *crate::servers::runtime::active(s)).then(|| s.session(&away.tab.id)).flatten();
    let title = info.map_or(away.tab.title.as_str(), |i| &*i.title);
    let dir = if away.tab.directory.is_empty() { info.map_or("", |i| i.directory.as_str()) } else { away.tab.directory.as_str() };
    (title.to_owned(), dir.to_owned())
}

/// A session tab's Snooze submenu: the durations, each with when it ends, then the snoozed tabs.
pub fn menu_lines(s: &App, uid: &str) -> Vec<Line> {
    if !on(s) || s.tab(uid).is_none_or(Tab::is_draft) {
        return Vec::new();
    }
    vec![Line::Sub { id: "snooze".into(), title: opencode_i18n::t!("rune.tabs.snooze").into(), menu: submenu(s) }]
}

/// Shared presets for tabs and Inbox sessions.
pub(crate) fn presets_menu(now_ms: i64) -> Menu {
    Menu::new(opencode_i18n::t!("rune.tabs.snooze"))
        .min_width(272.0)
        .items(For::ALL.map(|f| Item::new(f.id(), f.label()).note(when(f.until(now_ms), now_ms))))
}

pub fn submenu(s: &App) -> Menu {
    let mut menu = presets_menu(s.now_minute_ms());
    let snoozed = rows(s, |_| true);
    if !snoozed.is_empty() {
        menu = menu.separator().group(opencode_i18n::t!("rune.tabs.snooze.snoozed")).items(snoozed);
    }
    menu
}

/// Runs a row [`menu_lines`] or [`rows`] added; `false` for another id.
pub fn run_menu(s: &mut App, uid: &str, id: &str, tx: &mut Tx) -> bool {
    if let Some(woken) = id.strip_prefix("wake:") {
        wake(s, woken, How::Picked, tx);
        return true;
    }
    let Some(f) = For::from_id(id) else { return false };
    let until = f.until(*s.now_ms);
    snooze(s, uid, until, tx);
    true
}