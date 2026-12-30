//! The quote's comment editor, as Desktop draws it (`composer/editor/quote-comment.tsx` over
//! `LineCommentEditor`'s compact layout, `line-comment.tsx`, `line-comment.css`): 320 wide, the
//! quoted words over a growing field and one action button. Return saves the comment (Save, Add
//! comment or Done), Ctrl+Return sends the prompt with it (Send, or Steer or Queue while the
//! session works), and `@` lists files to mention. A leading `/` lists commands, and Return runs
//! one with the quote in its default delivery. It stands where the Quote toolbar was when
//! it replaced it, else over its card, and keeps its bottom edge as the draft grows.

mod layout;
mod search;
mod shell;
pub(crate) mod slash;

use std::rc::Rc;

use rune::{Cx, El, KeyEvent, Mods, Spring, TextEdit, TextStyle, Transition, Tx, WakeKey, col, el, row, text};
use session_view::palette::{Elevate as _, Pal};

use super::{QuoteHost, Quotes};
use super::cards::chip_key;
use super::comment::{self, Anchor, Bounds, Comment, Config, Event, FieldEffect, FieldEvent, FieldKey, Mention};
use super::place::{self, Place, Placing};
use layout::{ViewMeasure, resolve_editor_layout};
use shell::{action_shell, alert_shell};

pub use opencode_runtime::SendResult;
pub use opencode_ui::compact_comment::{FollowUp, key_of, mod_only};
pub use opencode_ui::toast::neutral_lift;
pub use search::{PathSearch, dispatch_path_search, insert_mention, prepare_path_search, request_path_search};
pub use shell::{
    CHECK, CompactAction, FieldAct, compact_action_shell, compact_field_scroller, compact_input_field, mention_rows,
    preview_bar,
};

/// `line-comment-v2-textarea`: 13 at 440 on the 20 pt base line.
const FIELD: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
/// Unique even ASCII `WakeKey` (`b"quo_mnt0"`, LSB `0`) for quote-comment `@` mention timeout wakes.
const QUOTE_MENTION_WAKE_KEY: WakeKey = WakeKey::new(0x7175_6f5f_6d6e_7430);

fn disarm_mention_wake(q: &Quotes, tx: &mut Tx) {
    if q.mention_wake.take().is_some() {
        tx.cancel_wake(QUOTE_MENTION_WAKE_KEY);
    }
}

fn arm_mention_wake(q: &Quotes, due: f64, tx: &mut Tx) {
    let clock = tx.clock();
    if !clock.is_finite() || !due.is_finite() {
        disarm_mention_wake(q, tx);
        return;
    }
    if q.mention_wake.get().is_some_and(|prev| prev > clock && prev.to_bits() == due.to_bits()) {
        return;
    }
    q.mention_wake.set(Some(due));
    tx.wake_at_key(QUOTE_MENTION_WAKE_KEY, due);
}

fn step_comment(host: &mut dyn QuoteHost, event: Event) -> rune::machine::Effects<comment::Effect> {
    let q = host.quotes_mut();
    comment::step(&mut q.comment_seq, &mut q.comment, event)
}

fn find_quote(host: &dyn QuoteHost, key: u64) -> Option<&opencode_kit::model::Quote> {
    host.quotes().item(key).and_then(|q| q.quote())
}

fn set_quote_comment(host: &mut dyn QuoteHost, key: u64, comment: String) {
    if let Some(quote) = host.quotes_mut().items.iter_mut().find(|q| q.key == key).and_then(|q| q.comment.quote_mut()) {
        quote.comment = Some(comment);
    }
}

/// Opens `key`'s editor (`quoteComment.set`): from its card with no anchor, or where the toolbar stood.
pub fn open(host: &mut dyn QuoteHost, key: u64, anchor: Option<Anchor>) {
    let Some(saved) = find_quote(host, key).map(|q| q.comment.clone().unwrap_or_default()) else { return };
    step_comment(host, Event::Opened { key, saved, anchor });
    let q = host.quotes();
    q.opening.set(0.0);
    q.placing.set(Placing::Unplaced);
    host.set_composer_focused(false);
}

/// Closes the editor; Cancel and a save put focus back in the prompt.
///
/// Callers without a [`Tx`] leave any armed `QUOTE_MENTION_WAKE_KEY` to be cancelled on the next
/// [`poll`], replaced by the next `wake_at_key`, or drained once as a no-op.
pub fn close(host: &mut dyn QuoteHost, focus: bool) {
    step_comment(host, Event::Closed);
    if focus && !session_view::style::touch_controls() {
        host.set_composer_focused(true);
    }
}

