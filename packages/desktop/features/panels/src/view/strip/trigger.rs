use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_ui::focus::FocusExt;
use opencode_ui::one_line::one_line;
use opencode_ui::palette::Pal;
use opencode_ui::tab::TabExt;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Color, Drag, El, PointerPress, Tx, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use crate::drag::{choose_side_new_tab, side_tab_gesture};
use crate::host::PanelsHost;
use crate::state::{
    MouseClose, ResolvedEntry, WidthHoldEvent, close_side_tab, dismiss_side_new_tab,
    promote_preview_tab, select_side_tab,
};
use crate::{CloseButtonMode, SessionPane};

use super::super::pane::hash_icon_source;
use super::widths::{CLOSE_END, FILE_TAB_UI, TAB_SMALL, TAB_UI};
use super::{on_open_tab_menu, safe_id};

/// Copyable mouse-close width-hold parameters; `MouseClose` (and its owned `session_id`) is
/// materialized only when a close button or middle-click actually fires.
#[derive(Clone, Copy)]
pub(super) struct CloseSpec {
    pub pane_w: f32,
    pub closed_w: f32,
    pub is_last: bool,
    pub overflowing: bool,
    pub remaining: usize,
}

impl CloseSpec {
    fn into_mouse_close(self, session_id: &str) -> MouseClose {
        MouseClose {
            session_id: session_id.to_owned(),
            pane_w: self.pane_w,
            closed_w: self.closed_w,
            is_last: self.is_last,
            overflowing: self.overflowing,
            remaining: self.remaining,
            gap: 8.0,
        }
    }
}

#[inline]
fn stack_safe_key<'a>(
    buf: &'a mut [u8; 160],
    overflow: &'a mut String,
    prefix: &str,
    key: &str,
) -> &'a str {
    let len = prefix.len().saturating_add(key.len());
    if let Some(dst) = buf.get_mut(..len) {
        dst[..prefix.len()].copy_from_slice(prefix.as_bytes());
        for (d, &b) in dst[prefix.len()..].iter_mut().zip(key.as_bytes()) {
            *d = match b {
                b':' => b'-',
                b'/' => b'_',
                _ => b,
            };
        }
        if let Ok(s) = std::str::from_utf8(dst) {
            return s;
        }
    }
    overflow.clear();
    overflow.reserve(len);
    overflow.push_str(prefix);
    overflow.push_str(&safe_id(key));
    overflow.as_str()
}

fn pane_panel_key(pane: SessionPane) -> &'static str {
    match pane {
        SessionPane::Side => "pane-panel-side",
        SessionPane::Split => "pane-panel-split",
        SessionPane::Bottom => "pane-panel-bottom",
    }
}

fn tab_pill_shell(
    p: &Pal,
    pane: SessionPane,
    key: &str,
    width: f32,
    pl: f32,
    pr: f32,
    active: bool,
) -> El {
    let pill = row()
        .key(key)
        .role("tab")
        .focus_selected(active)
        .a11y_selected(active);
    let pill = if active {
        pill.controls(pane_panel_key(pane)).landmark_entry()
    } else {
        pill
    };
    pill.h(28.0)
        .w(width)
        .pl(pl)
        .pr(pr)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
}

fn wrap_tab_slot(p: &Pal, width: f32, active: bool, dragging: bool, pill: El, close: Option<El>) -> El {
    row()
        .role("none")
        .w(width)
        .h(28.0)
        .radius(6.0)
        .fill(if active { p.layer2 } else { Color::TRANSPARENT })
        .hover(if active { p.layer2 } else { p.hover })
        .hover_group_focus()
        .opacity(if dragging { 0.4 } else { 1.0 })
        .child(pill)
        .children(close.map(|btn| btn.pin(None, Some(4.0), Some(4.0), None)))
}

struct NewTabArgs<'a> {
    pane: SessionPane,
    sid: &'a Rc<str>,
    nid: &'a str,
    width: f32,
    active: bool,
    focused: bool,
    close: CloseSpec,
}

struct TabTriggerCall<'a> {
    pane: SessionPane,
    sid: &'a Rc<str>,
    entry: &'a ResolvedEntry,
    width: f32,
    active: bool,
    focused: bool,
    dragging: bool,
    close: CloseSpec,
}

mod trigger_ops {
    use std::marker::PhantomData;
    use std::rc::Rc;

    use opencode_ui::palette::Pal;
    use opencode_ui::tab::TabExt;
    use rune::{Drag, El, Tx};

    use super::{CloseSpec, close_button, on_mouse_dismiss_new_tab, on_new_tab_press};
    use crate::SessionPane;
    use crate::drag::side_new_tab_gesture;
    use crate::host::PanelsHost;

