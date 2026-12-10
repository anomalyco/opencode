//! The quote's comment editor, as Desktop draws it (`composer/editor/quote-comment.tsx` over
//! `LineCommentEditor`'s compact layout, `line-comment.tsx`, `line-comment.css`): 320 wide, the
//! quoted words over a growing field and one action button. Return saves the comment (Save, Add
//! comment or Done), Ctrl+Return sends the prompt with it (Send, or Steer or Queue while the
//! session works), and `@` lists files to mention. It stands where the Quote toolbar was when
//! it replaced it, else over its card, and keeps its bottom edge as the draft grows.

use std::rc::Rc;

use opencode_kit::client::Server;
use rune::{Color, Cx, El, Icon, KeyEvent, Mods, Spring, TextEdit, TextStyle, Transition, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use serde_json::Value;
use session_view::palette::{Elevate as _, Pal, kit};

use super::QuoteHost;
use super::cards::chip_key;
use super::comment::{self, Anchor, Bounds, Comment, Config, Event, FieldEffect, FieldEvent, FieldKey, Mention};
use super::place::{self, Place, Placing};

/// `quote-comment.tsx` `GAP`, `WIDTH`.
const GAP: f32 = 8.0;
const WIDTH: f32 = 320.0;
/// `line-comment-v2-textarea`: 13 at 440 on the 20 pt base line.
const FIELD: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
/// The alert under a failed send: 12 on the 16 pt compact line.
const ALERT: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
/// `line-comment-v2-mention-path`: 12/16.
const PATH: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);

/// `quote-check.svg`, the compact action's tick.
pub static CHECK: Icon = Icon {
    name: "line-comment-check",
    view: 16.0,
    body: r#"<path d="M2.44444 8.22222L6 12.6667L13.5556 3.33333" stroke-linecap="square" stroke="currentColor"/>"#,
};

pub use opencode_runtime::SendResult;

/// Follow-up delivery preference while a session works (`Settings > Follow-up`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FollowUp {
    #[default]
    Queue,
    Steer,
}

fn step_comment(host: &mut dyn QuoteHost, event: Event) -> rune::machine::Effects<comment::Effect> {
    let q = host.quotes_mut();
    comment::step(&mut q.comment_seq, &mut q.comment, event)
}

