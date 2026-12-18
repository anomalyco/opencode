//! Per-tab slot builder and memoization for [`super::tab_strip`].
//!
//! Each tab slot is memoized by `(tab_id, is_active, is_adjacent_to_active, status, title, unread,
//! drag_active)` plus its visual chrome inputs so switching Tab A -> Tab B rebuilds only the
//! affected tab slots instead of every tab in the strip.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use rune::{El, TextStyle, Tx, el, icon, row, text};
use rune_kit::shell::{TabBreak, TabDensity, TabItem, TabItemStatus};

use super::{DRAFT_PENCIL, StripCtx, TabMeta, active_flight};
use crate::App;
use crate::palette::Pal;
use crate::session_menu::Target;
use super::super::{GLIDE, UI_MED, sidebar};

/// Break elements standing between tabs (`TabStrip::breaks`), paired with their
/// `(before, length_bits)` metadata when pushed via [`super::Sections::push_break`] so per-tab
/// slot memoization knows each tab's drag-lane partition and break-adjacent separator/reach flags.
pub(crate) struct TabBreaks {
    items: Vec<TabBreak>,
    meta: Option<Vec<(usize, u32)>>,
}

impl Default for TabBreaks {
    fn default() -> Self {
        Self { items: Vec::new(), meta: Some(Vec::new()) }
    }
}

impl TabBreaks {
    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(super) fn take_meta(&mut self) -> Option<Vec<(usize, u32)>> {
        self.meta.take()
    }
}

impl FromIterator<TabBreak> for TabBreaks {
    fn from_iter<I: IntoIterator<Item = TabBreak>>(iter: I) -> Self {
        let items: Vec<TabBreak> = iter.into_iter().collect();
        let meta = items.is_empty().then(Vec::new);
        Self { items, meta }
    }
}

impl IntoIterator for TabBreaks {
    type Item = TabBreak;
    type IntoIter = std::vec::IntoIter<TabBreak>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter()
    }
}

/// Break-derived geometry and drag-lane bounds for one tab slot, matching
/// `rune_kit::shell::tab_strip::layout` (`partition_bounds`, `separator`, `reach`, and
/// horizontal `taken` width budget).
#[derive(Clone, Copy, Hash)]
pub(super) struct SlotBreaks {
    pub lane_start: usize,
    pub lane_end: usize,
    pub break_before: bool,
    pub reach_before: bool,
    pub reach_after: bool,
    pub horiz_breaks: Option<(usize, u32)>,
}

/// Precomputed break barrier table for one strip build so each tab slot resolves its exact
/// break-bounded drag lane and separator/reach flags in `slot::item`.
pub(super) struct BreakPlan {
    count: usize,
    broken: Vec<bool>,
    horiz_breaks: Option<(usize, u32)>,
}

impl BreakPlan {
    pub(super) fn new(count: usize, vertical: bool, mut meta: Vec<(usize, u32)>) -> Self {
        if meta.is_empty() {
            return Self { count, broken: Vec::new(), horiz_breaks: None };
        }
        for (before, _) in &mut meta {
            *before = (*before).min(count);
        }
        meta.sort_by_key(|&(before, _)| before);
        let mut broken = vec![false; count + 1];
        let mut total_len = 0.0f32;
        for &(before, len_bits) in &meta {
            broken[before] = true;
            total_len += f32::from_bits(len_bits);
        }
        let horiz_breaks = (!vertical).then_some((meta.len(), total_len.to_bits()));
        Self { count, broken, horiz_breaks }
    }

