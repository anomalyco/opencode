//! `PLUGIN_TOP` overlay for plugin drag-and-drop: the drop-zone placement indicator and the
//! live-offset drag ghost.

use rune::{El, Icon, TextStyle, el, icon as rune_icon, row, text};
use session_view::palette::Elevate as _;

use super::DRAG;
use super::machine::{ActiveDrag, DragState, DropPlacement};
use crate::App;
use crate::palette::Pal;

static DRAG_GRIP_ICON: Icon = Icon {
    name: "plugin-drag-grip",
    view: 16.0,
    body: r#"<circle cx="6" cy="4.5" r="1.1" fill="currentColor"/><circle cx="10" cy="4.5" r="1.1" fill="currentColor"/><circle cx="6" cy="8" r="1.1" fill="currentColor"/><circle cx="10" cy="8" r="1.1" fill="currentColor"/><circle cx="6" cy="11.5" r="1.1" fill="currentColor"/><circle cx="10" cy="11.5" r="1.1" fill="currentColor"/>"#,
};

/// Renders the drop-zone placement indicator and subtle live-offset drag ghost in `PLUGIN_TOP`.
pub(crate) fn overlay(app: &App, p: &Pal) -> Vec<El> {
    let Some(rt) = app.kernel.slots.try_get(&DRAG) else {
        return Vec::new();
    };
    let state = rt.state.borrow();
    let DragState::Dragging(drag) = &*state else {
        return Vec::new();
    };
    let ActiveDrag { label, over_zone, .. } = drag.as_ref();
    let mut out = Vec::new();
    if let Some(z) = over_zone {
        let [rx, ry, rw, rh] = z.rect;
        let line = |y: f32| el().absolute(rx, y.max(0.0)).size(rw.max(4.0), 2.0).radius(1.0).fill(p.bg_accent);
        let indicator = match z.placement {
            DropPlacement::Before => line(ry - 1.0),
            DropPlacement::After => line(ry + rh - 1.0),
            DropPlacement::Inside => {
                el().absolute(rx, ry).size(rw.max(4.0), rh.max(4.0)).radius(6.0).fill(p.selection).border(1.5, p.bg_accent)
            }
        };
        out.push(indicator.key("plugin-dnd-indicator").inert().unmirrored().a11y_hidden());
    }

    let mut ghost = row()
        .key("plugin-dnd-ghost")
        .absolute(0.0, 0.0)
        .paint_contained_self()
        .live_offset(&rt.ghost_offset)
        .h(26.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(p.layer1.alpha(0.94))
        .elevate(p.floating)
        .inert()
        .unmirrored()
        .a11y_hidden()
        .child(rune_icon(&DRAG_GRIP_ICON, 14.0).color(p.icon_muted));
    if let Some(raw_label) = label {
        let shown: String = if raw_label.chars().count() > 28 { raw_label.chars().take(27).chain(['\u{2026}']).collect() } else { raw_label.clone() };
        ghost = ghost.child(text(shown).font(TextStyle::new(12.0, 500.0).lh(16.0)).color(p.text).single_line());
    }
    out.push(ghost);
    out
}
