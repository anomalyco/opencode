//! Edge-to-edge automation list and workbench, stacked in narrow panes.

use std::rc::Rc;

use opencode_i18n::t;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::button;
use rune::{Align, Color, El, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::{ButtonVariant, ControlSize, IconButton, IconButtonVariant, Loader, TextInput};
use rune_theme_opencode::icons as ic;

use super::{AutomationsHost, detail, list, parts, source};

const SIDEBAR_TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);
const EMPTY_TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);
const EMPTY_DESC: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);

pub fn page<H: AutomationsHost + 'static>(s: &H, p: &Pal, panel_sz: [f32; 2]) -> El {
    let proj = source::projection(s);
    let filtered = source::filtered_entries(s, &proj.entries);
    let selected = source::selected_entry(s, &filtered);
    let target = source::draft_target(s, selected.map(Rc::as_ref));

    if proj.entries.is_empty() {
        return col()
            .key("automations-panel")
            .w_full()
            .h_full()
            .min_h(0.0)
            .child(empty_header(s, p))
            .child(empty_state(s, p, target.is_some()));
    }

    let w = panel_sz[0];
    let beside = w >= 760.0;
    let list_width = (w * 0.22).clamp(250.0, 390.0);
    let detail_width = if beside { w - list_width } else { w };
    let viewport = col().w_full().grow(1.0).shrink().min_h(0.0).scroll_fade(rune::ScrollFade::strength(16.0));
    let sidebar = col()
        .key("automations-sidebar")
        .min_h(0.0)
        .fill(p.bg_base.mix(p.bg_deep, 0.25))
        .child(sidebar_header(s, p, target.is_some()))
        .child(list::pane(s, p, viewport, &filtered, selected));
    let panel = if beside {
        row()
            .child(sidebar.w(list_width).h_full())
            .child(el().w(0.5).h_full().fill(p.border).a11y_hidden())
    } else {
        col()
            .child(sidebar.w_full().h_frac(0.4).min_h(166.0))
            .child(parts::rule(p))
    };
    panel.key("automations-panel").w_full().h_full().min_h(0.0).children(selected.map(|entry| {
        detail::inspector(s, p, entry, proj.multi_project, detail_width)
    }))
}

fn empty_header(s: &dyn AutomationsHost, p: &Pal) -> El {
    let bar = row()
        .key("automations-header")
        .w_full()
        .h(48.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .child(s.collapsed_sidebar_slot())
        .child(text(t!("automations.title")).key("automations-title").role("heading").level(1).font(SIDEBAR_TITLE).color(p.text).truncate());
    if s.header_window_drag() { bar.window_drag_thresholded() } else { bar }
}

fn clear_search(s: &mut dyn AutomationsHost, tx: &mut Tx) {
    let query = &mut s.automations_mut().query;
    query.replace_text("");
    query.focused = true;
    tx.instant();
}

trait SidebarHeaderOps {
    fn wire_new(&self, btn: IconButton) -> IconButton;
    fn wire_search(&self, input: TextInput, has_query: bool) -> TextInput;
}

const _: Option<&dyn SidebarHeaderOps> = None;

impl<H: AutomationsHost + 'static> SidebarHeaderOps for H {
    fn wire_new(&self, btn: IconButton) -> IconButton {
        btn.on_press(|s: &mut H, tx: &mut Tx| super::open_new_automation(s, None, tx))
    }

    fn wire_search(&self, mut input: TextInput, has_query: bool) -> TextInput {
        if has_query {
            input = input.clear_button().on_action(|s: &mut H, tx: &mut Tx| clear_search(s, tx));
        }
        input.on_edit(|s: &mut H| &mut s.automations_mut().query)
    }
}

fn sidebar_header<H: AutomationsHost + 'static>(s: &H, p: &Pal, has_draft: bool) -> El {
    sidebar_header_inner(s, s, p, has_draft)
}

#[inline(never)]
fn sidebar_header_inner(s: &dyn AutomationsHost, ops: &dyn SidebarHeaderOps, p: &Pal, has_draft: bool) -> El {
    let st = s.automations();
    let k = &kit(p);
    let mut title_row = row()
        .key("automations-header")
        .w_full()
        .h(64.0)
        .pl(16.0)
        .pr(10.0)
        .center_y()
        .child(s.collapsed_sidebar_slot())
        .child(text(t!("automations.title")).key("automations-title").role("heading").level(1).font(SIDEBAR_TITLE).color(p.text).truncate())
        .child(spacer());
    if s.header_window_drag() {
        title_row = title_row.window_drag_thresholded();
    }
    if has_draft {
        let new_btn = IconButton::new(&ic::PLUS)
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Large)
            .label(t!("automations.new"));
        let new_btn = ops.wire_new(new_btn)
            .build(k)
            .key("automations-new")
            .help(t!("automations.new"))
            .no_window_drag();
        title_row = title_row.child(new_btn);
    }

    // Only show the clear glyph when a query is present (packages/app/src/automations/route.tsx).
    let search = TextInput::new(&st.query)
        .placeholder(t!("automations.search"))
        .label(t!("automations.search"))
        .leading_icon(&ic::MAGNIFYING_GLASS)
        .spellcheck(false)
        .width(None)
        .height(28.0)
        .plain()
        .selection_style(p.field_selection);
    let search = ops.wire_search(search, !st.query.text.is_empty())
        .build(k)
        .key("automations-search")
        .radius(6.0)
        .fill(if st.query.text.is_empty() { Color::TRANSPARENT } else { p.hover })
        .hover(p.hover);

    col().w_full()
        .child(title_row)
        .child(parts::rule(p))
        .child(col().w_full().px(10.0).py(7.0).child(search))
        .child(parts::rule(p))
}

fn empty_state<H: AutomationsHost + 'static>(s: &H, p: &Pal, has_draft: bool) -> El {
    let loading = source::is_loading(s);
    let failed = source::is_failed(s);
    let heading = if failed {
        t!("automations.failed")
    } else if loading {
        t!("automations.loading")
    } else {
        t!("automations.empty.title")
    };
    let glyph = if loading {
        Loader::new().size(16.0).build(&kit(p))
    } else {
        icon(&super::CLOCK, 16.0).color(p.icon_muted)
    };
    let mut copy = col()
        .w_full()
        .gap(4.0)
        .items_center()
        .child(text(heading).role("heading").level(2).font(EMPTY_TITLE).color(p.text).align(Align::Center).wrap());
    if has_draft && !loading && !failed {
        copy = copy.child(text(t!("automations.empty.description")).font(EMPTY_DESC).color(p.muted).align(Align::Center).wrap());
    }

    let mut inner = col()
        .key("automations-empty")
        .w_full()
        .max_w(440.0)
        .px(24.0)
        .gap(16.0)
        .items_center()
        .child(col().w_full().gap(8.0).items_center().child(glyph).child(copy));

    if has_draft && !loading && !failed {
        let cta = button(t!("automations.empty.cta"), ButtonVariant::Neutral)
            .control_size(ControlSize::Small)
            .icon(&ic::PLUS)
            .on_press(|s: &mut H, tx: &mut Tx| super::open_new_automation(s, None, tx))
            .build(&kit(p))
            .key("automations-empty-cta");
        inner = inner.child(cta);
    }

    col().w_full().grow(1.0).shrink().min_h(0.0).center().child(inner)
}
