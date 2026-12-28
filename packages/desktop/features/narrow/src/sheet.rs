//! The narrow window's two drawers (`opencode_ui::sheet`): the titlebar's tabs and the
//! session's More, each on screen while its [`Presence`] says so.

use rune::{Cx, Drag, El, Phase, Tx};
use opencode_ui::palette::Pal;

use crate::host::NarrowHost;
use crate::machine::{MoreEvent, Presence, TabsEvent};

pub(crate) use opencode_ui::sheet::Pull;

fn dismiss_tabs_dyn(host: &mut dyn NarrowHost, tx: &mut Tx) {
    crate::tabs_drawer(host, TabsEvent::Changed { open: false }, tx);
}

fn dismiss_more_dyn(host: &mut dyn NarrowHost, tx: &mut Tx) {
    crate::more_drawer(host, MoreEvent::Close, tx);
}

fn drag_sheet(host: &mut dyn NarrowHost, key: &'static str, d: &Drag, travel: f32, dismiss: fn(&mut dyn NarrowHost, &mut Tx), tx: &mut Tx) {
    let zoom = host.zoom();
    if host.narrow_state_mut().pull.step(key, d, travel, zoom) {
        dismiss(host, tx);
    } else if d.phase == Phase::Up {
        tx.animated();
    } else {
        tx.instant();
    }
}

fn dismiss_tabs<H: NarrowHost + 'static>(s: &mut H, tx: &mut Tx) {
    dismiss_tabs_dyn(s, tx);
}

fn dismiss_more<H: NarrowHost + 'static>(s: &mut H, tx: &mut Tx) {
    dismiss_more_dyn(s, tx);
}

/// Both drawers, over the whole window (`Drawer.Portal`), while the window is narrow.
pub fn layer<H: NarrowHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    if !crate::narrow(s) {
        return Vec::new();
    }
    let n = s.narrow_state();
    let (tabs_presence, more_presence, pull) = (n.tabs_presence, n.more_presence, n.pull);
    if matches!(tabs_presence, Presence::Gone) && matches!(more_presence, Presence::Gone) {
        return Vec::new();
    }
    let win_h = cx.layout_size("zoom").map_or(800.0 / s.zoom(), |[_, h]| h);
    let mut out = Vec::new();
    for (key, presence, content, dismiss_h, dismiss_dyn) in [
        (
            crate::tabs::SHEET,
            tabs_presence,
            crate::tabs::drawer_for_height::<H> as fn(&H, &Pal, f32) -> El,
            dismiss_tabs::<H> as fn(&mut H, &mut Tx),
            dismiss_tabs_dyn as fn(&mut dyn NarrowHost, &mut Tx),
        ),
        (
            crate::session::MORE_SHEET,
            more_presence,
            crate::session::more_for_height::<H> as fn(&H, &Pal, f32) -> El,
            dismiss_more::<H> as fn(&mut H, &mut Tx),
            dismiss_more_dyn as fn(&mut dyn NarrowHost, &mut Tx),
        ),
    ] {
        let leaving = match presence {
            Presence::Gone => continue,
            Presence::Shown => false,
            Presence::Leaving { .. } => true,
        };
        let travel = cx.layout_size(key).map_or(win_h, |[_, h]| h);
        let dy = pull.offset(key);
        let mut handle = opencode_ui::sheet::handle(p);
        if cx.touch_controls() {
            handle = handle.on_drag(move |s: &mut H, d: &mut Drag, tx: &mut Tx| {
                drag_sheet(s, key, d, travel, dismiss_dyn, tx);
            });
        }
        out.extend(opencode_ui::sheet::draggable_sheet(p, key, leaving, travel, win_h, content(s, p, win_h), dismiss_h, dy, handle));
    }
    out
}
