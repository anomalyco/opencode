//! Queue tray above the composer and alternate-delivery hint (`queue-panel.tsx`, `editor.tsx`).
//!
//! All state queries and pointer/keyboard handlers operate on `&dyn QueueHost` / `&mut dyn QueueHost`.
//! Generic `H: QueueHost + 'static` bounds appear strictly on `rune::El` view wrappers and delegate
//! 1-line to non-generic functions.

mod reveal;
mod row;

use std::any::TypeId;
use std::cell::Cell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_kit::model::{self, Inbox, InboxItem, PromptComment};
use opencode_ui::keycap::{self, Size as KeycapSize, Tone as KeycapTone};
use opencode_ui::keymap::Bind;
use opencode_ui::odometer::odometer_reduced;
use opencode_ui::palette::Pal;
use opencode_ui::style::UI_MED;
use rune::{El, Key, KeyEvent, Tx, col, el, row as hrow, text};

use super::QueueHost;
use super::drag;
use super::machine::Queue;
pub use reveal::RowReveals;
use row::{RowState, queue_row, row_state};

const LABEL: rune::TextStyle = rune::TextStyle::new(11.0, 530.0).lh(14.0).tracking(0.05);
/// Four rows show; more scroll, with half a row peeking.
const ROW_H: f32 = 33.0;
const MAX_LIST_H: f32 = 148.0;

pub(super) fn fits(n: usize) -> bool { n as f32 * ROW_H <= MAX_LIST_H }

/// How far the tray runs under the composer card (`-mb-3`, `queue-panel.tsx:93`).
const TUCK: f32 = 12.0;
const PANEL_KEY: &str = "queue";

/// Preview shown in place of missing prompt text for a queued prompt carrying quotes or plugin
/// notes (`QueuePreview`, `packages/app/src/session/composer/queue-machine.ts:39-41`, `opencode#67544`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Preview {
    Quote { text: String, comment: Option<String> },
    Note { label: String, icon: Option<String>, comment: Option<String> },
}

/// A row of the strip (`QueueRow`, `queue-machine.ts:29-37`, `opencode#67544`).
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub text: String,
    pub preview: Option<Preview>,
    pub quotes: usize,
    pub files: usize,
    pub comments: usize,
    pub pending: bool,
}

impl Row {
    pub(super) fn card_target(&self, ops: Option<&Queue>) -> bool {
        self.files > 0 && self.text.is_empty() && self.preview.is_none() && !self.pending
            && !ops.is_some_and(|q| q.editing() == Some(self.id.as_str()) || q.edit_gen(&self.id) != 0)
    }

    /// Timeline destination key when this queued row promotes to a pending/delivered steer:
    /// attachment-only rows (with zero comments of any kind, including `PromptComment::File`)
    /// mount `ui-{id}/attachments` without a `u-{id}/bubble` text bubble (`span.rs`,
    /// `delivery.rs`).
    pub fn steer_target_key(&self) -> String {
        self.timeline_ends().map_or_else(|| format!("u-{}/bubble", self.id), |ends| ends.face)
    }
}

pub(super) type QueueRow = Row;

/// Extracted display fields for one queued prompt row (`queuedPromptRows`, `opencode#67544`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowLabel {
    pub text: String,
    pub preview: Option<Preview>,
    pub quotes: usize,
    pub files: usize,
    pub comments: usize,
}

impl RowLabel {
    pub fn into_row(self, id: String, pending: bool) -> Row {
        Row {
            id,
            text: self.text,
            preview: self.preview,
            quotes: self.quotes,
            files: self.files,
            comments: self.comments,
            pending,
        }
    }
}

fn collapse_ws(s: &str) -> String {
    let mut words = s.split_whitespace();
    let Some(first) = words.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(s.len());
    out.push_str(first);
    for word in words {
        out.push(' ');
        out.push_str(word);
    }
    out
}

/// What a pending steer's bubble says: its words, or its quote/attachment count when it has none.
pub fn pending_label(item: &InboxItem) -> String {
    if !item.text.trim().is_empty() {
        return item.text.clone();
    }
    let files = item.files.len() + opencode_kit::mention::user_path_attachments(&item.id).len();
    let quotes = model::user_comments(&item.id)
        .iter()
        .filter(|c| matches!(c, PromptComment::Quote(_) | PromptComment::Note(_)))
        .count();
    format_counts(false, quotes, files)
}