    pub(super) struct Wire<H>(PhantomData<fn(&mut H)>);

    pub(super) const fn wire<H: PanelsHost + 'static>() -> Wire<H> {
        Wire(PhantomData)
    }

    pub(super) struct NewTabWire {
        pub(super) pane: SessionPane,
        pub(super) sid: Rc<str>,
        pub(super) nid: Rc<str>,
        pub(super) shown: bool,
        pub(super) close: CloseSpec,
    }

    pub(super) trait NewTabOps: 'static {
        fn wire_pill(&self, pill: El, w: &NewTabWire) -> El;
        fn wire_slot(&self, slot: El, w: &NewTabWire) -> El;
        fn close_btn(&self, p: &Pal, key: &str, active: bool, w: &NewTabWire) -> El;
    }

    const _: Option<&dyn NewTabOps> = None;

    impl<H: PanelsHost + 'static> NewTabOps for Wire<H> {
        fn wire_pill(&self, pill: El, w: &NewTabWire) -> El {
            let (pane, shown) = (w.pane, w.shown);
            let (drag_nid, press_nid) = (w.nid.clone(), w.nid.clone());
            pill
                // Selected as the mouse button goes down, as the pane's other tabs are (Kobalte's
                // `Tabs.Trigger`); a key or a tap selects it on the press.
                .on_drag(move |s: &mut H, d: &mut Drag, tx: &mut Tx| {
                    side_new_tab_gesture(s, pane, &drag_nid, shown, d, tx)
                })
                .on_press(move |s: &mut H, tx: &mut Tx| on_new_tab_press(s, pane, &press_nid, tx))
        }

        fn wire_slot(&self, slot: El, w: &NewTabWire) -> El {
            let (pane, close, middle_nid, middle_sid) = (w.pane, w.close, w.nid.clone(), w.sid.clone());
            // A middle click closes it, as its × does (`side-region.tsx`'s `onMiddleClick`).
            slot.closable_tab(move |s: &mut H, tx: &mut Tx| {
                on_mouse_dismiss_new_tab(
                    s,
                    pane,
                    &middle_nid,
                    close.into_mouse_close(&middle_sid),
                    true,
                    tx,
                )
            })
        }

        fn close_btn(&self, p: &Pal, key: &str, active: bool, w: &NewTabWire) -> El {
            let (pane, close, close_nid, close_sid) = (w.pane, w.close, w.nid.clone(), w.sid.clone());
            close_button::<H>(
                p,
                key,
                opencode_i18n::t!("session.tab.new"),
                active,
                move |s: &mut H, tx: &mut Tx| {
                    on_mouse_dismiss_new_tab(
                        s,
                        pane,
                        &close_nid,
                        close.into_mouse_close(&close_sid),
                        !tx.focus_visible(),
                        tx,
                    )
                },
            )
        }
    }
}

#[inline(never)]
fn new_tab_trigger_inner(p: &Pal, a: NewTabArgs<'_>, ops: &dyn trigger_ops::NewTabOps) -> El {
    let wire = trigger_ops::NewTabWire {
        pane: a.pane,
        sid: a.sid.clone(),
        nid: Rc::from(a.nid),
        shown: a.active && a.focused,
        close: a.close,
    };
    let pill = with_prefixed_key("side-new-", a.nid, |k| {
        tab_pill_shell(p, a.pane, k, a.width, 10.0, CLOSE_END, a.active)
    })
    .label_static(opencode_i18n::t!("session.tab.new"));
    let pill = ops.wire_pill(pill, &wire).child(
        text(opencode_i18n::t!("session.tab.new"))
            .font(TAB_UI)
            .color(if wire.shown { p.text } else { p.muted })
            .truncate_fade()
            .shrink(),
    );
    let close = with_prefixed_key("side-new-close-", a.nid, |k| {
        ops.close_btn(p, k, a.active, &wire)
    });
    let slot = ops.wire_slot(wrap_tab_slot(p, a.width, a.active, false, pill, Some(close)), &wire);
    with_prefixed_key("side-new-slot-", a.nid, |k| slot.key(k))
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn new_tab_trigger<H: PanelsHost + 'static>(
    p: &Pal,
    pane: SessionPane,
    sid: &Rc<str>,
    nid: &str,
    width: f32,
    active: bool,
    focused: bool,
    close: CloseSpec,
) -> El {
    new_tab_trigger_inner(p, NewTabArgs { pane, sid, nid, width, active, focused, close }, &trigger_ops::wire::<H>())
}

