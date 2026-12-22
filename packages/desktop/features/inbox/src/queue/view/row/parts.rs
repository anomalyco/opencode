//! Non-generic queue-row face, slot, and container builders compiled once inside `inbox`.

use std::cell::RefCell;
use std::rc::Rc;

use opencode_ui::keymap::Bind;
use opencode_ui::palette::Pal;
use opencode_ui::style::{UI, UI_MED, align_baseline, bubble_font};
use opencode_ui::virtual_key::with_u64_key;
use rune::{Color, El, Icon, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::super::super::transfer::CardFace;
use super::super::reveal::{FlightOwner, RowBindings, RowRevealEntry, Shown};
use super::super::{Preview, QueueRow, fits, format_counts, ink_key};
use super::RowState;

/// The handle's width: its padding either side of two dot columns 2 apart.
const HANDLE_W: f32 = 4.0 + 2.0 + 2.0 + 2.0 + 4.0;

pub(super) fn counts_label(r: &QueueRow) -> String {
    format_counts(r.preview.is_some(), r.quotes, r.files)
}

pub(super) fn row_a11y_label(r: &QueueRow, counts: &str) -> String {
    if !r.text.is_empty() {
        return r.text.clone();
    }
    match &r.preview {
        Some(Preview::Quote {
            text,
            comment: Some(c),
        }) => format!("{text} {c}"),
        Some(Preview::Quote {
            text,
            comment: None,
        }) => text.clone(),
        Some(Preview::Note {
            label,
            comment: Some(c),
            ..
        }) => format!("{label} {c}"),
        Some(Preview::Note {
            label,
            comment: None,
            ..
        }) => label.clone(),
        None => counts.to_owned(),
    }
}

#[inline(never)]
pub(super) fn words_body(p: &Pal, r: &QueueRow, dim: bool, counts: &str, mut container: El) -> El {
    let color = if dim { p.faint } else { p.text };
    container = container.gap(8.0).center_y();
    if !r.text.is_empty() {
        return container.child(
            text(r.text.clone())
                .key("label")
                .font(bubble_font(p.dark))
                .color(color)
                .truncate_fade(),
        );
    }
    match &r.preview {
        Some(Preview::Quote {
            text: quoted,
            comment,
        }) => {
            let bar =
                el().w(2.0)
                    .self_stretch()
                    .fill(if dim { p.border } else { p.q.border_strong });
            let q = row()
                .key("quote-preview")
                .min_w(48.0)
                .shrink()
                .gap(8.0)
                .center_y()
                .child(bar)
                .child(
                    text(quoted.clone())
                        .font(UI)
                        .color(if dim { p.faint } else { p.muted })
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                );
            container = container.child(q);
            if let Some(c) = comment {
                container = container.child(
                    text(c.clone())
                        .key("comment")
                        .font(UI)
                        .color(color)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                );
            }
            container
        }
        Some(Preview::Note {
            label,
            icon: icon_name,
            comment,
        }) => {
            let glyph = match icon_name.as_deref() {
                Some("select-element") => &ic::SELECT_ELEMENT,
                _ => &ic::GLOBE,
            };
            let n = row()
                .key("note-preview")
                .min_w(0.0)
                .shrink()
                .gap(6.0)
                .center_y()
                .child(icon(glyph, 16.0).color(p.icon_muted))
                .child(
                    text(label.clone())
                        .font(UI)
                        .color(color)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                );
            container = container.child(n);
            if let Some(c) = comment {
                container = container.child(
                    text(c.clone())
                        .key("comment")
                        .font(UI)
                        .color(color)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                );
            }
            container
        }
        None => container.child(
            text(counts.to_owned())
                .key("label")
                .font(UI)
                .color(color)
                .truncate_fade(),
        ),
    }
}

fn sort_motion() -> rune::Anim {
    rune::Anim::new(rune::Curve::tween(
        0.25,
        rune::Easing::cubic(0.25, 1.0, 0.5, 1.0),
    ))
}

#[inline(never)]
pub(super) fn icon_button_face(
    p: &Pal,
    key: &str,
    label: &str,
    glyph: &'static Icon,
    side: f32,
    size: f32,
) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .size(side, side)
        .center()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .child(
            el().key("ink")
                .transition(rune::Transition::none())
                .center()
                .inert()
                .a11y_hidden()
                .child(icon(glyph, size).color(p.icon_muted)),
        )
}

