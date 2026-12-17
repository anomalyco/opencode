//! Row layout editor modal for New navigation's `Row details -> Custom`
//! (`packages/app/src/shell/navigation/layout-editor.tsx`, `opencode#67795`).

use opencode_feature_settings::new_navigation::RowDetails;
use opencode_feature_settings::row_layout::{Lane, RowItem, RowLayout};
use opencode_i18n::t;
use opencode_kernel::{AppOverlays as _, OverlayEffect, OverlayEvent};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::popup::{self, Item, Menu, MenuButton as _};
use opencode_ui::widgets::{BODY, DialogSize, Fit, button, dialog_window, sized_modal};
use rune::{Align, Cx, El, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

use crate::App;
use crate::view::UI_SMALL;

mod drag;
mod preview;

use drag::{INTERACTION, Interaction, Zone};

pub const OVERLAY_ID: &str = "dialog.navigation_layout";
const TITLE_FONT: TextStyle = TextStyle::new(15.0, 500.0).lh(20.0);
const LANE_HEAD: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0);

pub fn open(s: &mut App, trigger: &'static str, tx: &mut Tx) {
    if !s.settings.new_navigation.enabled || super::state(s).layout_editor.is_some() {
        return;
    }
    s.kernel.slots.insert(&INTERACTION, Interaction::default());
    let initial = s.settings.new_navigation.row_layout.clone().unwrap_or_else(RowLayout::default_custom);
    super::state_mut(s).layout_editor = Some(initial);
    // The menu item disappears before the editor closes. Keep its persistent trigger instead.
    s.on_overlay_opened(OVERLAY_ID, Some(trigger.to_owned()));
    tx.instant();
}

pub fn close(s: &mut App, tx: &mut Tx) {
    s.kernel.slots.remove(&INTERACTION);
    super::state_mut(s).layout_editor = None;
    // Kernel Escape already popped the entry and returned focus. Buttons and backdrop close it here.
    for effect in s.kernel.step_overlay(OverlayEvent::Close(OVERLAY_ID)) {
        if let OverlayEffect::Dismissed { restore_focus: Some(key), .. } = effect {
            tx.focus(key, tx.focus_visible());
        }
    }
    tx.instant();
}

fn save(s: &mut App, tx: &mut Tx) {
    if !s.settings.new_navigation.enabled {
        return close(s, tx);
    }
    let Some(layout) = super::state_mut(s).layout_editor.take() else { return };
    let normalized = layout.normalize();
    s.change_settings(|x| {
        x.new_navigation.row_details = RowDetails::Custom;
        x.new_navigation.row_layout = Some(normalized);
    });
    close(s, tx);
}

fn build_item_menu(layout: &RowLayout, item: RowItem) -> Menu {
    let lane = layout.lane_of(item);
    let items = layout.lane(lane);
    let pos = items.iter().position(|&x| x == item).unwrap_or(0);
    let ordered = lane != Lane::Hidden;
    let mut menu = Menu::new(t!("navigation.layout.itemOptions", item = item.label())).align(Align::Start).min_width(180.0);
    for target in Lane::ALL {
        let lbl = match target {
            Lane::Line1 => t!("navigation.layout.moveTo.line1"),
            Lane::Line2 => t!("navigation.layout.moveTo.line2"),
            Lane::Line3 => t!("navigation.layout.moveTo.line3"),
            Lane::Hidden => t!("navigation.layout.moveTo.hidden"),
        };
        menu = menu.item(
            Item::new(format!("nle:to:{}", target.name()), lbl)
                .enabled(target != lane && !(item == RowItem::Title && target == Lane::Hidden)),
        );
    }
    if ordered {
        menu = menu
            .separator()
            .item(Item::new("nle:left", t!("navigation.layout.moveLeft")).enabled(pos > 0))
            .item(Item::new("nle:right", t!("navigation.layout.moveRight")).enabled(pos + 1 < items.len()));
    }
    if let Some(fi) = item.form_item() {
        let cur = layout.form(fi);
        menu = menu.separator();
        for &form in fi.allowed_forms() {
            menu = menu.item(Item::new(format!("nle:form:{}", form.name()), form.label()).checked(cur == form));
        }
    }
    menu
}

fn move_to(s: &mut App, tx: &mut Tx, item: RowItem, lane: Lane, before: Option<RowItem>) {
    let Some(layout) = super::state(s).layout_editor.as_ref() else { return };
    let index = before
        .and_then(|target| layout.lane(lane).iter().copied().filter(|&entry| entry != item).position(|entry| entry == target));
    let next = layout.move_item(item, lane, index);
    moved(s, tx, item, next);
}