fn find_quote(host: &dyn QuoteHost, key: u64) -> Option<&opencode_kit::model::Quote> {
    host.quotes().items.iter().find(|q| q.key == key).and_then(|q| q.quote())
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
pub fn close(host: &mut dyn QuoteHost, focus: bool) {
    step_comment(host, Event::Closed);
    if focus && !session_view::style::touch_controls() {
        host.set_composer_focused(true);
    }
}

fn saved(host: &dyn QuoteHost, key: u64) -> &str {
    find_quote(host, key).and_then(|q| q.comment.as_deref()).unwrap_or("")
}

/// `canDismissOutside`: nothing would be lost.
pub fn can_dismiss(host: &dyn QuoteHost) -> bool {
    let q = host.quotes();
    match (&q.comment, q.comment.key(), q.comment.draft()) {
        (Comment::Sending { .. }, ..) => false,
        (_, Some(key), Some(draft)) => draft.text.trim() == saved(host, key).trim(),
        _ => true,
    }
}

/// The primary action (`onSubmit`): the trimmed draft becomes the quote's comment, an empty one
/// clearing it, and focus goes back to the prompt.
fn save(host: &mut dyn QuoteHost) {
    let (key, comment) = {
        let q = host.quotes();
        let (Some(key), Some(draft)) = (q.comment.key(), q.comment.draft()) else { return };
        (key, draft.text.trim().to_owned())
    };
    set_quote_comment(host, key, comment);
    close(host, true);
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

/// True when only Ctrl or Cmd is held (no Alt or Shift).
pub fn mod_only(m: Mods) -> bool {
    (m.ctrl || m.cmd) && !m.alt && !m.shift
}

/// The alternate action (`quoteComment.send`): this quote goes with this comment, on its own, as
/// Ctrl+Return sends it (`QuoteHost::send_quote`). The editor stays, read-only, until the send's
/// result comes back (`send_result`), as Desktop's waits for the request: it closes once the
/// server has the prompt or the outbox keeps it, and says so, the draft and quote kept, when
/// it failed.
fn send(host: &mut dyn QuoteHost, tx: &mut Tx) {
    for comment::Effect::Send { attempt, key, comment } in step_comment(host, Event::SendRequested) {
        let from = if comment.trim().is_empty() { "quote-comment" } else { "quote-comment-field" };
        set_quote_comment(host, key, comment);
        let result = match host.send_quote(key, Some(from), tx) {
            None => Some(SendResult::Failed),
            Some(None) => Some(SendResult::Accepted),
            Some(Some(id)) => {
                step_comment(host, Event::SendOut { attempt, prompt: id.clone() });
                host.quote_send_result(&id)
            }
        };
        if let Some(result) = result {
            settle(host, attempt, result);
        }
    }
}

/// A send's result (`SendResult`), for the editor's send waiting on prompt `id`.
pub fn send_result(host: &mut dyn QuoteHost, id: &str, result: SendResult) {
    if let Some((attempt, Some(prompt))) = host.quotes().comment.send()
        && prompt == id
    {
        settle(host, attempt, result);
    }
}

/// The send settles (`send.settled`): it went, so its quote leaves the composer; or it failed,
/// and the failed prompt goes too, so only the editor's send can try it again.
fn settle(host: &mut dyn QuoteHost, attempt: rune::machine::Attempt, result: SendResult) {
    let (Some(key), prompt) = (
        host.quotes().comment.key(),
        host.quotes().comment.send().and_then(|(_, p)| p.map(str::to_owned)),
    ) else {
        return;
    };
    let sent = result != SendResult::Failed;
    step_comment(host, Event::SendSettled { attempt, sent });
    if sent {
        host.quotes_mut().remove(key);
    } else if let Some(id) = prompt {
        host.delete_failed_quote_prompt(&id);
    }
}

/// Replaces a mention `token` in `draft` with `@path `.
pub fn insert_mention(draft: &mut TextEdit, path: &str, token: &comment::Token) {
    let text = format!("@{path} ");
    draft.set_selection(token.start, token.end);
    draft.insert(&text);
}

/// Dispatches a prepared `@` path search, returning immediate items or spawning an async fetch.
pub fn dispatch_path_search(
    search: PathSearch, latest: &mut rune::Latest<(rune::machine::Attempt, Option<Vec<String>>)>,
    attempt: rune::machine::Attempt, query: String, due: f64, tx: &mut Tx,
) -> Option<Vec<String>> {
    tx.wake_at(due);
    match search {
        PathSearch::Immediate(items) => Some(items),
        PathSearch::Live { server, directory } => { request_path_search(latest, server, directory, attempt, query); None }
    }
}

fn config(host: &dyn QuoteHost) -> Config {
    let q = host.quotes();
    let blank = q.comment.draft().is_none_or(|d| d.text.trim().is_empty());
    Config { alternate: Some(!host.can_send_quote()), submitting: q.comment.sending(), allow_empty: true, blank }
}

fn field(host: &mut dyn QuoteHost, event: FieldEvent, tx: &mut Tx) -> bool {
    if host.quotes().comment.field().is_none() {
        return false;
    }
    let (effects, handled) = {
        let q = host.quotes_mut();
        let Some(f) = q.comment.field_mut() else { return false };
        comment::field_step(&mut q.comment_seq, f, event)
    };
    for effect in effects {
        match effect {
            FieldEffect::Search { attempt, query, due } => {
                let ps = prepare_path_search(host, &query);
                if let Some(items) = dispatch_path_search(ps, &mut host.quotes_mut().mention_fetch, attempt, query, due, tx) {
                    field(host, FieldEvent::Loaded { attempt, items }, tx);
                }
            }
            FieldEffect::Insert { path, token } => {
                if let Some(draft) = host.quotes_mut().comment.draft_mut() {
                    insert_mention(draft, &path, &token);
                }
            }
            FieldEffect::Submit { alternate: true } => send(host, tx),
            FieldEffect::Submit { alternate: false } => save(host),
            FieldEffect::Cancel => close(host, true),
        }
    }
    handled
}

/// Resolved destination for a comment field's `@` path search.
pub enum PathSearch {
    Immediate(Vec<String>),
    Live { server: Server, directory: String },
}

/// Prepares a comment field's search for paths to mention (Desktop's `searchPaths`): the
/// fixture's files at once, or the server's search for files and folders.
pub fn prepare_path_search(host: &dyn QuoteHost, query: &str) -> PathSearch {
    match host.live_server() {
        Some(server) => PathSearch::Live { server, directory: host.active_directory() },
        None => PathSearch::Immediate(host.search_local_paths(query, 50)),
    }
}

/// Dispatches an async `/api/fs/find` search into `latest`.
pub fn request_path_search(
    latest: &mut rune::Latest<(rune::machine::Attempt, Option<Vec<String>>)>,
    server: Server, directory: String, attempt: rune::machine::Attempt, query: String,
) {
    latest.request(query, move |query| {
        let path = format!(
            "/api/fs/find?location%5Bdirectory%5D={}&query={}",
            opencode_search::query::percent_encode(&directory),
            opencode_search::query::percent_encode(&query),
        );
        (attempt, server.get(&path).ok().map(|v| found_paths(&v)))
    });
}

fn found_paths(v: &Value) -> Vec<String> {
    v.get("data")
        .unwrap_or(v)
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["path"].as_str().or(f.as_str()))
        .map(|p| p.strip_prefix("./").or_else(|| p.strip_prefix(".\\")).unwrap_or(p).to_owned())
        .collect()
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
    let missing = {
        let q = host.quotes();
        q.comment.key().is_some_and(|k| !q.items.iter().any(|item| item.key == k))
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
    if let Some((due, attempt)) = loading
        && tx.clock() + 1e-9 >= due
    {
        field(host, FieldEvent::Failed { attempt }, tx);
        changed = true;
    }
    changed
}

pub fn key_of(ev: &KeyEvent, tx: &Tx) -> FieldKey {
    if let Some(step) = session_view::popover::nav_step_tx(ev, true, tx) {
        return FieldKey::Step(step as i32);
    }
    let m = ev.mods;
    match ev.key {
        rune::Key::Escape => FieldKey::Escape,
        rune::Key::Enter if !m.shift => FieldKey::Enter { modified: (m.ctrl || m.cmd) && !m.alt, repeat: tx.key_repeat() },
        rune::Key::Tab if !(m.alt || m.ctrl || m.cmd) => FieldKey::Tab,
        _ => FieldKey::Other,
    }
}

struct ViewMeasure {
    vw: f32,
    vh: f32,
    origin: [f32; 2],
    measured: Option<f32>,
    chip: Option<[f32; 4]>,
    scroll: Option<[f32; 4]>,
    dock: Option<[f32; 4]>,
    anchor_origin: Option<[f32; 4]>,
    reduced_motion: bool,
    hover_none: bool,
}

struct EditorLayout {
    width: f32,
    band: [f32; 4],
    available: f32,
    place: Place,
    measured: bool,
    preview_lines: usize,
}

fn resolve_editor_layout(host: &dyn QuoteHost, m: &ViewMeasure) -> EditorLayout {
    let q = host.quotes();
    let [ox, oy] = m.origin;
    let shell = |r: [f32; 4]| [r[0] - ox, r[1] - oy, r[2], r[3]];
    let width = WIDTH.min(m.vw - GAP * 2.0);
    if q.opening.get() == 0.0
        && let Some(h) = m.measured
    {
        q.opening.set(h);
    }
    let opening = q.opening.get();
    let height = m.measured.unwrap_or(0.0);
    let rect = m.chip.map(shell).unwrap_or([GAP, m.vh - GAP, 0.0, 0.0]);
    let header = if host.narrow() || !matches!(q.comment.anchor().map(|a| &a.bounds), Some(Bounds::Timeline(_))) { 0.0 } else { session_view::style::HEADER_H };
    let was = q.placing.get();
    let spot = q
        .comment
        .anchor()
        .and_then(|a| (opening > 0.0).then(|| source_position(a, m, shell, width, opening, header, was)).flatten());
    // The bottom edge stays where it opened as the draft grows upward. By its text it's drawn in
    // the timeline's band, so it goes out under the header or the composer with the text.
    let (band, left, bottom, available, place) = match spot {
        Some(spot) => {
            // Drawn over the whole window (a terminal's), it stays inside it (`quote-comment.tsx:101-106`).
            let bottom = if spot.band[0] == 0.0 { (m.vh - GAP).min((GAP + opening).max(spot.top + opening)) } else { spot.top + opening };
            ([0.0, spot.band[0], m.vw, spot.band[1]], spot.left, bottom, (bottom - spot.band[0] - GAP).max(opening), spot.place)
        }
        None => {
            let above = rect[1] - opening - GAP;
            let desired = if above >= GAP { above } else { rect[1] + rect[3] + GAP };
            let bottom = (m.vh - GAP).min((GAP + opening).max(desired + opening));
            ([0.0, 0.0, m.vw, m.vh], rect[0], bottom, (bottom - GAP).max(0.0), Place::Card)
        }
    };
    let left = left.max(GAP).min(m.vw - width - GAP);
    let top = if band[1] == 0.0 { GAP.max(bottom - height) } else { bottom - height };
    let mut next = was;
    let event = place::Event::Placed { place, at: [left - band[0], top - band[1]], glide: !m.reduced_motion };
    for effect in place::step(&mut next, event) {
        place::AT.with(|at| match effect {
            place::Effect::Glide(to) => at.set(to),
            place::Effect::Land(to) => at.snap(to),
        });
    }
    q.placing.set(next);
    let preview_lines = if q.comment.anchor().is_some() { 2 } else { 4 };
    EditorLayout { width, band, available, place, measured: m.measured.is_some(), preview_lines }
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
}

fn on_input_key(host: &mut dyn QuoteHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let key = key_of(ev, tx);
    if key == FieldKey::Other {
        return false;
    }
    tx.instant();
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
/// document's `pointerdown`, `quote-comment.tsx:88-94`).
fn on_press_anywhere(host: &mut dyn QuoteHost, size: [f32; 2], chip: Option<[f32; 4]>, at: rune::PointerEvent) {
    let on = |r: [f32; 4], x: f32, y: f32| x >= r[0] && y >= r[1] && x <= r[0] + r[2] && y <= r[1] + r[3];
    if !on([0.0, 0.0, size[0], size[1]], at.x, at.y) && !chip.is_some_and(|c| on(c, at.window_x, at.window_y)) && can_dismiss(host) {
        close(host, false);
    }
}

fn on_rested(host: &mut dyn QuoteHost, tx: &mut Tx) {
    let mut placing = host.quotes().placing.get();
    place::step(&mut placing, place::Event::Rested);
    host.quotes().placing.set(placing);
    tx.live_only();
}

/// 2 pt `p.layer3` vertical quote/selector preview rule beside `body`.
pub fn preview_bar(p: &Pal, key: &'static str, body: El) -> El {
    row().key(key).w_full().child(el().key("rule").w(2.0).h_full().fill(p.layer3)).child(body)
}

/// Shared compact comment text field styled for floating quote and browser comment editors.
#[allow(clippy::too_many_arguments)]
pub fn compact_input_field(
    draft: &TextEdit, style: TextStyle, key: &'static str, label: &'static str, placeholder: &'static str, min_h: f32, spellcheck: bool, p: &Pal,
) -> El {
    session_view::style::field(draft, style)
        .key(key).label_static(label).color(p.text).w_full().min_h(min_h)
        .placeholder(placeholder, p.faint).caret(p.text, p.selection).selection_style(p.field_selection).spellcheck(spellcheck)
        // `dir="auto"` and `unicode-bidi: plaintext` (`line-comment.tsx`): each line in its own direction.
        .dir(rune::Direction::Auto).dir_by_paragraph()
}

/// Growing scroller (`min_h..160 pt`) wrapping a compact comment text field (`line-comment.css:209-219`).
pub fn compact_field_scroller<H: 'static>(p: &Pal, key: &'static str, min_h: f32, stable_gutter: bool, field: El) -> El {
    let sc = session_view::scroller::scroller(key);
    let sc = if stable_gutter { sc.stable_gutter() } else { sc };
    sc.build::<H>(p, col().w_full().min_h(min_h).max_h(160.0), field)
}

fn alert_shell(p: &Pal, failed: bool) -> Option<El> {
    failed.then(|| {
        row().key("quote-comment-failed").role("alert").w_full().px(12.0).pb(12.0)
            .child(text(opencode_i18n::t!("session.quote.sendFailed")).font(ALERT).color(p.text).wrap())
    })
}

/// The editor (`QuoteCommentEditor`).
pub fn view<H: QuoteHost + 'static>(s: &H, p: &Pal, cx: &mut Cx<H>) -> Option<El> {
    let q = s.quotes();
    let key = q.comment.key()?;
    let quote = q.items.iter().find(|item| item.key == key)?.quote()?;
    let draft = q.comment.draft()?;
    let f = q.comment.field()?;
    let sending = q.comment.sending();
    let [vw, vh] = cx.layout_size("zoom").unwrap_or([f32::INFINITY, f32::INFINITY]);
    let origin = cx.layout_with("zoomed", |r| [r[0], r[1]]).unwrap_or([0.0, 0.0]);
    let measured = cx.layout_size("quote-comment").map(|[_, h]| h).filter(|h| *h > 0.0);
    let chip = cx.window_layout(&chip_key(key));
    let opening = if q.opening.get() == 0.0 { measured.unwrap_or(0.0) } else { q.opening.get() };
    let (scroll, dock, anchor_origin) = match q.comment.anchor().filter(|_| opening > 0.0) {
        // The timeline runs on under the composer; a terminal's pane is its own.
        Some(a) => match &a.bounds {
            Bounds::Timeline(session) => (
                cx.window_layout(&format!("scroll-{session}")),
                cx.window_layout("composer-dock").or_else(|| cx.window_layout("dock")),
                cx.window_layout(&a.path),
            ),
            Bounds::Element(key) => (cx.window_layout(key), None, cx.window_layout(&a.path)),
        },
        None => (None, None, None),
    };
    let m = ViewMeasure {
        vw, vh, origin, measured, chip, scroll, dock, anchor_origin,
        reduced_motion: cx.is_reduced_motion(), hover_none: cx.hover_none(),
    };
    let layout = resolve_editor_layout(s, &m);

    let size = [layout.width, measured.unwrap_or(0.0)];
    let preview = preview_bar(
        p,
        "line-comment-preview",
        text(quote.text.clone()).key("quote").font(FIELD).color(p.muted).wrap().max_lines(layout.preview_lines).dir(rune::Direction::Auto).pl(12.0).shrink().min_w(0.0).grow(1.0),
    );
    let field_el = compact_input_field(
        draft, FIELD, "quote-comment-field", opencode_i18n::t!("ui.lineComment.submit"),
        opencode_i18n::t!("session.quote.optionalCommentPlaceholder"), 20.0, s.spellcheck(), p,
    )
    .on_edit(|s: &mut H| on_edit_draft(s))
    .on_input_change(|s: &mut H, tx: &mut Tx| on_input_change(s, tx))
    .on_input_key(|s: &mut H, ev, tx| on_input_key(s, ev, tx));
    let input = compact_field_scroller::<H>(p, "quote-comment-field-scroll", 20.0, true, field_el);
    let mentions = mention_rows::<H>(p, &f.mention, Rc::new(|s: &mut H, e: FieldEvent, tx: &mut Tx| { field(s, e, tx); }));
    let field_col = col().key("quote-editor-field").grow(1.0).shrink().min_w(0.0).child(input).children(mentions);
    let (action_el, enabled) = action_shell(s, p, draft.text.trim().is_empty(), f.alternate, sending, key);
    let action = if enabled {
        action_el.on_press(|s: &mut H, tx: &mut Tx| on_action_press(s, tx))
    } else {
        action_el
    };
    let input_row = row().key("line-comment-input").w_full().gap(12.0).items_end().min_h(20.0).child(field_col).child(action);
    let shell_col = col().key("line-comment-shell").w_full().padding(12.0).gap(10.0).child(preview).child(input_row);
    let alert = alert_shell(p, q.comment.failed());
    // `MenuScroll` (`quote-comment.tsx:147`).
    let body = session_view::scroller::scroller("quote-comment-scroll")
        .bar(session_view::scroller::Bar::MenuScroll)
        .build::<H>(p, col().w_full().max_h(layout.available), col().w_full().child(shell_col).children(alert));
    let editor = col()
        .key("quote-comment")
        .absolute(0.0, 0.0).unmirrored().paint_contained_self()
        .live_offset(place::AT.with(|at| at.smooth(place::spring(s.knobs()))))
        .on_drawn_layout_tx(|s: &mut H, _, tx: &mut Tx| on_rested(s, tx))
        .w(layout.width).radius(8.0).fill(p.layer1).elevate(p.floating).clip_soft(0.0)
        // Unmeasured, it lays out unseen, so the field can take focus as it mounts.
        .opacity(if layout.measured { 1.0 } else { 0.0 })
        .opacity_motion(rune::Anim::INSTANT).transition(Transition::none()).motion(Spring::NONE)
        .preserve_focus_on_press(true).keeps_text_selection()
        .on_press(|_: &mut H| {})
        .on_any_press(move |s: &mut H, _, at, _: &mut Tx| on_press_anywhere(s, size, chip, at))
        .child(body);

    let layer = el().key("quote-comment-band").absolute(layout.band[0], layout.band[1]).unmirrored();
    let layer = if layout.place == Place::Card { layer.w_full().h_full() } else { layer.w(layout.band[2]).h(layout.band[3]).clip_rounded(0.0) };
    Some(layer.child(editor))
}

/// Where the editor stands by its quote's text: its top and left for its opening height, and
/// the timeline's band under the header and over the composer, `[top, height]`, it's drawn in.
struct Spot {
    top: f32,
    left: f32,
    place: Place,
    band: [f32; 2],
}

/// `ComposerQuoteAnchor` and `quotePosition`: over a short or backward quote, else under it,
/// whichever fits in the timeline, centred on its visible lines. Where neither fits it keeps the
/// side it's on and scrolls with its text, out of the band when the text goes (Kit, t1564);
/// while the text's row isn't laid out it waits past the band's edge the text left by.
fn source_position(
    a: &Anchor, m: &ViewMeasure, shell: impl Fn([f32; 4]) -> [f32; 4], width: f32, height: f32, header: f32, was: Placing,
) -> Option<Spot> {
    let view = shell(m.scroll?);
    let (b_top, b_bottom, b_left, b_right) = (view[1], view[1] + view[3], view[0], view[0] + view[2]);
    // The timeline runs on under the composer.
    let dock = m.dock.map(&shell).map_or(b_bottom, |d| d[1]);
    let band = [b_top + header, (b_bottom.min(dock) - b_top - header).max(0.0)];
    let (high, low) = (band[0] + GAP, band[0] + band[1] - GAP - height);
    // A terminal's editor is drawn over the whole window, as official's (`fixed`, clamped to the
    // viewport): only its place is kept inside the pane.
    let element = matches!(a.bounds, Bounds::Element(_));
    let spot = |top: f32, left: f32, place: Place| Some(Spot { top, left, place, band: if element { [0.0, m.vh] } else { band } });
    if m.hover_none {
        return spot(low.max(high), (b_left + b_right - width) * 0.5, Place::Pinned);
    }
    let centred = |l: f32, r: f32| ((l + r - width) / 2.0).max(b_left + GAP).min((b_left + GAP).max(b_right - width - GAP));
    let preferred = if a.short || a.backward { Place::Above } else { Place::Below };
    let side = match was.place() {
        Some(side @ (Place::Above | Place::Below)) => side,
        _ => preferred,
    };
    let Some(origin) = m.anchor_origin.map(&shell).filter(|_| !(element && a.rects.is_empty())) else {
        // A write or a resize moved its rows, or the terminal is hidden: at the composer
        // (`quote-machine.ts:258-281`, `quote-comment.tsx:96-101`).
        if element {
            return None;
        }
        let left = was.at().map_or_else(|| centred(b_left, b_right), |[x, _]| x);
        let gone_up = was.at().is_some_and(|[_, y]| y < band[1] / 2.0);
        return spot(if gone_up { band[0] - height * 2.0 - GAP } else { band[0] + band[1] + GAP }, left, side);
    };
    let rects: Vec<[f32; 4]> = a.rects.iter().map(|r| [origin[0] + r[0], origin[1] + r[1], r[2], r[3]]).collect();
    let (first, last) = (rects.first()?, rects.last()?);
    let (top, bottom) = (first[1], last[1] + last[3]);
    let visible: Vec<&[f32; 4]> = rects.iter().filter(|r| r[1] + r[3] > b_top.max(top) && r[1] < b_bottom.min(bottom)).collect();
    let shown: Vec<&[f32; 4]> = if visible.is_empty() { rects.iter().collect() } else { visible };
    let left = shown.iter().map(|r| r[0]).fold(f32::INFINITY, f32::min);
    let right = shown.iter().map(|r| r[0] + r[2]).fold(f32::NEG_INFINITY, f32::max);
    let y = |place: Place| if place == Place::Above { top - height - GAP } else { bottom + GAP };
    let other = if preferred == Place::Above { Place::Below } else { Place::Above };
    let fits = |place: Place| (high..=low).contains(&y(place));
    let Some(place) = [preferred, other].into_iter().find(|&p| fits(p)).or((!element).then_some(side)) else {
        // `quotePosition`: where neither side fits, at the pane's bottom edge.
        return spot(low, centred(left, right), Place::Pinned);
    };
    spot(y(place), centred(left, right), place)
}

pub use opencode_ui::toast::neutral_lift;

/// Configuration for [`compact_action_shell`] (20×20 check/arrow/loader button + 2-row tooltip).
pub struct CompactAction<'a> {
    pub key: &'static str,
    pub empty: bool,
    pub alternate: bool,
    pub sending: bool,
    pub available: bool,
    pub primary_label: &'a str,
    pub alt_label: &'a str,
    pub alt_keys: [String; 2],
}

