//! Quoting timeline text into the composer, as Desktop does (`session/timeline/quote.tsx`): a
//! Quote button over a settled timeline selection adds it to the composer as a card, where it
//! can carry a comment (`cards`). It goes out as lines in the prompt's text and an entry
//! in `metadata.comments` (`opencode_kit::quote`).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use opencode_kit::model::{PromptComment, Quote};
use rune::{SelectionChange, TextEdit, Tx, Waker};

/// About 5k tokens: a longer selection says so and can't be quoted.
pub const MAX_LEN: usize = 20_000;

pub use session_view::user_parts::OUTLINE_QUOTE;

mod bar;
pub mod cards;
pub mod comment;
pub mod editor;
mod host;
pub mod machine;
pub mod place;

pub use editor::{FollowUp, SendResult, send_result};
use machine::Ident;

pub use bar::{bar_with, toolbar};
pub use host::QuoteHost;

/// Update emitted by a watched selectable-text surface.
enum SelectionUpdate<'a> {
    Cleared { dragging: bool },
    Dragging,
    Selected {
        text: std::borrow::Cow<'a, str>,
        truncated: bool,
        backward: bool,
        ident: Ident,
        marks: Vec<rune::TextMark>,
    },
}

/// The quotes waiting in the composer, the comment editor, and the toolbar's machine.
#[derive(Default)]
pub struct Quotes {
    /// Waiting in the composer for the next send, in the order they were added.
    pub items: Vec<Pending>,
    next: u64,
    /// The quote whose comment editor is open, and the comment being written.
    pub comment: machine::Comment,
    pub toolbar: machine::Toolbar,
    seq: rune::machine::Seq,
    /// The timeline's selection as it last changed, which the toolbar reads once it settles
    /// and a right-click there copies or quotes.
    selection: Option<Heard>,
    /// Sent prompts whose quote cards were opened past the first five.
    pub more: HashSet<String>,
    /// Takes an edit that lands after the comment editor closed: the field's `on_edit` needs
    /// somewhere to write.
    pub(crate) spare: TextEdit,
    pub(crate) comment_seq: rune::machine::Seq,
    /// The editor's height when it opened, which its bottom edge keeps as the draft grows.
    pub(crate) opening: Cell<f32>,
    /// Where the editor stands as its text scrolls.
    pub(crate) placing: Cell<place::Placing>,
    /// Where the offered selection stands, for the editor that replaces the toolbar.
    pub(crate) placed: RefCell<Option<comment::Anchor>>,
    /// The comment field's `@` file search.
    pub(crate) mention_fetch: rune::Latest<(rune::machine::Attempt, Option<Vec<String>>)>,
}

/// A comment waiting in the composer: a quote, or a comment on lines of a file.
#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    pub key: u64,
    pub comment: PromptComment,
    /// Where in the timeline a quote was quoted from, lit while its comment editor is open.
    pub source: Vec<rune::TextMark>,
}

impl Pending {
    pub fn quote(&self) -> Option<&Quote> {
        self.comment.quote()
    }
}

/// A timeline selection as heard.
#[derive(Clone)]
struct Heard {
    session: String,
    text: String,
    truncated: bool,
    backward: bool,
    ident: Ident,
    /// The selected bytes of each text, to light once quoted.
    source: Vec<rune::TextMark>,
}