    pub(super) fn for_tab(&self, index: usize) -> SlotBreaks {
        if self.broken.is_empty() {
            return SlotBreaks {
                lane_start: 0,
                lane_end: self.count,
                break_before: false,
                reach_before: index > 0,
                reach_after: index + 1 < self.count,
                horiz_breaks: self.horiz_breaks,
            };
        }
        let i = index.min(self.count.saturating_sub(1));
        let lane_start = (0..=i).rfind(|&j| self.broken[j]).unwrap_or(0);
        let lane_end = ((i + 1)..self.count).find(|&j| self.broken[j]).unwrap_or(self.count);
        SlotBreaks {
            lane_start,
            lane_end,
            break_before: self.broken[i],
            reach_before: i > 0 || self.broken[0],
            reach_after: i + 1 < self.count || self.broken[self.count],
            horiz_breaks: self.horiz_breaks,
        }
    }
}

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
    has_draft: bool,
    has_status: bool,
    active_pill: bool,
    marked: bool,
    max_w: f32,
) -> El {
    let touch = session_view::style::hover_none();
    let marks_pad = sidebar::pins::slot_marks_pad(muted, has_draft);
    let end: f32 = marks_pad + if touch && has_status { 40.0 } else { 24.0 };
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
                .pin(None, Some(0.0), Some(marks_pad + 4.0), Some(0.0))
                .center_y()
                .a11y_hidden()
                .child(hidden(tail.group_opacity(1.0, 0.0))),
        );
    }
    slot
}

fn label_close_button(slot: &mut El) {
    let has_close = slot
        .children
        .iter()
        .find(|c| c.key.as_deref() == Some("pill"))
        .and_then(|p| {
            p.children
                .iter()
                .find(|c| c.key.as_deref() == Some("status"))
        })
        .and_then(|s| {
            s.children
                .iter()
                .find(|c| c.key.as_deref() == Some("close"))
        })
        .is_some_and(|c| !c.children.is_empty());
    if !has_close {
        return;
    }
    let Some(title) = slot
        .label_ref()
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
    else {
        return;
    };
    if let Some(pill) = slot
        .children
        .iter_mut()
        .find(|c| c.key.as_deref() == Some("pill"))
        && let Some(status) = pill
            .children
            .iter_mut()
            .find(|c| c.key.as_deref() == Some("status"))
        && let Some(close) = status
            .children
            .iter_mut()
            .find(|c| c.key.as_deref() == Some("close"))
        && let Some(button) = close.children.first_mut()
    {
        button.set_label(format!("{} {title}", opencode_i18n::t!("common.closeTab")));
    }
}

