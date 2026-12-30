//! The quote comment editor's `/` picker: typing a leading `/query` lists, in a popover floating
//! beside the editor, the commands the host can run with this quote. Picking one fills in
//! `/name `; Return then runs it.

use opencode_ui::compact_comment::FieldKey;
use opencode_ui::scroller::{Bar, scroller};
use opencode_ui::virtual_key::with_u64_key;
use rune::machine::Effects;
use rune::{Color, El, Mods, ScrollFade, Spring, TextEdit, TextStyle, Transition, Tx, col, row, text};
use session_view::palette::{Elevate as _, Pal};

use super::super::place;
use super::super::{QuoteHost, QuoteSlashItem};
use super::layout::{EditorLayout, popover_spot};

pub(crate) const MAX_SLASH_ITEMS: usize = 50;

const LIST_KEY: &str = "quote-comment-slash";
const ROW_PREFIX: &str = "quote-slash-";
const POP_GAP: f32 = 6.0;
const ROW_H: f32 = 26.0;
const LIST_PAD: f32 = 4.0;
/// Half a row peeks under the top padding, so overflow shows without a count.
const MAX_VISIBLE_ROWS: f32 = 7.5;
const MAX_LIST_H: f32 = MAX_VISIBLE_ROWS * ROW_H + LIST_PAD;
const ROW_PAD_X: f32 = 8.0;
const ROW_GAP: f32 = 8.0;
/// Less room than this beside the name drops the description rather than showing a stub.
const MIN_DESC_W: f32 = 72.0;
/// Less room than this for a cut `server` prefix drops the prefix.
const MIN_PREFIX_W: f32 = 28.0;
const FADE_TOP: f32 = 18.0;
const FADE_BOTTOM: f32 = 24.0;
const NAME: TextStyle = opencode_ui::style::UI;
const DESC: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);

/// The `/query` leading the draft: what lies between the `/` and the caret, and where its word
/// ends, in bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SlashToken {
    pub query: String,
    pub end: usize,
}