impl Quotes {
    /// Approximate heap bytes retained by queued composer quotes, active quote-comment editors,
    /// timeline selection buffers, and expanded-quote tracking.
    pub fn estimated_bytes(&self) -> usize {
        use std::mem::size_of;
        let opt_cap = |s: &Option<String>| s.as_ref().map_or(0, String::capacity);
        let ident_b = |id: &Ident| {
            id.capacity()
                .saturating_mul(size_of::<(String, std::ops::Range<usize>)>())
                .saturating_add(id.iter().fold(0usize, |a, (p, _)| a.saturating_add(p.capacity())))
        };
        let marks_b = |m: &[rune::TextMark]| {
            m.len()
                .saturating_mul(size_of::<rune::TextMark>())
                .saturating_add(m.iter().fold(0usize, |a, t| a.saturating_add(t.path().len()).saturating_add(t.text().len())))
        };
        let anchor_b = |a: &comment::Anchor| {
            let bounds_b = match &a.bounds {
                comment::Bounds::Timeline(s) | comment::Bounds::Element(s) => s.capacity(),
            };
            bounds_b
                .saturating_add(a.path.capacity())
                .saturating_add(a.rects.capacity().saturating_mul(size_of::<[f32; 4]>()))
        };
        let mention_b = |m: &comment::Mention| match m {
            comment::Mention::Idle => 0,
            comment::Mention::Dismissed { query, .. } => query.capacity(),
            comment::Mention::Loading { token, items, .. }
            | comment::Mention::Open { token, items, .. } => token
                .query
                .capacity()
                .saturating_add(items.capacity().saturating_mul(size_of::<String>()))
                .saturating_add(items.iter().fold(0usize, |a, s| a.saturating_add(s.capacity()))),
        };
        let mut total = self
            .items
            .capacity()
            .saturating_mul(size_of::<Pending>())
            .saturating_add(self.more.capacity().saturating_mul(size_of::<String>() + 1))
            .saturating_add(self.more.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())))
            .saturating_add(self.spare.text.capacity());
        for item in &self.items {
            total = total.saturating_add(marks_b(&item.source));
            let c_bytes = match &item.comment {
                PromptComment::Quote(q) => q
                    .text
                    .capacity()
                    .saturating_add(opt_cap(&q.comment))
                    .saturating_add(q.source.as_ref().map_or(0, opencode_kit::json::value_heap_bytes)),
                PromptComment::File(f) => f
                    .path
                    .capacity()
                    .saturating_add(f.comment.capacity())
                    .saturating_add(opt_cap(&f.preview))
                    .saturating_add(opt_cap(&f.id)),
                PromptComment::Note(n) => n
                    .origin
                    .capacity()
                    .saturating_add(n.label.capacity())
                    .saturating_add(opt_cap(&n.title))
                    .saturating_add(opt_cap(&n.subtitle))
                    .saturating_add(opt_cap(&n.icon))
                    .saturating_add(n.subject.capacity())
                    .saturating_add(n.comment.capacity())
                    .saturating_add(opt_cap(&n.href))
                    .saturating_add(opt_cap(&n.live_subject))
                    .saturating_add(opt_cap(&n.live_href)),
            };
            total = total.saturating_add(c_bytes);
        }
        match &self.comment {
            machine::Comment::Closed => {}
            machine::Comment::Open { draft, anchor, field, .. }
            | machine::Comment::Failed { draft, anchor, field, .. } => {
                total = total
                    .saturating_add(draft.text.capacity())
                    .saturating_add(anchor.as_ref().map_or(0, anchor_b))
                    .saturating_add(mention_b(&field.mention));
            }
            machine::Comment::Sending { draft, anchor, field, prompt, .. } => {
                total = total
                    .saturating_add(draft.text.capacity())
                    .saturating_add(anchor.as_ref().map_or(0, anchor_b))
                    .saturating_add(mention_b(&field.mention))
                    .saturating_add(opt_cap(prompt));
            }
        }
        let offer_b = |o: &machine::Offer| {
            size_of::<machine::Offer>()
                .saturating_add(o.session.capacity())
                .saturating_add(o.text.capacity())
        };
        match &self.toolbar {
            machine::Toolbar::Idle | machine::Toolbar::Pressing => {}
            machine::Toolbar::Settling { prior, .. } => {
                let prior_b = match prior {
                    machine::Prior::None => 0,
                    machine::Prior::Shown(o) => offer_b(o),
                    machine::Prior::Dismissed(id) => ident_b(id),
                };
                total = total.saturating_add(prior_b);
            }
            machine::Toolbar::Shown(o) => total = total.saturating_add(offer_b(o)),
            machine::Toolbar::Dismissed(id) => total = total.saturating_add(ident_b(id)),
        }
        if let Some(h) = &self.selection {
            total = total
                .saturating_add(h.session.capacity())
                .saturating_add(h.text.capacity())
                .saturating_add(ident_b(&h.ident))
                .saturating_add(marks_b(&h.source));
        }
        if let Ok(placed) = self.placed.try_borrow()
            && let Some(a) = placed.as_ref()
        {
            total = total.saturating_add(anchor_b(a));
        }
        total
    }

    /// Connects the window waker to the comment editor's `@` file search.
    pub fn set_waker(&mut self, waker: Waker) {
        self.mention_fetch.set_waker(waker);
    }

    /// The toolbar is showing (or about to, once measured).
    pub fn offered(&self) -> bool {
        self.offer().is_some()
    }

    fn offer(&self) -> Option<&machine::Offer> {
        self.toolbar.offer()
    }

    fn step(&mut self, event: machine::Event<'_>, tx: &mut Tx) {
        for effect in machine::step(&mut self.seq, &mut self.toolbar, event) {
            match effect {
                machine::Effect::WakeAt(due) => tx.wake_at(due),
                machine::Effect::Read => {}
            }
        }
    }

    /// Adds a comment to the composer; its key.
    pub fn push(&mut self, comment: impl Into<PromptComment>) -> u64 {
        self.push_from(comment.into(), Vec::new())
    }

    /// [`Self::push`] for a quote taken from the timeline at `source`.
    pub fn push_from(&mut self, comment: PromptComment, source: Vec<rune::TextMark>) -> u64 {
        self.next += 1;
        self.items.push(Pending { key: self.next, comment, source });
        self.next
    }

    pub fn remove(&mut self, key: u64) {
        self.items.retain(|q| q.key != key);
        // An editor whose quote is gone closes (`retained`).
        if self.comment.key() == Some(key) {
            self.comment = machine::Comment::Closed;
        }
    }

    /// The comments to send, leaving the composer without them. A comment typed in the open
    /// editor goes with its quote ([`Self::keep_typed`]).
    pub fn take(&mut self) -> Vec<PromptComment> {
        self.keep_typed();
        self.comment = machine::Comment::Closed;
        std::mem::take(&mut self.items).into_iter().map(|q| q.comment).collect()
    }

    /// The comments the next send carries, a comment typed in the open editor with its quote.
    pub fn quotes(&self) -> Vec<PromptComment> {
        self.items.iter().map(|q| self.with_typed(q)).collect()
    }

    /// What the open editor's draft says when it differs from its quote's saved comment: words
    /// typed but not yet saved with Return or the tick. Not while its send is in flight, which
    /// already carries them.
    fn typed(&self, item: &Pending) -> Option<String> {
        let (machine::Comment::Open { key, draft, .. } | machine::Comment::Failed { key, draft, .. }) = &self.comment else { return None };
        let saved = item.quote().map(|q| q.comment.as_deref().unwrap_or("").trim())?;
        let typed = draft.text.trim();
        (*key == item.key && typed != saved).then(|| typed.to_owned())
    }

    fn with_typed(&self, item: &Pending) -> PromptComment {
        let mut comment = item.comment.clone();
        if let (Some(typed), Some(quote)) = (self.typed(item), comment.quote_mut()) {
            quote.comment = Some(typed);
        }
        comment
    }

    /// The open editor's typed comment becomes its quote's, as its tick saves it: whatever
    /// closes the editor other than Cancel or Escape (its card's click, a send from the
    /// composer, the draft parked as its session is left) never drops what was written.
    /// Deliberate difference: Desktop's card toggle and submit drop an unsaved draft
    /// (`composer/editor/editor.tsx:957`, `composer/submit.ts`), which loses the words a reader
    /// wrote once the editor has scrolled away with its text (Kit, t1564).
    pub fn keep_typed(&mut self) {
        let typed = self.items.iter().find_map(|item| self.typed(item).map(|t| (item.key, t)));
        if let Some((key, typed)) = typed
            && let Some(quote) = self.items.iter_mut().find(|q| q.key == key).and_then(|q| q.comment.quote_mut())
        {
            quote.comment = Some(typed);
        }
    }

    pub fn any(&self) -> bool {
        !self.items.is_empty()
    }

    /// Changes when the cards change: one added or removed, or a comment saved (its editor
    /// closes), for the draft's saved copy (`restore::draft_doc`).
    pub fn revision(&self) -> (usize, u64, Option<u64>) {
        (self.items.len(), self.next, self.comment.key())
    }
}