fn close_tx(host: &mut dyn QuoteHost, focus: bool, tx: &mut Tx) {
    close(host, focus);
    disarm_mention_wake(host.quotes(), tx);
}

fn saved(host: &dyn QuoteHost, key: u64) -> &str {
    find_quote(host, key).and_then(|q| q.comment.as_deref()).unwrap_or("")
}

pub(super) fn same_sending_context(host: &dyn QuoteHost, comment: &Comment) -> bool {
    let Some((session, server, detached)) = comment.sending_owner() else {
        return false;
    };
    if detached {
        return false;
    }
    let cur_session = host.active_session_id().or_else(|| host.quote_session());
    let cur_server = host.live_server();
    let cur_scope = cur_server.as_ref().map(|s| s.project_scope());
    session == cur_session && server == cur_scope
}

/// `canDismissOutside`: nothing would be lost.
pub fn can_dismiss(host: &dyn QuoteHost) -> bool {
    let q = host.quotes();
    match (&q.comment, q.comment.key(), q.comment.draft()) {
        (Comment::Sending { detached, .. }, ..) => *detached,
        (_, Some(key), Some(draft)) => draft.text.trim() == saved(host, key).trim(),
        _ => true,
    }
}

/// The primary action (`onSubmit`): the trimmed draft becomes the quote's comment, an empty one
/// clearing it, and focus goes back to the prompt.
fn save(host: &mut dyn QuoteHost, tx: &mut Tx) {
    let (key, comment) = {
        let q = host.quotes();
        let (Some(key), Some(draft)) = (q.comment.key(), q.comment.draft()) else { return };
        (key, draft.text.trim().to_owned())
    };
    set_quote_comment(host, key, comment);
    close_tx(host, true, tx);
}

/// Where Ctrl+Return sends the prompt (`quoteSubmit.delivery`): steering or queueing, whichever
/// Return doesn't, while the session works; a plain send otherwise.
fn delivery(host: &dyn QuoteHost) -> &'static str {
    match (host.quote_session_busy(), host.quote_follow_up()) {
        (false, _) => opencode_i18n::t!("session.quote.send"),
        (true, FollowUp::Queue) => opencode_i18n::t!("session.quote.steer"),
        (true, FollowUp::Steer) => opencode_i18n::t!("session.quote.queue"),
    }
}

/// Where Return sends a runnable `/` command: the default delivery, the one `delivery` flips.
fn primary_delivery(host: &dyn QuoteHost) -> &'static str {
    match (host.quote_session_busy(), host.quote_follow_up()) {
        (false, _) => opencode_i18n::t!("session.quote.send"),
        (true, FollowUp::Queue) => opencode_i18n::t!("session.quote.queue"),
        (true, FollowUp::Steer) => opencode_i18n::t!("session.quote.steer"),
    }
}

/// The alternate action (`quoteComment.send`): this quote goes with this comment, on its own, as
/// Ctrl+Return sends it (`QuoteHost::send_quote`), or plain Return runs a `/` command in the
/// default delivery (`QuoteHost::send_comment`). The editor stays, read-only, until the send's
/// result comes back (`send_result`), as Desktop's waits for the request: it closes once the
/// server has the prompt or the outbox keeps it, and says so, the draft and quote kept, when
/// it failed.
fn send(host: &mut dyn QuoteHost, alternate: bool, tx: &mut Tx) {
    let session = host.active_session_id().or_else(|| host.quote_session()).map(str::to_owned);
    let server = host.live_server().map(|s| s.project_scope().to_owned());
    for comment::Effect::Send { attempt, key, comment } in step_comment(host, Event::SendRequested { session, server }) {
        let from = if comment.trim().is_empty() { "quote-comment" } else { "quote-comment-field" };
        set_quote_comment(host, key, comment);
        let sent = if alternate { host.send_quote(key, Some(from), tx) } else { host.send_comment(key, Some(from), tx) };
        let result = match sent {
            None => Some(SendResult::Failed),
            Some(None) => Some(SendResult::Accepted),
            Some(Some(id)) => {
                step_comment(host, Event::SendOut { attempt, prompt: id.clone() });
                host.quotes_mut().stash_sending(key);
                host.quote_send_result(&id)
            }
        };
        if let Some(result) = result {
            settle(host, attempt, result, false);
        }
    }
    let q = host.quotes();
    if !q.comment.field().is_some_and(|f| matches!(f.mention, Mention::Loading { .. })) {
        disarm_mention_wake(q, tx);
    }
}