#[inline(never)]
fn tab_trigger_inner(
    p: &Pal,
    a: TabTriggerCall<'_>,
    lead: Option<El>,
    build: &dyn Fn(&str, Option<El>) -> El,
) -> El {
    let TabTriggerCall { pane, sid, entry, width, active, focused, dragging, close } = a;
    let (mut key_buf, mut key_ov) = ([0u8; 160], String::new());
    let pill_key = stack_safe_key(&mut key_buf, &mut key_ov, "side-tab-", &entry.key);
    let (mut slot_buf, mut slot_ov) = ([0u8; 160], String::new());
    let slot_key = stack_safe_key(&mut slot_buf, &mut slot_ov, "side-tab-slot-", &entry.key);
    if dragging || lead.is_some() {
        return build(pill_key, lead).key(slot_key);
    }

    let session_id: &str = sid;
    let mut h = DefaultHasher::new();
    hash_icon_source(entry.tab.icon.as_ref(), &mut h);
    (
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_ui::scroller::device_scale().to_bits(),
            rune::text::font_epoch(),
            opencode_i18n::locale().id(),
        ),
        (
            pane as u8,
            session_id,
            width.to_bits(),
            active,
            focused,
            (
                close.pane_w.to_bits(),
                close.closed_w.to_bits(),
                close.is_last,
                close.overflowing,
                close.remaining,
            ),
        ),
        (
            entry.key.as_str(),
            entry.plugin,
            entry.tab.id.as_str(),
            entry.tab.title.as_str(),
            entry.tab.file.as_deref(),
            entry.tab.badge.as_deref(),
            (entry.tab.missing, entry.tab.pinned, entry.tab.draggable, entry.tab.closable as u8),
        ),
    )
        .hash(&mut h);
    rune::memo(slot_key, h.finish(), || build(pill_key, None))
}

/// One tab of a pane's strip (`PanelTrigger`): 28 tall, 10 in, 72 at the narrowest, the
/// selected one on `layer-02`; 13/440 labels in the muted ink, the selected one's in the base
/// ink while its pane has the keyboard; the 20 pt close button 4 from its end. A press selects
/// it as the button goes down, a drag moves it between panes, a right click opens its menu.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn tab_trigger<H: PanelsHost + 'static>(
    p: &Pal,
    pane: SessionPane,
    sid: &Rc<str>,
    entry: &ResolvedEntry,
    lead: Option<El>,
    width: f32,
    active: bool,
    focused: bool,
    dragging: bool,
    close: CloseSpec,
) -> El {
    let call = TabTriggerCall { pane, sid, entry, width, active, focused, dragging, close };
    tab_trigger_inner(p, call, lead, &|pill_key, lead| {
        build_tab_trigger::<H>(p, pane, sid, entry, lead, pill_key, width, active, focused, dragging, close)
    })
}

struct TabTriggerArgs<'a> {
    pane: SessionPane,
    entry: &'a ResolvedEntry,
    lead: Option<El>,
    pill_key: &'a str,
    width: f32,
    active: bool,
    focused: bool,
    dragging: bool,
}

struct TabTriggerHooks<'a> {
    wire_pill: &'a dyn Fn(El) -> El,
    wire_slot: &'a dyn Fn(El) -> El,
    close_btn: &'a dyn Fn(&str, bool) -> El,
}

#[allow(clippy::too_many_arguments)]
fn build_tab_trigger<H: PanelsHost + 'static>(
    p: &Pal,
    pane: SessionPane,
    sid: &Rc<str>,
    entry: &ResolvedEntry,
    lead: Option<El>,
    pill_key: &str,
    width: f32,
    active: bool,
    focused: bool,
    dragging: bool,
    close: CloseSpec,
) -> El {
    let key: Rc<str> = Rc::from(entry.key.as_str());
    let can_close = entry.tab.can_close();
    let (draggable, shown) = (!entry.tab.pinned && entry.tab.draggable, active && focused);
    let wire_pill = |pill: El| {
        let (select_key, promote_key, drag_key) = (key.clone(), key.clone(), key.clone());
        let drag_title = entry.tab.title.clone();
        pill.on_press(move |s: &mut H, tx: &mut Tx| on_tab_press(s, &select_key, tx))
            .on_double_press(move |s: &mut H| promote_preview_tab(s, &promote_key))
            .on_drag(move |s: &mut H, d: &mut Drag, tx: &mut Tx| {
                side_tab_gesture(s, &drag_key, &drag_title, draggable, shown, d, tx);
            })
    };
    let wire_slot = |slot: El| {
        let menu_key = key.clone();
        let mut slot = slot.on_secondary_press(move |s: &mut H, ev: PointerPress, tx: &mut Tx| {
            on_open_tab_menu(s, &menu_key, ev, tx)
        });
        // A middle click closes a tab that can close, on its release over the tab
        // (`panel-trigger.tsx`'s `onMiddleClick`, Desktop's `auxclick`).
        if can_close {
            let (middle_key, middle_sid) = (key.clone(), sid.clone());
            slot = slot.closable_tab(move |s: &mut H, tx: &mut Tx| {
                on_mouse_close_tab(s, pane, &middle_key, close.into_mouse_close(&middle_sid), true, tx)
            });
        }
        slot
    };
    let close_btn = |close_key: &str, always_visible: bool| {
        let (tab_key, close_sid) = (key.clone(), sid.clone());
        close_button::<H>(p, close_key, &entry.tab.title, always_visible, move |s: &mut H, tx: &mut Tx| {
            on_mouse_close_tab(s, pane, &tab_key, close.into_mouse_close(&close_sid), !tx.focus_visible(), tx)
        })
    };
    build_tab_trigger_inner(
        p,
        TabTriggerArgs { pane, entry, lead, pill_key, width, active, focused, dragging },
        &TabTriggerHooks { wire_pill: &wire_pill, wire_slot: &wire_slot, close_btn: &close_btn },
    )
}