/// Connects the window waker to the quote editor's `@` mention search.
pub fn setup(host: &mut dyn QuoteHost, waker: Waker) {
    host.quotes_mut().set_waker(waker);
}

fn reset_watched(host: &mut dyn QuoteHost, tx: &mut Tx) {
    let q = host.quotes_mut();
    q.selection = None;
    *q.placed.borrow_mut() = None;
    q.step(machine::Event::Reset, tx);
}

fn selection_changed_for(host: &mut dyn QuoteHost, update: SelectionUpdate<'_>, tx: &mut Tx) {
    let now = tx.clock();
    if let SelectionUpdate::Cleared { dragging } = update {
        let q = host.quotes();
        if q.toolbar == machine::Toolbar::Idle && q.selection.is_none() { tx.live_only(); return; }
        let q = host.quotes_mut();
        q.selection = None;
        *q.placed.borrow_mut() = None;
        return q.step(machine::Event::Cleared { dragging }, tx);
    }
    let Some(session) = host.quote_session().map(str::to_owned) else {
        return reset_watched(host, tx);
    };
    let q = host.quotes_mut();
    match update {
        SelectionUpdate::Dragging => {
            if !q.offered() && !q.toolbar.is_dismissed() { tx.live_only(); }
            q.selection = None;
            *q.placed.borrow_mut() = None;
            q.step(machine::Event::Dragging, tx);
        }
        SelectionUpdate::Selected { text, truncated, backward, ident, marks } => {
            // Virtualized scrolling can re-fire `on_selection_change` for an unchanged logical
            // range when rows mount or unmount; keep any Escape dismissal and avoid re-settling,
            // while still reconciling any refreshed text/truncated payload.
            if let Some(prev) = q.selection.as_mut()
                && prev.session == session
                && prev.ident == ident
                && prev.backward == backward
                && !matches!(q.toolbar, machine::Toolbar::Pressing)
            {
                prev.source = marks;
                let changed = prev.truncated != truncated || prev.text.as_str() != &*text;
                if changed {
                    prev.text = text.into_owned();
                    prev.truncated = truncated;
                    if let Some(offer) = q.toolbar.offer_mut() {
                        let (qt, qt_trunc) = quote_text(&prev.text);
                        offer.text = qt;
                        offer.truncated = truncated || qt_trunc;
                    }
                } else {
                    tx.live_only();
                }
                return;
            }
            *q.placed.borrow_mut() = None;
            q.selection = Some(Heard { session, text: text.into_owned(), truncated, backward, ident, source: marks });
            q.step(machine::Event::Changed { now }, tx);
        }
        SelectionUpdate::Cleared { .. } => {}
    }
}

