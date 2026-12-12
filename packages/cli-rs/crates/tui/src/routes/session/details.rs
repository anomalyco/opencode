//! Details: a visit by keyboard to the work Low verbosity hides ([`super::quiet`]).
//!
//! `<leader>d` starts a visit and ends it from any depth. The arrows move between groups of hidden work, then among
//! the calls of an open one; Enter goes deeper, Escape one step back, and `d` shows all activity in place. A visit is
//! a key mode, as Find is: the draft and its caret wait, Escape never interrupts the run, and a request that arrives
//! waits at the bottom edge until the visit ends.

use std::ops::Range;

use opentui::widget::Input;

use super::find::{find_pattern, find_ranges};
use super::grouping::opaque;
use super::messages::list::{Context, Row, ScrollAnchor, Spec, Stop, Transcript};
use super::messages::{errors, shell};
use super::quiet::{self, At, Depth, Line, Rich, Tone};
use super::scroll::{self, after_layout};
use super::tools::patch;
use crate::prelude::*;

pub const COMMAND: &str = "session.details";
const KEY: &str = "<leader>d";
const MODE: &str = "details";
const SEARCH_MODE: &str = "details.search";
/// Digits typed within this many milliseconds make one number.
const TYPING: f64 = 1_200.0;
/// The rows the paged view lays out, the newest of a longer output.
const MAX_ROWS: usize = 20_000;

pub struct Details(Rc<Inner>);

struct Inner {
    tui: Weak<Tui>,
    this: Weak<Inner>,
    transcript: Transcript,
    scroll: Weak<scroll::Inner>,
    /// Gives the keys back to the prompt, unless something else holds its place.
    restore: Box<dyn Fn(&Tui)>,
    /// Beside the transcript's status: what the keys do, or the request that waits.
    guide: Text,
    owed: Cell<Option<&'static str>>,
    command: RefCell<Vec<Disposer>>,
    keys: RefCell<Vec<Disposer>>,
    /// Where the reader was when the visit started.
    entry: RefCell<Option<Entry>>,
    /// The number typed so far, and when its last digit was.
    typed: Cell<(usize, f64)>,
    /// The focused line's last place below the view's top, for when its item goes.
    place: Cell<f64>,
    /// The focus returned from an open group, which opens at the same call again.
    returned: Cell<bool>,
    pane: RefCell<Option<Rc<Pane>>>,
}

enum Entry {
    /// Following the newest rows.
    Tail,
    At(Option<ScrollAnchor>),
}

impl Details {
    /// `available` says whether the prompt's place is free of a request; `restore` gives it the keys back.
    pub fn new(
        tui: &Tui,
        transcript: &Transcript,
        scroll: &scroll::Controls,
        available: impl Fn() -> bool + 'static,
        restore: impl Fn(&Tui) + 'static,
    ) -> Self {
        let guide = Text::new(&tui.app, "").wrap(WrapMode::None).visible(false);
        transcript.status().add(&guide);
        let inner = Rc::new_cyclic(|this| Inner {
            tui: tui.weak(),
            this: this.clone(),
            transcript: transcript.clone(),
            scroll: Rc::downgrade(&scroll.0),
            restore: Box::new(restore),
            guide,
            owed: Cell::new(None),
            command: RefCell::default(),
            keys: RefCell::default(),
            entry: RefCell::default(),
            typed: Cell::default(),
            place: Cell::default(),
            returned: Cell::new(false),
            pane: RefCell::default(),
        });
        inner.register(tui, available);
        Self(inner)
    }

    /// Whether a visit has the keys.
    pub fn is_on(&self) -> bool {
        self.0.on()
    }

    /// Ends the visit once `textarea` takes the focus, as a click on it does.
    pub fn yield_to(&self, textarea: &opentui::widget::Textarea) {
        let weak = Rc::downgrade(&self.0);
        textarea.on_focus(move |cx, focused| {
            if !focused || !weak.upgrade().is_some_and(|inner| inner.on()) {
                return;
            }
            cx.defer(bind!(weak, |inner, _| {
                if let Some(tui) = inner.tui.upgrade().filter(|_| inner.on()) {
                    inner.finish(&tui, false);
                }
            }));
        });
    }

    /// Follows the transcript, whose rows are synced, with the request that waits for the visit to end.
    pub fn sync(&self, tui: &Tui, owed: Option<&'static str>) {
        let inner = &self.0;
        if !inner.on() {
            return;
        }
        if !inner.transcript.groups().quiet() {
            return inner.finish(tui, false);
        }
        if inner.owed.replace(owed) != owed {
            inner.paint_guide(tui);
        }
        inner.recover(tui);
        if let Some(pane) = inner.pane() {
            pane.refresh(tui, &inner.transcript, inner.owed.get());
        }
    }

    pub fn restyle(&self, tui: &Tui) {
        let inner = &self.0;
        inner.paint_guide(tui);
        if let Some(pane) = inner.pane() {
            pane.restyle(tui);
            pane.refresh(tui, &inner.transcript, inner.owed.get());
        }
    }
}

impl Drop for Details {
    fn drop(&mut self) {
        let inner = &self.0;
        let pane = inner.pane.take();
        let layers: Vec<Disposer> = inner.command.take().into_iter().chain(inner.keys.take()).collect();
        if let Some(tui) = inner.tui.upgrade() {
            // A key of the visit may be what navigates away.
            tui.app.defer(move |_| {
                drop(layers);
                drop(pane);
            });
        }
    }
}

type Run = fn(&Inner, &Tui) -> bool;

impl Inner {
    fn on(&self) -> bool {
        self.transcript.groups().visit.on.get()
    }

