//! Single queue row rendering and drag handle (`queue-panel.tsx:194-300`).

use std::rc::Rc;

use opencode_ui::keymap::Bind;
use opencode_ui::palette::Pal;
use opencode_ui::style::{UI, UI_MED, align_baseline, bubble_font};
use rune::{El, Icon, KeyEvent, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::super::QueueHost;
use super::super::machine::Queue;
use super::super::transfer::{CardFace, Descent};
use super::reveal::{FlightOwner, RowReveals, Shown};
use super::{Preview, QueueRow, format_counts, launch_row_steer, on_edit_press, on_handle_drag, on_handle_key, row_key};

const UNDO: Icon = Icon {
    name: "outline-undo",
    view: 16.0,
    body: r#"<path d="M2 10L4.25193 7.76999C7.29213 4.7594 12.4119 5.77372 14.0747 9.71606" stroke="currentColor"/><path d="M2 6V10H6" stroke="currentColor" stroke-linecap="square"/>"#,
};
const XMARK: Icon = Icon {
    name: "outline-xmark",
    view: 16.0,
    body: r#"<path fill-rule="evenodd" clip-rule="evenodd" d="M4.99487 5.70186L7.29297 7.99995L4.99487 10.2981L5.70198 11.0052L8.00008 8.70706L10.2982 11.0052L11.0053 10.2981L8.70718 7.99995L11.0053 5.70186L10.2982 4.99475L8.00008 7.29285L5.70198 4.99475L4.99487 5.70186Z" fill="currentColor"/>"#,
};
/// The handle's width: its padding either side of two dot columns 2 apart.
const HANDLE_W: f32 = 4.0 + 2.0 + 2.0 + 2.0 + 4.0;

pub(super) struct RowState {
    busy: bool,
    parked: bool,
    editing: bool,
    changing: bool,
    lifted: bool,
    dragging: bool,
    offset: f32,
    key: String,
    card: Option<Rc<CardFace>>,
    transfer_flying: bool,
    edit_gen: u64,
    reduced_motion: bool,
    reveals: RowReveals,
    index: usize,
}

pub(super) fn row_state(host: &dyn QueueHost, session: &str, r: &QueueRow, k: usize, busy: bool) -> RowState {
    let ops = host.queue_ops().get(session);
    let key = row_key(ops, r);
    RowState {
        busy,
        parked: !busy && k == 0,
        editing: ops.and_then(|q| q.editing()) == Some(r.id.as_str()),
        changing: ops.is_some_and(Queue::busy),
        lifted: host.queue_drag().lifted(session, &r.id),
        dragging: host.queue_drag().active(session),
        offset: host.queue_drag().offset(session, k),
        card: if !host.reduced_motion() && r.card_target(ops) {
            host.queue_card().face_for(session, &key)
        } else {
            None
        },
        key,
        transfer_flying: ops.and_then(|q| q.descent_for(&r.id)).is_some_and(Descent::is_flying),
        edit_gen: ops.map_or(0, |q| q.edit_gen(&r.id)),
        reduced_motion: host.reduced_motion(),
        reveals: host.queue_reveals(),
        index: k,
    }
}

fn counts_label(r: &QueueRow) -> String {
    format_counts(r.preview.is_some(), r.quotes, r.files)
}

fn row_a11y_label(r: &QueueRow, counts: &str) -> String {
    if !r.text.is_empty() {
        return r.text.clone();
    }
    match &r.preview {
        Some(Preview::Quote { text, comment: Some(c) }) => format!("{text} {c}"),
        Some(Preview::Quote { text, comment: None }) => text.clone(),
        Some(Preview::Note { label, comment: Some(c), .. }) => format!("{label} {c}"),
        Some(Preview::Note { label, comment: None, .. }) => label.clone(),
        None => counts.to_owned(),
    }
}

fn words_body(p: &Pal, r: &QueueRow, dim: bool, counts: &str, mut container: El) -> El {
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
        Some(Preview::Quote { text: quoted, comment }) => {
            let bar = el().w(2.0).self_stretch().fill(if dim { p.border } else { p.q.border_strong });
            let q = row()
                .key("quote-preview")
                .min_w(48.0)
                .shrink()
                .gap(8.0)
                .center_y()
                .child(bar)
                .child(text(quoted.clone()).font(UI).color(if dim { p.faint } else { p.muted }).truncate().shrink().min_w(0.0));
            container = container.child(q);
            if let Some(c) = comment {
                container = container.child(text(c.clone()).key("comment").font(UI).color(color).truncate().shrink().min_w(0.0));
            }
            container
        }
        Some(Preview::Note { label, icon: icon_name, comment }) => {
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
                .child(text(label.clone()).font(UI).color(color).truncate().shrink().min_w(0.0));
            container = container.child(n);
            if let Some(c) = comment {
                container = container.child(text(c.clone()).key("comment").font(UI).color(color).truncate().shrink().min_w(0.0));
            }
            container
        }
        None => container.child(text(counts.to_owned()).key("label").font(UI).color(color).truncate_fade()),
    }
}