/// Extracts text, optional quote/note preview, remaining quote count, and file attachment count
/// for a queued prompt (`queuedPromptRows`, `packages/app/src/session/composer/queue-machine.ts:855-898`).
pub(crate) fn row_label(item: &InboxItem) -> RowLabel {
    let text = collapse_ws(&item.text);
    let comments = model::user_comments(&item.id);
    let quotes: Vec<&PromptComment> = comments
        .iter()
        .filter(|c| matches!(c, PromptComment::Quote(_) | PromptComment::Note(_)))
        .collect();
    let preview = if text.is_empty() { queue_preview(&quotes) } else { None };
    let extra_quotes = quotes.len().saturating_sub(usize::from(preview.is_some()));
    let files = item.files.len() + opencode_kit::mention::user_path_attachments(&item.id).len();
    RowLabel { text, preview, quotes: extra_quotes, files, comments: comments.len() }
}

fn queue_preview(comments: &[&PromptComment]) -> Option<Preview> {
    for c in comments {
        if let PromptComment::Quote(q) = c {
            let quoted = collapse_ws(&q.text);
            if !quoted.is_empty() {
                let comment = q.comment().map(collapse_ws).filter(|s| !s.is_empty());
                return Some(Preview::Quote { text: quoted, comment });
            }
        }
    }
    for c in comments {
        if let PromptComment::Note(n) = c {
            let label = n.title.as_deref().map(str::trim).filter(|t| !t.is_empty()).unwrap_or(&n.label);
            let comment = Some(collapse_ws(&n.comment)).filter(|s| !s.is_empty());
            return Some(Preview::Note { label: collapse_ws(label), icon: n.icon.clone(), comment });
        }
    }
    None
}

pub(super) fn format_counts(has_preview: bool, quotes: usize, files: usize) -> String {
    let quote_label = (quotes > 0).then(|| {
        if has_preview {
            opencode_i18n::plural!("session.queue.moreQuotes", quotes)
        } else {
            opencode_i18n::plural!("session.queue.quotes", quotes)
        }
    });
    let file_label = (files > 0).then(|| opencode_i18n::plural!("session.queue.attachments", files));
    match (quote_label, file_label) {
        (Some(q), Some(f)) => format!("{q}, {f}"),
        (Some(q), None) => q,
        (None, Some(f)) => f,
        (None, None) => String::new(),
    }
}

fn row_slot() -> El {
    el().w_full().transition(rune::Transition::none())
}

struct VirtualQueueList {
    pal: Pal,
    session: String,
    busy: bool,
    keys: Rc<[String]>,
    rows: Rc<[QueueRow]>,
    ids: Rc<[String]>,
}

trait QueuePanelOps {
    fn host_type(&self) -> TypeId;
    fn virtual_list(&self, list: El, spec: VirtualQueueList) -> El;
    fn row(&self, p: &Pal, session: &str, r: &QueueRow, ids: &[String], st: RowState) -> El;
}

const _: Option<&dyn QueuePanelOps> = None;

impl<H: QueueHost + 'static> QueuePanelOps for H {
    fn host_type(&self) -> TypeId {
        TypeId::of::<H>()
    }

    fn virtual_list(&self, list: El, spec: VirtualQueueList) -> El {
        let VirtualQueueList { pal, session, busy, keys, rows, ids } = spec;
        let n = rows.len();
        let version = keys.clone();
        list.virtual_rows_key_with(
            n,
            ROW_H,
            move |_: &H, k, emit| emit(&keys[k]),
            move |s: &H, k| row_slot().child(queue_row::<H>(&pal, &session, &rows[k], &ids, row_state(s, &session, &rows[k], k, busy))),
        )
        .virtual_rows_version(version)
    }

    fn row(&self, p: &Pal, session: &str, r: &QueueRow, ids: &[String], st: RowState) -> El {
        queue_row::<H>(p, session, r, ids, st)
    }
}

