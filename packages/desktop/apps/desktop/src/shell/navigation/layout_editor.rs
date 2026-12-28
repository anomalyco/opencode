//! Row layout editor modal for New navigation's `Row details -> Custom`
//! (`packages/app/src/shell/navigation/layout-editor.tsx`, `opencode#67795`).
//!
//! On split `wasm32` builds (`all(target_arch = "wasm32", rune_wasm_split)`), the editor modal UI
//! and mutations sit behind `#[rune::split("shell_dialogs")]` in
//! `crate::view::move_recovery::split`.

use opencode_feature_settings::new_navigation::RowDetails;
use opencode_feature_settings::row_layout::{FormItem, ItemForm, Lane, RowItem, RowLayout};
use opencode_i18n::date::{Unit, relative};
use opencode_i18n::{plural, t};
use opencode_ui::focus::FocusExt;
use opencode_kernel::AppOverlays as _;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::{self, Item, Menu, MenuButton as _};
use opencode_ui::virtual_key::with_prefixed_key;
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
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        open_impl(s, tx);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if !crate::view::move_recovery::split::is_settings_open(s, false) {
            close(s, tx);
            return;
        }
        if !crate::view::move_recovery::split::dock_shown(s, false)
            && let Some(m) = crate::view::move_recovery::split::ready_module(s)
        {
            let _cleared = crate::view::move_recovery::split::cancel_pending_layout(s, Some(tx));
            (m.layout_editor_open)(s, tx);
            return;
        }
        crate::view::move_recovery::split::request_layout_open(s, tx);
    }
}

pub(crate) fn open_impl(s: &mut App, tx: &mut Tx) {
    let initial = s.settings.new_navigation.row_layout.clone().unwrap_or_else(RowLayout::default_custom);
    super::state_mut(s).layout_editor = Some(initial);
    s.on_overlay_opened(OVERLAY_ID, None);
    tx.instant();
}

pub fn close(s: &mut App, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        close_impl(s, tx);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let cleared = crate::view::move_recovery::split::cancel_pending_layout(s, Some(tx));
        let has = s
            .kernel
            .slots
            .try_untracked(&super::NEW_NAV)
            .is_some_and(|n| n.layout_editor.is_some());
        if !cleared && !has {
            return;
        }
        if has && let Some(m) = crate::view::move_recovery::split::ready_module(s) {
            (m.layout_editor_close)(s, tx);
            return;
        }
        if has {
            super::state_mut(s).layout_editor = None;
        }
        s.on_overlay_closed(OVERLAY_ID);
        tx.instant();
    }
}