fn parse(draft: &TextEdit) -> Option<(&str, usize)> {
    if draft.is_composing() {
        return None;
    }
    let (a, b) = draft.range();
    if a != b {
        return None;
    }
    let body = draft.text.strip_prefix('/')?;
    let caret = draft.text.floor_char_boundary(b.min(draft.text.len()));
    let query = draft.text.get(1..caret)?;
    if query.chars().any(|c| c == '/' || c.is_whitespace()) {
        return None;
    }
    // A path such as `/etc/hosts` is no command, wherever the caret sits in it.
    let word = &body[..body.find(char::is_whitespace).unwrap_or(body.len())];
    if word.contains('/') {
        return None;
    }
    Some((query, 1 + word.len()))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SlashState {
    #[default]
    Idle,
    /// Escape closed the picker on `query`; it stays closed until the query changes.
    Dismissed { query: String },
    /// Nothing matches yet: a catalog still loading may change `stamp`. Draws and takes nothing.
    Waiting { query: String, end: usize, stamp: u64 },
    /// Never empty, at most `MAX_SLASH_ITEMS`.
    Open { query: String, end: usize, stamp: u64, items: Vec<QuoteSlashItem>, active: usize },
}

impl SlashState {
    pub(super) fn is_open(&self) -> bool {
        matches!(self, SlashState::Open { .. })
    }

    fn stamp(&self) -> Option<u64> {
        match self {
            SlashState::Waiting { stamp, .. } | SlashState::Open { stamp, .. } => Some(*stamp),
            SlashState::Idle | SlashState::Dismissed { .. } => None,
        }
    }

    fn active(&self) -> Option<usize> {
        match self {
            SlashState::Open { active, .. } => Some(*active),
            _ => None,
        }
    }

    fn synced(&self, token: Option<(&str, usize)>) -> bool {
        match (self, token) {
            (SlashState::Idle, None) => true,
            (SlashState::Dismissed { query }, Some((q, _))) => query == q,
            (SlashState::Waiting { query, end, .. } | SlashState::Open { query, end, .. }, Some((q, e))) => {
                query == q && *end == e
            }
            _ => false,
        }
    }

    pub fn retained_bytes(&self) -> usize {
        match self {
            SlashState::Idle => 0,
            SlashState::Dismissed { query } | SlashState::Waiting { query, .. } => query.capacity(),
            SlashState::Open { query, items, .. } => items.iter().fold(
                query.capacity().saturating_add(items.capacity().saturating_mul(size_of::<QuoteSlashItem>())),
                |a, item| a.saturating_add(item.name.capacity()).saturating_add(item.description.capacity()),
            ),
        }
    }
}

pub(crate) enum SlashEvent {
    TokenChanged(Option<SlashToken>),
    StampChanged(u64),
    Loaded { stamp: u64, items: Vec<QuoteSlashItem> },
    Step(isize),
    Hovered(usize),
    Picked(usize),
    Dismiss,
    Reset,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SlashEffect {
    Query { query: String },
    Insert { end: usize, name: String },
    Reveal(usize),
}

pub(crate) fn step(state: &mut SlashState, event: SlashEvent) -> Effects<SlashEffect> {
    match event {
        SlashEvent::TokenChanged(None) | SlashEvent::Reset => *state = SlashState::Idle,
        SlashEvent::TokenChanged(Some(SlashToken { query, end })) => match state {
            SlashState::Dismissed { query: q } if *q == query => {}
            SlashState::Waiting { query: q, end: e, .. } | SlashState::Open { query: q, end: e, .. } if *q == query => {
                *e = end;
            }
            _ => {
                *state = SlashState::Waiting { query: query.clone(), end, stamp: 0 };
                return Effects::one(SlashEffect::Query { query });
            }
        },
        SlashEvent::StampChanged(now) => {
            if let SlashState::Waiting { query, stamp, .. } | SlashState::Open { query, stamp, .. } = state
                && *stamp != now
            {
                return Effects::one(SlashEffect::Query { query: query.clone() });
            }
        }
        SlashEvent::Loaded { stamp, mut items } => {
            items.truncate(MAX_SLASH_ITEMS);
            items.shrink_to_fit();
            let (query, end, active) = match std::mem::take(state) {
                SlashState::Waiting { query, end, .. } => (query, end, 0),
                SlashState::Open { query, end, active, .. } => (query, end, active),
                other => {
                    *state = other;
                    return Effects::none();
                }
            };
            *state = if items.is_empty() {
                SlashState::Waiting { query, end, stamp }
            } else {
                let active = active.min(items.len() - 1);
                SlashState::Open { query, end, stamp, items, active }
            };
        }
        SlashEvent::Step(d) => {
            if let SlashState::Open { items, active, .. } = state {
                *active = (*active as isize + d).rem_euclid(items.len() as isize) as usize;
                return Effects::one(SlashEffect::Reveal(*active));
            }
        }
        SlashEvent::Hovered(i) => {
            if let SlashState::Open { items, active, .. } = state
                && i < items.len()
            {
                *active = i;
            }
        }
        SlashEvent::Picked(i) => {
            if let SlashState::Open { end, items, .. } = state
                && i < items.len()
            {
                let effect = SlashEffect::Insert { end: *end, name: items.swap_remove(i).name };
                *state = SlashState::Idle;
                return Effects::one(effect);
            }
        }
        SlashEvent::Dismiss => {
            if let SlashState::Open { query, .. } = state {
                *state = SlashState::Dismissed { query: std::mem::take(query) };
            }
        }
    }
    Effects::none()
}

/// Replaces the leading `/query` with `/name ` and leaves the caret after the space.
fn insert(draft: &mut TextEdit, end: usize, name: &str) {
    let end = draft.text.floor_char_boundary(end.min(draft.text.len()));
    let spaced = draft.text[end..].starts_with(' ');
    let mut fill = String::with_capacity(name.len() + 2);
    fill.push('/');
    fill.push_str(name);
    if !spaced {
        fill.push(' ');
    }
    draft.set_selection(0, end);
    draft.insert(&fill);
    let caret = if spaced { fill.len() + 1 } else { fill.len() };
    draft.set_selection(caret, caret);
}

fn reveal(i: usize, tx: &mut Tx) {
    with_u64_key(ROW_PREFIX, i as u64, |k| tx.scroll_into_view_in(LIST_KEY, k));
}

fn run(host: &mut dyn QuoteHost, event: SlashEvent, tx: &mut Tx) {
    let Some(state) = host.quotes_mut().comment.slash_mut() else { return };
    for effect in step(state, event) {
        match effect {
            SlashEffect::Query { query } => {
                let mut items = host.quote_slash_items(&query, tx);
                items.truncate(MAX_SLASH_ITEMS);
                for item in &mut items {
                    item.description = rune::text::collapse_whitespace_owned(std::mem::take(&mut item.description));
                }
                // Read after the query, which may itself start loading the catalog.
                let stamp = host.quote_slash_stamp();
                run(host, SlashEvent::Loaded { stamp, items }, tx);
            }
            SlashEffect::Insert { end, name } => {
                if let Some(draft) = host.quotes_mut().comment.draft_mut() {
                    insert(draft, end, &name);
                }
                super::on_input_change(host, tx);
            }
            SlashEffect::Reveal(i) => reveal(i, tx),
        }
    }
}

/// Follows the draft's leading `/query`; whether the picker took a change.
pub(super) fn sync(host: &mut dyn QuoteHost, tx: &mut Tx) -> bool {
    let (token, moved) = {
        let comment = &host.quotes().comment;
        let (Some(state), Some(draft)) = (comment.slash(), comment.draft()) else { return false };
        if draft.is_composing() {
            return false;
        }
        let token = parse(draft);
        if state.synced(token) {
            return false;
        }
        let moved = state.active().is_some_and(|i| i > 0);
        (token.map(|(query, end)| SlashToken { query: query.to_owned(), end }), moved)
    };
    run(host, SlashEvent::TokenChanged(token), tx);
    if moved && active(host) == Some(0) {
        reveal(0, tx);
    }
    true
}

/// The caret moved: a picker in use follows it or closes, but moving alone opens none.
pub(super) fn caret_moved(host: &mut dyn QuoteHost, tx: &mut Tx) {
    let following = host.quotes().comment.slash().is_some_and(|s| !matches!(s, SlashState::Idle));
    if following && sync(host, tx) {
        tx.instant();
    }
}

/// Asks again once the host's catalog changed under a waiting or open picker.
pub(super) fn poll(host: &mut dyn QuoteHost, tx: &mut Tx) -> bool {
    let Some(stamp) = host.quotes().comment.slash().and_then(SlashState::stamp) else { return false };
    let now = host.quote_slash_stamp();
    if now == stamp {
        return false;
    }
    run(host, SlashEvent::StampChanged(now), tx);
    tx.instant();
    // Even with the same rows, the new catalog may change whether the draft runs.
    true
}

fn active(host: &dyn QuoteHost) -> Option<usize> {
    host.quotes().comment.slash().and_then(SlashState::active)
}

/// The open picker's keys, ahead of the field's. Mod+Return stays the field's alternate send.
pub(super) fn key(host: &mut dyn QuoteHost, key: FieldKey, mods: Mods, tx: &mut Tx) -> bool {
    let Some(at) = active(host) else { return false };
    if host.quotes().comment.draft().is_some_and(TextEdit::is_composing) {
        return false;
    }
    let plain = !(mods.shift || mods.alt || mods.ctrl || mods.cmd);
    let event = match key {
        FieldKey::Escape => SlashEvent::Dismiss,
        FieldKey::Step(d) => SlashEvent::Step(d as isize),
        FieldKey::Enter { modified: false, repeat: true } if plain => return true,
        FieldKey::Enter { modified: false, repeat: false } | FieldKey::Tab if plain => SlashEvent::Picked(at),
        _ => return false,
    };
    run(host, event, tx);
    true
}

pub(super) fn dismiss(host: &mut dyn QuoteHost, tx: &mut Tx) {
    if active(host).is_some() {
        tx.instant();
        run(host, SlashEvent::Dismiss, tx);
    }
}

fn hovered(host: &mut dyn QuoteHost, i: usize, tx: &mut Tx) {
    if active(host).is_none_or(|at| at == i) {
        tx.live_only();
        return;
    }
    tx.instant();
    run(host, SlashEvent::Hovered(i), tx);
}

fn picked(host: &mut dyn QuoteHost, i: usize, tx: &mut Tx) {
    tx.instant();
    run(host, SlashEvent::Picked(i), tx);
}

/// The open picker's rect in the editor's own points, which places it and tells a press on it.
pub(super) fn slash_rect(state: &SlashState, l: &EditorLayout) -> Option<[f32; 4]> {
    let SlashState::Open { items, .. } = state else { return None };
    let chrome = 2.0 * LIST_PAD;
    let wanted = (items.len() as f32 * ROW_H + chrome).min(MAX_LIST_H);
    // Never shorter than a row: an open picker takes Return, so its lit row has to show.
    let (dy, h) = popover_spot(l, wanted, ROW_H + chrome, POP_GAP)?;
    Some([0.0, dy, l.width, h])
}

#[inline]
pub(super) fn slash_popover<H: QuoteHost + 'static>(
    p: &Pal, state: &SlashState, rect: [f32; 4], spring: Spring, measured: bool,
) -> El {
    let (pop, list) = popover_parts(p, state, rect, spring, measured, &|item, i| {
        item.on_pointer_move_local(move |s: &mut H, _, tx: &mut Tx| hovered(s, i, tx))
            .on_press(move |s: &mut H, tx: &mut Tx| picked(s, i, tx))
    });
    pop.on_background_press(|_: &mut H| {}).child(list)
}

fn width(s: &str) -> f32 {
    let w = rune::text::measure(s, &[], NAME, None).0;
    if w.is_finite() && w > 0.0 { w } else { s.chars().count() as f32 * 7.0 }
}

fn part(key: &'static str, s: &str, ink: Color) -> El {
    text(s.to_owned()).key(key).font(NAME).color(ink)
}

/// `/server:` muted before the command, giving up its width first; and the name's whole width.
fn name(p: &Pal, item: &str, label: &str, inner_w: f32) -> (El, f32) {
    let Some((server, rest)) = item.split_once(':').filter(|(a, b)| !a.is_empty() && !b.is_empty()) else {
        return (part("label", label, p.text).truncate().shrink().min_w(0.0), width(label));
    };
    let at = server.len() + 1;
    let head = &label[..=at];
    let (head_w, rest_w) = (width(head), width(rest));
    let whole = head_w + rest_w;
    let group = row().key("label").dir(rune::Direction::Ltr).center_y().shrink().min_w(0.0);
    if whole <= inner_w {
        return (group.child(part("server", head, p.muted)).child(part("name", rest, p.text)), whole);
    }
    // Cut, the prefix keeps its colon after the ellipsis while a few of its letters fit.
    let room = inner_w - rest_w - width(":");
    if room < MIN_PREFIX_W {
        return (part("label", &format!("/{rest}"), p.text).truncate().shrink().min_w(0.0), whole);
    }
    let cut = group
        .w(inner_w)
        .child(part("server", &label[..at], p.muted).truncate().shrink().min_w(0.0))
        .child(part("colon", ":", p.muted).shrink_by(0.0))
        .child(part("name", rest, p.text).shrink_by(0.0));
    (cut, whole)
}

fn slash_row(p: &Pal, i: usize, item: &QuoteSlashItem, active: bool, inner_w: f32) -> El {
    let label = format!("/{}", item.name);
    let (name, name_w) = name(p, &item.name, &label, inner_w);
    let described = !item.description.is_empty();
    // `grow` starts it at no width, so it only takes what the name leaves.
    let description = (described && inner_w - name_w - ROW_GAP >= MIN_DESC_W).then(|| {
        text(item.description.clone()).key("description").font(DESC).color(p.muted).truncate().grow(1.0).min_w(0.0)
    });
    let r = with_u64_key(ROW_PREFIX, i as u64, |k| row().key(k))
        .role("option")
        .label(label)
        .w_full()
        .h(ROW_H)
        .shrink_by(0.0)
        .gap(ROW_GAP)
        .px(ROW_PAD_X)
        .radius(4.0)
        .center_y()
        .fill(if active { p.layer3 } else { Color::TRANSPARENT })
        .child(name)
        .children(description);
    if described { r.description(item.description.clone()) } else { r }
}

/// The surface, on the editor's own `place::AT` so both glide as one, and the list inside it.
#[inline(never)]
fn popover_parts(
    p: &Pal, state: &SlashState, rect: [f32; 4], spring: Spring, measured: bool, wire: &dyn Fn(El, usize) -> El,
) -> (El, El) {
    let [x, y, w, h] = rect;
    let (items, active): (&[QuoteSlashItem], usize) = match state {
        SlashState::Open { items, active, .. } => (items, *active),
        _ => (&[], 0),
    };
    let inner_w = (w - 2.0 * LIST_PAD - 2.0 * ROW_PAD_X).max(0.0);
    let list = col()
        .w_full()
        .padding(LIST_PAD)
        .instant_changes()
        .children(items.iter().enumerate().map(|(i, item)| wire(slash_row(p, i, item, i == active, inner_w), i)));
    let viewport = col()
        .role("listbox")
        .label_static(opencode_i18n::t!("ui.promptInput.commands"))
        .w_full()
        .h(h)
        .scroll_fade(ScrollFade::feather(FADE_TOP).with_end(ScrollFade::feather(FADE_BOTTOM)))
        .scroll_margin(if h > 3.0 * ROW_H { FADE_BOTTOM } else { LIST_PAD });
    // An overlay thumb takes no gutter, so `inner_w` holds whether or not the list scrolls.
    let list = scroller(LIST_KEY).bar(Bar::MenuScroll).build::<()>(p, viewport, list);
    let pop = col()
        .key("quote-comment-slash-popover")
        .absolute(x, y)
        .unmirrored()
        .live_offset(place::AT.with(|at| at.smooth(spring)))
        .w(w)
        .h(h)
        .radius(8.0)
        .clip_soft(0.0)
        .opacity(if measured { 1.0 } else { 0.0 })
        .opacity_motion(rune::Anim::INSTANT)
        .transition(Transition::none())
        .motion(Spring::NONE)
        .preserve_focus_on_press(true)
        .keeps_text_selection();
    // `p.floating` carries the hairline ring, so no laid-out border adds to the height.
    let pop = if opencode_ui::glass::is_active() {
        opencode_ui::glass::apply(pop, opencode_ui::glass::GlassTier::Popover)
    } else {
        pop.fill(p.layer1).elevate(p.floating)
    };
    (pop, list)
}
