//! Single queue row rendering and drag handle (`queue-panel.tsx:194-300`).

mod parts;

use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;

use opencode_ui::palette::Pal;
use rune::{El, Icon, KeyEvent, Tx, row};

use self::parts::{
    build_actions_row, build_full_slot, build_left_column, build_pending_actions, build_row_shell,
    finish_row_offset, handle_face, icon_button_face, marker, prepare_queue_row, steer_button_face,
    words_body,
};
use super::super::QueueHost;
use super::super::machine::Queue;
use super::super::transfer::{CardFace, Descent};
use super::reveal::{RowRevealEntry, RowReveals};
use super::{QueueRow, launch_row_steer, on_edit_press, on_handle_drag, on_handle_key, row_key};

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
    ink_flying: bool,
    transfer_flying: bool,
    edit_gen: u64,
    reduced_motion: bool,
    reveals: RowReveals,
    index: usize,
}

pub(super) fn row_state(
    host: &dyn QueueHost,
    session: &str,
    r: &QueueRow,
    k: usize,
    busy: bool,
) -> RowState {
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
        ink_flying: !host.reduced_motion() && host.queue_card().ink_flying(session, &key),
        key,
        transfer_flying: ops
            .and_then(|q| q.descent_for(&r.id))
            .is_some_and(Descent::is_flying),
        edit_gen: ops.map_or(0, |q| q.edit_gen(&r.id)),
        reduced_motion: host.reduced_motion(),
        reveals: host.queue_reveals(),
        index: k,
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn edit_button_face(
    p: &Pal,
    r: &QueueRow,
    dim: bool,
    counts: &str,
    label: String,
    index: usize,
    editing: bool,
    words_opacity: rune::live::Binding<f32>,
) -> El {
    let edit_ink = words_body(
        p,
        r,
        dim,
        counts,
        row()
            .key("ink")
            .transition(rune::Transition::none())
            .shrink()
            .min_w(0.0)
            .inert()
            .a11y_hidden()
            .live_opacity(words_opacity),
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
        .child(edit_ink)
        .child(marker(format!("edit-{index}")));
    // `queue-panel.tsx:228-230`: `cursor-progress` while the message is being sent, `cursor-text`
    // at rest, neither (the arrow) while it is open in the composer.
    if r.pending {
        edit_btn.cursor(rune::Cursor::Progress)
    } else if editing {
        edit_btn
    } else {
        edit_btn.hover(p.hover).cursor(rune::Cursor::Text)
    }
}

#[derive(Clone, Copy)]
enum RowIconAction {
    Undo,
    Remove,
}

fn run_row_icon_action(s: &mut dyn QueueHost, session: &str, id: &str, action: RowIconAction, tx: &mut Tx) {
    match action {
        RowIconAction::Undo => super::super::undo_queued(s, session, id),
        RowIconAction::Remove => super::super::withdraw(s, session, id, tx),
    }
}

struct SteerSpec {
    session: String,
    id: String,
    from: String,
    target: String,
}

struct HandleSpec<'a> {
    session: &'a str,
    id: &'a str,
    ids: &'a [String],
    index: usize,
    disabled: bool,
}

trait QueueRowOps {
    fn wire_edit(&self, el: El, session: String, id: String) -> El;
    fn handle(&self, p: &Pal, spec: HandleSpec<'_>) -> El;
    fn wire_steer(&self, el: El, spec: SteerSpec) -> El;
    fn wire_icon_action(&self, el: El, session: String, id: String, action: RowIconAction) -> El;
    fn wire_focus_within(&self, el: El, focus_entry: Rc<RefCell<RowRevealEntry>>) -> El;
}

const _: Option<&dyn QueueRowOps> = None;

impl<H: QueueHost + 'static> QueueRowOps for PhantomData<H> {
    fn wire_edit(&self, el: El, session: String, id: String) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| on_edit_press(s, &session, &id, tx))
    }

    fn handle(&self, p: &Pal, spec: HandleSpec<'_>) -> El {
        handle::<H>(p, spec.session, spec.id, spec.ids, spec.index, spec.disabled)
    }

    fn wire_steer(&self, el: El, spec: SteerSpec) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| {
            launch_row_steer(s, &spec.session, &spec.from, &spec.id, &spec.target, tx);
            super::super::steer_queued(s, &spec.session, &spec.id);
        })
    }

    fn wire_icon_action(&self, el: El, session: String, id: String, action: RowIconAction) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| run_row_icon_action(s, &session, &id, action, tx))
    }

    fn wire_focus_within(&self, el: El, focus_entry: Rc<RefCell<RowRevealEntry>>) -> El {
        el.chain_on_focus_within_change(move |_: &mut H, inside, tx: &mut Tx| {
            focus_entry.borrow_mut().set_focused(inside);
            tx.live_only();
        })
    }
}

