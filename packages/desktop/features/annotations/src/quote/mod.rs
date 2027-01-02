//! Quoting timeline text into the composer, as Desktop does (`session/timeline/quote.tsx`): a
//! Quote button over a settled timeline selection adds it to the composer as a card, where it
//! can carry a comment (`cards`). It goes out as lines in the prompt's text and an entry
//! in `metadata.comments` (`opencode_kit::quote`).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use opencode_kit::model::{PromptComment, Quote};
use rune::{SelectionChange, TextEdit, Tx, WakeKey, Waker};

/// About 5k tokens: a longer selection says so and can't be quoted.
pub const MAX_LEN: usize = 20_000;
/// Unique even ASCII `WakeKey` (`b"quo_tbr0"`, LSB `0`) for quote toolbar selection-settle timers.
const QUOTE_TOOLBAR_WAKE_KEY: WakeKey = WakeKey::new(0x7175_6f5f_7462_7230);

pub use session_view::user_parts::OUTLINE_QUOTE;

mod bar;
pub mod cards;
pub mod comment;
pub mod editor;
mod host;
pub mod machine;
pub mod place;
mod threads;

pub use editor::{FollowUp, SendResult, send_result};
pub use machine::Origin;
use machine::Ident;
use threads::{focus_composer, origin_session, selected_thread};

pub use bar::{bar_with, toolbar};
pub use host::QuoteHost;

/// Update emitted by a watched selectable-text surface (timeline or rendered Markdown file).
pub enum SelectionUpdate<'a> {
    Cleared,
    Dragging,
    Selected {
        text: std::borrow::Cow<'a, str>,
        truncated: bool,
        backward: bool,
        ident: Ident,
        marks: Vec<rune::TextMark>,
    },
}

/// Source metadata (`label`, `icon`, `subject`) for a quote taken from a workspace file.
pub fn file_source(path: &str) -> serde_json::Value {
    let clean: std::borrow::Cow<'_, str> = if path.as_bytes().iter().any(|&b| b == b'\r' || b == b'\n') {
        std::borrow::Cow::Owned(path.replace(['\r', '\n'], " "))
    } else {
        std::borrow::Cow::Borrowed(path)
    };
    let name = opencode_kit::path::basename(&clean);
    let label = if name.is_empty() { clean.as_ref() } else { name };
    opencode_kit::quote::source(label, "file", &clean)
}

