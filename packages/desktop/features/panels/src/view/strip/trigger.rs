use opencode_ui::focus::FocusExt;
use opencode_ui::one_line::one_line;
use opencode_ui::palette::Pal;
use opencode_ui::tab::TabExt;
use rune::{Color, Drag, El, PointerPress, TextStyle, Tx, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use crate::drag::{choose_side_new_tab, side_new_tab_gesture, side_tab_gesture};
use crate::host::PanelsHost;
use crate::state::{
    MouseClose, ResolvedEntry, WidthHoldEvent, close_side_tab, dismiss_side_new_tab,
    promote_preview_tab, select_side_tab,
};
use crate::{CloseButtonMode, SessionPane, TERMINAL_PLUGIN};

use super::{CLOSE_END, INSTANT, TAB_SMALL, TAB_UI, on_open_tab_menu, safe_id};

/// File tab filename (`packages/gui-plugins/src/file/label.tsx:14`, `packages/ui/src/styles/theme.css:9,13,19`,
/// `packages/ui/src/navigation/tabs/tabs.css:556,561`): `13px`, `font-medium` (`--font-weight-medium: 530`),
/// `leading-[calc(var(--font-size-base)*1.5)]` (`14px * 1.5 = 21px`), `tracking-normal` (`0`), inheriting `tnum`.
const FILE_TAB_UI: TextStyle = TextStyle::new(13.0, 530.0).lh(21.0).features("\"tnum\"");

fn tab_pill_shell(p: &Pal, key: String, width: f32, pl: f32, pr: f32, active: bool) -> El {
    row()
        .key(key)
        .role("tab")
        .h(28.0)
        .w(width)
        .pl(pl)
        .pr(pr)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .hover_group()
        .fill(if active { p.layer2 } else { Color::TRANSPARENT })
        .hover(if active { p.layer2 } else { p.hover })
        .hover_motion(INSTANT, INSTANT)
}

pub(super) fn new_tab_trigger<H: PanelsHost + 'static>(
    p: &Pal,
    pane: SessionPane,
    nid: &str,
    width: f32,
    active: bool,
    focused: bool,
    close_meta: MouseClose,
) -> El {
    let middle_meta = close_meta.clone();
    let drag_nid = nid.to_owned();
    let press_nid = nid.to_owned();
    let close_nid = nid.to_owned();
    let middle_nid = nid.to_owned();
    let shown = active && focused;
    tab_pill_shell(p, format!("side-new-{nid}"), width, 10.0, 4.0, active)
        .label_static(opencode_i18n::t!("session.tab.new"))
        // Selected as the mouse button goes down, as the pane's other tabs are (Kobalte's
        // `Tabs.Trigger`); a key or a tap selects it on the press.
        .on_drag(move |s: &mut H, d: &mut Drag, tx: &mut Tx| side_new_tab_gesture(s, pane, &drag_nid, shown, d, tx))
        .on_press(move |s: &mut H, tx: &mut Tx| on_new_tab_press(s, pane, &press_nid, tx))
        .child(
            text(opencode_i18n::t!("session.tab.new"))
                .font(TAB_UI)
                .color(if active && focused { p.text } else { p.muted })
                .truncate_fade()
                .shrink(),
        )
        .child(close_button::<H>(
            p,
            format!("side-new-close-{close_nid}"),
            active,
            move |s: &mut H, tx: &mut Tx| on_mouse_dismiss_new_tab(s, pane, &close_nid, &close_meta, !tx.focus_visible(), tx),
        ))
        // A middle click closes it, as its × does (`side-region.tsx`'s `onMiddleClick`).
        .closable_tab(move |s: &mut H, tx: &mut Tx| on_mouse_dismiss_new_tab(s, pane, &middle_nid, &middle_meta, true, tx))
}

/// The width tab `entry`'s content takes unshrunk (CSS `max-content`), as `tab_trigger` lays
/// it out: 10 in, the icon and 6, the title, the badge, then 8 to the close button and 4 from the
/// end, or 10 without one. A panel's own label (`lead`) is taken as the icon and the title it shows; a
/// terminal's or browser's title stops at 160 (`TerminalTabLabel`, `browser/renderer.tsx` `max-w-40`).
pub(super) fn tab_natural(entry: &ResolvedEntry, lead: bool) -> f32 {
    let style = if !lead && entry.tab.file.is_some() { FILE_TAB_UI } else { TAB_UI };
    let title = rune::text::measure(&one_line(&entry.tab.title), &[], style, None).0.ceil();
    let body = match (lead, entry.tab.icon.as_ref()) {
        (true, _) if matches!(entry.plugin, TERMINAL_PLUGIN | "browser") => 22.0 + title.min(160.0),
        // `packages/gui-plugins/src/context/renderer.tsx:23`: `gap-2` (8 pt) between 16 pt ring and title.
        (true, _) if entry.plugin == "context" => 24.0 + title,
        (true, _) => 22.0 + title,
        (false, Some(_)) if entry.tab.file.is_some() => 16.0 + 8.0 + title,
        (false, Some(_)) => 16.0 + 6.0 + title,
        (false, None) => title,
    };
    let badge = entry
        .tab
        .badge
        .as_ref()
        .map_or(0.0, |b| 6.0 + rune::text::measure(b, &[], TAB_SMALL, None).0);
    let start = if !lead && entry.tab.file.is_some() { 8.0 } else { 10.0 };
    let end = if entry.tab.can_close() { CLOSE_END } else { 10.0 };
    start + body + badge + end
}