    fn pane(&self) -> Option<Rc<Pane>> {
        self.pane.borrow().clone()
    }

    /// The command, which the palette lists, with its key in the base mode. A visit's own layer binds it again.
    fn register(&self, tui: &Tui, available: impl Fn() -> bool + 'static) {
        let command = TuiCommand::new(
            COMMAND,
            bind!(self.this, |inner, _, _| {
                let Some(tui) = inner.tui.upgrade() else { return };
                tui.dialogs.clear();
                match inner.on() {
                    true => inner.finish(&tui, true),
                    false => inner.start(&tui),
                }
            }),
        )
        .title("Details")
        .description("Open the thoughts, calls and agent work the transcript hides")
        .group("Session")
        .bind(Bind::Off)
        .enabled(Condition::when(available))
        .palette_when(Condition::when(bind!(self.this, |inner| inner.transcript.groups().quiet())));
        let key = KeymapLayer::default().keys(vec![(KEY.to_owned(), COMMAND.to_owned())]);
        for layer in [KeymapLayer::global(vec![command]), key] {
            match tui.keymap.layer(layer) {
                Ok(disposer) => self.command.borrow_mut().push(disposer),
                Err(error) => log::error!("details keymap layer: {error}"),
            }
        }
    }

    fn start(&self, tui: &Tui) {
        let info = |text: &str| tui.toasts.show(ToastOptions::new(Variant::Info, text));
        if !self.transcript.groups().quiet() {
            return info("Details opens what Low verbosity hides. This session shows its activity already.");
        }
        let stops = self.transcript.stops();
        let Some(stop) = self.nearest(&stops) else { return info("Nothing is hidden here yet") };
        let Some(leaf) = stop.entries.last().and_then(|at| self.transcript.leaf(tui, *at)) else { return };
        let Some(scroll) = self.scroll.upgrade() else { return };
        *self.entry.borrow_mut() = Some(match scroll.is_away() {
            true => Entry::At(self.transcript.anchor(tui, scroll.slack_height.get())),
            false => Entry::Tail,
        });
        let visit = &self.transcript.groups().visit;
        visit.on.set(true);
        visit.all.set(false);
        visit.depth.set(Depth::Rows);
        visit.known.set(true);
        *visit.focus.borrow_mut() = Some(leaf);
        self.returned.set(false);
        self.transcript.visiting(true);
        self.take_keys(tui);
        // The prompt keeps its draft, its caret and its place, only not the keys.
        tui.app.blur();
        scroll.update_away();
        self.show(tui);
    }

    fn take_keys(&self, tui: &Tui) {
        let key = |keys: &str, title: &str, run: Run| {
            TuiCommand::inline(
                keys,
                // A key typed right after the visit ended, before its layer went, is the prompt's.
                bind!(self.this, |inner, _, _| {
                    inner.tui.upgrade().is_some_and(|tui| inner.on() && run(&inner, &tui))
                }),
            )
            .title(title)
            .group("Details")
        };
        let mut commands = vec![
            key("up,k", "Previous", |inner, tui| inner.step(tui, -1)),
            key("down,j", "Next", |inner, tui| inner.step(tui, 1)),
            key("return", "Open", Inner::enter),
            key("escape", "Back", Inner::back),
            key("d", "All activity", Inner::toggle_all),
            key("home", "First", |inner, tui| inner.edge(tui, true)),
            key("end", "Last", |inner, tui| inner.edge(tui, false)),
            key("pageup", "Page up", |inner, tui| inner.page(tui, -1.0)),
            key("pagedown", "Page down", |inner, tui| inner.page(tui, 1.0)),
            key("/", "Search the output", |inner, tui| inner.pane().is_some_and(|pane| pane.search(tui))),
            key("n", "Next match", |inner, tui| inner.pane().is_some_and(|pane| pane.next(tui, 1))),
            key("shift+n", "Previous match", |inner, tui| inner.pane().is_some_and(|pane| pane.next(tui, -1))),
            key("y", "Copy the output", Inner::copy),
        ];
        commands.extend((0..10).map(|digit: usize| {
            TuiCommand::inline(
                digit.to_string(),
                bind!(self.this, |inner, _, _| {
                    inner.tui.upgrade().is_some_and(|tui| inner.on() && inner.digit(&tui, digit))
                }),
            )
            .title("Jump to a call")
            .group("Details")
        }));
        let active = Condition::when(bind!(tui, |tui| !tui.dialogs.is_open()));
        let mut keys = self.keys.borrow_mut();
        keys.push(tui.keymap.push_mode(MODE, active));
        // Before the global paging keys, which an open output takes.
        let layer = KeymapLayer::new(commands).mode(MODE).priority(1).keys(vec![(KEY.to_owned(), COMMAND.to_owned())]);
        match tui.keymap.layer(layer) {
            Ok(disposer) => keys.push(disposer),
            Err(error) => log::error!("details keymap layer: {error}"),
        }
    }