/// The compact action (`line-comment-v2-submit`, a small `IconButton`): a tick in `ghost-muted`
/// over an empty draft or `neutral` over a written one; with Mod held, the send's arrow in the
/// `submit` look; a loader while the send settles. Its tooltip names the action and its keys.
pub fn compact_action_shell(p: &Pal, cfg: CompactAction<'_>) -> (El, bool) {
    let label = if cfg.alternate { cfg.alt_label } else { cfg.primary_label };
    let glyph = if cfg.sending {
        rune_kit::Loader::new().size(16.0).build(&kit(p))
    } else if cfg.alternate {
        icon(&ic::ARROW_UP, 16.0).color(p.q.submit_text)
    } else {
        icon(&CHECK, 16.0).color(if cfg.empty { p.icon_muted } else { p.text })
    };
    let face = if cfg.alternate || cfg.sending {
        session_view::composer::submit_button(p, true).key(cfg.key).size(20.0, 20.0).radius(4.0)
    } else {
        let base = el().key(cfg.key).role("button").size(20.0, 20.0).radius(4.0).center().hover(p.hover).press(p.pressed);
        if cfg.empty { base } else { base.fill(if p.dark && p.theme == 0 { Color::WHITE.alpha(0.06) } else { p.q.neutral }).elevate(neutral_lift(p)) }
    };
    let disabled = cfg.sending || (cfg.alternate && !cfg.available);
    // While the tick shows, the send sits on a row of its own under it (`line-comment.tsx`).
    let tip = if cfg.alternate {
        face.help(label).help_keys(cfg.alt_keys)
    } else {
        face.help(label).help_keys(["⏎".to_owned()]).help_row(cfg.alt_label).help_keys(cfg.alt_keys)
    };
    let b = tip.label(label).help_above().motion(Spring::NONE).child(glyph);
    if disabled { (b.opacity(if cfg.sending { 1.0 } else { 0.5 }).focusable(false), false) } else { (b, true) }
}

