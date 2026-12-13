//! Settled turn footers (`settled_tail`) and shared footer widgets for `TurnTail` / `TurnFooter`.

use opencode_kit::model::{Message, Part, Transcript};
use rune::{El, Tx, col, row, text};

use super::super::parts::{META, footer_top, reply_meta, settled_hover, sources_of};
use super::{render_turn_media, turn_footer_info};
use crate::TimelineHost;
use crate::focus::FocusExt as _;
use crate::palette::Pal;
use crate::style::{INSTANT, interrupted_label};
use crate::working::{COPY, COPY_AT, COPY_GLYPH};

/// A finished turn's tail under its reply's words (`text-part-copy-wrapper`): 8 under them
/// (lower by the prose's trimmed half-leading, and past a closing code block), 20 tall, Copy
/// then "Model · 1s", with Interrupted right after Copy on a stopped turn's and its meta
/// following on hover. On the latest finished turn (`keep_copy`) Copy stays in view and the
/// meta waits for the pointer or keyboard focus; earlier turns show the whole footer only then
/// (anomalyco/opencode#64640). It shares its hover with the words it ends (`parts::reply_hover`).
/// `sources`: it leads with the Sources chip, as its row was spaced (`RowContent::TurnFooter`).
#[allow(clippy::too_many_arguments)]
pub fn settled_tail<S: TimelineHost>(s: &S, p: &Pal, t: &Transcript, reply: Option<usize>, anchor: usize, interrupted: bool, sources: bool, keep_copy: bool) -> El {
    let sources = reply.filter(|_| sources && !interrupted).and_then(|i| sources_of(s, t, i));
    let items = reply.map_or_else(Vec::new, |i| reply_meta(s, t, i));
    let hover_id = t.messages[reply.unwrap_or(anchor)].id();
    let sealing = reply.and_then(|i| s.working_state().sealed_footer(&t.session, t.messages[i].id()));
    let button = reply.map(|i| copy_button(s, p, &t.session, t.messages[i].id(), sealing.is_none()));
    let wrapper = row()
        .key("reply-footer")
        .h(COPY)
        .mt(footer_top(t, reply, sources.is_some()))
        .gap(4.0)
        .center_y()
        .frame_motion(INSTANT);
    let footer = if interrupted {
        // The hidden Copy keeps its 20 pt slot so Interrupted stays put when a newer turn
        // takes `keep_copy` away (no jump left the moment this footer goes quiet).
        let copy = button.map(|b| {
            let b = b.ml(COPY_AT.0);
            if keep_copy { b } else { crate::style::hover_reveal(b) }
        });
        // Left-aligned copy footer: Interrupted sits beside Copy, its meta after it on hover
        // (`message-part.css:645`, `opencode#68044`).
        wrapper.w_full().children(copy).child(interrupted_tail(p, items))
    } else {
        let Some(button) = button else { return col() };
        let copy = button.ml(if sources.is_some() { 4.0 } else { COPY_AT.0 });
        let items_row = row().key("reply-footer-items").h(COPY).gap(4.0).center_y().frame_motion(INSTANT).child(copy).children((!items.is_empty()).then(|| meta_row(p, items)));
        let trailing = if keep_copy { items_row } else { crate::style::hover_reveal(items_row) };
        wrapper.children(sources.as_ref().map(|c| crate::sources_chip::chip(s, p, c))).child(trailing)
    };
    // packages/session-ui/src/timeline-next/row.tsx gates Copy on its
    // reply. A later prompt can seal this row before its last ink lands.
    let footer = if let Some(fade) = sealing {
        footer.live_opacity(fade.binding_after_fade())
    } else { footer };
    let plugin_footer = if s.message_footer_version() != 0 {
        turn_footer_info(t, reply.unwrap_or(anchor), true).map_or_else(Vec::new, |info| s.message_footer(p, &info))
    } else {
        Vec::new()
    };
    let turn_media = if !interrupted { reply.and_then(|i| render_turn_media(s, p, t, i)) } else { None };
    col()
        .w_full()
        .hover_group_shared(settled_hover(hover_id))
        .hover_group_focus()
        .hover_motion(INSTANT, INSTANT)
        .children(turn_media)
        // Under `lane`, as `turn_tail` holds it (`wrap_tail`), so sealing a run's tail into
        // this footer keeps the lane and its Copy row at rest with zero re-fade.
        .child(col().key("lane").w_full().frame_motion(INSTANT).child(footer))
        .children((!plugin_footer.is_empty()).then(|| col().key("plugin-message-footer").w_full().mt(4.0).gap(4.0).children(plugin_footer)))
}

