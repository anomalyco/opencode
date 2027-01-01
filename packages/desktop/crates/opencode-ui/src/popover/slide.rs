//! The lit row's highlight in a list: one fill under the rows that slides to the row the arrow
//! keys light, rather than jumping (Kit, t1150: "If it has the highlight around it, it should
//! animate width of movement"). It rides a live offset, so it moves even inside a surface whose
//! other changes land at once. The pointer and a new filter put it in place at once: a hover
//! that trails the pointer lights the wrong row (p169).

use std::cell::{Cell, RefCell};

use rune::{Color, El, Live, Spring, el};
use rune_knobs::Knobs;

use super::Look;
use super::motion::SLIDE;
use crate::virtual_key::with_u64_key;

rune::tls::thread_local! {
    /// Where the open list's highlight is: one list is open at a time.
    static AT: Live<[f32; 2]> = Live::new([0.0, 0.0]);
    /// The filter the highlight last showed under, and how many it has had.
    static SHOWN: RefCell<(String, u64)> = const { RefCell::new((String::new(), 0)) };
    /// The next build lights a row the pointer moved onto.
    static JUMP: Cell<bool> = const { Cell::new(false) };
    /// Whether this thread's rest hook to release `SHOWN`'s query buffer is registered.
    static REST_HOOK: Cell<bool> = const { Cell::new(false) };
}

fn clear_shown_on_rest() {
    let dropped = SHOWN
        .try_with(|cell| {
            let mut slot = cell.try_borrow_mut().ok()?;
            // Keep a live filter so an open list keeps sliding after idle rest.
            (slot.0.is_empty() && slot.0.capacity() > 0).then(|| std::mem::take(&mut slot.0))
        })
        .ok()
        .flatten();
    drop(dropped);
}

/// The pointer lit a row: the next build puts the highlight under it at once.
pub fn jump() {
    JUMP.set(true);
}

/// The highlight under a list's rows, `fill`, at `y` in it, for the list filtered by `query`. A
/// new query mounts a new one in place; under one query it slides.
pub fn highlight(k: &Knobs, fill: Color, look: Look, y: f32, query: &str) -> El {
    let (generation, register_hook) = SHOWN.with_borrow_mut(|(q, n)| {
        if q != query {
            query.clone_into(q);
            *n += 1;
            (*n, q.capacity() > 0)
        } else {
            (*n, false)
        }
    });
    if register_hook {
        REST_HOOK
            .try_with(|registered| {
                if !registered.replace(true) {
                    rune::register_thread_rest_hook(clear_shown_on_rest);
                }
            })
            .ok();
    }
    AT.with(|at| at.set([0.0, y]));
    let secs = k.get(&SLIDE);
    let jump = JUMP.take();
    let spring = if secs <= 0.0 || jump || crate::style::settled_software() {
        Spring::NONE
    } else {
        Spring::new(secs, 0.0)
    };
    AT.with(|at| {
        with_u64_key("lit-", generation, |k| el().key(k))
            .absolute(0.0, 0.0)
            .w_full()
            .h(look.row_h)
            .px(look.inset)
            .transition(rune::Transition::none())
            .live_offset(at.smooth(spring))
            .child(el().key("lit-fill").w_full().h_full().radius(look.row_radius).fill(fill))
    })
}
