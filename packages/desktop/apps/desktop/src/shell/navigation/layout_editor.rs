//! Row layout editor modal for New navigation's `Row details -> Custom`
//! (`packages/app/src/shell/navigation/layout-editor.tsx`, `opencode#67795`).

use opencode_feature_settings::new_navigation::RowDetails;
use opencode_feature_settings::row_layout::{FormItem, ItemForm, Lane, RowItem, RowLayout};
use opencode_i18n::{plural, t};
use opencode_ui::focus::FocusExt;
use opencode_kernel::AppOverlays as _;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::{self, Item, Menu, MenuButton as _};
use opencode_ui::widgets::{BODY, DialogSize, Fit, button, dialog_window, sized_modal};
use rune::{Align, Color, Cx, El, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

use crate::App;
use crate::view::{UI, UI_MED, UI_SMALL};

pub const OVERLAY_ID: &str = "dialog.navigation_layout";
const TITLE_FONT: TextStyle = TextStyle::new(15.0, 500.0).lh(20.0);
const LANE_HEAD: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0);
const SUB_META: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0);

pub fn open(s: &mut App, tx: &mut Tx) {
    let initial = s.settings.new_navigation.row_layout.clone().unwrap_or_else(RowLayout::default_custom);
    super::state_mut(s).layout_editor = Some(initial);
    s.on_overlay_opened(OVERLAY_ID, None);
    tx.instant();
}

pub fn close(s: &mut App, tx: &mut Tx) {
    super::state_mut(s).layout_editor = None;
    s.on_overlay_closed(OVERLAY_ID);
    tx.instant();
}

fn save(s: &mut App, tx: &mut Tx) {
    let Some(layout) = super::state_mut(s).layout_editor.take() else { return };
    let normalized = layout.normalize();
    s.change_settings(|x| {
        x.new_navigation.row_details = RowDetails::Custom;
        x.new_navigation.row_layout = Some(normalized);
    });
    s.on_overlay_closed(OVERLAY_ID);
    tx.instant();
}

struct SampleRow<'a> {
    key: &'static str,
    title: &'a str,
    branch: &'a str,
    server: Option<&'a str>,
    age: &'a str,
    subagents: usize,
    dot: Option<Color>,
}

fn sample_item_el(s: &App, p: &Pal, item: RowItem, layout: &RowLayout, sample: &SampleRow<'_>) -> Option<El> {
    match item {
        // Match `packages/app/src/shell/navigation/layout-editor.tsx` preview rows (`directory: "/opencode"`).
        RowItem::Title => Some(text(sample.title.to_owned()).font(UI_MED).color(p.text).grow(1.0).shrink().min_w(0.0).truncate()),
        RowItem::Time => Some(text(sample.age.to_owned()).font(SUB_META).color(p.faint)),
        RowItem::ProjectName => match layout.form(FormItem::ProjectName) {
            ItemForm::Icon => Some(el().key("avatar").size(16.0, 16.0).center().child(crate::icons::badge(s, p, None, "opencode"))),
            ItemForm::Name => Some(
                row()
                    .gap(4.0)
                    .center_y()
                    .child(el().key("avatar").size(16.0, 16.0).center().child(crate::icons::badge(s, p, None, "opencode")))
                    .child(text("opencode".to_owned()).font(SUB_META).color(p.faint).truncate()),
            ),
            ItemForm::Text => Some(text("opencode".to_owned()).font(SUB_META).color(p.faint).truncate()),
        },
        RowItem::Branch => {
            let mut r = row().gap(3.0).center_y().child(icon(&ic::BRANCH, 12.0).color(p.icon_muted));
            if layout.form(FormItem::Branch) == ItemForm::Name {
                r = r.child(text(sample.branch.to_owned()).font(SUB_META).color(p.faint).truncate());
            }
            Some(r)
        }
        RowItem::Worktree => {
            let mut r = row().gap(3.0).center_y().child(icon(&ic::OUTLINE_WORKTREE, 12.0).color(p.icon_muted));
            if layout.form(FormItem::Worktree) == ItemForm::Name {
                r = r.child(text("opencode-sidebar".to_owned()).font(SUB_META).color(p.faint).truncate());
            }
            Some(r)
        }
        RowItem::Server => {
            let name = sample.server?;
            let mut r = row().gap(3.0).center_y().child(icon(&ic::SERVER, 12.0).color(p.icon_muted));
            if layout.form(FormItem::Server) == ItemForm::Name {
                r = r.child(text(name.to_owned()).font(SUB_META).color(p.faint).truncate());
            }
            Some(r)
        }
        RowItem::Subagents => (sample.subagents > 0).then(|| text(plural!("navigation.running", sample.subagents)).font(SUB_META).color(p.faint)),
    }
}