fn sort_motion() -> rune::Anim {
    rune::Anim::new(rune::Curve::tween(0.25, rune::Easing::cubic(0.25, 1.0, 0.5, 1.0)))
}

#[allow(clippy::too_many_arguments)]
fn icon_button<H: QueueHost + 'static>(
    p: &Pal,
    key: &str,
    label: &str,
    glyph: &'static Icon,
    side: f32,
    size: f32,
    ink_alpha: rune::live::Binding<f32>,
    f: impl Fn(&mut H, &mut Tx) + 'static,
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
        .on_press(move |s: &mut H, tx: &mut Tx| f(s, tx))
        .child(
            el()
                .key("ink")
                .transition(rune::Transition::none())
                .center()
                .inert()
                .a11y_hidden()
                .live_opacity(ink_alpha)
                .child(icon(glyph, size).color(p.icon_muted)),
        )
}

pub(super) fn queue_row<H: QueueHost + 'static>(p: &Pal, session: &str, r: &QueueRow, ids: &[String], st: RowState) -> El {
    let busy = st.busy;
    let counts = counts_label(r);
    let label = row_a11y_label(r, &counts);
    let (ss, is, from, target) = (session.to_owned(), r.id.clone(), st.key.clone(), r.steer_target_key());
    let (su, iu) = (session.to_owned(), r.id.clone());
    let (sr, ir) = (session.to_owned(), r.id.clone());
    let (se, ie) = (session.to_owned(), r.id.clone());
    let shown = match (st.parked || st.editing || opencode_ui::style::hover_none(), st.lifted) {
        (true, _) => Shown::Always,
        (false, true) => Shown::Never,
        (false, false) => Shown::OnHover,
    };
    let card = st.card.as_deref().filter(|_| ids.len() <= super::VIRTUAL_PAST);
    let flying = st.transfer_flying || card.is_some();
    let (entry, reveal) = st.reveals.resolve(
        session,
        &st.key,
        shown,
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
    let pending_key = (st.transfer_flying && !session.is_empty() && !rtl)
        .then(|| format!("pending-words-{session}-{}", r.id));
    let face = card.filter(|_| pending_key.is_none());
    let count = |owner, ink| match face {
        Some(card) if reveal.flight == owner => card.count(ink),
        _ => ink,
    };
    let carry = |owner, line: El| {
        // Land a preempted flight without replacing the line or its count on a normal landing.
        if st.editing || r.pending { return line.instant_changes(); }
        if reveal.flight != owner { return line; }
        if let Some(card) = face { return card.carry(p, line); }
        if let Some(key) = &pending_key {
            return line.matched(key.as_str()).matched_crop().matched_motion(opencode_ui::roll::SLIDE);
        }
        line
    };

    let steer_label = if busy { opencode_i18n::t!("session.queue.steer") } else { opencode_i18n::t!("session.queue.send") };
    let steer_ink = row()
        .key("ink")
        .transition(rune::Transition::none())
        .gap(2.0)
        .center_y()
        .inert()
        .a11y_hidden()
        .live_opacity(reveal.actions())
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
        .on_press(move |s: &mut H, tx: &mut Tx| {
            launch_row_steer(s, &ss, &from, &is, &target, tx);
            super::super::steer_queued(s, &ss, &is);
        })
        .child(steer_ink);
    let steer = if busy {
        let s = steer.help(opencode_i18n::t!("session.queue.steerTooltip")).help_above();
        if st.index == 0 { s.help_keys(Bind::SubmitAlternate.keycaps()) } else { s }
    } else {
        steer
    };

    let edit_ink = words_body(
        p,
        r,
        dim,
        &counts,
        row()
            .key("ink")
            .transition(rune::Transition::none())
            .shrink()
            .min_w(0.0)
            .inert()
            .a11y_hidden()
            .live_opacity(reveal.words()),
    );
    let edit_btn = row()
        .key("edit")
        .transition(rune::Transition::none())
        .role("button")
        .label(label)
        .shrink()
        .min_w(0.0)
        .radius(4.0)
        .center_y()
        .on_press(move |s: &mut H, tx: &mut Tx| on_edit_press(s, &se, &ie, tx))
        .child(edit_ink)
        .child(marker(format!("edit-{}", st.index)));
    // `queue-panel.tsx:228-230`: `cursor-progress` while the message is being sent, `cursor-text`
    // at rest, neither (the arrow) while it is open in the composer.
    let edit_btn = if r.pending {
        edit_btn.cursor(rune::Cursor::Progress)
    } else if st.editing {
        edit_btn
    } else {
        edit_btn.hover(p.hover).cursor(rune::Cursor::Text)
    };

    let has_words = !r.text.is_empty() || r.preview.is_some();
    let full_backing = if st.editing || st.lifted { p.bg_base.alpha(0.0) } else { p.bg_base };
    let full_inner = words_body(
        p,
        r,
        dim,
        &counts,
        row().key("words").transition(rune::Transition::none()).shrink().min_w(0.0),
    );
    let full_inner = count(FlightOwner::Full, full_inner);
    let full_line = carry(FlightOwner::Full, full_line_el(p, r, &counts, full_inner, full_backing));
    let mut full_launch = row()
        .key(format!("full-words-{}", st.edit_gen))
        .transition(rune::Transition::none())
        .shrink()
        .min_w(0.0)
        .center_y();
    if has_words {
        full_launch = full_launch.h_full();
    }
    let full_launch = full_launch.child(full_line);
    let full = row()
        .key(format!("full-{}", st.edit_gen))
        .transition(rune::Transition::none())
        .w_full()
        .h_full()
        .pl(2.0)
        .pr(if r.pending { 22.0 } else { 4.0 })
        .gap(8.0)
        .center_y()
        .child(el().w(HANDLE_W))
        .child(full_launch);
    let full_slot = row()
        .key("full-slot")
        .transition(rune::Transition::none())
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .inert()
        .a11y_hidden()
        .live_opacity(reveal.full())
        .child(full);

    let words_backing = if st.editing || st.lifted { p.bg_base.alpha(0.0) } else { p.bg_base };
    let edit_btn = count(FlightOwner::Words, edit_btn);
    // A card owns the whole backing. A pinned, count-sized backing would punch a
    // dark patch through the outgoing caption when the hover slot flies.
    let words_line = if face.is_some() && reveal.flight == FlightOwner::Words {
        full_line_el(p, r, &counts, edit_btn, words_backing)
    } else {
        words_line_el(p, r, &counts, edit_btn, words_backing, &reveal)
    };
    let words_line = carry(FlightOwner::Words, words_line);
    let mut words_launch = row()
        .key(format!("words-{}", st.edit_gen))
        .transition(rune::Transition::none())
        .shrink()
        .min_w(0.0)
        .center_y();
    if has_words {
        words_launch = words_launch.h_full();
    }
    let words_launch = words_launch.child(words_line);
    let mut words_slot = row()
        .key("words-slot")
        .transition(rune::Transition::none())
        .h_full()
        .shrink()
        .min_w(0.0)
        .center_y()
        .child(words_launch);
    if flying || st.lifted {
        words_slot = words_slot.inert();
    }
    let left = row()
        .key("left")
        .transition(rune::Transition::none())
        .h_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(handle::<H>(p, session, &r.id, ids, st.index, st.changing || r.pending || flying))
        .child(words_slot);

    let actions = if r.pending {
        row()
            .key("actions")
            .gap(4.0)
            .center_y()
            .inert()
            .live_opacity(reveal.actions())
            .child(rune_kit::Loader::new().size(14.0).color(p.faint).build(&opencode_ui::palette::kit(p)))
    } else {
        let mut actions = row().key("actions").gap(4.0).center_y();
        if !st.editing {
            actions = actions
                .child(steer.child(marker(format!("steer-{}", st.index))))
                .child(
                    icon_button::<H>(
                        p,
                        "undo",
                        opencode_i18n::t!("session.queue.undo"),
                        &UNDO,
                        24.0,
                        16.0,
                        reveal.actions(),
                        move |s, _| super::super::undo_queued(s, &su, &iu),
                    )
                    .child(marker(format!("undo-{}", st.index))),
                );
        }
        let actions = actions.child(
            icon_button::<H>(
                p,
                "remove",
                opencode_i18n::t!("session.queue.remove"),
                &XMARK,
                24.0,
                16.0,
                reveal.actions(),
                move |s, tx| super::super::withdraw(s, &sr, &ir, tx),
            )
            .child(marker(format!("remove-{}", st.index))),
        );
        if st.changing || st.dragging || st.lifted || flying { actions.inert() } else { actions }
    };

    let row_el = row()
        .key(st.key)
        .role("listitem")
        .w_full()
        .h(32.0)
        .mb(1.0)
        .pl(2.0)
        .pr(4.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .clip_soft(0.0)
        .motion_intent(rune::MotionIntent::COMPOSITE | rune::MotionIntent::CUT)
        .fill(if st.editing { p.hover } else { p.bg_base.alpha(0.0) })
        .transition(rune::Transition::none())
        .on_hover_change_any(move |inside, tx| {
            hover_entry.borrow_mut().set_hovered(inside);
            tx.live_only();
        })
        .chain_on_focus_within_change(move |_: &mut H, inside, tx: &mut Tx| {
            focus_entry.borrow_mut().set_focused(inside);
            tx.live_only();
        })
        .child(full_slot)
        .child(left)
        .child(actions);
    if st.lifted {
        row_el.opacity(0.6).raise().offset(0.0, st.offset).offset_motion(rune::Anim::INSTANT)
    } else {
        row_el.offset(0.0, st.offset).offset_motion(sort_motion())
    }
}

fn counts_ref_font(p: &Pal, r: &QueueRow) -> rune::TextStyle {
    if r.text.is_empty() { UI } else { bubble_font(p.dark) }
}

fn full_line_el(p: &Pal, r: &QueueRow, counts: &str, words: El, backing: rune::Color) -> El {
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

fn words_line_el(
    p: &Pal,
    r: &QueueRow,
    counts: &str,
    edit_btn: El,
    backing: rune::Color,
    reveal: &super::reveal::RowBindings,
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

fn marker(key: String) -> El {
    el().key(key).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
}

fn handle<H: QueueHost + 'static>(p: &Pal, session: &str, id: &str, ids: &[String], index: usize, disabled: bool) -> El {
    let dot = || el().size(2.0, 2.0).fill(p.q.layer4);
    let column = || col().gap(2.25).child(dot()).child(dot()).child(dot());
    let h = row()
        .key("reorder")
        .role("button")
        .label_static(opencode_i18n::t!("session.queue.reorder"))
        .padding(4.0)
        .gap(2.0)
        .child(column())
        .child(column())
        .child(marker(format!("reorder-{index}")));
    if disabled {
        return h;
    }
    let (sd, idd, idsd) = (session.to_owned(), id.to_owned(), ids.to_vec());
    let (sk, idk, idsk) = (session.to_owned(), id.to_owned(), ids.to_vec());
    // No grab cursor: Desktop forces `.cursor-grab` back to the arrow (`packages/desktop/src/renderer/styles.css:4`).
    h.focusable(true)
        .on_drag(move |s: &mut H, d: &mut rune::Drag, tx: &mut Tx| on_handle_drag(s, &sd, &idd, &idsd, d, tx))
        .on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| on_handle_key(s, &sk, &idk, &idsk, ev, tx))
}