    /// Ends the visit: what it opened folds. `back` returns to the line the reader left to start it; otherwise the
    /// view stays with the focused work.
    fn finish(&self, tui: &Tui, back: bool) {
        let visit = &self.transcript.groups().visit;
        let (at, place) = (self.transcript.focused(tui), self.transcript.focus_place(tui));
        drop(self.pane.take());
        visit.on.set(false);
        let all = visit.all.replace(false);
        visit.depth.set(Depth::Rows);
        visit.focus.take();
        self.guide.visible(false);
        self.owed.set(None);
        let layers = self.keys.take();
        tui.app.defer(move |_| drop(layers));
        match self.entry.take().filter(|_| back) {
            Some(Entry::Tail) => {
                self.transcript.visiting(false);
                self.transcript.to_tail(tui);
                self.transcript.refold(tui);
            }
            Some(Entry::At(Some(anchor))) if self.transcript.sit(tui, &anchor) => {}
            _ => {
                let held = all && at.zip(place).is_some_and(|(at, y)| self.transcript.mount_item(tui, at, y));
                if !held {
                    self.transcript.refold(tui);
                }
            }
        }
        self.transcript.visiting(false);
        after_layout(
            &tui.app,
            bind!(self.this, |inner| {
                let (Some(tui), Some(scroll)) = (inner.tui.upgrade(), inner.scroll.upgrade()) else { return };
                if !inner.on() {
                    inner.transcript.follow(&tui, true);
                    scroll.update_away();
                }
            }),
        );
        (self.restore)(tui);
        // A request that waited shows now.
        tui.app.defer(bind!(self.tui, |tui, _| tui.sync_view()));
    }