fn preview_row(s: &App, p: &Pal, layout: &RowLayout, sample: &SampleRow<'_>) -> El {
    let mut c = col().key(sample.key).w_full().px(8.0).py(5.0).gap(2.0).radius(6.0);
    for (idx, lane) in [&layout.line1, &layout.line2, &layout.line3].into_iter().enumerate() {
        if lane.is_empty() {
            continue;
        }
        let mut line = row().w_full().gap(6.0).center_y();
        if idx == 0
            && let Some(col) = sample.dot
        {
            line = line.child(el().size(6.0, 6.0).radius(3.0).fill(col));
        }
        for &item in lane {
            if let Some(node) = sample_item_el(s, p, item, layout, sample) {
                line = line.child(node);
            }
        }
        c = c.child(line);
    }
    c
}

fn build_item_menu(layout: &RowLayout, item: RowItem) -> Menu {
    let lane = layout.lane_of(item);
    let items = layout.lane(lane);
    let pos = items.iter().position(|&x| x == item).unwrap_or(0);
    let ordered = lane != Lane::Hidden;
    let mut menu = Menu::new(t!("navigation.layout.itemOptions", item = item.label()))
        .align(Align::Start)
        .min_width(176.0)
        .item(Item::new("nle:left", t!("navigation.layout.moveLeft")).enabled(ordered && pos > 0))
        .item(Item::new("nle:right", t!("navigation.layout.moveRight")).enabled(ordered && pos + 1 < items.len()))
        .separator();
    for target in Lane::ALL {
        if target == lane {
            continue;
        }
        if item == RowItem::Title && target == Lane::Hidden {
            continue;
        }
        let lbl = match target {
            Lane::Line1 => t!("navigation.layout.moveTo.line1"),
            Lane::Line2 => t!("navigation.layout.moveTo.line2"),
            Lane::Line3 => t!("navigation.layout.moveTo.line3"),
            Lane::Hidden => t!("navigation.layout.moveTo.hidden"),
        };
        menu = menu.item(Item::new(format!("nle:to:{}", target.name()), lbl));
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

fn apply_item_menu(s: &mut App, item: RowItem, picked: &str) {
    let Some(cur) = super::state(s).layout_editor.clone() else { return };
    let next = match picked {
        "nle:left" => cur.nudge_item(item, -1),
        "nle:right" => cur.nudge_item(item, 1),
        "nle:to:line1" => cur.move_item(item, Lane::Line1, None),
        "nle:to:line2" => cur.move_item(item, Lane::Line2, None),
        "nle:to:line3" => cur.move_item(item, Lane::Line3, None),
        "nle:to:hidden" => cur.move_item(item, Lane::Hidden, None),
        "nle:form:icon" => if let Some(fi) = item.form_item() { cur.set_form(fi, ItemForm::Icon) } else { cur },
        "nle:form:name" => if let Some(fi) = item.form_item() { cur.set_form(fi, ItemForm::Name) } else { cur },
        "nle:form:text" => if let Some(fi) = item.form_item() { cur.set_form(fi, ItemForm::Text) } else { cur },
        _ => cur,
    };
    super::state_mut(s).layout_editor = Some(next);
}

fn lane_view(s: &App, p: &Pal, layout: &RowLayout, lane: Lane) -> El {
    let items = layout.lane(lane);
    let mut chips = row().w_full().gap(6.0).wrap().center_y();
    if items.is_empty() {
        let msg = if lane == Lane::Hidden {
            t!("navigation.layout.emptyLane")
        } else {
            t!("navigation.layout.emptyLine")
        };
        chips = chips.child(text(msg).font(UI_SMALL).color(p.faint));
    } else {
        for &item in items {
            let anchor = format!("nle-chip-{}", item.name());
            let open = s.popup.open_at(&anchor);
            let mut chip = row()
                .key(anchor.clone())
                .role("button")
                .label(item.label())
                .expanded(open)
                .h(28.0)
                .px(10.0)
                .gap(6.0)
                .center_y()
                .radius(6.0)
                .border(0.5, p.border_muted)
                .fill(if open { p.pressed } else { p.layer1 })
                .hover(if open { p.pressed } else { p.hover })
                .press(p.pressed)
                .focus_inset(p)
                .menu_button(anchor.clone(), move |s: &mut App, tx: &mut Tx| {
                    let Some(cur) = super::state(s).layout_editor.clone() else { return };
                    let menu = build_item_menu(&cur, item);
                    popup::open(s, menu, anchor.clone(), tx, move |s: &mut App, picked, tx| {
                        if let Some(id) = picked {
                            tx.instant();
                            apply_item_menu(s, item, id);
                        }
                    });
                })
                .child(text(item.label()).font(UI_SMALL).color(p.text));
            if item == RowItem::Title {
                chip = chip.child(text(t!("navigation.layout.required")).font(SUB_META).color(p.faint));
            }
            chips = chips.child(chip);
        }
    }
    col()
        .key(format!("nle-lane-{}", lane.name()))
        .w_full()
        .gap(6.0)
        .child(text(lane.label()).font(LANE_HEAD).color(p.muted))
        .child(
            el()
                .w_full()
                .min_h(44.0)
                .padding(8.0)
                .radius(8.0)
                .border(0.5, p.border_muted)
                .fill(p.bg_deep)
                .child(chips),
        )
}

pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some(layout) = super::state(s).layout_editor.as_ref() else {
        return Vec::new();
    };
    let is_default = *layout == RowLayout::default();

    let preview = col()
        .key("navigation-layout-preview")
        .w_full()
        .padding(12.0)
        .gap(4.0)
        .radius(8.0)
        .border(0.5, p.border_muted)
        .fill(p.bg_deep)
        .child(preview_row(s, p, layout, &SampleRow { key: "nle-sample-1", title: t!("navigation.status.working"), branch: "dev", server: None, age: "now", subagents: 2, dot: Some(p.accent) }))
        .child(preview_row(s, p, layout, &SampleRow { key: "nle-sample-2", title: t!("navigation.status.approval"), branch: "sidebar-tests", server: None, age: "2m", subagents: 0, dot: Some(p.v1_icon_warning) }))
        .child(preview_row(s, p, layout, &SampleRow { key: "nle-sample-3", title: t!("navigation.status.unread"), branch: "dev", server: Some("devbox"), age: "14m", subagents: 0, dot: Some(p.bg_accent) }))
        .child(preview_row(s, p, layout, &SampleRow { key: "nle-sample-4", title: t!("navigation.status.failed"), branch: "redirects", server: None, age: "3h", subagents: 0, dot: Some(p.danger) }));

    let mut lanes = col().w_full().gap(12.0);
    for lane in Lane::ALL {
        lanes = lanes.child(lane_view(s, p, layout, lane));
    }

    let header = col()
        .w_full()
        .px(20.0)
        .pt(16.0)
        .pb(12.0)
        .gap(4.0)
        .child(text(t!("navigation.layout.title")).font(TITLE_FONT).color(p.text))
        .child(text(t!("navigation.layout.description")).font(BODY).color(p.muted));

    let content = opencode_ui::scroller::scroller("nle-scroll").hidden(
        col().w_full().grow(1.0).shrink().min_h(0.0),
        col().w_full().px(20.0).pb(16.0).gap(16.0).child(preview).child(lanes),
    );

    let reset_btn = (!is_default).then(|| {
        row()
            .key("nle-reset")
            .role("button")
            .label_static(t!("navigation.layout.reset"))
            .h(28.0)
            .px(10.0)
            .gap(6.0)
            .radius(6.0)
            .center_y()
            .hover(p.hover)
            .focus_inset(p)
            .on_press(|s: &mut App, tx: &mut Tx| {
                tx.instant();
                super::state_mut(s).layout_editor = Some(RowLayout::default());
            })
            .child(icon(&ic::RESET, 14.0).color(p.icon_muted))
            .child(text(t!("navigation.layout.reset")).font(UI).color(p.muted))
    });

    let k = &kit(p);
    let cancel_btn = button(t!("common.cancel"), ButtonVariant::Ghost).on_press(close).build(k).key("nle-cancel");
    let done_btn = button(t!("navigation.layout.done"), ButtonVariant::Submit).on_press(save).build(k).key("nle-done");
    let footer = row()
        .w_full()
        .px(20.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.5, 0.0, 0.0, 0.0], p.border_muted)
        .children(reset_btn)
        .child(spacer())
        .child(cancel_btn)
        .child(done_btn);

    let card = col()
        .key("navigation-layout-dialog")
        .role("dialog")
        .label_static(t!("navigation.layout.title"))
        .w_full()
        .h_full()
        .radius(12.0)
        .fill(p.bg_base)
        .border(0.5, p.border_muted)
        .modal_tx(true, close)
        .child(header)
        .child(content)
        .child(footer);

    sized_modal("navigation-layout-modal", p, DialogSize::XLarge, Fit::Fixed, dialog_window(cx, *s.zoom), card)
}