fn moved(s: &mut App, tx: &mut Tx, item: RowItem, next: RowLayout) {
    if super::state(s).layout_editor.as_ref() == Some(&next) {
        return;
    }
    let lane = next.lane_of(item);
    super::state_mut(s).layout_editor = Some(next);
    tx.announce(t!("navigation.layout.moved", item = item.label(), lane = lane.label()), rune::LiveRegion::Polite);
}

fn apply_item_menu(s: &mut App, tx: &mut Tx, item: RowItem, picked: &str) {
    let Some(layout) = super::state(s).layout_editor.as_ref() else { return };
    if let Some(lane) = Lane::ALL.into_iter().find(|lane| picked.strip_prefix("nle:to:") == Some(lane.name())) {
        move_to(s, tx, item, lane, None);
    } else if let Some(fi) = item.form_item()
        && let Some(&form) = fi.allowed_forms().iter().find(|form| picked.strip_prefix("nle:form:") == Some(form.name()))
    {
        let next = layout.set_form(fi, form);
        super::state_mut(s).layout_editor = Some(next);
    } else if matches!(picked, "nle:left" | "nle:right") {
        let next = layout.nudge_item(item, if picked == "nle:left" { -1 } else { 1 });
        moved(s, tx, item, next);
    }
    tx.focus(format!("nle-chip-{}", item.name()), tx.focus_visible());
    tx.instant();
}

fn chip_menu(s: &App, p: &Pal, item: RowItem) -> El {
    let anchor = format!("nle-chip-{}", item.name());
    let open = s.popup.open_at(&anchor);
    el().key(anchor.clone())
        .role("button")
        .label(t!("navigation.layout.itemOptions", item = item.label()))
        .expanded(open)
        .size(20.0, 20.0)
        .center()
        .radius(4.0)
        .fill(if open { p.pressed } else { rune::Color::TRANSPARENT })
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .menu_button(anchor.clone(), move |s: &mut App, tx: &mut Tx| {
            let Some(layout) = super::state(s).layout_editor.as_ref() else { return };
            let menu = build_item_menu(layout, item);
            popup::open(s, menu, anchor.clone(), tx, move |s: &mut App, picked, tx| {
                if let Some(id) = picked {
                    apply_item_menu(s, tx, item, id);
                }
            });
        })
        .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted))
}

fn chip(s: &App, p: &Pal, layout: &RowLayout, item: RowItem, state: &Interaction) -> El {
    let grip = col()
        .gap(2.25)
        .px(2.0)
        .a11y_hidden()
        .children((0..3).map(|_| row().gap(2.0).children((0..2).map(|_| el().size(2.0, 2.0).fill(p.q.layer4)))));
    let suffix = match item {
        RowItem::Title => Some(t!("navigation.layout.required")),
        _ => item.form_item().map(|fi| layout.form(fi).label()),
    };
    let handle = row()
        .h_full()
        .min_w(0.0)
        .shrink()
        .gap(4.0)
        .center_y()
        .on_drag(move |s: &mut App, d: &mut rune::Drag, tx: &mut Tx| drag::handle(s, tx, item, d))
        .child(grip)
        .child(text(item.label()).font(LANE_HEAD).color(p.text).shrink().min_w(0.0).truncate())
        .children(suffix.map(|label| text(format!("· {label}")).font(LANE_HEAD).color(p.faint).shrink().min_w(0.0).truncate()));
    let zone = Zone::Chip(item);
    let mut chip = row()
        .key(format!("nle-item-{}", item.name()))
        .h(24.0)
        .max_w_frac(1.0)
        .pl(4.0)
        .pr(2.0)
        .gap(4.0)
        .center_y()
        .radius(6.0)
        .border(1.0, p.border)
        .border_layout()
        .fill(opencode_ui::palette::token(p.dark, "background-bg-raised").unwrap_or(p.bg_base))
        .child(handle)
        .child(chip_menu(s, p, item));
    if state.over(zone) {
        chip = chip.child(el().pin(Some(-5.0), Some(2.0), None, Some(2.0)).w(2.0).radius(1.0).fill(p.v2.border_focus).inert());
    }
    if let Some([dx, dy]) = state.offset(item) {
        chip = chip.raise().offset(dx, dy).offset_motion(rune::Anim::INSTANT).elevate(p.floating);
    } else {
        chip = chip.elevate(p.raised);
    }
    drag::watch(chip, zone)
}