/// A send's result (`SendResult`), for the editor's send waiting on prompt `id`.
pub fn send_result(host: &mut dyn QuoteHost, id: &str, result: SendResult) {
    if let Some((attempt, Some(prompt))) = host.quotes().comment.send()
        && prompt == id
    {
        settle(host, attempt, result, true);
    }
}

/// The send settles (`send.settled`): it went, so its quote leaves the composer; or it failed,
/// and the failed prompt goes too when the quote can stay in place (or the caller verified it can
/// re-attach or park the quote for its owner).
fn settle(host: &mut dyn QuoteHost, attempt: rune::machine::Attempt, result: SendResult, delete_detached_failed: bool) {
    let (key, prompt, stay) = {
        let q = host.quotes();
        let Some((cur_attempt, prompt)) = q.comment.send() else {
            return;
        };
        if cur_attempt != attempt {
            return;
        }
        let Some(key) = q.comment.key() else {
            return;
        };
        (key, prompt.map(str::to_owned), same_sending_context(host, &q.comment))
    };
    let sent = result != SendResult::Failed;
    let stashed = host.quotes_mut().comment.take_sending_item();
    step_comment(host, Event::SendSettled { attempt, sent });
    if sent {
        host.quotes_mut().remove(key);
    } else {
        let delete_prompt = if stay {
            if let Some(item) = stashed {
                host.quotes_mut().restore_item(item);
            }
            true
        } else {
            host.quotes_mut().remove(key);
            delete_detached_failed
        };
        if delete_prompt
            && let Some(id) = prompt
        {
            host.delete_failed_quote_prompt(&id);
        }
    }
}

fn config(host: &dyn QuoteHost) -> Config {
    let q = host.quotes();
    let blank = q.comment.draft().is_none_or(|d| d.text.trim().is_empty());
    Config { alternate: Some(!host.can_send_quote()), submitting: q.comment.sending(), allow_empty: true, blank }
}

fn field(host: &mut dyn QuoteHost, event: FieldEvent, tx: &mut Tx) -> bool {
    if host.quotes().comment.field().is_none() {
        disarm_mention_wake(host.quotes(), tx);
        return false;
    }
    let (effects, handled) = {
        let q = host.quotes_mut();
        let (res, loading) = {
            let Some(f) = q.comment.field_mut() else { return false };
            let res = comment::field_step(&mut q.comment_seq, f, event);
            (res, matches!(f.mention, Mention::Loading { .. }))
        };
        if !loading {
            disarm_mention_wake(q, tx);
        }
        res
    };
    for effect in effects {
        match effect {
            FieldEffect::Search { attempt, query, due } => match prepare_path_search(host, &query) {
                PathSearch::Immediate(items) => {
                    disarm_mention_wake(host.quotes(), tx);
                    field(host, FieldEvent::Loaded { attempt, items }, tx);
                }
                PathSearch::Live { server, directory } => {
                    let q = host.quotes_mut();
                    request_path_search(&mut q.mention_fetch, server, directory, attempt, query);
                    arm_mention_wake(q, due, tx);
                }
            },
            FieldEffect::Insert { path, token } => {
                if let Some(draft) = host.quotes_mut().comment.draft_mut() {
                    insert_mention(draft, &path, &token);
                }
            }
            FieldEffect::Submit { alternate } => {
                let runnable = host.quotes().comment.draft().is_some_and(|d| host.quote_slash_runnable(&d.text));
                if runnable {
                    // A command that can't run now waits in the draft rather than saving as text.
                    if host.can_send_quote() {
                        send(host, alternate, tx);
                    }
                } else if alternate {
                    send(host, true, tx);
                } else {
                    save(host, tx);
                }
            }
            FieldEffect::Cancel => close_tx(host, true, tx),
        }
    }
    handled
}

/// Held modifiers (`modifier.changed`): Mod alone shows the alternate send.
pub fn modifiers(host: &mut dyn QuoteHost, mods: Mods, tx: &mut Tx) -> bool {
    let held = mod_only(mods);
    let cfg = config(host);
    if host.quotes().comment.field().is_none_or(|f| f.alternate == (held && cfg.alternate.is_some())) {
        return false;
    }
    field(host, FieldEvent::Modifier { held, config: cfg }, tx);
    tx.instant();
    true
}