    /// The lowest hidden work whose mark is on screen, else the nearest above, else the first below.
    fn nearest<'s>(&self, stops: &'s [Stop]) -> Option<&'s Stop> {
        let place = |stop: &Stop| {
            let (y, height) = self.transcript.row_place(&stop.row)?;
            Some((y + stop.mark, height))
        };
        let mounted = |stop: &&Stop| place(stop).is_some();
        let above = stops.iter().rfind(|stop| place(stop).is_some_and(|(y, height)| y < height));
        above.or_else(|| stops.iter().find(mounted)).or(stops.last())
    }

    /// Focuses `at` and shows the visit, on the line it has.
    fn focus(&self, tui: &Tui, at: At) {
        if let Some(leaf) = self.transcript.leaf(tui, at) {
            *self.transcript.groups().visit.focus.borrow_mut() = Some(leaf);
        }
        self.show(tui);
    }

    fn show(&self, tui: &Tui) {
        self.transcript.show_visit(tui);
        if let Some(place) = self.transcript.focus_place(tui) {
            self.place.set(place);
        }
        self.paint_guide(tui);
    }

    /// Keeps a focus: when its item went (a trimmed page, a compaction), the nearest work left takes it.
    fn recover(&self, tui: &Tui) {
        let at = self.transcript.focused(tui);
        if at.is_some_and(|at| self.transcript.holds(at)) {
            if let Some(place) = self.transcript.focus_place(tui) {
                self.place.set(place);
            }
            return;
        }
        let stops = self.transcript.stops();
        let distance = |stop: &Stop| {
            self.transcript.row_place(&stop.row).map_or(f64::INFINITY, |(y, _)| (y - self.place.get()).abs())
        };
        let Some(stop) = stops.iter().min_by(|a, b| distance(a).total_cmp(&distance(b))) else {
            return self.finish(tui, false);
        };
        drop(self.pane.take());
        self.transcript.groups().visit.depth.set(Depth::Rows);
        self.returned.set(false);
        if let Some(at) = stop.entries.last() {
            self.focus(tui, *at);
        }
    }

    /// The arrows: a row of an open output, a call of an open group, or the next hidden work.
    fn step(&self, tui: &Tui, delta: isize) -> bool {
        self.typed.set((0, 0.0));
        if let Some(pane) = self.pane() {
            pane.scroll.scroll_by(0.0, delta as f64);
            return true;
        }
        let visit = &self.transcript.groups().visit;
        let stops = self.transcript.stops();
        let at = self.transcript.focused(tui);
        let current = at.and_then(|at| stops.iter().position(|stop| stop.entries.contains(&at)));
        let (Some(at), Some(current)) = (at, current) else {
            self.recover(tui);
            return true;
        };
        if !visit.all.get() && visit.depth.get() != Depth::Rows {
            let entries = &stops[current].entries;
            let index = entries.iter().position(|entry| *entry == at).unwrap_or(0);
            visit.depth.set(Depth::Calls);
            self.focus(tui, entries[index.saturating_add_signed(delta).min(entries.len() - 1)]);
            return true;
        }
        visit.depth.set(Depth::Rows);
        self.returned.set(false);
        let seen = |stop: &Stop| {
            let place = self.transcript.row_place(&stop.row);
            place.is_some_and(|(y, height)| y + stop.mark >= 0.0 && y + stop.mark < height)
        };
        // After the reader paged away, the arrows go on from what they read.
        let away = (!seen(&stops[current])).then(|| match delta < 0 {
            true => stops.iter().rposition(seen),
            false => stops.iter().position(seen),
        });
        let next = away.flatten().or_else(|| current.checked_add_signed(delta).filter(|next| *next < stops.len()));
        let Some(next) = next else {
            // Past the last work there is only prose to read on; before the first one, older pages.
            if delta > 0 || !self.transcript.older(tui) {
                self.travel(tui, delta as f64 * 3.0);
            }
            return true;
        };
        self.go(tui, &stops[next], delta < 0);
        true
    }

    /// Focuses `stop`, mounting the rows around it first when they are not.
    fn go(&self, tui: &Tui, stop: &Stop, up: bool) {
        let Some(at) = stop.entries.last() else { return };
        if self.transcript.row_place(&stop.row).is_some() {
            self.focus(tui, *at);
            // The rows past the view mount before the next step needs them.
            if up {
                self.transcript.reveal_older(tui);
            } else {
                self.transcript.reveal_newer(tui);
            }
            return;
        }
        if let Some(leaf) = self.transcript.leaf(tui, *at) {
            *self.transcript.groups().visit.focus.borrow_mut() = Some(leaf);
        }
        let height = f64::from(self.transcript.scroll().rect().height);
        self.transcript.mount_item(tui, *at, if up { 2.0 } else { (height - 4.0).max(0.0) });
        self.paint_guide(tui);
    }

    /// Scrolls the transcript, as its own keys do.
    fn travel(&self, tui: &Tui, rows: f64) {
        if let Some(scroll) = self.scroll.upgrade() {
            scroll.move_by(tui, rows);
        }
    }

    fn page(&self, tui: &Tui, pages: f64) -> bool {
        match self.pane() {
            Some(pane) => drop(pane.scroll.scroll_by(0.0, pages * f64::from(pane.scroll.rect().height - 1.0))),
            None => self.travel(tui, pages * f64::from(self.transcript.scroll().rect().height) / 2.0),
        }
        true
    }

    fn edge(&self, tui: &Tui, first: bool) -> bool {
        self.typed.set((0, 0.0));
        if let Some(pane) = self.pane() {
            match first {
                true => pane.scroll.scroll_to(0.0, 0.0),
                false => pane.scroll.scroll_to_bottom(),
            };
            return true;
        }
        let stops = self.transcript.stops();
        let visit = &self.transcript.groups().visit;
        if !visit.all.get() && visit.depth.get() != Depth::Rows {
            let at = self.transcript.focused(tui);
            let stop = at.and_then(|at| stops.iter().find(|stop| stop.entries.contains(&at)));
            let entry = stop.and_then(|stop| if first { stop.entries.first() } else { stop.entries.last() });
            if let Some(entry) = entry {
                visit.depth.set(Depth::Calls);
                self.focus(tui, *entry);
            }
            return true;
        }
        visit.depth.set(Depth::Rows);
        self.returned.set(false);
        if let Some(stop) = if first { stops.first() } else { stops.last() } {
            self.go(tui, stop, first);
        }
        true
    }

    /// Enter: opens the group, then the call under its line, or in the paged view when it is long or already open.
    fn enter(&self, tui: &Tui) -> bool {
        self.typed.set((0, 0.0));
        if self.pane.borrow().is_some() {
            return true;
        }
        let visit = &self.transcript.groups().visit;
        let stops = self.transcript.stops();
        let at = self.transcript.focused(tui);
        let stop = at.and_then(|at| stops.iter().find(|stop| stop.entries.contains(&at)));
        let (Some(at), Some(stop)) = (at, stop) else {
            self.recover(tui);
            return true;
        };
        if !visit.all.get() && visit.depth.get() == Depth::Rows {
            visit.depth.set(Depth::Calls);
            let entry = if self.returned.get() { at } else { self.telling(tui, &stop.entries).unwrap_or(at) };
            self.focus(tui, entry);
            return true;
        }
        let count = stop.entries.len();
        let fits = visit.depth.get() != Depth::Output
            && self.transcript.with_context(tui, |cx| quiet::fits_in_place(cx, at, count)).unwrap_or(false);
        if fits {
            visit.depth.set(Depth::Output);
            self.show(tui);
            return true;
        }
        self.inspect(tui, at, (!visit.all.get()).then_some(stop));
        true
    }

    /// The call a group opens at: its first failure, else its first.
    fn telling(&self, tui: &Tui, entries: &[At]) -> Option<At> {
        let failed = self.transcript.with_context(tui, |cx| {
            let failed =
                |at: &At| quiet::item(cx, *at).is_some_and(|item| matches!(item.outcome, quiet::Outcome::Failed(..)));
            entries.iter().copied().find(failed)
        });
        failed.flatten().or(entries.first().copied())
    }

    /// Opens the paged view of `at` over the transcript, which keeps its place below.
    fn inspect(&self, tui: &Tui, at: At, group: Option<&Stop>) {
        let Some(leaf) = self.transcript.leaf(tui, at) else { return };
        let number =
            group.and_then(|stop| Some((stop.entries.iter().position(|entry| *entry == at)? + 1, stop.entries.len())));
        let pane = Pane::new(tui, leaf, number);
        self.transcript.root().add(&pane.root);
        pane.refresh(tui, &self.transcript, self.owed.get());
        *self.pane.borrow_mut() = Some(pane);
        self.guide.visible(false);
    }

    /// Escape: one step back, and out of the visit from its outermost level.
    fn back(&self, tui: &Tui) -> bool {
        self.typed.set((0, 0.0));
        if self.pane.borrow().is_some() {
            drop(self.pane.take());
            self.paint_guide(tui);
            return true;
        }
        let visit = &self.transcript.groups().visit;
        match visit.depth.get() {
            Depth::Output => visit.depth.set(if visit.all.get() { Depth::Rows } else { Depth::Calls }),
            Depth::Calls => {
                visit.depth.set(Depth::Rows);
                self.returned.set(true);
            }
            Depth::Rows => {
                self.finish(tui, false);
                return true;
            }
        }
        self.show(tui);
        true
    }

    /// `d`: every hidden item as a row of its own, or folded again, with the focused line where it is.
    fn toggle_all(&self, tui: &Tui) -> bool {
        self.typed.set((0, 0.0));
        drop(self.pane.take());
        let visit = &self.transcript.groups().visit;
        let (at, place) = (self.transcript.focused(tui), self.transcript.focus_place(tui));
        let height = f64::from(self.transcript.scroll().rect().height);
        let place = place.filter(|place| *place >= 0.0 && *place < height).unwrap_or((height / 3.0).floor());
        visit.all.set(!visit.all.get());
        visit.depth.set(Depth::Rows);
        self.returned.set(false);
        if !at.is_some_and(|at| self.transcript.mount_item(tui, at, place)) {
            self.transcript.refold(tui);
        }
        self.place.set(place);
        self.paint_guide(tui);
        true
    }

    /// A digit of a call's number: the focus moves as it is typed.
    fn digit(&self, tui: &Tui, digit: usize) -> bool {
        let visit = &self.transcript.groups().visit;
        if self.pane.borrow().is_some() || visit.all.get() || visit.depth.get() == Depth::Rows {
            return true;
        }
        let Some(at) = self.transcript.focused(tui) else { return true };
        let stops = self.transcript.stops();
        let Some(stop) = stops.iter().find(|stop| stop.entries.contains(&at)) else { return true };
        let (typed, last) = self.typed.get();
        let now = errors::now();
        let longer = if now - last < TYPING { typed * 10 + digit } else { digit };
        let number = if longer <= stop.entries.len() { longer } else { digit };
        self.typed.set((number, now));
        if let Some(entry) = number.checked_sub(1).and_then(|index| stop.entries.get(index)) {
            visit.depth.set(Depth::Calls);
            self.focus(tui, *entry);
        }
        true
    }

    fn copy(&self, tui: &Tui) -> bool {
        let visit = &self.transcript.groups().visit;
        if let Some(pane) = self.pane() {
            let (text, note) = pane.text();
            copy(tui, &text, note.as_deref());
            return true;
        }
        if !visit.all.get() && visit.depth.get() == Depth::Rows {
            return true;
        }
        let Some(at) = self.transcript.focused(tui) else { return true };
        let doc = self.transcript.with_context(tui, |cx| quiet::doc(cx, at)).flatten();
        if let Some(doc) = doc {
            copy(tui, &doc.text(), doc.note.as_deref());
        }
        true
    }

    /// The keys of the visit's outer level, which has no legend of its own, or the request that waits.
    fn paint_guide(&self, tui: &Tui) {
        if !self.on() {
            return;
        }
        let visit = &self.transcript.groups().visit;
        let theme = tui.page();
        let muted = theme.text.muted;
        let room = usize::from(self.transcript.status().rect().width as u16).max(20);
        let mut clauses: Vec<(&str, Color, bool)> = Vec::new();
        if let Some(owed) = self.owed.get() {
            clauses.push((owed, theme.text.feedback.warning.base, true));
            clauses.push(("ctrl+x d answer", muted, false));
        }
        let keys: &[&str] = match (visit.all.get(), visit.depth.get()) {
            (true, _) => &["All activity", "↑↓ move", "enter open", "d fold", "esc back"],
            (_, Depth::Rows) => &["Details", "↑↓ move", "enter open", "d all", "esc back"],
            _ => &["Details"],
        };
        clauses.extend(keys.iter().map(|key| (*key, muted, false)));
        let clauses = clauses.into_iter().map(|(text, color, keep)| (named(tui, text), color, keep)).collect();
        self.guide.visible(true).set_text(quiet::spans(&quiet::join(clauses, muted, room)));
    }
}

