//! 60/40 split Automations screen: grouped list on the left, inspector on the right (stacked narrow).

use std::rc::Rc;

use opencode_i18n::t;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::button;
use rune::{Align, El, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, TextInput};
use rune_theme_opencode::icons as ic;

use super::detail;
use super::source::{self, Entry, RowGroup};
use super::{AutomationsHost, list, parts};

const EMPTY_HEADER_TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);
const EMPTY_TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);
const EMPTY_DESC: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);

#[inline]
pub fn page<H: AutomationsHost + 'static>(s: &H, p: &Pal, panel_sz: [f32; 2]) -> El {
    page_inner(s, s, p, panel_sz)
}

#[inline(never)]
fn page_inner(s: &dyn AutomationsHost, ops: &dyn ViewOps, p: &Pal, panel_sz: [f32; 2]) -> El {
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
            .child(empty_state(s, ops, p, target.is_some()));
    }

    let failing_count = proj
        .entries
        .iter()
        .filter(|e| RowGroup::for_entry(s, e) == RowGroup::Failed)
        .count();
    let multi_server = s
        .automations()
        .servers
        .values()
        .filter(|srv| !srv.rows.is_empty())
        .count()
        > 1;

    let w = panel_sz[0];
    let beside = w >= 760.0;
    let list_width = if beside {
        (w * 0.60).clamp(380.0, (w - 340.0).max(380.0))
    } else {
        w
    };
    let detail_width = if beside { (w - list_width).max(0.0) } else { w };
    let viewport = col()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll_fade(rune::ScrollFade::strength(16.0));
    let left = col()
        .key("automations-sidebar")
        .min_h(0.0)
        .fill(p.bg_base)
        .child(list_header_inner(s, ops, p, target.is_some(), failing_count, list_width))
        .child(parts::rule(p))
        .child(ops.list_pane(p, viewport, &filtered, selected, list_width, multi_server));

    let right = match selected {
        Some(entry) => ops.detail_inspector(p, entry, multi_server, detail_width),
        None => col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .fill(p.bg_base.mix(p.bg_deep, 0.35)),
    };

    let panel = if beside {
        row()
            .child(left.w(list_width).h_full())
            .child(el().w(0.5).h_full().fill(p.border).a11y_hidden())
            .child(right.h_full())
    } else {
        col()
            .child(left.w_full().h_frac(0.45).min_h(180.0))
            .child(parts::rule(p))
            .child(right.w_full())
    };
    panel.key("automations-panel").w_full().h_full().min_h(0.0)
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
        .child(text(t!("automations.title")).key("automations-title").role("heading").level(1).font(EMPTY_HEADER_TITLE).color(p.text).truncate());
    if s.header_window_drag() { bar.window_drag_thresholded() } else { bar }
}

fn clear_search(s: &mut dyn AutomationsHost, tx: &mut Tx) {
    let query = &mut s.automations_mut().query;
    query.replace_text("");
    query.focused = true;
    tx.instant();
}

trait ViewOps {
    fn wire_new_icon(&self, btn: IconButton) -> IconButton;
    fn wire_new_button(&self, btn: Button) -> Button;
    fn wire_search(&self, input: TextInput, has_query: bool) -> TextInput;
    fn list_pane(
        &self,
        p: &Pal,
        viewport: El,
        filtered: &[&Rc<Entry>],
        selected: Option<&Rc<Entry>>,
        list_width: f32,
        multi_server: bool,
    ) -> El;
    fn detail_inspector(&self, p: &Pal, entry: &Rc<Entry>, multi_server: bool, width: f32) -> El;
}

const _: Option<&dyn ViewOps> = None;

impl<H: AutomationsHost + 'static> ViewOps for H {
    fn wire_new_icon(&self, btn: IconButton) -> IconButton {
        btn.on_press(|s: &mut H, tx: &mut Tx| super::open_new_automation(s, None, tx))
    }

    fn wire_new_button(&self, btn: Button) -> Button {
        btn.on_press(|s: &mut H, tx: &mut Tx| super::open_new_automation(s, None, tx))
    }

    fn wire_search(&self, mut input: TextInput, has_query: bool) -> TextInput {
        if has_query {
            input = input.clear_button().on_action(|s: &mut H, tx: &mut Tx| clear_search(s, tx));
        }
        input.on_edit(|s: &mut H| &mut s.automations_mut().query)
    }

    fn list_pane(
        &self,
        p: &Pal,
        viewport: El,
        filtered: &[&Rc<Entry>],
        selected: Option<&Rc<Entry>>,
        list_width: f32,
        multi_server: bool,
    ) -> El {
        list::pane(self, p, viewport, filtered, selected, list_width, multi_server)
    }

    fn detail_inspector(&self, p: &Pal, entry: &Rc<Entry>, multi_server: bool, width: f32) -> El {
        detail::inspector(self, p, entry, multi_server, width)
    }
}