fn lane_view(s: &App, p: &Pal, layout: &RowLayout, lane: Lane, state: &Interaction) -> El {
    let items = layout.lane(lane);
    let zone = Zone::Lane(lane);
    let mut well = row()
        .key(format!("nle-lane-{}", lane.name()))
        .role("group")
        .label_static(lane.label())
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(36.0)
        .padding(6.0)
        .gap(6.0)
        .flex_wrap()
        .center_y()
        .radius(8.0)
        .border_layout();
    if state.over(zone) {
        well = well.border(1.0, p.v2.border_focus).fill(p.hover);
    } else {
        well = well.border(1.0, p.border);
    }
    if lane == Lane::Hidden {
        well = well.border_dash(3.0, 3.0);
    }
    if items.is_empty() {
        let msg = if lane == Lane::Hidden { t!("navigation.layout.emptyLane") } else { t!("navigation.layout.emptyLine") };
        well = well.child(text(msg).px(6.0).font(UI_SMALL).color(p.faint).shrink().wrap());
    } else {
        well = well.children(items.iter().map(|&item| chip(s, p, layout, item, state)));
    }
    row()
        .w_full()
        .gap(12.0)
        .center_y()
        .child(text(lane.label()).w(56.0).font(LANE_HEAD).color(p.muted).wrap())
        .child(drag::watch(well, zone))
}

pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some(layout) = super::state(s).layout_editor.as_ref().filter(|_| s.settings.new_navigation.enabled) else {
        return Vec::new();
    };
    let interaction = s.kernel.slots.get(&INTERACTION);
    let close_button = el()
        .key("nle-close")
        .role("button")
        .label_static(t!("common.close"))
        .size(24.0, 24.0)
        .radius(6.0)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .focus_inset(p)
        .on_press(close)
        .child(icon(&ic::CLOSE, 16.0).color(p.icon_muted));
    let header = col()
        .w_full()
        .px(16.0)
        .pt(12.0)
        .pb(16.0)
        .gap(4.0)
        .child(
            row()
                .w_full()
                .center_y()
                .child(text(t!("navigation.layout.title")).font(TITLE_FONT).color(p.text).grow(1.0).shrink().wrap())
                .child(close_button),
        )
        .child(text(t!("navigation.layout.description")).font(BODY).color(p.muted).wrap());

    let lanes = col().w_full().gap(8.0).pb(4.0).children(Lane::ALL.map(|lane| lane_view(s, p, layout, lane, interaction)));
    let win = dialog_window(cx, s.effective_zoom());
    let size = DialogSize::Large;
    // Give up preview height before scrolling any controls. At normal text size the
    // header, four 38pt wells with gaps, and footer occupy 332pt including padding.
    let preview_height = (size.height(win[1]) - 332.0).max(160.0);
    let body = opencode_ui::scroller::scroller("nle-scroll").hidden(
        col().w_full().min_h(0.0).shrink(),
        col()
            .w_full()
            .px(16.0)
            .gap(16.0)
            .child(preview::view(s, p, layout, preview_height, size.width(win[0]) - 32.0))
            .child(lanes),
    );

    let k = &kit(p);
    let reset = (*layout != RowLayout::default_custom()).then(|| {
        button(t!("navigation.layout.reset"), ButtonVariant::Ghost)
            .icon(&ic::RESET)
            .on_press(|s: &mut App, tx: &mut Tx| {
                super::state_mut(s).layout_editor = Some(RowLayout::default_custom());
                tx.focus("nle-done", tx.focus_visible());
                tx.instant();
            })
            .build(k)
            .key("nle-reset")
    });
    let footer = row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .children(reset)
        .child(spacer())
        .child(button(t!("common.cancel"), ButtonVariant::Ghost).on_press(close).build(k).key("nle-cancel"))
        .child(button(t!("navigation.layout.done"), ButtonVariant::Contrast).on_press(save).build(k).key("nle-done"));

    let card = col()
        .key("navigation-layout-dialog")
        .role("dialog")
        .label_static(t!("navigation.layout.title"))
        .radius(12.0)
        .fill(p.bg_base)
        .elevate(p.overlay)
        .modal_tx(true, close)
        .child(header)
        .child(body)
        .child(footer);
    sized_modal("navigation-layout-modal", p, size, Fit::Content, win, card)
}