/// `text` with the key that ends a visit as the reader has it bound.
fn named(tui: &Tui, text: &str) -> String {
    match tui.keymap.shortcut(COMMAND) {
        Some(key) => text.replace("ctrl+x d", &key),
        None => text.to_owned(),
    }
}

fn copy(tui: &Tui, text: &str, note: Option<&str>) {
    if text.trim().is_empty() {
        tui.toasts.show(ToastOptions::new(Variant::Info, "Nothing to copy"));
        return;
    }
    let message = match note {
        Some(note) => format!("Copied what is loaded. {note}"),
        None => "Copied input and output".to_owned(),
    };
    crate::features::selection::copy(tui, text, &message);
}

/// One call's whole input and output, paged, over the transcript.
struct Pane {
    tui: Weak<Tui>,
    this: Weak<Pane>,
    leaf: quiet::Leaf,
    /// The call's number in its group, and the group's size.
    number: Option<(usize, usize)>,
    root: View,
    head: Text,
    scroll: ScrollBox,
    body: View,
    /// The host's or the plugin's own drawing of the call: diffs, or a claimed tool.
    drawn: View,
    text: Text,
    search: View,
    input: Input,
    foot: Text,
    state: RefCell<State>,
    /// A claimed call's row.
    row: RefCell<Option<Row>>,
    paints: Paints,
    read: RefCell<shell::Output>,
    poll: Cell<Option<TimerId>>,
    keys: RefCell<Vec<Disposer>>,
}

#[derive(Default)]
struct State {
    doc: quiet::Doc,
    title: Rich,
    /// The text as laid out, one entry a row, and the width it was cut to.
    rows: Vec<Line>,
    width: usize,
    /// The shell's first read landed.
    loaded: bool,
    query: String,
    /// Each match's row and place in it.
    hits: Vec<(usize, Range<usize>)>,
    hit: usize,
    owed: Option<&'static str>,
}