/// The timeline's `on_selection_change`: a new selection waits to settle; a cleared one closes
/// the toolbar at once, and so does a press making one.
pub fn selection_changed(host: &mut dyn QuoteHost, change: &SelectionChange, tx: &mut Tx) {
    let update = match change.selection() {
        None => SelectionUpdate::Cleared { dragging: change.dragging() },
        Some(_) if change.dragging() => SelectionUpdate::Dragging,
        Some(sel) => SelectionUpdate::Selected {
            text: std::borrow::Cow::Borrowed(sel.text()),
            truncated: sel.truncated(),
            backward: sel.backward(),
            ident: sel.texts().iter().filter(|t| t.is_selected()).map(|t| (t.path().to_owned(), t.range())).collect(),
            marks: sel.texts().iter().filter(|t| t.is_selected()).map(|t| t.mark()).collect(),
        },
    };
    selection_changed_for(host, update, tx);
}

/// The app's poll: reads a selection once it has settled, and closes what the route leaves
/// behind.
pub fn poll(host: &mut dyn QuoteHost, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    let stale = {
        let q = host.quotes();
        q.offer().is_some_and(|o| Some(o.session.as_str()) != host.quote_session())
            || q.selection.as_ref().is_some_and(|h| Some(h.session.as_str()) != host.quote_session())
    };
    if stale {
        reset_watched(host, tx);
        changed = true;
    }
    changed |= editor::poll(host, tx);
    if host.quotes().toolbar.settle_due().is_some_and(|due| now + 1e-3 >= due) {
        // Every poll comes here: the session is compared in place, and copied only for a read.
        let session = host.quote_session().map(str::to_owned);
        let q = host.quotes_mut();
        let read = machine::step(&mut q.seq, &mut q.toolbar, machine::Event::Due { now });
        if read.into_iter().any(|e| e == machine::Effect::Read) {
            read_selection(host, session.as_deref(), tx);
            changed = true;
        }
    }
    changed
}