/// The quotes waiting in the composer, the comment editor, and the toolbar's machine.
#[derive(Default)]
pub struct Quotes {
    /// Waiting in the composer for the next send, in the order they were added.
    pub items: Vec<Pending>,
    /// Waiting in a side thread's composer, each under its thread's session.
    threads: Vec<(String, Pending)>,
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
    pub(crate) mention_fetch: opencode_kit::async_task::AsyncLatest<(rune::machine::Attempt, Option<Vec<String>>)>,
    /// Currently armed quote-comment `@` mention wake deadline (avoids re-arming unchanged wakes).
    pub(crate) mention_wake: Cell<Option<f64>>,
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

/// A watched selection (timeline or rendered Markdown file) as heard.
#[derive(Clone)]
struct Heard {
    session: String,
    origin: Origin,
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
        let item_b = |item: &Pending| {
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
            marks_b(&item.source).saturating_add(c_bytes)
        };
        for item in &self.items {
            total = total.saturating_add(item_b(item));
        }
        total = total.saturating_add(self.threads.capacity().saturating_mul(size_of::<(String, Pending)>()));
        for (thread, item) in &self.threads {
            total = total.saturating_add(thread.capacity()).saturating_add(item_b(item));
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
            machine::Comment::Sending { draft, anchor, field, prompt, session, server, item, .. } => {
                total = total
                    .saturating_add(draft.text.capacity())
                    .saturating_add(anchor.as_ref().map_or(0, anchor_b))
                    .saturating_add(mention_b(&field.mention))
                    .saturating_add(opt_cap(prompt))
                    .saturating_add(opt_cap(session))
                    .saturating_add(opt_cap(server))
                    .saturating_add(item.as_deref().map_or(0, |p| size_of::<Pending>().saturating_add(item_b(p))));
            }
        }
        let origin_b = |o: &Origin| match o {
            Origin::Timeline => 0,
            Origin::Thread(id) => id.capacity(),
            Origin::MarkdownFile { path, scroll_key } => path.capacity().saturating_add(scroll_key.capacity()),
        };
        let offer_b = |o: &machine::Offer| {
            size_of::<machine::Offer>()
                .saturating_add(o.session.capacity())
                .saturating_add(origin_b(&o.origin))
                .saturating_add(o.text.capacity())
        };
        match &self.toolbar {
            machine::Toolbar::Idle => {}
            machine::Toolbar::Pressing(o) => total = total.saturating_add(origin_b(o)),
            machine::Toolbar::Settling { origin, prior, .. } => {
                let prior_b = match prior {
                    machine::Prior::None => 0,
                    machine::Prior::Shown(o) => offer_b(o),
                    machine::Prior::Dismissed(id) => ident_b(id),
                };
                total = total.saturating_add(origin_b(origin)).saturating_add(prior_b);
            }
            machine::Toolbar::Shown(o) => total = total.saturating_add(offer_b(o)),
            machine::Toolbar::Dismissed { origin, ident } => {
                total = total.saturating_add(origin_b(origin)).saturating_add(ident_b(ident));
            }
        }
        if let Some(h) = &self.selection {
            total = total
                .saturating_add(h.session.capacity())
                .saturating_add(origin_b(&h.origin))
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
        let was_settling = self.toolbar.settle_due().is_some();
        let mut armed = false;
        for effect in machine::step(&mut self.seq, &mut self.toolbar, event) {
            match effect {
                machine::Effect::WakeAt(due) => {
                    tx.wake_at_key(QUOTE_TOOLBAR_WAKE_KEY, due);
                    armed = true;
                }
                machine::Effect::Read => {}
            }
        }
        if was_settling && !armed && self.toolbar.settle_due().is_none() {
            tx.cancel_wake(QUOTE_TOOLBAR_WAKE_KEY);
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
        self.threads.retain(|(_, q)| q.key != key);
        // An editor whose quote is gone closes (`retained`).
        if self.comment.key() == Some(key) {
            self.comment = machine::Comment::Closed;
        }
    }

    fn sending_key(&self) -> Option<u64> {
        match &self.comment {
            machine::Comment::Sending { key, .. } => Some(*key),
            _ => None,
        }
    }

    fn held(&self) -> impl Iterator<Item = &Pending> {
        self.items.iter().chain(self.threads.iter().map(|(_, item)| item))
    }

    pub(crate) fn item_mut(&mut self, key: u64) -> Option<&mut Pending> {
        self.items.iter_mut().chain(self.threads.iter_mut().map(|(_, item)| item)).find(|q| q.key == key)
    }

    pub fn item(&self, key: u64) -> Option<&Pending> {
        self.held()
            .find(|q| q.key == key)
            .or_else(|| self.comment.sending_item().filter(|q| q.key == key))
    }

    /// Moves `key` out of `items` into the active [`machine::Comment::Sending`] state so direct
    /// readers of `items` cannot display, remove, or persist an in-flight quote across tab or
    /// server switches.
    pub(crate) fn stash_sending(&mut self, key: u64) {
        if self.sending_key() != Some(key) || self.comment.sending_item().is_some() {
            return;
        }
        if let Some(pos) = self.items.iter().position(|q| q.key == key) {
            let item = self.items.remove(pos);
            self.comment.set_sending_item(item);
        }
    }

    /// Re-inserts a previously stashed [`Pending`] quote in `key` order when not already present.
    pub(crate) fn restore_item(&mut self, item: Pending) {
        if !self.items.iter().any(|q| q.key == item.key) {
            let at = self.items.iter().position(|q| q.key > item.key).unwrap_or(self.items.len());
            self.items.insert(at, item);
        }
    }

    /// The comments to send, leaving the composer without them. A comment typed in the open
    /// editor goes with its quote ([`Self::keep_typed`]). Any item currently in
    /// [`machine::Comment::Sending`] is moved out of `items` into `comment` so `items` never
    /// retains an in-flight quote across tab or server switches.
    pub fn take(&mut self) -> Vec<PromptComment> {
        self.keep_typed();
        if let Some(sending) = self.sending_key() {
            self.stash_sending(sending);
            self.items.retain(|q| q.key != sending);
        } else {
            self.comment = machine::Comment::Closed;
        }
        std::mem::take(&mut self.items).into_iter().map(|q| q.comment).collect()
    }

    /// The comments the next send carries, a comment typed in the open editor with its quote.
    pub fn quotes(&self) -> Vec<PromptComment> {
        let sending = self.sending_key();
        self.items.iter().filter(|q| sending != Some(q.key)).map(|q| self.with_typed(q)).collect()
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
        let typed = self.held().find_map(|item| self.typed(item).map(|t| (item.key, t)));
        if let Some((key, typed)) = typed
            && let Some(quote) = self.item_mut(key).and_then(|q| q.comment.quote_mut())
        {
            quote.comment = Some(typed);
        }
    }

    pub fn any(&self) -> bool {
        let sending = self.sending_key();
        self.items.iter().any(|q| sending != Some(q.key))
    }

    /// Changes when the cards change: one added or removed, or a comment saved (its editor
    /// closes), for the draft's saved copy (`restore::draft_doc`).
    pub fn revision(&self) -> (usize, u64, Option<u64>) {
        let sending = self.sending_key();
        let count = self.items.iter().filter(|q| sending != Some(q.key)).count();
        let open = self.comment.key().filter(|k| sending != Some(*k));
        (count, self.next, open)
    }
}

/// Connects the window waker to the quote editor's `@` mention search.
pub fn setup(host: &mut dyn QuoteHost, waker: Waker) {
    host.quotes_mut().set_waker(waker);
}

fn owns_selection(q: &Quotes, origin: &Origin) -> bool {
    q.toolbar.owner() == Some(origin) || q.selection.as_ref().is_some_and(|h| &h.origin == origin)
}

fn origin_valid(host: &dyn QuoteHost, session: &str, origin: &Origin) -> bool {
    match origin {
        Origin::Thread(id) => id == session && host.thread_takes_quotes(id),
        Origin::Timeline => host.quote_session() == Some(session),
        Origin::MarkdownFile { path, .. } => host.quote_session() == Some(session) && host.markdown_quote_visible(session, path),
    }
}

fn reset_watched(host: &mut dyn QuoteHost, tx: &mut Tx) {
    let q = host.quotes_mut();
    q.selection = None;
    *q.placed.borrow_mut() = None;
    q.step(machine::Event::Reset, tx);
}

fn valid_session(host: &dyn QuoteHost, filter: Option<&str>, origin: &Origin) -> Option<String> {
    origin_session(host, origin).filter(|sid| filter.is_none_or(|s| s == *sid) && origin_valid(host, sid, origin)).map(str::to_owned)
}

fn selection_changed_for(host: &mut dyn QuoteHost, filter: Option<&str>, origin: Origin, update: SelectionUpdate<'_>, tx: &mut Tx) {
    let now = tx.clock();
    if matches!(update, SelectionUpdate::Cleared) {
        if !owns_selection(host.quotes(), &origin) { tx.live_only(); return; }
        let q = host.quotes_mut();
        q.selection = None;
        *q.placed.borrow_mut() = None;
        return q.step(machine::Event::Cleared, tx);
    }
    let Some(session) = valid_session(host, filter, &origin) else {
        if owns_selection(host.quotes(), &origin) { reset_watched(host, tx); } else { tx.live_only(); }
        return;
    };
    let q = host.quotes_mut();
    match update {
        SelectionUpdate::Dragging => {
            if !q.offered() && !q.toolbar.is_dismissed() { tx.live_only(); }
            q.selection = None;
            *q.placed.borrow_mut() = None;
            q.step(machine::Event::Dragging(origin), tx);
        }
        SelectionUpdate::Selected { text, truncated, backward, ident, marks } => {
            // Virtualized scrolling can re-fire `on_selection_change` for an unchanged logical
            // range when rows mount or unmount; keep any Escape dismissal and avoid re-settling
            // when unchanged, while reconciling refreshed payloads (and re-settling from `Idle`).
            if let Some(prev) = q.selection.as_mut()
                && prev.session == session
                && prev.origin == origin
                && prev.ident == ident
                && prev.backward == backward
                && !matches!(q.toolbar, machine::Toolbar::Pressing(_))
            {
                prev.source = marks;
                let changed = prev.truncated != truncated || prev.text.as_str() != &*text;
                if !changed {
                    tx.live_only();
                    return;
                }
                prev.text = text.into_owned();
                prev.truncated = truncated;
                if let Some(offer) = q.toolbar.offer_mut() {
                    let (qt, qt_trunc) = quote_text(&prev.text);
                    let offer_trunc = truncated || qt_trunc;
                    if qt.is_empty() && !offer_trunc {
                        q.step(machine::Event::Reset, tx);
                    } else {
                        offer.text = qt;
                        offer.truncated = offer_trunc;
                    }
                    return;
                }
                if q.toolbar.is_dismissed() || matches!(q.toolbar, machine::Toolbar::Settling { .. }) {
                    return;
                }
                *q.placed.borrow_mut() = None;
                q.step(machine::Event::Changed { origin, now }, tx);
                return;
            }
            *q.placed.borrow_mut() = None;
            q.selection = Some(Heard { session, origin: origin.clone(), text: text.into_owned(), truncated, backward, ident, source: marks });
            q.step(machine::Event::Changed { origin, now }, tx);
        }
        SelectionUpdate::Cleared => {}
    }
}

/// `session`'s timeline's `on_selection_change`: a new selection waits to settle; a cleared one
/// closes the toolbar at once, and so does a press making one.
pub fn selection_changed(host: &mut dyn QuoteHost, session: &str, change: &SelectionChange, tx: &mut Tx) {
    let update = match change.selection() {
        None => SelectionUpdate::Cleared,
        Some(_) if change.dragging() => SelectionUpdate::Dragging,
        Some(sel) => SelectionUpdate::Selected {
            text: std::borrow::Cow::Borrowed(sel.text()),
            truncated: sel.truncated(),
            backward: sel.backward(),
            ident: sel.texts().iter().filter(|t| t.is_selected()).map(|t| (t.path().to_owned(), t.range())).collect(),
            marks: sel.texts().iter().filter(|t| t.is_selected()).map(|t| t.mark()).collect(),
        },
    };
    let origin = if host.thread_takes_quotes(session) { Origin::Thread(session.to_owned()) } else { Origin::Timeline };
    selection_changed_for(host, None, origin, update, tx);
}

/// A rendered Markdown file's `on_selection_change`: shares timeline settle, toolbar, Escape
/// dismissal, and comment-editor anchoring without interfering with other surfaces.
pub fn markdown_selection_changed(host: &mut dyn QuoteHost, session: &str, path: &str, scroll_key: &str, update: SelectionUpdate<'_>, tx: &mut Tx) {
    selection_changed_for(host, Some(session), Origin::MarkdownFile { path: path.to_owned(), scroll_key: scroll_key.to_owned() }, update, tx);
}

/// The app's poll: reads a selection once it has settled, and closes what the route or panel leaves
/// behind.
pub fn poll(host: &mut dyn QuoteHost, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    let stale = {
        let q = host.quotes();
        q.offer().is_some_and(|o| !origin_valid(host, &o.session, &o.origin))
            || q.selection.as_ref().is_some_and(|h| !origin_valid(host, &h.session, &h.origin))
            || q.toolbar.owner().is_some_and(|o| origin_session(host, o).is_none_or(|sid| !origin_valid(host, sid, o)))
    };
    if stale {
        reset_watched(host, tx);
        changed = true;
    }
    changed |= editor::poll(host, tx);
    if host.quotes().toolbar.settle_due().is_some_and(|due| now + 1e-3 >= due) {
        let q = host.quotes_mut();
        let read = machine::step(&mut q.seq, &mut q.toolbar, machine::Event::Due { now });
        if read.into_iter().any(|e| e == machine::Effect::Read) {
            read_selection(host, tx);
            changed = true;
        }
    }
    changed
}

/// The settled selection becomes what the toolbar offers (`quote.read`, then `quote.measured`).
fn read_selection(host: &mut dyn QuoteHost, tx: &mut Tx) {
    let Some(heard) = host.quotes().selection.clone() else {
        return host.quotes_mut().step(machine::Event::Read { offer: None, ident: &Vec::new() }, tx);
    };
    let (text, text_truncated) = quote_text(&heard.text);
    let truncated = heard.truncated || text_truncated;
    let valid = origin_valid(host, &heard.session, &heard.origin);
    let offer = (valid && (!text.is_empty() || truncated))
        .then(|| machine::Offer { session: heard.session.clone(), origin: heard.origin.clone(), text, truncated, backward: heard.backward });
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
    if q.comment.sending() && !editor::same_sending_context(host, &q.comment) {
        return Vec::new();
    }
    let key = q.comment.key().filter(|k| q.thread_of(*k).map_or_else(|| host.quote_session().is_some(), |id| host.thread_takes_quotes(id)));
    key.and_then(|k| q.item(k)).map(|item| item.source.clone()).unwrap_or_default()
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
    let Some(offer) = host.quotes().offer().filter(|o| !o.truncated).cloned() else { return };
    if !origin_valid(host, &offer.session, &offer.origin) {
        return reset_watched(host, tx);
    }
    let from = match &offer.origin {
        Origin::Timeline | Origin::Thread(_) => None,
        Origin::MarkdownFile { path, .. } => Some(file_source(path)),
    };
    add_text(host, offer.text, from, comment, QuoteTarget::Watched, tx);
}

fn exceeds_max_len(selected: &str) -> bool {
    selected.len() > MAX_LEN && selected.char_indices().nth(MAX_LEN).is_some()
}

fn active_markdown_heard(host: &dyn QuoteHost) -> Option<(&str, &Heard)> {
    let heard = host.quotes().selection.as_ref()?;
    let Origin::MarkdownFile { path, .. } = &heard.origin else { return None };
    origin_valid(host, &heard.session, &heard.origin).then_some((path.as_str(), heard))
}

/// Whether the active selection is a quotable rendered Markdown selection (`context.addSelection`).
pub fn can_quote_active_markdown(host: &dyn QuoteHost) -> bool {
    let Some((_, heard)) = active_markdown_heard(host) else { return false };
    !heard.truncated && !exceeds_max_len(&heard.text) && !heard.text.trim().is_empty()
}

/// Quotes the active rendered Markdown selection into the composer (`context.addSelection`).
/// Returns `true` when a rendered Markdown selection was quoted.
pub fn quote_active_markdown(host: &mut dyn QuoteHost, tx: &mut Tx) -> bool {
    let Some((path, heard)) = active_markdown_heard(host) else { return false };
    if heard.truncated {
        return false;
    }
    let path = path.to_owned();
    let (text, truncated) = quote_text(&heard.text);
    if truncated || text.is_empty() {
        return false;
    }
    add_text(host, text, Some(file_source(&path)), false, QuoteTarget::Watched, tx);
    true
}

/// The timeline's selection when it lies in message `message` (a selected text's path names
/// it), for a right-click there to copy or quote.
pub fn selected_in(host: &dyn QuoteHost, message: &str) -> Option<String> {
    let heard = host.quotes().selection.as_ref()?;
    if matches!(heard.origin, Origin::MarkdownFile { .. }) {
        return None;
    }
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
    (host.quote_session().is_some() || selected_thread(host).is_some()) && !exceeds_max_len(selected) && !selected.trim().is_empty()
}

/// `selected` becomes a quote in the composer, as the button's click makes one.
pub fn quote_selected(host: &mut dyn QuoteHost, selected: &str, tx: &mut Tx) {
    let (text, truncated) = quote_text(selected);
    if (host.quote_session().is_none() && selected_thread(host).is_none()) || truncated || text.is_empty() {
        return;
    }
    add_text(host, text, None, false, QuoteTarget::Watched, tx);
}

/// [`quote_selected`] for text from outside the watched selection, such as a terminal's output or
/// a context menu pick: the quote keeps `source` (`opencode_kit::quote::source`), which its card
/// and the model name. With `comment` its comment editor opens, beside its source at `anchor`
/// (`quote.tsx`'s anchor), else at the composer.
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
    let thread = match target {
        QuoteTarget::Watched => selected_thread(host).map(str::to_owned),
        QuoteTarget::External(_) => None,
    };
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
        let key = match &thread {
            Some(id) => q.push_to_thread(id.clone(), quote.into(), source),
            None => q.push_from(quote.into(), source),
        };
        (key, anchor)
    };
    if comment {
        editor::open(host, key, anchor);
    } else if host.auto_focus_composer(tx) {
        focus_composer(host, thread.as_deref(), tx);
    }
}