impl Pane {
    fn new(tui: &Tui, leaf: quiet::Leaf, number: Option<(usize, usize)>) -> Rc<Self> {
        let app = &tui.app;
        let head = Text::new(app, "").wrap(WrapMode::None).height(1).shrink(0.0).margin_edge(Edge::Bottom, 1);
        let drawn = View::new(app).column().shrink(0.0);
        let text = Text::new(app, "").wrap(WrapMode::None).shrink(0.0);
        let body = View::new(app).column().shrink(0.0).child(&drawn).child(&text);
        let scroll = ScrollBox::new(app).grow(1.0).basis(Length::Auto).min_height(0).scrollbars(false);
        opencode_tui_ui::scroll::apply(&scroll, crate::dialogs::scroll_config(&tui.settings.info()));
        scroll.add(&body);
        let input = Input::new(app).grow(1.0).placeholder("Search this output");
        let slash = Text::new(app, "/ ").width(2).shrink(0.0);
        let search = View::new(app)
            .row()
            .height(1)
            .shrink(0.0)
            .padding_edge(Edge::Left, 3)
            .visible(false)
            .child(&slash)
            .child(&input);
        let foot = Text::new(app, "").wrap(WrapMode::None).height(1).shrink(0.0);
        let root = View::new(app)
            .column()
            .absolute()
            .position(Edge::Top, 0)
            .position(Edge::Left, 0)
            .position(Edge::Right, 0)
            .position(Edge::Bottom, 0)
            .z_index(5)
            .child(&head)
            .child(&scroll)
            .child(&search)
            .child(&foot);
        let pane = Rc::new_cyclic(|this| Self {
            tui: tui.weak(),
            this: this.clone(),
            leaf,
            number,
            root,
            head,
            scroll,
            body,
            drawn,
            text,
            search,
            input,
            foot,
            state: RefCell::default(),
            row: RefCell::default(),
            paints: Paints::default(),
            read: RefCell::default(),
            poll: Cell::new(None),
            keys: RefCell::default(),
        });
        pane.input.on_change(bind!(pane, |pane, _, value| {
            let Some(tui) = pane.tui.upgrade() else { return };
            value.clone_into(&mut pane.state.borrow_mut().query);
            pane.find(&tui);
        }));
        pane.scroll.on_scroll(bind!(pane, |pane, _, _| {
            if let Some(tui) = pane.tui.upgrade() {
                pane.paint_foot(&tui);
            }
        }));
        pane.body.on_resize(bind!(pane, |pane, cx, _| {
            cx.defer(bind!(pane, |pane, _| {
                if let Some(tui) = pane.tui.upgrade() {
                    pane.paint_foot(&tui);
                }
            }));
        }));
        // The rows are cut to the width, so a new width lays them out again.
        pane.scroll.on_resize(bind!(pane, |pane, cx, rect: &Rect| {
            if (rect.width as usize) != pane.state.borrow().width {
                cx.defer(bind!(pane, |pane, _| {
                    if let Some(tui) = pane.tui.upgrade() {
                        pane.lay_out(&tui);
                    }
                }));
            }
        }));
        pane.restyle(tui);
        pane
    }

    fn restyle(&self, tui: &Tui) {
        let theme = tui.page();
        self.root.bg(opaque(theme.background.base));
        self.input
            .colors(theme.text.base, Color::TRANSPARENT)
            .focused_colors(theme.text.base, Color::TRANSPARENT)
            .placeholder_color(theme.text.muted)
            .cursor_color(theme.text.base);
        self.paints.restyle(&theme);
    }

    /// Reads the call again, as it runs or finishes.
    fn refresh(&self, tui: &Tui, transcript: &Transcript, owed: Option<&'static str>) {
        let read = transcript.with_context(tui, |cx| {
            let at = (cx.lookup.key(&self.leaf.message)?, self.leaf.part);
            let doc = quiet::doc(cx, at)?;
            self.draw(cx, at, &doc);
            Some((quiet::headline(cx, at, self.number), doc))
        });
        let Some((title, doc)) = read.flatten() else { return };
        let shell = doc.shell.clone();
        let mut state = self.state.borrow_mut();
        (state.title, state.doc, state.owed) = (title, doc, owed);
        if state.width == 0 {
            // Not laid out yet: it takes the transcript's place.
            state.width = transcript.root().rect().width as usize;
        }
        drop(state);
        match shell {
            Some(shell) => self.follow(tui, &shell),
            // The finished call has its own output now.
            None => {
                if let Some(timer) = self.poll.take() {
                    tui.app.cancel_timer(timer);
                }
            }
        }
        self.lay_out(tui);
    }

    /// The call as its plugin draws it, or the changes it made as diffs.
    fn draw(&self, cx: &Context<'_>, at: At, doc: &quiet::Doc) {
        if doc.claimed {
            let (message, Some(part)) = at else { return };
            let spec = Spec::Part { message, part };
            let mut row = self.row.borrow_mut();
            let row = row.get_or_insert_with(|| {
                let row = Row::new(cx, &spec);
                self.drawn.add(&row.wrapper);
                row
            });
            return row.update(cx, &spec);
        }
        if self.state.borrow().doc.patches == doc.patches {
            return;
        }
        self.drawn.clear();
        self.paints.clear();
        let (view, wrap) = patch::diff_layout(cx, i64::from(cx.content));
        for (path, text) in &doc.patches {
            let name = super::tools::dispatch::format_path(cx, Some(path));
            let name = Text::new(cx.app, format!("   {name}")).wrap(WrapMode::None);
            let painted = name.clone();
            self.paints.add(cx.theme, move |theme| {
                painted.fg(theme.text.muted);
            });
            let diff = opencode_tui_ui::diff::view_painted(
                cx.app,
                cx.theme,
                cx.syntax,
                text,
                view,
                opentui::syntax::filetype_for_path(path),
                wrap,
                0,
                &self.paints,
            );
            let diff = View::new(cx.app).padding_edge(Edge::Left, 3).padding_edge(Edge::Right, 1).child(&diff);
            self.drawn
                .add(&View::new(cx.app).column().shrink(0.0).margin_edge(Edge::Bottom, 1).child(&name).child(&diff));
        }
    }

