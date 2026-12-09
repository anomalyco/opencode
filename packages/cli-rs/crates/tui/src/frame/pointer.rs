//! Clears hover once the pointer has left the window. No terminal says that it left (kitty does, in a mode OpenTUI does
//! not use): the last cell reported stays the pointer's place, and what it was over stays hovered.

use opentui::input::{Event, MouseEvent};

use crate::prelude::*;

/// A pointer that rests on a pane's bar this long has probably left across the edge. A click there still works.
const ON_BAR: Duration = Duration::from_secs(1);
/// The bottom two rows hold the footer (the session's has a blank row under it), whose tooltip takes a while to read.
const ON_BOTTOM: Duration = Duration::from_secs(5);
/// A cell no screen has.
const OUTSIDE: u16 = u16::MAX;

pub(super) fn install(tui: &Tui) {
    tui.app.on_terminal_focus(|cx, _| left(cx.app()));
    tui.app.on_mouse(bind!(tui, |tui, _, event| seen(&tui, event)));
}

/// The pointer is nowhere until its next report: every widget under it gets its leave.
fn left(app: &App) {
    app.defer(|cx| {
        // A selection drag follows the pointer's place, also outside the window.
        if !cx.app().is_selecting() {
            let (kind, modifiers) = (MouseEventKind::Moved, Modifiers::NONE);
            cx.app().dispatch(Event::Mouse(MouseEvent { kind, x: OUTSIDE, y: OUTSIDE, modifiers }));
        }
    });
}

/// The terminal reported the pointer; a widget that stops a move or a release calls this itself. Nothing hovers in a
/// window without focus: some terminals report the pointer over one, and no focus change follows when it leaves.
pub(crate) fn seen(tui: &Tui, event: &MouseEvent) {
    if event.x == OUTSIDE {
        return;
    }
    rest(tui, None);
    if matches!(event.kind, MouseEventKind::Down(_) | MouseEventKind::Drag(_)) {
        return;
    }
    if tui.tabs.blurred() {
        left(&tui.app);
    } else if tui.frame.on_bar.get() {
        rest(tui, Some(ON_BAR));
    } else if event.y + 2 >= tui.app.size().1 {
        rest(tui, Some(ON_BOTTOM));
    }
}

/// The pointer came onto a pane's bar or left it, or the bar moved under it.
pub(super) fn on_bar(tui: &Tui, over: bool) {
    tui.frame.on_bar.set(over);
    rest(tui, over.then_some(ON_BAR));
}

/// Takes the pointer as gone unless it is seen again within `wait`.
fn rest(tui: &Tui, wait: Option<Duration>) {
    let timer = wait.map(|wait| tui.app.set_timeout(wait, |cx| left(cx.app())));
    if let Some(timer) = tui.frame.resting.replace(timer) {
        tui.app.cancel_timer(timer);
    }
}