pub(super) fn queue_row<H: QueueHost + 'static>(
    p: &Pal,
    session: &str,
    r: &QueueRow,
    ids: &[String],
    st: RowState,
) -> El {
    queue_row_inner(p, session, r, ids, st, &PhantomData::<H>)
}

#[inline(never)]
fn queue_row_inner(
    p: &Pal,
    session: &str,
    r: &QueueRow,
    ids: &[String],
    st: RowState,
    ops: &dyn QueueRowOps,
) -> El {
    let prep = prepare_queue_row(session, r, ids.len(), &st);
    let edit_btn = ops.wire_edit(
        edit_button_face(
            p,
            r,
            prep.dim,
            &prep.counts,
            prep.label.clone(),
            st.index,
            st.editing,
            prep.reveal.words(),
        ),
        session.to_owned(),
        r.id.clone(),
    );

    let full_slot = build_full_slot(p, r, &st, &prep);
    let handle_el = ops.handle(
        p,
        HandleSpec {
            session,
            id: &r.id,
            ids,
            index: st.index,
            disabled: st.changing || r.pending || prep.flying,
        },
    );
    let left = build_left_column(p, r, &st, &prep, handle_el, edit_btn);

    let actions = if r.pending {
        build_pending_actions(p)
    } else {
        let steer = (!st.editing).then(|| {
            ops.wire_steer(
                steer_button_face(p, st.busy, st.index),
                SteerSpec {
                    session: session.to_owned(),
                    id: r.id.clone(),
                    from: st.key.clone(),
                    target: r.steer_target_key(),
                },
            )
        });
        let undo = (!st.editing).then(|| {
            ops.wire_icon_action(
                icon_button_face(
                    p,
                    "undo",
                    opencode_i18n::t!("session.queue.undo"),
                    &UNDO,
                    24.0,
                    16.0,
                ),
                session.to_owned(),
                r.id.clone(),
                RowIconAction::Undo,
            )
            .child(marker(format!("undo-{}", st.index)))
        });
        let remove = ops
            .wire_icon_action(
                icon_button_face(
                    p,
                    "remove",
                    opencode_i18n::t!("session.queue.remove"),
                    &XMARK,
                    24.0,
                    16.0,
                ),
                session.to_owned(),
                r.id.clone(),
                RowIconAction::Remove,
            )
            .child(marker(format!("remove-{}", st.index)));
        build_actions_row(
            st.changing || st.dragging || st.lifted || prep.flying,
            steer,
            undo,
            remove,
        )
    };

    let active = st.editing || prep.flying || st.lifted || st.offset != 0.0;
    let row_el = ops.wire_focus_within(
        build_row_shell(
            p,
            st.key,
            st.editing,
            active,
            prep.hover_entry,
            full_slot,
            left,
            // Hide the buttons and their hit targets together. The row still
            // owns hover and focus while the long label makes room.
            actions.live_opacity(prep.reveal.actions()),
        ),
        prep.focus_entry,
    );
    finish_row_offset(row_el, st.lifted, st.offset)
}

fn handle<H: QueueHost + 'static>(
    p: &Pal,
    session: &str,
    id: &str,
    ids: &[String],
    index: usize,
    disabled: bool,
) -> El {
    let h = handle_face(p, index);
    if disabled {
        return h;
    }
    let (sd, idd, idsd) = (session.to_owned(), id.to_owned(), ids.to_vec());
    let (sk, idk, idsk) = (session.to_owned(), id.to_owned(), ids.to_vec());
    // No grab cursor: Desktop forces `.cursor-grab` back to the arrow (`packages/desktop/src/renderer/styles.css:4`).
    h.focusable(true)
        .on_drag(move |s: &mut H, d: &mut rune::Drag, tx: &mut Tx| {
            on_handle_drag(s, &sd, &idd, &idsd, d, tx);
        })
        .on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| {
            on_handle_key(s, &sk, &idk, &idsk, ev, tx)
        })
}
