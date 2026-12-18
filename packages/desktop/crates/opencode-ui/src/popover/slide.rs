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
use crate::virtual_key::format_index_key;

thread_local! {
    /// Where the open list's highlight is: one list is open at a time.
    static AT: Live<[f32; 2]> = Live::new([0.0, 0.0]);
    /// The filter the highlight last showed under, and how many it has had.
    static SHOWN: RefCell<(String, u64)> = const { RefCell::new((String::new(), 0)) };
    /// The next build lights a row the pointer moved onto.
    static JUMP: Cell<bool> = const { Cell::new(false) };
}

/// The pointer lit a row: the next build puts the highlight under it at once.
pub fn jump() {
    JUMP.set(true);
}

/// The highlight under a list's rows, `fill`, at `y` in it, for the list filtered by `query`. A
/// new query mounts a new one in place; under one query it slides.
pub fn highlight(k: &Knobs, fill: Color, look: Look, y: f32, query: &str) -> El {
    let generation = SHOWN.with_borrow_mut(|(q, n)| {
        if q != query {
            *q = query.to_owned();
            *n += 1;
        }
        *n
    });
    AT.with(|at| at.set([0.0, y]));
    let secs = k.get(&SLIDE);
    let jump = JUMP.take();
    let spring = if secs <= 0.0 || jump || crate::style::settled_software() {
        Spring::NONE
    } else {
        Spring::new(secs, 0.0)
    };
    AT.with(|at| {
        let root = match usize::try_from(generation) {
            Ok(n) => {
                let mut key_buf = [0u8; 32];
                el().key(format_index_key(b"lit-", n, &mut key_buf))
            }
            Err(_) => el().key(format!("lit-{generation}")),
        };
        root.absolute(0.0, 0.0)
            .w_full()
            .h(look.row_h)
            .px(look.inset)
            .transition(rune::Transition::none())
            .live_offset(at.smooth(spring))
            .child(el().key("lit-fill").w_full().h_full().radius(look.row_radius).fill(fill))
    })
}
