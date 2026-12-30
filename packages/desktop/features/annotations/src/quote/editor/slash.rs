//! The quote comment editor's inline `/` picker: typing a leading `/query` lists the commands the
//! host can run with this quote. Picking one fills in `/name `; Return then runs it.

use opencode_ui::compact_comment::FieldKey;
use opencode_ui::virtual_key::with_u64_key;
use rune::machine::Effects;
use rune::{Color, El, Mods, TextEdit, TextStyle, Tx, col, row, text};
use session_view::palette::Pal;

use super::super::{QuoteHost, QuoteSlashItem};

pub(crate) const MAX_SLASH_ITEMS: usize = 50;

const LIST_KEY: &str = "quote-comment-slash";
const ROW_PREFIX: &str = "quote-slash-";
/// The `@` mention rows' 12/16 face, on their 28 pt row.
const ROW: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);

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

#[inline]
pub(super) fn slash_rows<H: QuoteHost + 'static>(p: &Pal, state: &SlashState) -> Option<El> {
    slash_rows_inner(p, state, &|item, i| {
        item.on_pointer_move_local(move |s: &mut H, _, tx: &mut Tx| hovered(s, i, tx))
            .on_press(move |s: &mut H, tx: &mut Tx| picked(s, i, tx))
    })
}

fn slash_row(p: &Pal, i: usize, item: &QuoteSlashItem, active: bool) -> El {
    let label = format!("/{}", item.name);
    // The description's basis is 0 (`grow`), so the name keeps its width until it alone overflows.
    let description = (!item.description.is_empty()).then(|| {
        text(item.description.clone()).key("description").font(ROW).color(p.muted).truncate().grow(1.0).min_w(0.0)
    });
    let r = with_u64_key(ROW_PREFIX, i as u64, |k| row().key(k))
        .role("option")
        .label(label.clone())
        .w_full()
        .gap(8.0)
        .px(8.0)
        .py(6.0)
        .radius(4.0)
        .center_y()
        .fill(if active { p.layer3 } else { Color::TRANSPARENT })
        .child(text(label).key("label").font(ROW).color(p.text).truncate().shrink().min_w(0.0))
        .children(description);
    if item.description.is_empty() { r } else { r.description(item.description.clone()) }
}

/// The picker's list, in the `@` mention list's frame.
#[inline(never)]
fn slash_rows_inner(p: &Pal, state: &SlashState, wire: &dyn Fn(El, usize) -> El) -> Option<El> {
    let SlashState::Open { items, active, .. } = state else { return None };
    let rows = items.iter().enumerate().map(|(i, item)| wire(slash_row(p, i, item, i == *active), i));
    Some(opencode_ui::scroller::scroller(LIST_KEY).build::<()>(
        p,
        col()
            .w_full()
            .mt(8.0)
            .padding(4.0)
            .max_h(180.0)
            .radius(6.0)
            .fill(p.layer2)
            .border(0.5, p.border_muted)
            .border_layout(),
        col().w_full().gap(4.0).children(rows),
    ))
}