pub(super) struct QueueRowPrep {
    pub ink_key: Option<String>,
    pub counts: String,
    pub label: String,
    pub hover_entry: Rc<RefCell<RowRevealEntry>>,
    pub focus_entry: Rc<RefCell<RowRevealEntry>>,
    pub reveal: RowBindings,
    pub dim: bool,
    pub flying: bool,
    pub pending_key: Option<String>,
    pub has_card: bool,
}

#[inline(never)]
pub(super) fn prepare_queue_row(
    session: &str,
    r: &QueueRow,
    ids_len: usize,
    st: &RowState,
) -> QueueRowPrep {
    let counts = counts_label(r);
    let label = row_a11y_label(r, &counts);
    let shown = match (
        st.parked || st.editing || opencode_ui::style::hover_none(),
        st.lifted,
    ) {
        (true, _) => Shown::Always,
        (false, true) => Shown::Never,
        (false, false) => Shown::OnHover,
    };
    let has_card = st.card.is_some() && fits(ids_len);
    let ink = st.ink_flying && fits(ids_len);
    let flying = ink || has_card || (st.transfer_flying && fits(ids_len));
    let (entry, reveal) = st.reveals.resolve(
        session,
        &st.key,
        if ink { Shown::Never } else { shown },
        r.pending,
        st.editing,
        flying,
        st.reduced_motion,
        st.edit_gen,
    );
    let (hover_entry, focus_entry) = (Rc::clone(&entry), entry);
    let dim = st.editing || r.pending;
    let rtl = r.text.lines().next().and_then(rune::Direction::of) == Some(rune::Direction::Rtl);
    // The queue shows a count, not a filename (packages/app/src/session/composer/queue-panel.tsx).
    // Morph the card into just that line, leaving the reorder handle and actions in the tray.
    let pending_key = (flying && st.transfer_flying && !session.is_empty() && !rtl)
        .then(|| format!("pending-words-{session}-{}", r.id));
    QueueRowPrep {
        ink_key: ink_key(&st.key, r, ids_len),
        counts,
        label,
        hover_entry,
        focus_entry,
        reveal,
        dim,
        flying,
        pending_key,
        has_card,
    }
}