pub(crate) fn close_impl(s: &mut App, tx: &mut Tx) {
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

fn meta(p: &Pal, s: &str) -> El {
    text(s.to_owned()).font(SUB_META).color(p.faint).truncate()
}

/// An icon, followed by its name when the item's form is `Name`.
fn icon_item(p: &Pal, layout: &RowLayout, fi: FormItem, glyph: &'static rune::Icon, name: &str) -> El {
    let r = row().gap(3.0).center_y().child(icon(glyph, 12.0).color(p.icon_muted));
    if layout.form(fi) == ItemForm::Name { r.child(meta(p, name)) } else { r }
}

fn sample_item_el(s: &App, p: &Pal, item: RowItem, layout: &RowLayout, sample: &SampleRow<'_>) -> Option<El> {
    let avatar = || el().key("avatar").size(16.0, 16.0).center().child(crate::icons::badge(s, p, None, "opencode"));
    match item {
        // Match `packages/app/src/shell/navigation/layout-editor.tsx` preview rows (`directory: "/opencode"`).
        RowItem::Title => Some(text(sample.title.to_owned()).font(UI_MED).color(p.text).grow(1.0).shrink().min_w(0.0).truncate()),
        RowItem::Time => Some(text(sample.age.to_owned()).font(SUB_META).color(p.faint)),
        RowItem::ProjectName => Some(match layout.form(FormItem::ProjectName) {
            ItemForm::Icon => avatar(),
            ItemForm::Name => row().gap(4.0).center_y().child(avatar()).child(meta(p, "opencode")),
            ItemForm::Text => meta(p, "opencode"),
        }),
        RowItem::Branch => Some(icon_item(p, layout, FormItem::Branch, &ic::BRANCH, sample.branch)),
        RowItem::Worktree => Some(icon_item(p, layout, FormItem::Worktree, &ic::OUTLINE_WORKTREE, "opencode-sidebar")),
        RowItem::Server => Some(icon_item(p, layout, FormItem::Server, &ic::SERVER, sample.server?)),
        RowItem::Subagents => (sample.subagents > 0).then(|| text(plural!("navigation.running", sample.subagents)).font(SUB_META).color(p.faint)),
    }
}

fn preview_row(s: &App, p: &Pal, layout: &RowLayout, sample: &SampleRow<'_>) -> El {
    let mut c = col().key(sample.key).w_full().px(8.0).py(5.0).gap(2.0).radius(6.0);
    for (idx, lane) in [&layout.line1, &layout.line2, &layout.line3].into_iter().enumerate().filter(|(_, l)| !l.is_empty()) {
        let dot = sample.dot.filter(|_| idx == 0).map(|col| el().size(6.0, 6.0).radius(3.0).fill(col));
        let items = lane.iter().filter_map(|&item| sample_item_el(s, p, item, layout, sample));
        c = c.child(row().w_full().gap(6.0).center_y().children(dot).children(items));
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
    for target in Lane::ALL.into_iter().filter(|&l| l != lane && !(item == RowItem::Title && l == Lane::Hidden)) {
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
    let lane = picked.strip_prefix("nle:to:").and_then(|n| Lane::ALL.into_iter().find(|l| l.name() == n));
    let form = picked.strip_prefix("nle:form:").and_then(|n| ItemForm::ALL.into_iter().find(|f| f.name() == n));
    let next = match (picked, lane, form, item.form_item()) {
        ("nle:left", ..) => cur.nudge_item(item, -1),
        ("nle:right", ..) => cur.nudge_item(item, 1),
        (_, Some(lane), ..) => cur.move_item(item, lane, None),
        (_, None, Some(form), Some(fi)) => cur.set_form(fi, form),
        _ => cur,
    };
    super::state_mut(s).layout_editor = Some(next);
}

fn lane_view(s: &App, p: &Pal, layout: &RowLayout, lane: Lane) -> El {
    let items = layout.lane(lane);
    let mut chips = row().w_full().gap(6.0).wrap().center_y();
    if items.is_empty() {
        let msg = if lane == Lane::Hidden { t!("navigation.layout.emptyLane") } else { t!("navigation.layout.emptyLine") };
        chips = chips.child(text(msg).font(UI_SMALL).color(p.faint));
    }
    for &item in items {
        let anchor = format!("nle-chip-{}", item.name());
        let open = s.popup.open_at(&anchor);
        let chip = row()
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
                popup::open(s, build_item_menu(&cur, item), anchor.clone(), tx, move |s: &mut App, picked, tx| {
                    if let Some(id) = picked {
                        tx.instant();
                        apply_item_menu(s, item, id);
                    }
                });
            })
            .child(text(item.label()).font(UI_SMALL).color(p.text))
            .children((item == RowItem::Title).then(|| text(t!("navigation.layout.required")).font(SUB_META).color(p.faint)));
        chips = chips.child(chip);
    }
    let well = el().w_full().min_h(44.0).padding(8.0).radius(8.0).border(0.5, p.border_muted).fill(p.bg_deep).child(chips);
    with_prefixed_key("nle-lane-", lane.name(), |k| col().key(k))
        .w_full()
        .gap(6.0)
        .child(text(lane.label()).font(LANE_HEAD).color(p.muted))
        .child(well)
}

pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        view_impl(s, p, cx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if crate::view::move_recovery::split::has_pending_layout(s) {
            return crate::view::move_recovery::split::render_layout_editor(s, p, cx);
        }
        if super::state(s).layout_editor.is_none() {
            return Vec::new();
        }
        if !crate::view::move_recovery::split::is_settings_open(s, true) {
            crate::view::move_recovery::split::schedule_layout_close(s);
            return Vec::new();
        }
        let blocked = crate::view::move_recovery::split::dock_shown(s, true);
        crate::view::move_recovery::split::maybe_sync_layout_escape(s, blocked);
        if blocked {
            return Vec::new();
        }
        match crate::view::move_recovery::split::ready_tracked(s) {
            Some(m) => (m.layout_editor_view)(s, p, cx),
            None => Vec::new(),
        }
    }
}

pub(crate) fn view_impl(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some(layout) = super::state(s).layout_editor.as_ref() else {
        return Vec::new();
    };
    let is_default = *layout == RowLayout::default();

    let preview = col().key("navigation-layout-preview").w_full().padding(12.0).gap(4.0).radius(8.0).border(0.5, p.border_muted).fill(p.bg_deep)
        .children(
            [
                ("nle-sample-1", t!("navigation.status.working"), "dev", None, t!("rune.navigation.age.now").to_owned(), 2, p.accent),
                ("nle-sample-2", t!("navigation.status.approval"), "sidebar-tests", None, relative(-2, Unit::Minute), 0, p.v1_icon_warning),
                ("nle-sample-3", t!("navigation.status.unread"), "dev", Some("devbox"), relative(-14, Unit::Minute), 0, p.bg_accent),
                ("nle-sample-4", t!("navigation.status.failed"), "redirects", None, relative(-3, Unit::Hour), 0, p.danger),
            ]
            .map(|(key, title, branch, server, age, subagents, dot)| {
                preview_row(s, p, layout, &SampleRow { key, title, branch, server, age: &age, subagents, dot: Some(dot) })
            }),
        );
    let lanes = col().w_full().gap(12.0).children(Lane::ALL.map(|lane| lane_view(s, p, layout, lane)));

    let header = col().w_full().px(20.0).pt(16.0).pb(12.0).gap(4.0)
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
            .h(28.0).px(10.0).gap(6.0).radius(6.0).center_y().hover(p.hover).focus_inset(p)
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
    let footer = row().w_full().px(20.0).py(12.0).gap(8.0).center_y()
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

    sized_modal("navigation-layout-modal", p, DialogSize::XLarge, Fit::Fixed, dialog_window(cx, s.effective_zoom()), card)
}
