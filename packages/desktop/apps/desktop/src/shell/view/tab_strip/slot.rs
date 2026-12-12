//! Per-tab slot builder and memoization for [`super::tab_strip`].
//!
//! Each tab slot is memoized by `(tab_id, is_active, is_adjacent_to_active, status, title, unread,
//! drag_active)` plus its visual chrome inputs so switching Tab A -> Tab B rebuilds only the
//! affected tab slots instead of every tab in the strip.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use rune::{El, TextStyle, Tx, el, icon, row, text};
use rune_kit::shell::{TabDensity, TabItem, TabItemStatus};

use super::{DRAFT_PENCIL, StripCtx, active_flight, face, status, target};
use crate::App;
use crate::palette::Pal;
use crate::session_menu::Target;
use super::super::{GLIDE, UI_MED, sidebar};

/// Faint trailing label font on a vertical tab (`tab-nav.tsx:589`, `text-[11px]`).
const TAB_LABEL_FONT: TextStyle = TextStyle::new(11.0, 400.0).lh(16.0);

/// Faint trailing label overlay on a vertical tab, matching `tab-nav.tsx:585-594,858-867`
/// (`me-7 max-w-[40%] shrink-0 truncate text-[11px] text-v2-text-text-faint`). Painted on an
/// opaque ground matching `rune_kit::shell::tab_strip::tab`'s pill so overflowing titles never
/// bleed through the label or into the idle trailing slot.
#[allow(clippy::too_many_arguments)]
fn attach_tab_label(
    slot: El,
    p: &Pal,
    strip_key: &str,
    id: &str,
    label: String,
    muted: bool,
    has_status: bool,
    active_pill: bool,
    marked: bool,
    max_w: f32,
) -> El {
    let touch = session_view::style::hover_none();
    let muted_pad = if muted { 22.0 } else { 0.0 };
    let end: f32 = muted_pad + if touch && has_status { 40.0 } else { 24.0 };
    let hidden = |e: El| e.transition(rune::Transition::none()).motion_intent(rune::MotionIntent::CUT);
    let wrap_key = format!("tab-lbl-{strip_key}-{id}");
    let wrap_ver = {
        let mut h = DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            label.as_str(),
            active_pill,
            marked,
            end.to_bits(),
            max_w.to_bits(),
        )
            .hash(&mut h);
        h.finish()
    };
    let wrap = rune::memo(wrap_key.as_str(), wrap_ver, || {
        let overlay = if active_pill {
            Some(p.pressed)
        } else if marked {
            Some(p.hover)
        } else {
            None
        };
        let mut chip = row()
            .key("tab-label")
            .h(20.0)
            .max_w(max_w)
            .pl(6.0)
            .pr(4.0)
            .center_y()
            .fill(p.bg_deep)
            .a11y_hidden();
        chip = match overlay {
            Some(over) => chip.child(
                el().key("ground")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .fill(over),
            ),
            None => chip.child(hidden(
                el().key("ground-hover")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .fill(p.hover)
                    .group_opacity(0.0, 1.0),
            )),
        };
        chip = chip.child(
            text(label)
                .key("tab-label-text")
                .font(TAB_LABEL_FONT)
                .color(p.faint)
                .shrink()
                .min_w(0.0)
                .truncate()
                .dir(rune::Direction::Auto),
        );
        row()
            .key(wrap_key.clone())
            .pin(None, Some(0.0), Some(end), Some(0.0))
            .center_y()
            .a11y_hidden()
            .child(chip)
    });
    let mut slot = slot.child(wrap);
    // Idle unhovered tabs lay out their title all the way to the pill's right padding; mask the
    // empty 20 pt close-button slot at rest so a long title cannot peek past the server label.
    if !active_pill && !has_status && !touch {
        let mut tail = el().key("tab-label-tail").size(20.0, 20.0).fill(p.bg_deep).a11y_hidden();
        if marked {
            tail = tail.child(
                el().key("ground")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .fill(p.hover),
            );
        }
        slot = slot.child(
            row()
                .key("tab-label-tail-wrap")
                .pin(None, Some(0.0), Some(muted_pad + 4.0), Some(0.0))
                .center_y()
                .a11y_hidden()
                .child(hidden(tail.group_opacity(1.0, 0.0))),
        );
    }
    slot
}