fn action_shell(host: &dyn QuoteHost, p: &Pal, empty: bool, alternate: bool, sending: bool, key: u64) -> (El, bool) {
    let primary_label = if !saved(host, key).trim().is_empty() {
        opencode_i18n::t!("common.save")
    } else if !empty {
        opencode_i18n::t!("session.quote.addComment")
    } else {
        opencode_i18n::t!("session.quote.done")
    };
    compact_action_shell(p, CompactAction {
        key: "quote-comment-submit", empty, alternate, sending, available: host.can_send_quote(),
        primary_label, alt_label: delivery(host), alt_keys: [opencode_i18n::t!("common.key.ctrl").to_owned(), "⏎".to_owned()],
    })
}

fn mention_row_shell(p: &Pal, i: usize, path: &str, active: bool) -> El {
    let (dir, name) = match path.strip_suffix('/') {
        Some(_) => (path, ""),
        None => path.rfind(['/', '\\']).map_or(("", path), |at| (&path[..=at], &path[at + 1..])),
    };
    row()
        .key(format!("mention-{i}")).role("option").label(path.to_owned())
        .w_full().gap(8.0).px(8.0).py(6.0).radius(4.0).center_y()
        .fill(if active { p.layer3 } else { Color::TRANSPARENT })
        .child(icon(rune_theme_opencode::file_icons::file(path), 16.0).color(p.text))
        .child(
            row().key("path").shrink().min_w(0.0).center_y()
                .child(text(dir.to_owned()).font(PATH).color(p.muted).truncate().shrink().min_w(0.0))
                .children((!name.is_empty()).then(|| text(name.to_owned()).font(PATH).color(p.text))),
        )
}