/// The queue: Desktop's tray above the composer (`queue-panel.tsx:88-158`).
pub fn panel<H: QueueHost + 'static>(host: &H, p: &Pal, session: &str, busy: bool) -> El {
    panel_inner(host, p, session, busy, host)
}

struct PanelInputs<'a> {
    host_type: TypeId,
    session: &'a str,
    busy: bool,
    dock_shown: bool,
    reduced_motion: bool,
    dismissed: bool,
    reveals_empty: bool,
    metrics: (u64, u64),
    bypass_epoch: u64,
}

#[inline]
fn f32_bits(v: f32) -> u32 {
    if v.is_nan() { f32::NAN.to_bits() } else if v == 0.0 { 0 } else { v.to_bits() }
}

fn panel_bypass_epoch() -> Option<u64> {
    PANEL_BYPASS_EPOCH.try_with(Cell::get).ok()
}

fn bump_panel_bypass_epoch() {
    PANEL_BYPASS_EPOCH.try_with(|c| c.set(c.get().wrapping_add(1))).ok();
}

fn hash_inbox(inbox: Option<&Inbox>, dock_shown: bool, h: &mut DefaultHasher) {
    let Some(inbox) = inbox else {
        0u8.hash(h);
        return;
    };
    (1u8, inbox.created_rev(), inbox.revision(), inbox.synced).hash(h);
    if dock_shown {
        return;
    }
    // Hash queued items too because `Inbox::merge_listed` updates `items` without bumping `revision()`.
    let mut count = 0usize;
    for item in inbox.queued() {
        (item.id.as_str(), item.text.as_str(), item.files.len()).hash(h);
        count += 1;
    }
    count.hash(h);
}

fn panel_version(inputs: &PanelInputs<'_>, p: &Pal, inbox: Option<&Inbox>) -> u64 {
    let mut h = DefaultHasher::new();
    // Hash untrusted strings (`session`, queued item ids/text) with SipHash (`DefaultHasher`).
    (
        inputs.host_type,
        inputs.session,
        inputs.busy,
        inputs.dock_shown,
        inputs.reduced_motion,
        inputs.dismissed,
        inputs.reveals_empty,
        inputs.bypass_epoch,
        model::prompt_extras_generation(),
    )
        .hash(&mut h);
    (p.generation, p.theme, p.dark, p.forced, p.readable).hash(&mut h);
    (
        opencode_ui::style::settled_software(),
        opencode_ui::themes::raised_contrast(),
        opencode_ui::readability::stamp(),
        rune::theme::blends_srgb(),
        opencode_ui::style::hover_none(),
        opencode_ui::keymap::overrides::version(),
    )
        .hash(&mut h);
    (
        inputs.metrics,
        rune::text::font_epoch(),
        rune::text::system_fonts_enabled(),
        f32_bits(opencode_ui::scroller::device_scale()),
        f32_bits(opencode_ui::style::dock_w()),
    )
        .hash(&mut h);
    // `locale()` records the reactive i18n read outside `rune::memo` (which pauses tracking).
    (opencode_i18n::locale().id(), opencode_i18n::I18N.locale_revision(), opencode_i18n::direction() as u8)
        .hash(&mut h);
    hash_inbox(inbox, inputs.dock_shown, &mut h);
    h.finish()
}