/// Each frame: an editor whose quote went closes, and the file search's answer or time-out lands.
pub fn poll(host: &mut dyn QuoteHost, tx: &mut Tx) -> bool {
    let mut changed = false;
    let should_detach = {
        let q = host.quotes();
        q.comment.sending() && !q.comment.is_detached() && !same_sending_context(host, &q.comment)
    };
    if should_detach {
        host.quotes_mut().comment.detach();
        changed = true;
    }
    let missing = {
        let q = host.quotes();
        q.comment.key().is_some_and(|k| q.item(k).is_none())
    };
    if missing {
        let q = host.quotes_mut();
        let keys: Vec<u64> = q.items.iter().map(|q| q.key).collect();
        comment::step(&mut q.comment_seq, &mut q.comment, Event::Retained(keys));
        changed = true;
    }
    if let Some((attempt, items)) = host.quotes().mention_fetch.take() {
        field(host, items.map_or(FieldEvent::Failed { attempt }, |items| FieldEvent::Loaded { attempt, items }), tx);
        changed = true;
    }
    let loading = host.quotes().comment.field().and_then(|f| match f.mention {
        Mention::Loading { due, .. } => Some((due, f.attempt)),
        _ => None,
    });
    if let Some((due, attempt)) = loading {
        if tx.clock() + 1e-9 >= due {
            field(host, FieldEvent::Failed { attempt }, tx);
            changed = true;
        } else {
            arm_mention_wake(host.quotes(), due, tx);
        }
    } else {
        disarm_mention_wake(host.quotes(), tx);
    }
    changed | slash::poll(host, tx)
}

fn on_edit_draft(host: &mut dyn QuoteHost) -> &mut TextEdit {
    // Read-only while its send settles.
    let q = host.quotes_mut();
    if q.comment.sending() {
        return &mut q.spare;
    }
    q.comment.draft_mut().unwrap_or(&mut q.spare)
}

fn on_input_change(host: &mut dyn QuoteHost, tx: &mut Tx) {
    step_comment(host, Event::Edited);
    let token = host.quotes().comment.draft().and_then(comment::token);
    field(host, FieldEvent::Synced { token, now: tx.clock() }, tx);
    slash::sync(host, tx);
}

fn on_input_key(host: &mut dyn QuoteHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let key = key_of(ev, tx);
    if key == FieldKey::Other {
        return false;
    }
    tx.instant();
    if slash::key(host, key, ev.mods, tx) {
        return true;
    }
    let cfg = config(host);
    field(host, FieldEvent::Key { key, config: cfg }, tx)
}

fn on_action_press(host: &mut dyn QuoteHost, tx: &mut Tx) {
    tx.instant();
    let cfg = config(host);
    field(host, FieldEvent::Clicked { modified: mod_only(tx.mods()), config: cfg }, tx);
}

/// A press anywhere but on the editor (`size`, from its own corner) or on its quote's card closes
/// an unchanged editor, whatever the press lands on; a key that moves focus doesn't (the
/// document's `pointerdown`, `quote-comment.tsx:88-94`), and otherwise dismisses the `/` picker.
/// A press on that picker (`slash_rect`, in the editor's points) belongs to it.
fn on_press_anywhere(
    host: &mut dyn QuoteHost, size: [f32; 2], chip: Option<[f32; 4]>, slash_rect: Option<[f32; 4]>,
    at: rune::PointerEvent, tx: &mut Tx,
) {
    let on = |r: [f32; 4], x: f32, y: f32| x >= r[0] && y >= r[1] && x <= r[0] + r[2] && y <= r[1] + r[3];
    if on([0.0, 0.0, size[0], size[1]], at.x, at.y)
        || slash_rect.is_some_and(|r| on(r, at.x, at.y))
        || chip.is_some_and(|c| on(c, at.window_x, at.window_y))
    {
        return;
    }
    if can_dismiss(host) {
        close_tx(host, false, tx);
    } else {
        slash::dismiss(host, tx);
    }
}

fn on_rested(host: &mut dyn QuoteHost, tx: &mut Tx) {
    let mut placing = host.quotes().placing.get();
    place::step(&mut placing, place::Event::Rested);
    host.quotes().placing.set(placing);
    tx.live_only();
}