#[inline(never)]
fn list_header_inner(
    s: &dyn AutomationsHost,
    ops: &dyn ViewOps,
    p: &Pal,
    has_draft: bool,
    failing_count: usize,
    list_width: f32,
) -> El {
    let st = s.automations();
    let k = &kit(p);
    let has_query = !st.query.text.is_empty();
    let search_w = if list_width >= 680.0 {
        200.0
    } else if list_width >= 580.0 {
        170.0
    } else {
        130.0
    };

    let mut title_group = row()
        .gap(10.0)
        .items_baseline()
        .shrink()
        .min_w(0.0)
        .child(
            text(t!("automations.title"))
                .key("automations-title")
                .role("heading")
                .level(1)
                .font(parts::TITLE)
                .color(p.text)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );

    if failing_count > 0 {
        title_group = title_group.child(
            row()
                .gap(4.0)
                .items_baseline()
                .child(
                    text(opencode_i18n::integer(failing_count as i64))
                        .font(parts::SUB_TNUM)
                        .color(p.danger)
                        .nowrap(),
                )
                .child(text(t!("automations.note.failed")).font(parts::SUB).color(p.danger).nowrap()),
        );
    }

    let lead = row()
        .center_y()
        .shrink()
        .min_w(0.0)
        .child(s.collapsed_sidebar_slot())
        .child(title_group);

    let mut bar = row()
        .key("automations-header")
        .w_full()
        .h(52.0)
        .px(20.0)
        .gap(10.0)
        .center_y()
        .child(lead);

    // Only show the clear glyph when a query is present (packages/app/src/automations/route.tsx).
    let search = TextInput::new(&st.query)
        .placeholder(t!("automations.search"))
        .label(t!("automations.search"))
        .leading_icon(&ic::MAGNIFYING_GLASS)
        .spellcheck(false)
        .width(Some(search_w))
        .height(28.0)
        .plain()
        .selection_style(p.field_selection);
    let search = ops
        .wire_search(search, has_query)
        .build(k)
        .key("automations-search")
        .radius(6.0)
        .border(0.5, p.border_muted)
        .fill(if has_query { p.hover } else { p.bg_base.mix(p.bg_deep, 0.45) })
        .hover(p.hover)
        .no_window_drag();

    bar = bar.child(spacer()).child(search);

    if has_draft {
        let new_btn = if list_width < 520.0 {
            let btn = IconButton::new(&ic::PLUS)
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Regular)
                .label(t!("automations.new"));
            ops.wire_new_icon(btn)
                .build(k)
                .key("automations-new")
                .help(t!("automations.new"))
                .no_window_drag()
        } else {
            let size = if list_width >= 600.0 { ControlSize::Regular } else { ControlSize::Small };
            let btn = button(t!("automations.new"), ButtonVariant::Contrast)
                .control_size(size)
                .icon(&ic::PLUS);
            ops.wire_new_button(btn)
                .build(k)
                .key("automations-new")
                .no_window_drag()
        };
        bar = bar.child(new_btn);
    }

    if s.header_window_drag() { bar.window_drag_thresholded() } else { bar }
}

#[inline(never)]
fn empty_state(s: &dyn AutomationsHost, ops: &dyn ViewOps, p: &Pal, has_draft: bool) -> El {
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
        opencode_ui::widgets::loader().size(16.0).build(&kit(p))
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
        .child(col().w_full().gap(8.0).items_center().child(glyph.a11y_hidden()).child(copy));

    if has_draft && !loading && !failed {
        let cta = ops
            .wire_new_button(button(t!("automations.empty.cta"), ButtonVariant::Neutral).control_size(ControlSize::Small).icon(&ic::PLUS))
            .build(&kit(p))
            .key("automations-empty-cta");
        inner = inner.child(cta);
    }

    col().w_full().grow(1.0).shrink().min_h(0.0).center().child(inner)
}