#[inline(never)]
fn panel_inner(host: &dyn QueueHost, p: &Pal, session: &str, busy: bool, ops: &dyn QueuePanelOps) -> El {
    // Keep all reactive `Tracked` reads and `RowReveals` mutations outside `rune::memo` (which
    // pauses tracking and skips its closure on cache hits) so enclosing `region_with` scopes stay
    // subscribed and stale dismissals/reveal entries are always pruned.
    let dock_shown = host.dock_shown();
    let inbox = host.inboxes().get(session);
    let queue_ops = host.queue_ops().get(session);
    let ops_active = queue_ops.is_some_and(|q| !q.is_prunable());
    let drag_active = host.queue_drag().active(session);
    let card_flying = host.queue_card().is_flying();
    let reduced_motion = host.reduced_motion();
    let reveals = host.queue_reveals();
    let revision = inbox.map(Inbox::revision);
    let cache_key = if ops_active || drag_active || card_flying {
        None
    } else {
        rune::text::metrics_stamp().zip(panel_bypass_epoch())
    };
    let Some((metrics, bypass_epoch)) = cache_key else {
        bump_panel_bypass_epoch();
        let rows = shown_rows(host, session);
        let dismissed = reveals.closing(session, revision, &rows);
        reveals.retain_session_rows(session, &rows, queue_ops);
        return build_panel(host, p, session, busy, ops, rows, dismissed).key(PANEL_KEY);
    };
    let (dismissed, reveals_empty) = if reveals.is_empty() {
        (false, true)
    } else {
        let visible = if dock_shown { None } else { inbox };
        let dismissed = reveals.closing_plain(session, revision, visible);
        reveals.retain_session_plain(session, visible);
        (dismissed, reveals.is_empty())
    };
    let ver = panel_version(
        &PanelInputs {
            host_type: ops.host_type(),
            session,
            busy,
            dock_shown,
            reduced_motion,
            dismissed,
            reveals_empty,
            metrics,
            bypass_epoch,
        },
        p,
        inbox,
    );
    // Omit `.key(...)` inside `build_panel`: `rune::memo` assigns `PANEL_KEY` without debug
    // `memo_key_replaced` warnings, and Rune's virtualizer remounts scrolled rows on its own.
    rune::memo(PANEL_KEY, ver, || build_panel(host, p, session, busy, ops, shown_rows(host, session), dismissed))
}

/// Builds the unkeyed queue tray root; any new input read inside must be included in `panel_version`.
#[inline(never)]
fn build_panel(
    host: &dyn QueueHost,
    p: &Pal,
    session: &str,
    busy: bool,
    ops: &dyn QueuePanelOps,
    rows: Vec<QueueRow>,
    dismissed: bool,
) -> El {
    let queue_ops = host.queue_ops().get(session);
    // Override the departing child only on the commit that removes it. The
    // shell owns the final tray; on earlier removals the list owns its slots.
    let retire = |parent: El| {
        if !dismissed || host.reduced_motion() { return parent; }
        parent.child_exit(rune::Transition::opacity().combined(rune::Transition::offset(0., -1.5)))
            .child_exit_motion(rune::Spring::new(0.19, 0.0))
            .child_exit_opacity_motion(rune::Curve::tween(0.105, rune::Easing::EASE_OUT))
    };
    // Keep the hairline on the shrinking edge. Removing the shadow outright lets
    // an unrelated commit cut it off. Fade only the surface, never a flying row.
    let fade = if host.reduced_motion() || !rows.is_empty() {
        rune::Anim::INSTANT
    } else {
        rune::Curve::tween(0.18, rune::Easing::LINEAR).into()
    };
    let surface = el().key("queue-surface").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .radius(10.0).fill(p.bg_base).box_shadow(Pal::ring_in(p.border))
        .opacity(if rows.is_empty() { 0.0 } else { 1.0 })
        .opacity_motion(fade)
        .inert().a11y_hidden();
    let shell = col().w_full().max_w(opencode_ui::style::dock_w()).radius(10.0).clip_soft(0.0).child(surface);
    if rows.is_empty() {
        return retire(shell).h(0.0);
    }
    let n = rows.len();
    let ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
    // Keep the same row keys when scrolling starts. Every scrollable queue
    // holds its visible row still when an earlier prompt leaves.
    let slot_key = |r: &QueueRow| format!("{}-row", row_key(queue_ops, r));
    let list = if !fits(n) {
        let keys: Rc<[String]> = rows.iter().map(slot_key).collect();
        ops.virtual_list(
            col().key("queue-list").w_full().growth(rune::GrowthSpec::default()),
            VirtualQueueList {
                pal: *p,
                session: session.to_owned(),
                busy,
                keys,
                rows: Rc::<[QueueRow]>::from(rows),
                ids: Rc::<[String]>::from(ids),
            },
        )
        .whole_rows()
    } else {
        let mut list = col().key("queue-list").w_full();
        for (k, r) in rows.iter().enumerate() {
            let row = ops.row(p, session, r, &ids, row_state(host, session, r, k, busy));
            list = list.child(row_slot().key(slot_key(r)).child(row));
        }
        list
    };
    let list_h = (n as f32 * ROW_H).min(MAX_LIST_H);
    // `Transition::none()` retires the last departing row's words immediately on takeoff while
    // `shell` closes smoothly on its height spring, preventing duplicate ink during upward exits.
    let mut tray = col()
        .key("queue-tray")
        .transition(rune::Transition::none())
        .motion_intent(rune::MotionIntent::CUT)
        .w_full()
        .px(6.0)
        .pt(6.0)
        .pb(if !fits(n) { TUCK } else { TUCK + 6.0 });
    if n > 3 {
        tray = tray.child(hrow().key("queue-count").px(6.0).pt(4.0).pb(1.0).child(odometer_reduced(
            format!("queue-count-{session}"),
            opencode_i18n::plural!("session.queue.count", n).to_uppercase(),
            n as f64,
            LABEL,
            p.muted,
            host.reduced_motion(),
        )));
    }
    // Keep the viewport active even at zero overflow. On 5 → 4 the
    // scroll range must clamp to zero before a fifth row can appear again.
    let viewport = col().key("queue-scroll").w_full().h(list_h)
        .scroll(rune::ScrollSpec { stick_bottom: false });
    let viewport = if fits(n) { viewport } else { viewport.clip_fade_linear(0.0, 8.0, 0.0, 12.0) };
    shell.role("list").label_static(opencode_i18n::t!("rune.queue.label")).mb(-TUCK).child(tray.child(viewport.child(retire(list))))
}