/// One tab of a pane's strip (`PanelTrigger`): 28 tall, 10 in, 72 at the narrowest, the
/// selected one on `layer-02`; 13/440 labels in the muted ink, the selected one's in the base
/// ink while its pane has the keyboard; the 20 pt close button 4 from its end. A press selects
/// it as the button goes down, a drag moves it between panes, a right click opens its menu.
#[allow(clippy::too_many_arguments)]
pub(super) fn tab_trigger<H: PanelsHost + 'static>(
    p: &Pal,
    pane: SessionPane,
    entry: &ResolvedEntry,
    lead: Option<El>,
    width: f32,
    active: bool,
    focused: bool,
    dragging: bool,
    close_meta: MouseClose,
) -> El {
    let middle_meta = close_meta.clone();
    let select_key = entry.key.clone();
    let promote_key = entry.key.clone();
    let menu_key = entry.key.clone();
    let close_key = entry.key.clone();
    let middle_key = entry.key.clone();
    let drag_key = entry.key.clone();
    let drag_title = entry.tab.title.clone();
    let id = safe_id(&entry.key);

    let label_color = if entry.tab.missing {
        p.faint
    } else if active && focused {
        p.text
    } else {
        p.muted
    };

    let is_file = lead.is_none() && entry.tab.file.is_some();
    let mut pill = tab_pill_shell(
        p,
        format!("side-tab-{id}"),
        width,
        if is_file { 8.0 } else { 10.0 },
        if entry.tab.can_close() { 4.0 } else { 10.0 },
        active,
    )
    .label(entry.tab.title.clone())
    .opacity(if dragging { 0.4 } else { 1.0 })
        .on_press(move |s: &mut H, tx: &mut Tx| on_tab_press(s, &select_key, tx))
        .on_double_press(move |s: &mut H| promote_preview_tab(s, &promote_key))
        .on_secondary_press(move |s: &mut H, ev: PointerPress, tx: &mut Tx| on_open_tab_menu(s, &menu_key, ev, tx));
    if let Some(file) = &entry.tab.file {
        pill = pill.help(file.clone());
    }
    // A middle click closes a tab that can close, on its release over the tab
    // (`panel-trigger.tsx`'s `onMiddleClick`, Desktop's `auxclick`).
    if entry.tab.can_close() {
        pill = pill.closable_tab(move |s: &mut H, tx: &mut Tx| on_mouse_close_tab(s, pane, &middle_key, &middle_meta, true, tx));
    }
    let (draggable, shown) = (!entry.tab.pinned && entry.tab.draggable, active && focused);
    pill = pill.on_drag(move |s: &mut H, d: &mut Drag, tx: &mut Tx| {
        side_tab_gesture(s, &drag_key, &drag_title, draggable, shown, d, tx);
    });

    if let Some(label) = lead {
        // Match `[data-slot="tabs-trigger"]` (`packages/ui/src/navigation/tabs/tabs.css:62,202,522-527`):
        // shrink the label with the tab and clip horizontal excess so a custom tab label never
        // paints over the close button (vertical bounds inherit from the `scroll_x()` viewport).
        pill = pill.child(
            row()
                .key("lead")
                .h_full()
                .center_y()
                .shrink()
                .min_w(0.0)
                .clip_x()
                .child(label.shrink().min_w(0.0)),
        );
    } else if entry.tab.file.is_some() {
        // `packages/gui-plugins/src/file/label.tsx:8-20`: `<div class="flex items-center gap-x-2 min-w-0">`
        // with 16 pt file icon (`tab-fileicon-color` / `-mono`) and `font-medium` `tracking-normal` label.
        let mut visual = row().gap(8.0).center_y().shrink().min_w(0.0);
        if let Some(glyph) = &entry.tab.icon {
            let badge = icon(glyph, 16.0).key("icon").color(label_color);
            visual = visual.child(if active {
                badge
            } else {
                el().key("icon")
                    .size(16.0, 16.0)
                    .child(badge.key("icon-color").absolute(0.0, 0.0).group_opacity(0.0, 1.0))
                    .child(
                        icon(glyph, 16.0)
                            .key("icon-mono")
                            .absolute(0.0, 0.0)
                            .icon_one_color()
                            .color(label_color)
                            .group_opacity(1.0, 0.0),
                    )
            });
        }
        visual = visual.child(
            text(one_line(&entry.tab.title).into_owned())
                .font(FILE_TAB_UI)
                .color(label_color)
                .truncate_fade()
                .shrink(),
        );
        pill = pill.child(visual);
    } else {
        if let Some(glyph) = &entry.tab.icon {
            pill = pill.child(icon(glyph, 16.0).color(if active { p.icon } else { p.icon_muted }));
        }
        pill = pill.child(
            text(one_line(&entry.tab.title).into_owned())
                .font(TAB_UI)
                .color(label_color)
                .truncate_fade()
                .shrink(),
        );
    }

    if let Some(badge) = &entry.tab.badge {
        pill = pill.child(text(badge.clone()).font(TAB_SMALL).color(p.faint));
    }

    if entry.tab.can_close() {
        let always_visible = entry.tab.closable == CloseButtonMode::Standard || active;
        pill = pill.child(close_button::<H>(
            p,
            format!("side-tab-close-{id}"),
            always_visible,
            move |s: &mut H, tx: &mut Tx| on_mouse_close_tab(s, pane, &close_key, &close_meta, !tx.focus_visible(), tx),
        ));
    }

    pill
}