#[inline(never)]
fn build_tab_trigger_inner(p: &Pal, args: TabTriggerArgs<'_>, hooks: &TabTriggerHooks<'_>) -> El {
    let TabTriggerArgs { pane, entry, lead, pill_key, width, active, focused, dragging } = args;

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
        pane,
        pill_key,
        width,
        if is_file { 8.0 } else { 10.0 },
        if entry.tab.can_close() { CLOSE_END } else { 10.0 },
        active,
    )
    .label(entry.tab.title.clone());
    if let Some(file) = &entry.tab.file {
        pill = pill.help(file.clone());
    }
    pill = (hooks.wire_pill)(pill);

    if let Some(label) = lead {
        // These labels start with a 16 pt icon and a 6 pt gap. When less than
        // one line-height remains for the title, keep the icon and expose the
        // full name on hover. Keep the original label mounted for its handlers.
        let compact = matches!(entry.plugin, crate::TERMINAL_PLUGIN | "btw")
            && entry.tab.can_close()
            && width < 10.0 + 16.0 + 6.0 + 20.0 + CLOSE_END;
        let lead = row().key("lead").h_full().center_y().shrink().min_w(0.0).clip_x();
        if compact {
            pill = pill.help(entry.tab.title.clone());
        }
        // Match `[data-slot="tabs-trigger"]` (`packages/ui/src/navigation/tabs/tabs.css:62,202,522-527`):
        // shrink the label with the tab and clip horizontal excess so a custom tab label never
        // paints over the close button (vertical bounds inherit from the `scroll_x()` viewport).
        pill = pill.child(if compact {
            lead.w(16.0).child(label)
        } else {
            lead.child(label.shrink().min_w(0.0))
        });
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

    let close = entry.tab.can_close().then(|| {
        let always_visible = entry.tab.closable == CloseButtonMode::Standard || active;
        let id = pill_key.strip_prefix("side-tab-").unwrap_or(&entry.key);
        with_prefixed_key("side-tab-close-", id, |k| (hooks.close_btn)(k, always_visible))
    });
    (hooks.wire_slot)(wrap_tab_slot(p, width, active, dragging, pill, close))
}

/// A tab's close button (`tabs-trigger-close-button`): 20 pt, the 16 pt small cross, shown on
/// the selected tab and on hover, 8 after the label (the tab's 6 pt gap and 2 more), as the
/// trigger wrapper's gap puts it.
fn close_button<H: PanelsHost + 'static>(
    p: &Pal,
    key: &str,
    title: &str,
    shown: bool,
    close: impl Fn(&mut H, &mut Tx) + 'static,
) -> El {
    let close_word = opencode_i18n::t!("common.closeTab");
    let btn = el().key(key).role("button").focusable(true);
    let btn = if title.is_empty() {
        btn.label_static(close_word)
    } else {
        btn.label([close_word, " ", title].concat())
    };
    btn.size(20.0, 20.0)
        .radius(4.0)
        .focus_inset(p)
        .center()
        .hover(p.hover)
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

fn step_close_width_hold(host: &mut dyn PanelsHost, pane: SessionPane, meta: MouseClose, pointer: bool) {
    let event = if pointer { WidthHoldEvent::MouseClose(meta) } else { WidthHoldEvent::Release };
    host.side_mut().width_holds[pane as usize].step(event);
}

fn on_mouse_close_tab(
    host: &mut dyn PanelsHost,
    pane: SessionPane,
    key: &str,
    meta: MouseClose,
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
    meta: MouseClose,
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