type HintWordCache = ((u64, u64), &'static str, [Option<f32>; 2]);

thread_local! {
    static HINT_WORD_W: Cell<Option<HintWordCache>> = const { Cell::new(None) };
    /// Bumped on uncached `panel` builds so exiting a bypass never revives a cold pre-bypass memo.
    static PANEL_BYPASS_EPOCH: Cell<u64> = const { Cell::new(0) };
}

/// Returns the localized alternate-delivery word (`"Queue"` / `"Steer"`) and its `UI_MED` width,
/// caching `[queue_w, steer_w]` in a fixed-size inline `Cell` keyed by `(metrics_stamp, locale)`.
/// Bypasses caching when `metrics_stamp` is `None`, shifts mid-call, or yields `NaN`.
fn alternate_hint_word(steer: bool) -> (&'static str, f32) {
    let locale = opencode_i18n::locale().id();
    let word = if steer { opencode_i18n::t!("ui.promptInput.steer") } else { opencode_i18n::t!("ui.promptInput.queue") };
    let Some(stamp) = rune::text::metrics_stamp() else {
        return (word, rune::text::measure(word, &[], UI_MED, None).0);
    };
    let slot = usize::from(steer);
    if let Some(width) = HINT_WORD_W
        .try_with(Cell::get)
        .ok()
        .flatten()
        .and_then(|(s, l, widths)| if s == stamp && l == locale { widths[slot] } else { None })
    {
        return (word, width);
    }
    let width = rune::text::measure(word, &[], UI_MED, None).0;
    if !width.is_nan() && rune::text::metrics_stamp() == Some(stamp) && opencode_i18n::locale().id() == locale {
        HINT_WORD_W
            .try_with(|cell| {
                let mut widths = match cell.get() {
                    Some((s, l, prev)) if s == stamp && l == locale => prev,
                    _ => [None; 2],
                };
                widths[slot] = Some(width);
                cell.set(Some((stamp, locale, widths)));
            })
            .ok();
    }
    (word, width)
}

/// Like [`alternate_hint`], evaluating width thresholds inside `rune::memo::layout_with`.
pub fn alternate_hint_for_room<H: QueueHost + 'static>(p: &Pal, room_key: &str, sm: bool, steer: bool, has_queue: bool) -> Option<El> {
    let (word, word_w) = alternate_hint_word(steer);
    let labels = if sm { Bind::SubmitAlternate.keycaps() } else { Vec::new() };
    let keys = if labels.is_empty() { 0.0 } else { 6.0 + keycap::chord_width(&labels, KeycapSize::Sm) };
    let width = word_w + 12.0 + 10.0;
    let tier = rune::memo::layout_with(room_key, move |r| {
        if r[2] < width {
            0u8
        } else if sm && r[2] >= width + keys {
            2u8
        } else {
            1u8
        }
    })
    .unwrap_or(if sm { 2 } else { 1 });
    if tier == 0 {
        return None;
    }
    let labels = if !sm && has_queue { Bind::SubmitAlternate.keycaps() } else { labels };
    Some(alternate_hint_el::<H>(p, word, labels, tier == 2, steer, has_queue))
}