    /// Cuts the text to the width and paints it, with the search's matches.
    fn lay_out(&self, tui: &Tui) {
        let mut state = self.state.borrow_mut();
        let width = match self.scroll.rect().width as usize {
            0 => state.width,
            width => width,
        };
        state.width = width;
        let mut all = state.doc.input.clone();
        // Changes show as diffs above; without one they are plain lines.
        if state.doc.patches.is_empty() {
            all.extend(state.doc.changes.iter().cloned());
        }
        let mut output = state.doc.output.clone();
        let mut note = state.doc.note.clone();
        if let Some(shell) = &state.doc.shell {
            let read = self.read.borrow();
            if read.truncated {
                output.push(Line { tone: Tone::Muted, text: "Earlier output omitted".to_owned() });
            }
            if !read.text.trim().is_empty() {
                output.extend(quiet::lines(&read.text, Tone::Base));
            }
            note = match (read.text.trim().is_empty(), state.loaded, shell.running) {
                (false, ..) => note,
                (_, false, _) => Some("Loading output…".to_owned()),
                (_, _, true) => Some("No output yet".to_owned()),
                _ => Some("Output gone: the server no longer keeps this command's.".to_owned()),
            };
        }
        if !all.is_empty() && !output.is_empty() {
            all.push(Line { tone: Tone::Muted, text: String::new() });
        }
        all.append(&mut output);
        if let Some(note) = note {
            all.push(Line { tone: Tone::Muted, text: note });
        }
        if all.is_empty() && !state.doc.claimed && state.doc.patches.is_empty() {
            all.push(Line { tone: Tone::Muted, text: "(no output)".to_owned() });
        }
        let mut rows = quiet::wrap(&all, width.saturating_sub(4).max(8));
        if rows.len() > MAX_ROWS {
            rows.drain(..rows.len() - MAX_ROWS);
        }
        state.rows = rows;
        state.hits = hits(&state.rows, &state.query);
        state.hit = state.hit.min(state.hits.len().saturating_sub(1));
        drop(state);
        self.paint(tui);
    }

    fn paint(&self, tui: &Tui) {
        let theme = tui.page();
        let state = self.state.borrow();
        self.head.set_text(quiet::spans(&state.title));
        self.text.visible(!state.rows.is_empty());
        let mut spans: Vec<Span<'static>> = Vec::new();
        // Rows of one color join, so a long output is few spans.
        let mut run = (String::new(), Tone::Base);
        let flush = |run: &mut (String, Tone), spans: &mut Vec<Span<'static>>| {
            if !run.0.is_empty() {
                spans.push(Span::styled(std::mem::take(&mut run.0), Style::new().fg(run.1.color(&theme))));
            }
        };
        let mut hits = state.hits.iter().enumerate().peekable();
        for (index, row) in state.rows.iter().enumerate() {
            if row.tone != run.1 {
                flush(&mut run, &mut spans);
                run.1 = row.tone;
            }
            run.0.push_str(if index == 0 { "   " } else { "\n   " });
            let mut from = 0;
            while let Some((at, (_, found))) = hits.next_if(|(_, (line, _))| *line == index) {
                run.0.push_str(&row.text[from..found.start]);
                flush(&mut run, &mut spans);
                let style = match at == state.hit {
                    true => Style::new().fg(theme.find.text.current).bg(theme.find.background.current),
                    false => Style::new().fg(row.tone.color(&theme)).bg(theme.find.background.r#match),
                };
                spans.push(Span::styled(row.text[found.clone()].to_owned(), style));
                from = found.end;
            }
            run.0.push_str(&row.text[from..]);
        }
        flush(&mut run, &mut spans);
        self.text.set_text(spans);
        drop(state);
        self.paint_foot(tui);
    }

    /// Where the view is, the search, and the keys.
    fn paint_foot(&self, tui: &Tui) {
        let theme = tui.page();
        let muted = theme.text.muted;
        let state = self.state.borrow();
        let (_, top) = self.scroll.scroll_position();
        let (total, height) = (self.body.rect().height, self.scroll.rect().height);
        let mut clauses: Vec<(String, Color, bool)> = Vec::new();
        if let Some(owed) = state.owed {
            clauses.push((owed.to_owned(), theme.text.feedback.warning.base, true));
        }
        if !state.query.trim().is_empty() {
            let found = match state.hits.len() {
                0 => "no matches in what is loaded".to_owned(),
                count => format!("{} of {count} · n next", state.hit + 1),
            };
            clauses.push((found, theme.text.base, true));
        }
        if total > height {
            let last = (top + f64::from(height)).min(f64::from(total));
            clauses.push((format!("{}–{last} of {total}", top + 1.0), muted, true));
        }
        for key in ["↑↓ scroll", "/ search", "y copy", "esc back", "ctrl+x d done"] {
            clauses.push((named(tui, key), muted, false));
        }
        let room = (self.root.rect().width as usize).saturating_sub(4).max(20);
        let mut line = vec![("   ".to_owned(), muted)];
        line.extend(quiet::join(clauses, muted, room));
        self.foot.set_text(quiet::spans(&line));
    }

    /// Reads a shell's output from the server: all of it once, and every second while it runs.
    fn follow(&self, tui: &Tui, shell: &quiet::ShellRead) {
        let fresh = !self.state.borrow().loaded;
        if !shell.running {
            if let Some(timer) = self.poll.take() {
                tui.app.cancel_timer(timer);
                self.load(tui, true);
            }
        } else if self.poll.get().is_none() {
            let poll = tui.app.set_interval(
                Duration::from_secs(1),
                bind!(self.this, |pane, _| {
                    if let Some(tui) = pane.tui.upgrade() {
                        pane.load(&tui, false);
                    }
                }),
            );
            self.poll.set(Some(poll));
            // A command still running is read from its end.
            self.scroll.sticky(true).sticky_start(opentui::widget::ScrollEdge::Bottom);
        }
        if fresh {
            self.load(tui, true);
        }
    }