trait QuoteEditorOps {
    fn layout_size(&self, key: &str) -> Option<[f32; 2]>;
    fn zoomed_origin(&self) -> Option<[f32; 2]>;
    fn window_layout(&self, key: &str) -> Option<[f32; 4]>;
    fn is_reduced_motion(&self) -> bool;
    fn hover_none(&self) -> bool;
    fn wire_field(&self, el: El) -> El;
    fn field_scroller(&self, p: &Pal, field: El) -> El;
    fn mention_rows(&self, p: &Pal, mention: &Mention) -> Option<El>;
    fn slash_popover(&self, p: &Pal, state: &slash::SlashState, rect: [f32; 4], spring: Spring, measured: bool) -> El;
    fn wire_action(&self, el: El) -> El;
    fn body_scroller(&self, p: &Pal, viewport: El, content: El) -> El;
    fn wire_drawn_layout(&self, el: El) -> El;
    fn wire_editor_press(&self, el: El, size: [f32; 2], chip: Option<[f32; 4]>, slash_rect: Option<[f32; 4]>) -> El;
}

const _: Option<&dyn QuoteEditorOps> = None;

struct HostQuoteEditor<'a, H>(&'a Cx<H>);

impl<H: QuoteHost + 'static> QuoteEditorOps for HostQuoteEditor<'_, H> {
    fn layout_size(&self, key: &str) -> Option<[f32; 2]> {
        self.0.layout_size(key)
    }

    fn zoomed_origin(&self) -> Option<[f32; 2]> {
        self.0.layout_with("zoomed", |r| [r[0], r[1]])
    }

    fn window_layout(&self, key: &str) -> Option<[f32; 4]> {
        self.0.window_layout(key)
    }

    fn is_reduced_motion(&self) -> bool {
        self.0.is_reduced_motion()
    }

    fn hover_none(&self) -> bool {
        self.0.hover_none()
    }

    fn wire_field(&self, el: El) -> El {
        el.on_edit(|s: &mut H| on_edit_draft(s))
            .on_input_change(|s: &mut H, tx: &mut Tx| on_input_change(s, tx))
            .on_input_selection(|s: &mut H, tx: &mut Tx| slash::caret_moved(s, tx))
            .on_input_key(|s: &mut H, ev, tx| on_input_key(s, ev, tx))
    }

    fn field_scroller(&self, p: &Pal, field: El) -> El {
        compact_field_scroller::<H>(p, "quote-comment-field-scroll", 20.0, true, field)
    }

    fn mention_rows(&self, p: &Pal, mention: &Mention) -> Option<El> {
        mention_rows::<H>(p, mention, Rc::new(|s: &mut H, e: FieldEvent, tx: &mut Tx| { field(s, e, tx); }))
    }

    fn slash_popover(&self, p: &Pal, state: &slash::SlashState, rect: [f32; 4], spring: Spring, measured: bool) -> El {
        slash::slash_popover::<H>(p, state, rect, spring, measured)
    }

    fn wire_action(&self, el: El) -> El {
        el.on_press(|s: &mut H, tx: &mut Tx| on_action_press(s, tx))
    }

    fn body_scroller(&self, p: &Pal, viewport: El, content: El) -> El {
        session_view::scroller::scroller("quote-comment-scroll")
            .bar(session_view::scroller::Bar::MenuScroll)
            .build::<H>(p, viewport, content)
    }

    fn wire_drawn_layout(&self, el: El) -> El {
        el.on_drawn_layout_tx(|s: &mut H, _, tx: &mut Tx| on_rested(s, tx))
    }

    fn wire_editor_press(&self, el: El, size: [f32; 2], chip: Option<[f32; 4]>, slash_rect: Option<[f32; 4]>) -> El {
        el.on_background_press(|_: &mut H| {})
            .on_any_press(move |s: &mut H, _, at, tx: &mut Tx| on_press_anywhere(s, size, chip, slash_rect, at, tx))
    }
}

/// The editor (`QuoteCommentEditor`).
pub fn view<H: QuoteHost + 'static>(s: &H, p: &Pal, cx: &mut Cx<H>) -> Option<El> {
    view_inner(s, p, &HostQuoteEditor(cx))
}