/// The 20 pt Copy icon button: wired for press when `enabled`, inert placeholder while hidden so
/// its fade stays bound on the active lane.
pub(super) fn copy_button<S: TimelineHost>(s: &S, p: &Pal, session: &str, id: &str, enabled: bool) -> El {
    let copy_key = format!("copy-{id}");
    let button = row().key("copy").role("button").label_static(opencode_i18n::t!("ui.message.copyResponse"))
        .size(COPY, COPY).center().radius(4.0)
        .child(crate::copied::glyph(s, &copy_key, COPY_GLYPH, p.icon_muted));
    if enabled { copy_press(s, p, button, session, id, copy_key) } else { button.inert().a11y_hidden() }
}

/// The "Interrupted · Model · 3s" group on a stopped turn: Interrupted leads, snug beside Copy,
/// and the "· Model · 3s" meta reveals to its right on hover, so nothing floats in a gap left of
/// the label (`opencode#68044`). Hidden meta keeps its width, so hover never shifts the row.
pub(super) fn interrupted_tail(p: &Pal, items: Vec<(String, bool, Option<String>)>) -> El {
    let mut end = row().key("tail").h(COPY).gap(4.0).center_y().child(interrupted_label(p));
    if !items.is_empty() {
        let sep = crate::style::hover_reveal(text("\u{00b7}").key("sep-interrupted").font(META).color(p.faint));
        let meta = row().key("late-meta").h(COPY).gap(4.0).center_y().child(sep).child(meta_row(p, items));
        end = end.child(meta);
    }
    end
}

/// The footer's "Model · 1s", faint, with optional sent-time tooltip on duration (`opencode#67995`).
pub(super) fn meta_row(p: &Pal, items: Vec<(String, bool, Option<String>)>) -> El {
    let mut r = row().key("meta").h(COPY).gap(4.0).center_y().a11y_hidden();
    for (k, (label, variant, tooltip)) in items.into_iter().enumerate() {
        if k > 0 && !variant {
            r = r.child(text("\u{00b7}").key(format!("sep{k}")).font(META).color(p.faint));
        }
        let item = text(label).key(format!("item{k}")).font(META).color(p.faint);
        let item = match tooltip {
            Some(tip) => item.help(tip).help_above(),
            None => item,
        };
        r = r.child(item);
    }
    crate::style::hover_reveal(r)
}

/// Copy on `button`: it copies reply `id`'s words, as they stand when pressed, and ticks.
fn copy_press<S: TimelineHost>(s: &S, p: &Pal, button: El, session: &str, id: &str, copy_key: String) -> El {
    let done = crate::copied::is_copied(s, &copy_key);
    let label = if done { opencode_i18n::t!("ui.message.copied") } else { opencode_i18n::t!("ui.message.copyResponse") };
    let (session, id) = (session.to_owned(), id.to_owned());
    button.label_static(label).help(label).help_above().help_open(done)
        .focus_inset(p).hover(p.hover).press(p.pressed).hover_motion(INSTANT, INSTANT)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            let copied = s
                .with_transcript(&session, |t| {
                    t.messages.iter().find(|m| m.id() == id).and_then(|m| match m {
                        Message::Assistant(a) => Some(
                            a.parts
                                .iter()
                                .filter_map(|part| match part {
                                    Part::Text { text } => Some(text.as_cow()),
                                    _ => None,
                                })
                                .collect::<Vec<_>>()
                                .join("\n\n"),
                        ),
                        _ => None,
                    })
                })
                .flatten();
            if let Some(body) = copied {
                tx.copy(body);
                crate::copied::mark_copied(s, copy_key.clone(), tx);
            }
        })
}