#[allow(clippy::too_many_arguments)]
fn decorate_slot(
    mut slot: El,
    density: TabDensity,
    vertical: bool,
    hover_none: bool,
    pal: Pal,
    mark: Option<TabItemStatus>,
    display_mark: Option<TabItemStatus>,
    muted: bool,
    has_draft: bool,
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
    label_close_button(&mut slot);
    let slot = if muted || has_draft {
        if !vertical {
            let s = if muted && density != TabDensity::IconOnly {
                sidebar::pins::marked_slot(slot, sidebar::pins::muted_mark(&pal), mark)
                    .description(sidebar::pins::row_description(mark, true, has_draft))
            } else {
                slot.description(sidebar::pins::row_description(mark, muted, has_draft))
            };
            if has_draft {
                // Horizontal tabs never steal pill width for drafts: IconOnly pins to bottom-end
                // (clear of top-end status dots; inactive IconOnly tabs have no close button).
                // On `hover_none`, `close` stays permanently visible inside `pill`, so muted tabs
                // place the badge inside the trailing `pr(22)` muted column (`end 1..13`, outside
                // `pill`) and unmuted Compact pins to `start 2..14` clear of `close`. On hover-capable
                // pointers, Compact (`9..21`) and muted Full (`10..22`) fade out on hover.
                let badge = sidebar::pins::corner_draft_badge(&pal);
                let badge = match density {
                    TabDensity::IconOnly => badge.pin(None, None, Some(2.0), Some(1.0)),
                    TabDensity::Compact | TabDensity::Full if hover_none && muted => {
                        badge.pin(None, None, Some(1.0), Some(1.0))
                    }
                    // Permanent status and close slots share the end on touch devices.
                    // Keep the draft in the opposite corner, outside both hit targets.
                    TabDensity::Compact if hover_none && display_mark.is_some() => {
                        badge.size(10.0, 10.0).pin(Some(0.0), None, None, Some(0.0))
                    }
                    TabDensity::Compact if hover_none => {
                        badge.pin(Some(2.0), None, None, Some(1.0))
                    }
                    TabDensity::Compact => badge.pin(Some(9.0), None, None, Some(1.0)).group_opacity(1.0, 0.0),
                    TabDensity::Full if muted => badge.pin(Some(10.0), None, None, Some(1.0)).group_opacity(1.0, 0.0),
                    TabDensity::Full => badge.pin(Some(10.0), None, None, Some(1.0)),
                };
                s.child(badge)
            } else {
                s
            }
        } else {
            sidebar::pins::decorate_slot_marks(slot, &pal, muted, has_draft, mark)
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
            has_draft,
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
    meta: &TabMeta<'a>,
    uid: String,
    index: usize,
    tab_index: usize,
    nav_ids: Rc<[String]>,
    hide_avatar: bool,
    label: Option<String>,
    shortcut: Option<usize>,
    slot_breaks: Option<SlotBreaks>,
    ctx: StripCtx<'a>,
) -> TabItem<'a, App> {
    let StripCtx { show_hints, sel_on, sel_mod, switching, spring, .. } = ctx;
    let draft = t.is_draft();
    let face = &meta.face;
    let target = meta.target.clone();
    let sel_key = if sel_on { format!("tab:{uid}") } else { String::new() };
    let marked = meta.marked;
    // Ordinary strips omit server badges (only previews name the server, `tab-nav.tsx:158-164`);
    // vertical strips like Customize supply an optional faint trailing `label` (`tab-nav.tsx:585`).
    let mark = meta.mark;
    let unread = mark == Some(TabItemStatus::Unread);
    let muted = meta.muted;
    let display_mark = if muted { None } else { mark };
    let is_active = ctx.active_index == Some(index);
    let panel_controls = is_active && !ctx.vertical && !s.settings_open() && !s.narrow();
    let prev_is_active = !ctx.vertical && index > 0 && ctx.active_index == Some(index - 1);
    let is_adjacent_to_active = !ctx.vertical
        && ctx.active_index.is_some_and(|a| index == a + 1 || a == index + 1);
    let prev_id = (!ctx.vertical && index > 0).then(|| nav_ids[index - 1].as_str());
    let show_badge = !draft && (!hide_avatar || (show_hints && shortcut.is_some()));
    let project_key = show_badge.then_some(face.project).flatten().map(|pr| {
        (pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str())
    });
    let fallback_name = (show_badge && face.project.is_none()).then(|| opencode_kit::path::basename(face.dir));
    let editing_field = crate::session_menu_view::field(s, p, &target, UI_MED);
    let editing = editing_field.is_some();
    let dragging = ctx.dragging_idx == Some(index);
    let drag_active = ctx.drag_active;
    let label_overlay = (!editing).then_some(label).flatten().map(|lbl| {
        let active_pill = is_active || dragging;
        let sidebar_w = match *s.gestures.sidebar_drag {
            sidebar::Resize::Dragging(from) => from,
            _ => *s.sidebar_w,
        };
        let max_w = ((sidebar_w - 16.0).max(0.0) * 0.4).max(32.0);
        (lbl, *p, strip_key.to_owned(), uid.clone(), active_pill, max_w)
    });
    // The routed session's, Settings open over it or not: Interface layout switches there.
    let active = meta.routed;
    let flight = active.then(|| active_flight(&uid));
    let heard = if draft { None } else { s.session_browser_heard(&t.server, &t.id) };
    let has_draft = meta.has_draft && !editing;
    let slot_pal = *p;
    // Bypass per-tab slot caching while inline-editing, actively dragging, or when non-empty
    // breaks were supplied without `Sections::push_break` boundary metadata. Include both the full
    // `order_ver`, this tab's underlying `App::tabs` `tab_index`, and its break-bounded
    // `SlotBreaks` partition/separator/reach geometry so removing a hidden tab or moving a group
    // break always refreshes cached slots and drag-lane bounds.
    let can_memo_slot = !editing && !drag_active && slot_breaks.is_some();
    let slot_ver = can_memo_slot.then(|| {
        let mut h = DefaultHasher::new();
        (
            (
                uid.as_str(),
                t.server.as_str(),
                is_active,
                panel_controls,
                is_adjacent_to_active,
                prev_is_active,
                mark,
                display_mark,
                muted,
                has_draft,
                unread,
            ),
            (
                face.title.as_ref(),
                drag_active,
                ctx.drag_pressed,
                marked,
                active,
                flight.as_deref(),
                heard,
            ),
            (
                strip_key,
                ctx.vertical,
                index,
                tab_index,
                ctx.count,
                ctx.viewport_bits,
                ctx.width_lock_bits,
                ctx.nav_ids_ver,
                ctx.order_ver,
                prev_id,
                slot_breaks,
            ),
            (ctx.pal_key, ctx.icons_ver, ctx.scale_bits, ctx.locale_id),
            (draft, hide_avatar, shortcut, show_hints, project_key, fallback_name),
            (switching, spring.map(|sp| (sp.duration.to_bits(), sp.bounce.to_bits()))),
            (sel_on, sel_mod, ctx.sel_active, ctx.can_tear, ctx.touch_controls, ctx.hover_none),
            label_overlay.as_ref().map(|(lbl, _, _, _, active_pill, max_w)| (lbl.as_str(), *active_pill, max_w.to_bits())),
        )
            .hash(&mut h);
        h.finish()
    });
    let av_key_opt = (!draft || (show_hints && shortcut.is_some())).then(|| format!("tab-av-{strip_key}-{uid}"));
    let mut item = TabItem::new(uid, face.title.clone()).status(display_mark).marked(marked);
    if !ctx.vertical && has_draft {
        item = item.help_detail(opencode_i18n::t!("rune.sidebar.unsentDraft"));
    }
    item = if let Some(av_key) = av_key_opt {
        let av_ver = (
            ctx.pal_key,
            ctx.icons_ver,
            ctx.scale_bits,
            (draft, hide_avatar, draft && is_active, shortcut, show_hints),
            project_key,
            fallback_name,
            heard,
        );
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
            // While you hear one of its pages, the speaker takes the avatar's 16 pt place inside
            // the pill, where the strip already lays the title out around it.
            match heard {
                Some(id) => sidebar::pins::speaker_mark(p, id).key(av_key.clone()),
                None => built.key(av_key.clone()),
            }
        });
        item.avatar(av)
    } else {
        item.icon(&DRAFT_PENCIL)
    };
    if let Some(field) = editing_field {
        item = item.editor(field);
    }
    let (count, vertical, hover_none) = (ctx.count, ctx.vertical, ctx.hover_none);
    item.decorate(move |slot, density| {
        if let Some(ver) = slot_ver {
            let slot_key = format!("t-{}", nav_ids[index]);
            // Pre-apply `aria_tab` attributes inside the memo so `built.root` matches the
            // trailing `rune_headless::tab_strip::aria_tab` pass in `tab::build` and preserves
            // Rune's `same_root_el` flattened-node reuse across unchanged tabs.
            rune::memo(slot_key.as_str(), (ver, density), move || {
                decorate_slot(
                    slot,
                    density,
                    vertical,
                    hover_none,
                    slot_pal,
                    mark,
                    display_mark,
                    muted,
                    has_draft,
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
                .controls(if panel_controls { "panel-body" } else { "" })
            })
        } else {
            decorate_slot(
                slot,
                density,
                vertical,
                hover_none,
                slot_pal,
                mark,
                display_mark,
                muted,
                has_draft,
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
            .controls(if panel_controls { "panel-body" } else { "" })
        }
    })
}