/// "Queue ⌘⏎" (or "Steer ⌘⏎") beside the submit button while a turn runs and the composer holds
/// a prompt.
pub fn alternate_hint<H: QueueHost + 'static>(p: &Pal, room: f32, sm: bool, steer: bool, has_queue: bool) -> Option<El> {
    let (word, labels) = alternate_hint_spec(room, sm, steer)?;
    let show_keys = !labels.is_empty();
    let labels = if has_queue && !show_keys { Bind::SubmitAlternate.keycaps() } else { labels };
    Some(alternate_hint_el::<H>(p, word, labels, show_keys, steer, has_queue))
}

fn alternate_hint_el<H: QueueHost + 'static>(p: &Pal, word: &'static str, labels: Vec<String>, show_keys: bool, steer: bool, has_queue: bool) -> El {
    let hint = hrow()
        .key("alternate-delivery")
        .role("button")
        .label(word)
        .h(24.0)
        .px(6.0)
        .mr(10.0)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .transition(rune::Transition::opacity())
        .on_press(|s: &mut H, tx: &mut Tx| on_alternate_press(s, tx))
        .child(text(word).font(UI_MED).color(p.faint))
        .children((show_keys && !labels.is_empty()).then(|| keycap::chord(p, &labels, KeycapSize::Sm, KeycapTone::Row)));
    if has_queue {
        hint.help(word)
            .help_keys(labels)
            .help_row(opencode_i18n::t!("session.queue.first"))
            .help_keys(Bind::SubmitFirst.keycaps())
            .help_above()
    } else if steer {
        hint.help(opencode_i18n::t!("ui.promptInput.steerHint")).help_above()
    } else {
        hint
    }
}

fn alternate_hint_spec(room: f32, sm: bool, steer: bool) -> Option<(&'static str, Vec<String>)> {
    let (word, word_w) = alternate_hint_word(steer);
    let width = word_w + 12.0 + 10.0;
    if room < width {
        return None;
    }
    if !sm {
        return Some((word, Vec::new()));
    }
    let labels = Bind::SubmitAlternate.keycaps();
    let keys = if labels.is_empty() { 0.0 } else { 6.0 + keycap::chord_width(&labels, KeycapSize::Sm) };
    let labels = if room >= width + keys { labels } else { Vec::new() };
    Some((word, labels))
}

fn on_alternate_press(host: &mut dyn QueueHost, tx: &mut Tx) {
    host.submit_alternate(tx);
}

pub(super) fn on_edit_press(host: &mut dyn QueueHost, session: &str, id: &str, tx: &mut Tx) {
    tx.instant();
    super::edit_queued(host, session, id);
}

pub(super) fn on_handle_drag(host: &mut dyn QueueHost, session: &str, id: &str, ids: &[String], d: &mut rune::Drag, tx: &mut Tx) {
    let effect = match d.phase {
        rune::Phase::Down => host.queue_drag_mut().step(drag::Event::Down { session, id }),
        rune::Phase::Move => {
            tx.animated();
            host.queue_drag_mut().step(drag::Event::Move { dx: d.dx, dy: d.dy, ids })
        }
        rune::Phase::Up => {
            tx.instant();
            host.queue_drag_mut().step(drag::Event::Up { cancelled: d.cancelled() })
        }
    };
    if let Some(drag::Effect::Reorder { session, ids }) = effect {
        super::reorder_queued(host, &session, ids);
    }
}