    fn load(&self, tui: &Tui, drain: bool) {
        let Some(shell) = self.state.borrow().doc.shell.clone() else { return };
        let pages = self.read.borrow_mut().start(tui.data.client(), shell.id, shell.directory, drain);
        let Some(pages) = pages else { return };
        tui.app.spawn(
            pages,
            bind!(self.this, |pane, _, pages| {
                let read = pane.read.borrow_mut().finish(pages);
                let first = !std::mem::replace(&mut pane.state.borrow_mut().loaded, true);
                let Some(tui) = pane.tui.upgrade() else { return };
                if read.again {
                    pane.load(&tui, true);
                }
                if read.changed || first {
                    pane.lay_out(&tui);
                }
            }),
        );
    }

    /// `/`: a field in the foot's place, in a mode of its own so that letters and digits type.
    fn search(&self, tui: &Tui) -> bool {
        self.search.visible(true);
        self.foot.visible(false);
        self.input.set_value("");
        let key = |keys: &str, title: &str, run: fn(&Pane, &Tui)| {
            TuiCommand::inline(
                keys,
                bind!(self.this, |pane, _, _| {
                    if let Some(tui) = pane.tui.upgrade() {
                        run(&pane, &tui);
                    }
                }),
            )
            .title(title)
            .group("Details")
        };
        let commands = vec![
            key("return", "Keep the search", |pane, tui| pane.leave_search(tui)),
            key("escape", "Drop the search", |pane, tui| {
                pane.state.borrow_mut().query.clear();
                pane.leave_search(tui);
                pane.find(tui);
            }),
            key("down", "Next match", |pane, tui| {
                pane.next(tui, 1);
            }),
            key("up", "Previous match", |pane, tui| {
                pane.next(tui, -1);
            }),
        ];
        let active = Condition::when(bind!(tui, |tui| !tui.dialogs.is_open()));
        let mut keys = self.keys.borrow_mut();
        keys.push(tui.keymap.push_mode(SEARCH_MODE, active));
        let layer = KeymapLayer::new(commands).mode(SEARCH_MODE).keys(vec![(KEY.to_owned(), COMMAND.to_owned())]);
        match tui.keymap.layer(layer) {
            Ok(disposer) => keys.push(disposer),
            Err(error) => log::error!("details search keymap layer: {error}"),
        }
        drop(keys);
        tui.app.focus(&self.input);
        true
    }

    fn leave_search(&self, tui: &Tui) {
        let layers = self.keys.take();
        tui.app.defer(move |_| drop(layers));
        self.search.visible(false);
        self.foot.visible(true);
        tui.app.blur();
        self.paint_foot(tui);
    }

    /// Takes the query: the first match at or below the view's top becomes the current one.
    fn find(&self, tui: &Tui) {
        let top = self.scroll.scroll_position().1 - self.above();
        let mut state = self.state.borrow_mut();
        state.hits = hits(&state.rows, &state.query);
        state.hit = state.hits.iter().position(|(row, _)| *row as f64 >= top).unwrap_or(0);
        drop(state);
        self.paint(tui);
        self.reveal();
    }

    fn next(&self, tui: &Tui, delta: isize) -> bool {
        let mut state = self.state.borrow_mut();
        let count = state.hits.len();
        if count == 0 {
            return true;
        }
        state.hit = (state.hit as isize + delta).rem_euclid(count as isize) as usize;
        drop(state);
        self.paint(tui);
        self.reveal();
        true
    }

    /// The rows drawn above the text.
    fn above(&self) -> f64 {
        self.text.rect().screen_y - self.body.rect().screen_y
    }

    fn reveal(&self) {
        let state = self.state.borrow();
        let Some((row, _)) = state.hits.get(state.hit) else { return };
        let (y, height) = (self.above() + *row as f64, f64::from(self.scroll.rect().height));
        let (_, top) = self.scroll.scroll_position();
        if y < top || y >= top + height {
            self.scroll.scroll_to(0.0, (y - (height / 2.0).floor()).max(0.0));
        }
    }

    /// What is here of the input and output, and what is not.
    fn text(&self) -> (String, Option<String>) {
        let state = self.state.borrow();
        let read = self.read.borrow();
        let mut text = state.doc.text();
        if state.doc.shell.is_some() && !read.text.is_empty() {
            text.push('\n');
            text.push_str(&read.text);
        }
        let note = read.truncated.then(|| "Earlier output is omitted.".to_owned()).or(state.doc.note.clone());
        (text, note)
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        self.root.detach();
        let Some(tui) = self.tui.upgrade() else { return };
        if let Some(timer) = self.poll.take() {
            tui.app.cancel_timer(timer);
        }
        let layers = self.keys.take();
        if layers.is_empty() {
            return;
        }
        tui.app.blur();
        tui.app.defer(move |_| drop(layers));
    }
}

/// Each match of `query` in the rows, plain and whatever its case.
fn hits(rows: &[Line], query: &str) -> Vec<(usize, Range<usize>)> {
    let pattern = find_pattern(query);
    if pattern.is_none() {
        return Vec::new();
    }
    let found = |(index, row): (usize, &Line)| {
        find_ranges(&row.text, pattern.as_ref()).into_iter().map(move |found| (index, found.start..found.end))
    };
    rows.iter().enumerate().flat_map(found).collect()
}