#[allow(clippy::too_many_arguments)]
fn decorate_slot(
    slot: El,
    density: TabDensity,
    bell: Option<El>,
    mark: Option<TabItemStatus>,
    display_mark: Option<TabItemStatus>,
    muted: bool,
    marked: bool,
    label_overlay: Option<(String, Pal, String, String, bool, f32)>,
    nav_ids: Rc<[String]>,
    index: usize,
    switching: bool,
    flight: Option<String>,
    spring: Option<rune::Spring>,
    sel_mod: bool,
    sel_on: bool,
    sel_key: String,
    target: Target,
) -> El {
    let slot = if let Some(bell_el) = bell {
        if density == TabDensity::IconOnly {
            slot.description(sidebar::pins::muted_description(mark))
        } else {
            sidebar::pins::marked_slot(slot, bell_el, mark)
        }
    } else {
        slot
    };
    let slot = if let Some((lbl, pal, sk, tab_id, active_pill, max_w)) = label_overlay {
        attach_tab_label(
            slot,
            &pal,
            &sk,
            &tab_id,
            lbl,
            muted,
            display_mark.is_some(),
            active_pill,
            marked,
            max_w,
        )
    } else {
        slot
    };
    // The arrows open the tab they reach as they pass it; its menu on a right-click.
    let slot = slot.on_key(move |s: &mut App, ev, _: &mut Tx| s.prefetch_navigation(&nav_ids, index, ev));
    // A layout switch flies the tab between the titlebar and the sidebar on GLIDE.
    let slot = if switching { slot.motion(GLIDE) } else { slot };
    // The active tab is the session's place in every layout: it flies into its Inbox card,
    // and back, as one element (`active_flight`), on SETTLE between the sidebar's two.
    let slot = match (flight, spring) {
        (Some(flight), Some(spring)) => slot.matched(flight).motion(spring),
        (Some(flight), None) => slot.matched(flight),
        (None, _) => slot,
    };
    let slot = if sel_mod { slot.press_on_down() } else { slot };
    if sel_on {
        slot.on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| {
            if sidebar::selection::handle_context_menu(s, &sel_key, press, tx) {
                return;
            }
            crate::session_menu::open(s, target.clone(), press, tx);
        })
    } else {
        crate::session_menu::on(slot, target)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn item<'a>(
    s: &'a App,
    p: &Pal,
    strip_key: &str,
    t: &'a crate::tabs::Tab,
    uid: String,
    index: usize,
    tab_index: usize,
    nav_ids: Rc<[String]>,
    hide_avatar: bool,
    label: Option<String>,
    shortcut: Option<usize>,
    ctx: StripCtx<'a>,
) -> TabItem<'a, App> {
    let StripCtx { show_hints, sel_on, sel_mod, switching, spring, .. } = ctx;
    let draft = t.is_draft();
    let face = face(s, t);
    let target = target(s, t);
    let sel_key = format!("tab:{uid}");
    let multi_selected = sel_on && sidebar::selection::is_selected(s, &sel_key);
    let marked = ctx.menu_on == Some(&target) || multi_selected;
    // Ordinary strips omit server badges (only previews name the server, `tab-nav.tsx:158-164`);
    // vertical strips like Customize supply an optional faint trailing `label` (`tab-nav.tsx:585`).
    let id = uid.clone();
    let mark = status(s, t);
    let unread = mark == Some(TabItemStatus::Unread);
    let muted = !draft && crate::session_menu::preferences::muted(&t.server, &t.id) && mark != Some(TabItemStatus::Busy);
    let display_mark = if muted { None } else { mark };
    let title_str = face.title.clone();
    let mut item = TabItem::new(uid, face.title).status(display_mark).marked(marked);
    let is_active = ctx.active_index == Some(index);
    let prev_is_active = !ctx.vertical && index > 0 && ctx.active_index == Some(index - 1);
    let is_adjacent_to_active = !ctx.vertical
        && ctx.active_index.is_some_and(|a| index == a + 1 || a == index + 1);
    let prev_id = (!ctx.vertical && index > 0).then(|| nav_ids[index - 1].as_str());
    let show_badge = !draft && (!hide_avatar || (show_hints && shortcut.is_some()));
    let project_key = show_badge.then_some(face.project).flatten().map(|pr| {
        (pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str())
    });
    let fallback_name = (show_badge && face.project.is_none()).then(|| opencode_kit::path::basename(face.dir));
    item = if draft && shortcut.is_none() {
        item.icon(&DRAFT_PENCIL)
    } else {
        let av_ver = (
            ctx.pal_key,
            ctx.icons_ver,
            ctx.scale_bits,
            (draft, hide_avatar, draft && is_active, shortcut, show_hints),
            project_key,
            fallback_name,
        );
        let av_key = format!("tab-av-{strip_key}-{id}");
        let av = rune::memo(av_key.as_str(), av_ver, || {
            let built = match (draft, hide_avatar) {
                (true, _) if show_hints => crate::icons::shortcut_badge(p, shortcut.unwrap_or(1)),
                (true, _) => icon(&DRAFT_PENCIL, 16.0).color(if is_active { p.icon } else { p.icon_muted }),
                // Its slot stays, empty (`[data-avatar="hidden"]`'s `visibility: hidden`, `tab-nav.css:466`),
                // unless Mod is held on a `1..=9` tab so its shortcut keycap appears in place.
                (false, true) if !(show_hints && shortcut.is_some()) => el().size(16.0, 16.0),
                (false, _) => {
                    let name = face.project.map_or_else(|| opencode_kit::path::basename(face.dir), |pr| pr.name.as_str());
                    crate::icons::tab_badge(s, p, face.project, name, shortcut, show_hints)
                }
            };
            built.key(av_key.clone())
        });
        item.avatar(av)
    };
    let editing = if let Some(field) = crate::session_menu_view::field(s, p, &target, UI_MED) {
        item = item.editor(field);
        true
    } else {
        false
    };
    let dragging = ctx.dragging_idx == Some(index);
    let drag_active = ctx.drag_active;
    let label_overlay = (!editing).then_some(label).flatten().map(|lbl| {
        let active_pill = is_active || dragging;
        let sidebar_w = match *s.gestures.sidebar_drag {
            sidebar::Resize::Dragging(from) => from,
            _ => *s.sidebar_w,
        };
        let max_w = ((sidebar_w - 16.0).max(0.0) * 0.4).max(32.0);
        (lbl, *p, strip_key.to_owned(), id.clone(), active_pill, max_w)
    });
    // The routed session's, Settings open over it or not: Interface layout switches there.
    let active = !draft && ctx.routed_session.is_some_and(|(server, root)| *server == t.server && root == t.id);
    let flight = active.then(|| active_flight(&id, s.inbox_on_shelf(&t.server, &t.id)));
    let bell = muted.then(|| sidebar::pins::muted_mark(p));
    // Bypass per-tab slot caching while inline-editing, actively dragging, or when group-break
    // partitions are present (whose private `TabBreak` boundaries alter per-tab drag `Lane` bounds).
    // Include both the full `order_ver` and this tab's underlying `App::tabs` `tab_index` so
    // removing a hidden tab always refreshes handlers capturing `order`.
    let can_memo_slot = !editing && !drag_active && ctx.breaks_len == 0;
    let slot_ver = can_memo_slot.then(|| {
        let mut h = DefaultHasher::new();
        (
            (id.as_str(), is_active, is_adjacent_to_active, prev_is_active, mark, display_mark, muted, unread),
            (title_str.as_str(), drag_active, marked, active, flight.as_deref()),
            (strip_key, ctx.vertical, index, tab_index, ctx.count, ctx.viewport_bits, ctx.width_lock_bits, ctx.nav_ids_ver, ctx.order_ver, prev_id),
            (ctx.pal_key, ctx.icons_ver, ctx.scale_bits, ctx.locale_id),
            (draft, hide_avatar, shortcut, show_hints, project_key, fallback_name),
            (switching, spring.map(|sp| (sp.duration.to_bits(), sp.bounce.to_bits()))),
            (sel_on, sel_mod, ctx.sel_active, ctx.can_tear, ctx.touch_controls, ctx.hover_none),
            label_overlay.as_ref().map(|(lbl, _, _, _, active_pill, max_w)| (lbl.as_str(), *active_pill, max_w.to_bits())),
        )
            .hash(&mut h);
        h.finish()
    });
    let count = ctx.count;
    item.decorate(move |slot, density| {
        if let Some(ver) = slot_ver {
            let slot_key = format!("t-{id}");
            // Pre-apply `aria_tab` attributes inside the memo so `built.root` matches the
            // trailing `rune_headless::tab_strip::aria_tab` pass in `tab::build` and preserves
            // Rune's `same_root_el` flattened-node reuse across unchanged tabs.
            rune::memo(slot_key.as_str(), (ver, density), move || {
                decorate_slot(
                    slot,
                    density,
                    bell,
                    mark,
                    display_mark,
                    muted,
                    marked,
                    label_overlay,
                    nav_ids,
                    index,
                    switching,
                    flight,
                    spring,
                    sel_mod,
                    sel_on,
                    sel_key,
                    target,
                )
                .position_in_set(index + 1, count)
                .focusable(true)
                .focus_selected(is_active)
                .role("tab")
            })
        } else {
            decorate_slot(
                slot,
                density,
                bell,
                mark,
                display_mark,
                muted,
                marked,
                label_overlay,
                nav_ids,
                index,
                switching,
                flight,
                spring,
                sel_mod,
                sel_on,
                sel_key,
                target,
            )
        }
    })
}