/// The settled selection becomes what the toolbar offers (`quote.read`, then `quote.measured`).
fn read_selection(host: &mut dyn QuoteHost, session: Option<&str>, tx: &mut Tx) {
    let Some(heard) = host.quotes().selection.clone() else {
        return host.quotes_mut().step(machine::Event::Read { offer: None, ident: &Vec::new() }, tx);
    };
    let (text, text_truncated) = quote_text(&heard.text);
    let truncated = heard.truncated || text_truncated;
    let offer = (session == Some(heard.session.as_str()) && (!text.is_empty() || truncated))
        .then(|| machine::Offer { session: heard.session.clone(), text, truncated, backward: heard.backward });
    host.quotes_mut().step(machine::Event::Read { offer, ident: &heard.ident }, tx);
}

/// The selection as a quote (Desktop's `quoteText`): lines without trailing spaces, no more than
/// one blank line in a row, trimmed, and cut at `MAX_LEN` (true when cut).
pub fn quote_text(selected: &str) -> (String, bool) {
    let (cut, truncated) = if selected.len() <= MAX_LEN {
        (selected, false)
    } else if let Some((idx, _)) = selected.char_indices().nth(MAX_LEN) {
        (&selected[..idx], true)
    } else {
        (selected, false)
    };
    let mut out = String::with_capacity(cut.len());
    let mut blanks = 0;
    for (i, line) in cut.split('\n').map(str::trim_end).enumerate() {
        blanks = if line.is_empty() { blanks + 1 } else { 0 };
        if blanks > 1 {
            continue;
        }
        if i > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
    let end = out.trim_end().len();
    out.truncate(end);
    let lead = out.len() - out.trim_start().len();
    if lead > 0 {
        out.drain(..lead);
    }
    (out, truncated)
}

/// Escape: hides the toolbar, and the same selection stays dismissed until it changes.
pub fn dismiss(host: &mut dyn QuoteHost, tx: &mut Tx) -> bool {
    if !host.quotes().offered() {
        return false;
    }
    let ident = host.quotes().selection.as_ref().map(|h| h.ident.clone());
    host.quotes_mut().step(machine::Event::Escape { ident }, tx);
    true
}

/// The timeline text the open comment editor's quote came from, lit in the timeline's
/// selection colour while the editor is open and the composer can take quotes
/// (`createTimelineQuoteHighlight`, `selectQuoteHighlightKey`).
pub fn marks(host: &dyn QuoteHost) -> Vec<rune::TextMark> {
    let q = host.quotes();
    let key = q.comment.key().filter(|_| host.quote_session().is_some());
    key.and_then(|k| q.items.iter().find(|item| item.key == k)).map(|item| item.source.clone()).unwrap_or_default()
}

/// Typing in the composer leaves the timeline's selection behind, as a page's selection moves
/// into the field typed in.
pub fn typed(host: &mut dyn QuoteHost, tx: &mut Tx) {
    if host.quotes().offered() || host.quotes().selection.is_some() {
        reset_watched(host, tx);
        tx.clear_text_selection();
    }
}

/// The toolbar's click: the selection becomes a quote in the composer and its comment editor
/// opens where the toolbar stood; with Alt held it skips the comment and the prompt takes focus
/// (`quote.tsx:343-395`).
pub fn add(host: &mut dyn QuoteHost, comment: bool, tx: &mut Tx) {
    let Some(text) = host.quotes().offer().filter(|o| !o.truncated).map(|o| o.text.clone()) else { return };
    add_text(host, text, None, comment, QuoteTarget::Watched, tx);
}

fn exceeds_max_len(selected: &str) -> bool {
    selected.len() > MAX_LEN && selected.char_indices().nth(MAX_LEN).is_some()
}

/// The timeline's selection when it lies in message `message` (a selected text's path names
/// it), for a right-click there to copy or quote.
pub fn selected_in(host: &dyn QuoteHost, message: &str) -> Option<String> {
    let heard = host.quotes().selection.as_ref()?;
    heard
        .ident
        .iter()
        .any(|(path, _)| path.contains(message))
        .then(|| heard.text.clone())
        .filter(|t| !t.trim().is_empty())
}

/// Whether `selected` can go into the composer as a quote now: there's one to take it, and it
/// isn't too long.
pub fn can_quote(host: &dyn QuoteHost, selected: &str) -> bool {
    host.quote_session().is_some() && !exceeds_max_len(selected) && !selected.trim().is_empty()
}

/// `selected` becomes a quote in the composer, as the button's click makes one.
pub fn quote_selected(host: &mut dyn QuoteHost, selected: &str, tx: &mut Tx) {
    let (text, truncated) = quote_text(selected);
    if host.quote_session().is_none() || truncated || text.is_empty() {
        return;
    }
    add_text(host, text, None, false, QuoteTarget::Watched, tx);
}

/// [`quote_selected`] for text from outside the watched selection, such as a terminal's output:
/// the quote keeps `source` (`opencode_kit::quote::source`), which its card and the model name.
/// With `comment` its comment editor opens, beside its source at `anchor` (`quote.tsx`'s
/// anchor), else at the composer.
pub fn quote_selected_from(host: &mut dyn QuoteHost, selected: &str, source: serde_json::Value, comment: bool, anchor: Option<comment::Anchor>, tx: &mut Tx) {
    let (text, truncated) = quote_text(selected);
    if host.quote_session().is_none() || truncated || text.is_empty() {
        return;
    }
    add_text(host, text, Some(source), comment, QuoteTarget::External(anchor), tx);
}

enum QuoteTarget { Watched, External(Option<comment::Anchor>) }

fn add_text(host: &mut dyn QuoteHost, text: String, from: Option<serde_json::Value>, comment: bool, target: QuoteTarget, tx: &mut Tx) {
    let quote = Quote { text, comment: None, source: from };
    tx.clear_text_selection();
    // The card lands in the click, with nothing moving, as in Desktop.
    tx.instant();
    tx.follow_edge();
    let (key, anchor) = {
        let q = host.quotes_mut();
        let (source, anchor) = match target {
            QuoteTarget::Watched => (q.selection.take().map(|h| h.source).unwrap_or_default(), comment.then(|| q.placed.borrow_mut().take()).flatten()),
            QuoteTarget::External(beside) => { q.selection = None; *q.placed.borrow_mut() = None; (Vec::new(), beside.filter(|_| comment)) }
        };
        q.step(machine::Event::Reset, tx);
        (q.push_from(quote.into(), source), anchor)
    };
    if comment {
        editor::open(host, key, anchor);
    } else if host.auto_focus_composer(tx) {
        host.set_composer_focused(true);
    }
}
