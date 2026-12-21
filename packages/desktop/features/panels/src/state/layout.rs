//! Placement of the side panel relative to the conversation in each session.

use rune::Tx;

use super::{press_side_toggle, session_side_mut, side_open};
use crate::host::PanelsHost;
use crate::width::{side_bar_hidden, side_width};

/// Physical screen edge, independent of the language's reading direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Edge {
    Left,
    Right,
}

impl Default for Edge {
    /// Preserve the previous trailing-edge layout for conversations without a preference.
    fn default() -> Self {
        if opencode_i18n::direction() == opencode_i18n::Direction::Rtl {
            Self::Left
        } else {
            Self::Right
        }
    }
}

impl Edge {
    /// Return the other physical edge for the Swap panes command.
    pub fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

/// Only a keyboard-opened menu takes focus. A long press stays open on release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuSource {
    Hover,
    LongPress,
    Keyboard,
}

/// Read the saved panel edge for the session currently displayed by `host`.
pub fn edge(host: &dyn PanelsHost) -> Edge {
    if !host.panel_docking() { return Edge::default(); }
    host.panel_session_id()
        .and_then(|id| host.side().sessions.get(id))
        .and_then(|st| st.placement)
        .unwrap_or_default()
}

/// Whether `host` lays out the panel before the conversation in reading order.
pub fn first(host: &dyn PanelsHost) -> bool {
    edge(host) != Edge::default()
}

/// Keep space for the session-list button in `host`'s leading panel even
/// while it slides closed. A separate title bar already contains the button.
pub fn reserves_navigation(host: &dyn PanelsHost) -> bool {
    host.panel_header_window_drag() && first(host)
}

/// Offer Swap panes only when `host` displays both panes.
pub fn can_swap(host: &dyn PanelsHost) -> bool {
    !host.settings_open() && side_open(host) && host.panel_docking()
}

/// Exchange the two panes in `host` without moving keyboard focus in `tx`.
pub fn swap(host: &mut dyn PanelsHost, tx: &mut Tx) {
    if can_swap(host) {
        let target = edge(host).opposite();
        dock(host, target, tx);
    }
}

/// Dock the current panel in `host` at physical edge `target`. Use the existing
/// toggle's opening and focus behavior in `tx` when the panel was closed.
pub(crate) fn dock(host: &mut dyn PanelsHost, target: Edge, tx: &mut Tx) {
    let Some(sid) = host.panel_session_id().map(str::to_owned) else { return };
    if host.narrow() || host.settings_open() || !host.panel_docking() { return; }
    host.side_mut().menu.close();
    let open = side_open(host);
    // Keep the divider in place where the existing minimum widths allow it.
    // A compact panel's temporary width must never become the saved chat width.
    let swapped = (open && target != edge(host) && !side_bar_hidden(host))
        .then(|| side_width(host, host.side().laid_w.get()));
    let st = session_side_mut(host, &sid);
    if let Some(w) = swapped.filter(|w| *w > 0.0) { st.session_width = Some(w); }
    st.placement = Some(target);
    if open {
        tx.instant();
    } else {
        press_side_toggle(host, tx);
    }
}