fn apply_count(face: Option<&CardFace>, flight: FlightOwner, owner: FlightOwner, ink: El) -> El {
    match face {
        Some(card) if flight == owner => card.count(ink),
        _ => ink,
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_carry(
    p: &Pal,
    editing: bool,
    pending: bool,
    flight: FlightOwner,
    owner: FlightOwner,
    face: Option<&CardFace>,
    pending_key: Option<&str>,
    line: El,
) -> El {
    // Land a preempted flight without replacing the line or its count on a normal landing.
    if editing || pending {
        return line.instant_changes();
    }
    if flight != owner {
        return line;
    }
    if let Some(card) = face {
        return card.carry(p, line);
    }
    if let Some(key) = pending_key {
        return line
            .matched(key)
            .matched_crop()
            .matched_motion(opencode_ui::roll::SLIDE);
    }
    line
}

#[inline(never)]
pub(super) fn steer_button_face(
    p: &Pal,
    busy: bool,
    index: usize,
) -> El {
    let steer_label = if busy {
        opencode_i18n::t!("session.queue.steer")
    } else {
        opencode_i18n::t!("session.queue.send")
    };
    let steer_ink = row()
        .key("ink")
        .transition(rune::Transition::none())
        .gap(2.0)
        .center_y()
        .inert()
        .a11y_hidden()
        .child(icon(&ic::ARROW_UP, 16.0).color(p.icon_muted))
        .child(text(steer_label).font(UI_MED).color(p.faint));
    let steer = row()
        .key("steer")
        .role("button")
        .label(steer_label)
        .h(24.0)
        .pl(4.0)
        .pr(9.0)
        .center_y()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .child(steer_ink)
        .child(marker(format!("steer-{index}")));
    if busy {
        let s = steer
            .help(opencode_i18n::t!("session.queue.steerTooltip"))
            .help_above();
        if index == 0 {
            s.help_keys(Bind::SubmitAlternate.keycaps())
        } else {
            s
        }
    } else {
        steer
    }
}

#[inline(never)]
pub(super) fn build_full_slot(p: &Pal, r: &QueueRow, st: &RowState, prep: &QueueRowPrep) -> El {
    let face = st
        .card
        .as_deref()
        .filter(|_| prep.has_card && prep.pending_key.is_none());
    let has_words = !r.text.is_empty() || r.preview.is_some();
    let full_backing = if st.ink_flying || !prep.flying || st.editing || st.lifted {
        p.bg_base.alpha(0.0)
    } else {
        p.bg_base
    };
    let full_inner = words_body(
        p,
        r,
        prep.dim,
        &prep.counts,
        row()
            .key("words")
            .transition(rune::Transition::none())
            .shrink()
            .min_w(0.0),
    );
    let full_inner = apply_count(face, prep.reveal.flight, FlightOwner::Full, full_inner);
    let full_line = apply_carry(
        p,
        st.editing,
        r.pending,
        prep.reveal.flight,
        FlightOwner::Full,
        face,
        prep.pending_key.as_deref(),
        full_line_el(p, r, &prep.counts, full_inner, full_backing),
    );
    let mut full_launch = row()
        .key(prep.ink_key.as_deref().unwrap_or("full-words"))
        // A lifted launch ignores ancestor opacity through its subpixel tail.
        .live_opacity(prep.reveal.full())
        .inert()
        .transition(rune::Transition::none())
        .shrink()
        .min_w(0.0)
        .center_y();
    if has_words {
        full_launch = full_launch.h_full();
    }
    let full = with_u64_key("full-", st.edit_gen, |k| row().key(k))
        .transition(rune::Transition::none())
        .w_full()
        .h_full()
        .pl(2.0)
        .pr(if r.pending { 22.0 } else { 4.0 })
        .gap(8.0)
        .center_y()
        .child(el().w(HANDLE_W))
        .child(full_launch.child(full_line));
    row()
        .key("full-slot")
        .transition(rune::Transition::none())
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .inert()
        .a11y_hidden()
        .child(full)
}

#[inline(never)]
pub(super) fn build_left_column(
    p: &Pal,
    r: &QueueRow,
    st: &RowState,
    prep: &QueueRowPrep,
    handle_el: El,
    edit_btn: El,
) -> El {
    let face = st
        .card
        .as_deref()
        .filter(|_| prep.has_card && prep.pending_key.is_none());
    let has_words = !r.text.is_empty() || r.preview.is_some();
    let words_backing = if st.editing || st.lifted {
        p.bg_base.alpha(0.0)
    } else {
        p.bg_base
    };
    let edit_btn = apply_count(face, prep.reveal.flight, FlightOwner::Words, edit_btn);
    // A card owns the whole backing. A pinned, count-sized backing would punch a
    // dark patch through the outgoing caption when the hover slot flies.
    let words_line = if face.is_some() && prep.reveal.flight == FlightOwner::Words {
        full_line_el(p, r, &prep.counts, edit_btn, words_backing)
    } else {
        words_line_el(p, r, &prep.counts, edit_btn, words_backing, &prep.reveal)
    };
    let words_line = apply_carry(
        p,
        st.editing,
        r.pending,
        prep.reveal.flight,
        FlightOwner::Words,
        face,
        prep.pending_key.as_deref(),
        words_line,
    );
    let mut words_launch = with_u64_key("words-", st.edit_gen, |k| row().key(k))
        .transition(rune::Transition::none())
        .shrink()
        .min_w(0.0)
        .center_y();
    if has_words {
        words_launch = words_launch.h_full();
    }
    let mut words_slot = row()
        .key("words-slot")
        .transition(rune::Transition::none())
        .h_full()
        .shrink()
        .min_w(0.0)
        .center_y()
        .child(words_launch.child(words_line));
    if prep.flying || st.lifted {
        words_slot = words_slot.inert();
    }
    row()
        .key("left")
        .transition(rune::Transition::none())
        .h_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(handle_el)
        .child(words_slot)
}

#[inline(never)]
pub(super) fn build_pending_actions(p: &Pal) -> El {
    row()
        .key("actions")
        .gap(4.0)
        .center_y()
        .inert()
        .child(
            rune_kit::Loader::new()
                .size(14.0)
                .color(p.faint)
                .build(&opencode_ui::palette::kit(p)),
        )
}

#[inline(never)]
pub(super) fn build_actions_row(
    inert: bool,
    steer: Option<El>,
    undo: Option<El>,
    remove: El,
) -> El {
    let actions = row()
        .key("actions")
        .gap(4.0)
        .center_y()
        .children(steer)
        .children(undo)
        .child(remove);
    if inert { actions.inert() } else { actions }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn build_row_shell(
    p: &Pal,
    key: String,
    editing: bool,
    active: bool,
    hover_entry: Rc<RefCell<RowRevealEntry>>,
    full_slot: El,
    left: El,
    actions: El,
) -> El {
    let shell = row()
        .key(key)
        .role("listitem")
        .w_full()
        .h(32.0)
        .mb(1.0)
        .pl(2.0)
        .pr(4.0)
        .gap(8.0)
        .center_y()
        .radius(6.0);
    // Keep `MotionIntent::CUT` for instant mount/drop transitions; elide `.clip_soft(0.0)`
    // and `MotionIntent::COMPOSITE` on stationary rows already bounded by `queue-scroll`.
    let shell = if active {
        shell
            .clip_soft(0.0)
            .motion_intent(rune::MotionIntent::COMPOSITE | rune::MotionIntent::CUT)
    } else {
        shell.motion_intent(rune::MotionIntent::CUT)
    };
    shell
        .fill(if editing {
            p.hover
        } else {
            p.bg_base.alpha(0.0)
        })
        .transition(rune::Transition::none())
        .on_hover_change_any(move |inside, tx| {
            hover_entry.borrow_mut().set_hovered(inside);
            tx.live_only();
        })
        .child(full_slot)
        .child(left)
        .child(actions)
}

#[inline(never)]
pub(super) fn finish_row_offset(row_el: El, lifted: bool, offset: f32) -> El {
    if lifted {
        row_el
            .opacity(0.6)
            .raise()
            .offset(0.0, offset)
            .offset_motion(rune::Anim::INSTANT)
    } else {
        row_el.offset(0.0, offset).offset_motion(sort_motion())
    }
}

fn counts_ref_font(p: &Pal, r: &QueueRow) -> rune::TextStyle {
    if r.text.is_empty() {
        UI
    } else {
        bubble_font(p.dark)
    }
}

#[inline(never)]
fn full_line_el(p: &Pal, r: &QueueRow, counts: &str, words: El, backing: Color) -> El {
    let has_words = !r.text.is_empty() || r.preview.is_some();
    let mut line = row()
        .key("line")
        .transition(rune::Transition::none())
        .shrink()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .radius(4.0)
        .fill(backing);
    if has_words {
        line = line.h_full();
    }
    let line = line.child(words);
    if has_words && !counts.is_empty() {
        line.child(align_baseline(
            text(counts.to_owned()).font(UI).color(p.muted),
            counts_ref_font(p, r),
            UI,
        ))
    } else {
        line
    }
}

#[inline(never)]
fn words_line_el(
    p: &Pal,
    r: &QueueRow,
    counts: &str,
    edit_btn: El,
    backing: Color,
    reveal: &RowBindings,
) -> El {
    let has_words = !r.text.is_empty() || r.preview.is_some();
    let bg = el()
        .key("backing")
        .transition(rune::Transition::none())
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .radius(4.0)
        .inert()
        .a11y_hidden()
        .fill(backing)
        .live_opacity(reveal.words());
    let mut line = row()
        .key("line")
        .transition(rune::Transition::none())
        .shrink()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .radius(4.0)
        // The pinned backing takes over the card fill without another color spring.
        .motion(rune::Spring::NONE);
    if has_words {
        line = line.h_full();
    }
    let line = line.child(bg).child(edit_btn);
    if has_words && !counts.is_empty() {
        line.child(align_baseline(
            row()
                .key("counts")
                .transition(rune::Transition::none())
                .inert()
                .a11y_hidden()
                .live_opacity(reveal.words())
                .child(text(counts.to_owned()).font(UI).color(p.muted)),
            counts_ref_font(p, r),
            UI,
        ))
    } else {
        line
    }
}

pub(super) fn marker(key: String) -> El {
    el().key(key)
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
}

#[inline(never)]
pub(super) fn handle_face(p: &Pal, index: usize) -> El {
    let dot = || el().size(2.0, 2.0).fill(p.q.layer4);
    let column = || col().gap(2.25).child(dot()).child(dot()).child(dot());
    row()
        .key("reorder")
        .role("button")
        .label_static(opencode_i18n::t!("session.queue.reorder"))
        .padding(4.0)
        .gap(2.0)
        .child(column())
        .child(column())
        .child(marker(format!("reorder-{index}")))
}