pub type FieldAct<H> = Rc<dyn Fn(&mut H, FieldEvent, &mut Tx)>;

/// `line-comment-v2-mention-list`: up to ten paths under the field (`line-comment.css:294-296`).
pub fn mention_rows<H: 'static>(p: &Pal, mention: &Mention, act: FieldAct<H>) -> Option<El> {
    let items = mention.items();
    if items.is_empty() {
        return None;
    }
    let active = mention.active();
    let rows = items.iter().enumerate().map(|(i, path)| {
        let (hover, pick) = (Rc::clone(&act), Rc::clone(&act));
        mention_row_shell(p, i, path, active == Some(path.as_str()))
            .on_pointer_move_local(move |s: &mut H, _, tx: &mut Tx| { tx.instant(); hover(s, FieldEvent::Hovered(i), tx); })
            .on_press(move |s: &mut H, tx: &mut Tx| { tx.instant(); pick(s, FieldEvent::Picked(i), tx); })
    });
    Some(session_view::scroller::scroller("line-comment-mentions").build::<H>(
        p,
        col().w_full().mt(8.0).padding(4.0).max_h(180.0).radius(6.0).fill(p.layer2).border(0.5, p.border_muted).border_layout(),
        col().w_full().gap(4.0).children(rows),
    ))
}