/// A tab's close button (`tabs-trigger-close-button`): 20 pt, the 16 pt small cross, shown on
/// the selected tab and on hover, 8 after the label (the tab's 6 pt gap and 2 more), as the
/// trigger wrapper's gap puts it.
fn close_button<H: PanelsHost + 'static>(
    p: &Pal,
    key: String,
    shown: bool,
    close: impl Fn(&mut H, &mut Tx) + 'static,
) -> El {
    el().key(key)
        .ml(2.0)
        .role("button")
        .label_static(opencode_i18n::t!("common.closeTab"))
        .size(20.0, 20.0)
        .radius(4.0)
        .center()
        .hover(p.hover)
        .hover_motion(INSTANT, INSTANT)
        .on_press(close)
        .child(
            icon(&ic::CLOSE, 16.0)
                .color(if shown { p.icon_muted } else { Color::TRANSPARENT })
                .group_color(p.icon_muted),
        )
}

fn on_new_tab_press(host: &mut dyn PanelsHost, pane: SessionPane, nid: &str, tx: &mut Tx) {
    if host.side_mut().pane_drag.take_suppressed() {
        return tx.live_only();
    }
    choose_side_new_tab(host, pane, nid, tx);
}

fn step_close_width_hold(host: &mut dyn PanelsHost, pane: SessionPane, meta: &MouseClose, pointer: bool) {
    let event = if pointer { WidthHoldEvent::MouseClose(meta.clone()) } else { WidthHoldEvent::Release };
    host.side_mut().width_holds[pane as usize].step(event);
}

fn on_mouse_close_tab(
    host: &mut dyn PanelsHost,
    pane: SessionPane,
    key: &str,
    meta: &MouseClose,
    pointer: bool,
    tx: &mut Tx,
) {
    step_close_width_hold(host, pane, meta, pointer);
    close_side_tab(host, key, tx);
}

fn on_mouse_dismiss_new_tab(
    host: &mut dyn PanelsHost,
    pane: SessionPane,
    nid: &str,
    meta: &MouseClose,
    pointer: bool,
    tx: &mut Tx,
) {
    step_close_width_hold(host, pane, meta, pointer);
    let was_open = if pane == SessionPane::Bottom { crate::bottom_open(host) } else { crate::side_open(host) };
    dismiss_side_new_tab(host, nid);
    let is_open = if pane == SessionPane::Bottom { crate::bottom_open(host) } else { crate::side_open(host) };
    if was_open && !is_open {
        tx.animated();
        crate::state::flight::note_moved(host);
    } else {
        tx.instant();
    }
}

fn on_tab_press(host: &mut dyn PanelsHost, key: &str, tx: &mut Tx) {
    // The press already selected it, and the release that ends a drag isn't a click on
    // the tab under it: either draws nothing. A key or a tap selects it here.
    if host.side_mut().pane_drag.take_suppressed() {
        return tx.live_only();
    }
    select_side_tab(host, key, tx);
}