#[inline(never)]
fn view_inner(s: &dyn QuoteHost, p: &Pal, ops: &dyn QuoteEditorOps) -> Option<El> {
    let q = s.quotes();
    if q.comment.sending() && !same_sending_context(s, &q.comment) {
        return None;
    }
    let key = q.comment.key()?;
    let quote = q.item(key)?.quote()?;
    let draft = q.comment.draft()?;
    let f = q.comment.field()?;
    let sending = q.comment.sending();
    let [vw, vh] = ops.layout_size("zoom").unwrap_or([f32::INFINITY, f32::INFINITY]);
    let origin = ops.zoomed_origin().unwrap_or([0.0, 0.0]);
    let measured = ops.layout_size("quote-comment").map(|[_, h]| h).filter(|h| *h > 0.0);
    let chip = ops.window_layout(&chip_key(key));
    let opening = if q.opening.get() == 0.0 { measured.unwrap_or(0.0) } else { q.opening.get() };
    let (scroll, dock, anchor_origin) = match q.comment.anchor().filter(|_| opening > 0.0) {
        // The timeline runs on under the composer; a terminal's pane is its own.
        Some(a) => match &a.bounds {
            Bounds::Timeline(session) => (
                ops.window_layout(&format!("scroll-{session}")),
                ops.window_layout("composer-dock").or_else(|| ops.window_layout("dock")),
                ops.window_layout(&a.path),
            ),
            Bounds::Element(key) => (ops.window_layout(key), None, ops.window_layout(&a.path)),
        },
        None => (None, None, None),
    };
    let m = ViewMeasure {
        vw, vh, origin, measured, chip, scroll, dock, anchor_origin,
        reduced_motion: ops.is_reduced_motion(), hover_none: ops.hover_none(),
    };
    let layout = resolve_editor_layout(s, &m);

    let size = [layout.width, measured.unwrap_or(0.0)];
    let preview = preview_bar(
        p,
        "line-comment-preview",
        text(quote.text.clone()).key("quote").font(FIELD).color(p.muted).wrap().max_lines(layout.preview_lines).dir(rune::Direction::Auto).pl(12.0).shrink().min_w(0.0).grow(1.0),
    );
    let field_el = ops.wire_field(compact_input_field(
        draft, FIELD, "quote-comment-field", opencode_i18n::t!("ui.lineComment.submit"),
        opencode_i18n::t!("session.quote.optionalCommentPlaceholder"), 20.0, s.spellcheck(), p,
    ));
    let input = ops.field_scroller(p, field_el);
    let picking = q.comment.slash().filter(|state| state.is_open());
    let mentions = if picking.is_some() { None } else { ops.mention_rows(p, &f.mention) };
    let field_col = col().key("quote-editor-field").grow(1.0).shrink().min_w(0.0).child(input).children(mentions);
    let (action_el, enabled) = action_shell(s, p, &draft.text, f.alternate, sending, key);
    let action = if enabled { ops.wire_action(action_el) } else { action_el };
    let input_row = row().key("line-comment-input").w_full().gap(12.0).items_end().min_h(20.0).child(field_col).child(action);
    let shell_col = col().key("line-comment-shell").w_full().padding(12.0).gap(10.0).child(preview).child(input_row);
    let alert = alert_shell(p, q.comment.failed());
    // `MenuScroll` (`quote-comment.tsx:147`).
    let body = ops.body_scroller(p, col().w_full().max_h(layout.available), col().w_full().child(shell_col).children(alert));
    let base = ops
        .wire_drawn_layout(
            col()
                .key("quote-comment")
                .absolute(0.0, 0.0).unmirrored().paint_contained_self()
                .live_offset(place::AT.with(|at| at.smooth(place::spring(s.knobs())))),
        )
        .w(layout.width).radius(8.0).clip_soft(0.0)
        // Unmeasured, it lays out unseen, so the field can take focus as it mounts.
        .opacity(if layout.measured { 1.0 } else { 0.0 })
        .opacity_motion(rune::Anim::INSTANT).transition(Transition::none()).motion(Spring::NONE)
        .preserve_focus_on_press(true).keeps_text_selection();
    let editor = if opencode_ui::glass::is_active() {
        opencode_ui::glass::apply(base, opencode_ui::glass::GlassTier::Popover)
    } else {
        base.fill(p.layer1).elevate(p.floating)
    };
    let slash_rect = picking.and_then(|state| slash::slash_rect(state, &layout));
    let editor = ops.wire_editor_press(editor, size, chip, slash_rect).child(body);
    let picker = picking.zip(slash_rect).map(|(state, rect)| {
        ops.slash_popover(p, state, rect, place::spring(s.knobs()), layout.measured)
    });

    let layer = el().key("quote-comment-band").absolute(layout.band[0], layout.band[1]).unmirrored();
    let layer = if layout.place == Place::Card { layer.w_full().h_full() } else { layer.w(layout.band[2]).h(layout.band[3]).clip_rounded(0.0) };
    Some(layer.child(editor).children(picker))
}