pub(super) fn on_handle_key(host: &mut dyn QueueHost, session: &str, id: &str, ids: &[String], ev: &KeyEvent, tx: &mut Tx) -> bool {
    let lifted = host.queue_drag().active(session);
    let event = match ev.key {
        Key::Text(ref t) if t == " " && !lifted => drag::Event::Pick { session, id, ids },
        Key::Enter if !lifted => drag::Event::Pick { session, id, ids },
        Key::Text(ref t) if t == " " => drag::Event::Drop,
        Key::Enter | Key::Tab if lifted => drag::Event::Drop,
        Key::Up if lifted => drag::Event::Step(-1),
        Key::Down if lifted => drag::Event::Step(1),
        Key::Escape if lifted => drag::Event::Cancel,
        _ => return false,
    };
    tx.animated();
    if let Some(drag::Effect::Reorder { session, ids }) = host.queue_drag_mut().step(event) {
        tx.instant();
        super::reorder_queued(host, &session, ids);
    }
    true
}

/// The `queued-{origin}` element key for prompt `id` across edits and reorders.
pub fn row_key_id(ops: Option<&Queue>, id: &str) -> String {
    match ops {
        Some(q) => format!("queued-{}", q.origin(id)),
        None => format!("queued-{id}"),
    }
}

/// A row's key: its prompt's, as it was first queued while a change moves it.
pub fn row_key(ops: Option<&Queue>, r: &QueueRow) -> String {
    row_key_id(ops, &r.id)
}

/// The queue's rows (`queue-machine.ts` `selectQueueRows`); none while a dock covers the composer.
fn shown_rows(host: &dyn QueueHost, session: &str) -> Vec<QueueRow> {
    if host.dock_shown() {
        return Vec::new();
    }
    super::rows(host, session)
}

/// Only a stationary, fully visible tray has known launch destinations. A
/// scroll list mounts clipped rows too, and a launch ignores all its clips.
pub fn enqueue_target(host: &mut dyn QueueHost, session: &str, id: &str, tx: &mut Tx) -> Option<(String, rune::Live<f32>)> {
    if !host.tray_flights(session) { return None; }
    let rows = shown_rows(host, session);
    let row = rows.iter().find(|r| r.id == id)?;
    let key = row_key(host.queue_ops().get(session), row);
    let ink = ink_key(&key, row, rows.len())?;
    Some((ink, super::transfer::enqueue_ink(host, session, key, tx)))
}

// Check again when building the destination: another send in the same
// commit can turn a visible tray into a scrolling one before takeoff.
fn ink_key(key: &str, row: &QueueRow, n: usize) -> Option<String> {
    (fits(n) && (!row.text.is_empty() || row.preview.is_some())).then(|| format!("ink-{key}"))
}

/// Only a visible row can keep a file or text handoff alive.
pub(super) fn flight_targets(host: &dyn QueueHost, session: &str) -> Vec<(String, bool)> {
    let rows = shown_rows(host, session);
    if !fits(rows.len()) { return Vec::new(); }
    let ops = host.queue_ops().get(session);
    rows.iter().filter_map(|r| {
        let card = r.card_target(ops);
        let editing = ops.is_some_and(|q| q.editing() == Some(r.id.as_str()));
        (card || (!editing && (!r.text.is_empty() || r.preview.is_some()))).then(|| (row_key(ops, r), card))
    }).collect()
}

/// Launches a queued strip row's flight into its promoted timeline steer target (or snaps via
/// `tx.instant()` when smooth flights are off, Reduce Motion is on, or the timeline is detached).
pub fn launch_row_steer(
    host: &dyn QueueHost,
    session: &str,
    from: &str,
    id: &str,
    target: &str,
    tx: &mut Tx,
) {
    if host.queue_flights(session) {
        tx.animated();
        tx.motion(opencode_ui::roll::SLIDE);
        tx.follow_edge();
        tx.unclipped_flights();
        let reversing_descent = host
            .queue_ops()
            .get(session)
            .and_then(|q| q.descent_for(id))
            .is_some_and(super::transfer::Descent::is_flying);
        if !reversing_descent {
            // A parked send starts a turn; a busy steer goes to Pending.
            host.launch_delivery(from, target, id, !host.queue_can_wait(session), tx);
        }
    } else {
        tx.instant();
    }
}
