//! OpenCode Go usage meter in the model picker's OpenCode header (`packages/app/src/usage/go-meter.tsx`,
//! `opencode#66849`), backed by the shared [`opencode_ui::go_meter`] primitives.

pub use opencode_ui::go_meter::{
    GoMeterStatus, GoRow, GoUsage, GoWindow, GoWindowKind, format_clock, format_duration, go_meter, go_rows,
};
use opencode_ui::palette::Pal;
use rune::{El, Tx};

use super::PickerHost;
use super::overlay::Guard;
use super::workspace::{HeaderMenuEvent, dispatch_header_menu};

/// The 26x8 Go meter trigger button on the OpenCode group header (`GoMeter`, `go-meter.tsx:25-50`).
pub(super) fn trigger<S: PickerHost>(
    p: &Pal,
    go: &GoUsage,
    now_ms: i64,
    open: bool,
    first_row_key: Option<String>,
) -> El {
    let mut btn = opencode_ui::go_meter::trigger::<S>(p, "go-meter-trigger", go, now_ms, open, |s: &mut S, tx: &mut Tx| {
        tx.instant();
        dispatch_header_menu(s, HeaderMenuEvent::ToggleGo, tx);
    });
    if let Some(scroll_key) = first_row_key {
        btn = btn.on_focus_change(move |s: &mut S, focused: bool, tx: &mut Tx| {
            if focused && tx.focus_visible() && Guard::MAIN_MODEL.current(s.pickers()) {
                tx.scroll_into_view_in("picker-scroll", scroll_key.clone());
            }
            tx.live_only();
        });
    }
    btn
}

/// The Go usage popover menu (`go-meter.tsx:54-81`, `go-meter.css:51-60`).
pub(super) fn popover<S: PickerHost>(p: &Pal, go: &GoUsage, now_ms: i64, view_all_active: bool) -> El {
    opencode_ui::go_meter::popover::<S>(
        p,
        "go-meter-popover",
        go,
        now_ms,
        view_all_active,
        |s: &mut S| s.pickers_mut().header_menu.hover(0),
        Guard::MAIN_MODEL.press(|s: &mut S, tx: &mut Tx| {
            tx.instant();
            s.pickers_mut().header_menu.close();
            s.picker_view_usage(tx);
        }),
    )
}
