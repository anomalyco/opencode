//! `ui.frame` `onLayout` (contract 1.24): reports where a frame is drawn, once per tick at most.
//!
//! Each observed frame writes its drawn rect to a `Live` (`El::drawn_rect_into`), whose change
//! wakes the window, and [`poll_impl`] runs the handlers. `El::on_layout_tx` can't do this: Rune
//! stops delivering it after a few commits in a row that only layout caused, which is what a
//! plugin that redraws from `onLayout` during a resize makes.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use opencode_plugin_runtime::ui_nodes::{LayoutHost, LayoutObserver};
use rune::live::Wake;
use rune::{El, Live, Tx};
use rune_psychoscript::{Data, Press};

use crate::App;
use crate::plugin_host::cx;

/// Moves and resizes up to this many points are rounding, not a change.
const TOLERANCE: f32 = 0.01;
/// The rect of a frame that has not been drawn yet.
const UNDRAWN: [f32; 4] = [0.0, 0.0, -1.0, -1.0];

pub(crate) static FRAME_LAYOUT: opencode_kernel::Slot<FrameLayout> = opencode_kernel::Slot::new_untracked_mut();

#[derive(Default)]
pub(crate) struct FrameLayout {
    wake: Option<Arc<Wake>>,
    frames: RefCell<Vec<Frame>>,
}

struct Frame {
    plugin: Rc<str>,
    id: String,
    drawn: Live<[f32; 4]>,
    reported: Cell<[f32; 4]>,
    on_layout: Press,
    /// Dies with the element, which holds the token in its unmount handler.
    alive: Weak<()>,
}

impl Frame {
    /// The drawn rect, when it is not the one last reported.
    fn take_change(&self) -> Option<[f32; 4]> {
        let rect = self.drawn.get();
        let same = rect.iter().zip(self.reported.get()).all(|(a, b)| (a - b).abs() <= TOLERANCE);
        if same || rect[2] < 0.0 || self.alive.strong_count() == 0 {
            return None;
        }
        self.reported.set(rect);
        Some(rect)
    }
}

impl LayoutHost for App {
    fn observe_layout(el: El, observer: LayoutObserver) -> El {
        let LayoutObserver { plugin, id, on_layout } = observer;
        let token = Rc::new(());
        let Some(drawn) = cx::with_app(|app| {
            let state = app.kernel.slots.try_untracked(&FRAME_LAYOUT)?;
            let mut frames = state.frames.borrow_mut();
            frames.retain(|f| f.alive.strong_count() > 0);
            // A redraw builds a new element: it goes on from what the last one reported.
            let (rect, reported) = frames
                .iter()
                .rfind(|f| f.id == id)
                .map_or((UNDRAWN, UNDRAWN), |f| (f.drawn.get(), f.reported.get()));
            let drawn = Live::new(rect);
            if let Some(wake) = &state.wake {
                drawn.source.subscribe(wake);
            }
            let alive = Rc::downgrade(&token);
            frames.push(Frame { plugin, id, drawn: drawn.clone(), reported: Cell::new(reported), on_layout, alive });
            Some(drawn)
        })
        .flatten() else {
            return el;
        };
        el.drawn_rect_into(&drawn).on_unmount(move |_: &mut App, tx: &mut Tx| {
            let _alive = &token;
            tx.live_only();
        })
    }
}

pub(crate) fn set_waker(app: &mut App, waker: rune::Waker) {
    app.kernel.slots.get_or_default_mut_untracked(&FRAME_LAYOUT).wake = Some(Wake::new(waker));
}

/// Whether an observed frame was drawn somewhere new since the last poll.
pub(crate) fn needs_poll(app: &App) -> bool {
    app.kernel
        .slots
        .try_untracked(&FRAME_LAYOUT)
        .and_then(|state| state.wake.as_ref())
        .is_some_and(|wake| wake.visible_pending())
}

/// Runs `onLayout` of every frame whose rect changed.
pub(in crate::plugin_host) fn poll_impl(app: &mut App, tx: &mut Tx) -> bool {
    let changed: Vec<(Press, [f32; 4])> = {
        let Some(state) = app.kernel.slots.try_untracked(&FRAME_LAYOUT) else { return false };
        // Taken before the rects are read, so a later write wakes the window again.
        if let Some(wake) = &state.wake {
            wake.take_visible();
        }
        state
            .frames
            .borrow()
            .iter()
            .filter_map(|f| f.take_change().map(|rect| (f.on_layout.clone(), rect)))
            .collect()
    };
    for (on_layout, [x, y, width, height]) in &changed {
        let number = |v: &f32| Data::Number(f64::from(*v));
        on_layout.run(
            app,
            tx,
            vec![
                ("kind", Data::String("layout".into())),
                ("x", number(x)),
                ("y", number(y)),
                ("width", number(width)),
                ("height", number(height)),
            ],
        );
    }
    !changed.is_empty()
}

/// Forgets `plugin`'s frames on stop or hot reload, so a reloaded plugin hears its first layout.
pub(in crate::plugin_host) fn clear_plugin(app: &App, plugin: &str) {
    if let Some(state) = app.kernel.slots.try_untracked(&FRAME_LAYOUT) {
        state.frames.borrow_mut().retain(|f| &*f.plugin != plugin);
    }
}
