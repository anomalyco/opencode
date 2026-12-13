//! Automations screen matching Settings & Home's 1056 px two-column geometry
//! (`packages/app/src/automations/{route.tsx,automations.css}`, `opencode#67373`):
//! sidebar with header, ghost search, and status-grouped rows on the left; inspector on the right.

use opencode_i18n::t;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::button;
use rune::{Align, Color, El, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::{ButtonVariant, ControlSize, IconButton, IconButtonVariant, Loader, TextInput};
use rune_theme_opencode::icons as ic;

use crate::App;

use super::AUTOMATIONS;
use super::source::{self, Entry};
use super::{detail, list};

const SIDEBAR_TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);
const EMPTY_TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);
const EMPTY_DESC: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);

/// Settings & Home two-column breakpoint (`automations.css:36`).
const WIDE_BP: f32 = 800.0;
const FULL_BP: f32 = 1008.0;
const MAX_SHELL_W: f32 = 1056.0;
const INSPECTOR_MAX_W: f32 = 728.0;

pub fn page(s: &App, p: &Pal, panel_sz: [f32; 2]) -> El {
    let all = source::entries(s);
    let filtered = source::filtered_entries(s, &all);
    let selected = source::selected_entry(s, &filtered);
    let target = source::draft_target(s, selected);

    if all.is_empty() {
        return col()
            .key("automations-panel")
            .w_full()
            .h_full()
            .min_h(0.0)
            .child(empty_header(s, p))
            .child(empty_state(s, p, target.is_some()));
    }

    let w = if panel_sz[0] == 0.0 { 1080.0 } else { panel_sz[0] };
    let h = if panel_sz[1] == 0.0 { 720.0 } else { panel_sz[1] };
    let wide = w >= WIDE_BP;
    let medium = wide && w < FULL_BP;
    let has_draft = target.is_some();

    let multi_proj = source::multi_project(&all);
    let context = |entry: &Entry| {
        if multi_proj && !entry.project_name.trim().is_empty() {
            vec![entry.project_name.clone()]
        } else {
            Vec::new()
        }
    };
    let inspector = match selected {
        Some(entry) => detail::inspector(s, p, entry, &context(entry)),
        None => el(),
    };

    let fade = || rune::ScrollFade::strength(16.0);
    let sidebar_head = sidebar_header(s, p, has_draft, !wide || medium);
    let list_vp = col().w_full().grow(1.0).shrink().min_h(0.0).scroll_fade(fade());
    let list_el = list::pane(s, p, list_vp, &filtered, selected);

    if wide {
        let side_w = if medium { 240.0 } else { 256.0 };
        let px_outer = if medium { 24.0 } else { ((w - MAX_SHELL_W) / 2.0 + 24.0).max(24.0) };
        let (side_pl, side_pr) = if medium { (16.0, 24.0) } else { (0.0, 12.0) };
        let content_ml = if medium { 0.0 } else { 28.0 };

        let sidebar = col()
            .key("automations-sidebar")
            .w(side_w)
            .h_full()
            .min_h(0.0)
            .pt(44.0)
            .pb(48.0)
            .pl(side_pl)
            .pr(side_pr)
            .child(sidebar_head)
            .child(list_el);

        let content_vp = col().grow(1.0).shrink().min_w(0.0).h_full().min_h(0.0).scroll_fade(fade());
        let content_inner = col()
            .key("automations-content")
            .w_full()
            .max_w(INSPECTOR_MAX_W)
            .pt(48.0)
            .pb(64.0)
            .child(inspector);
        let content_scroll = session_view::scroller::scroller("automations-detail-scroll")
            .stable_gutter()
            .build::<App>(p, content_vp, content_inner);

        row()
            .key("automations-panel")
            .w_full()
            .h_full()
            .min_h(0.0)
            .px(px_outer)
            .child(sidebar)
            .child(col().grow(1.0).shrink().min_w(0.0).h_full().min_h(0.0).ml(content_ml).child(content_scroll))
    } else {
        let sidebar = col()
            .key("automations-sidebar")
            .w_full()
            .max_h((h * 0.42).max(160.0))
            .min_h(0.0)
            .px(16.0)
            .py(12.0)
            .child(sidebar_head)
            .child(list_el);
        let content_vp = col().w_full().grow(1.0).shrink().min_h(0.0).scroll_fade(fade());
        let content_inner = col().key("automations-content").w_full().px(20.0).pt(24.0).pb(48.0).child(inspector);
        let content_scroll = session_view::scroller::scroller("automations-detail-scroll")
            .stable_gutter()
            .build::<App>(p, content_vp, content_inner);

        col()
            .key("automations-panel")
            .w_full()
            .h_full()
            .min_h(0.0)
            .child(sidebar)
            .child(el().w_full().h(0.5).fill(p.border_muted).a11y_hidden())
            .child(content_scroll)
    }
}

fn empty_header(s: &App, p: &Pal) -> El {
    row()
        .key("automations-header")
        .w_full()
        .h(48.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .window_drag()
        .child(crate::view::sidebar::collapsed_slot(s))
        .child(text(t!("automations.title")).key("automations-title").font(SIDEBAR_TITLE).color(p.text).truncate())
}

fn sidebar_header(s: &App, p: &Pal, has_draft: bool, show_toggle: bool) -> El {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    let k = &kit(p);
    let mut title_row = row()
        .key("automations-header")
        .w_full()
        .h(28.0)
        .pl(6.0)
        .pr(4.0)
        .center_y()
        .window_drag()
        .children(show_toggle.then(|| crate::view::sidebar::collapsed_slot(s)))
        .child(text(t!("automations.title")).key("automations-title").font(SIDEBAR_TITLE).color(p.muted).truncate())
        .child(spacer());
    if has_draft {
        let new_btn = IconButton::new(&ic::PLUS)
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Large)
            .label(t!("automations.new"))
            .on_press(|s: &mut App, tx: &mut Tx| super::open_new_automation(s, None, tx))
            .build(k)
            .key("automations-new")
            .help(t!("automations.new"))
            .no_window_drag();
        title_row = title_row.child(new_btn);
    }

    // Only show the clear glyph when a query is present (packages/app/src/automations/route.tsx).
    let mut search = TextInput::new(&st.query)
        .placeholder(t!("automations.search"))
        .label(t!("automations.search"))
        .leading_icon(&ic::MAGNIFYING_GLASS)
        .spellcheck(false)
        .width(None)
        .height(28.0)
        .plain()
        .selection_style(p.field_selection);
    if !st.query.text.is_empty() {
        search = search.clear_button().on_action(|s: &mut App, tx: &mut Tx| {
            let query = &mut s.kernel.slots.get_mut(&AUTOMATIONS).query;
            query.replace_text("");
            query.focused = true;
            tx.instant();
        });
    }
    let search = search
        .on_edit(|s: &mut App| &mut s.kernel.slots.get_mut(&AUTOMATIONS).query)
        .build(k)
        .key("automations-search")
        .radius(6.0)
        .fill(if st.query.text.is_empty() { Color::TRANSPARENT } else { p.hover })
        .hover(p.hover);

    col().w_full().mb(18.0).gap(14.0).child(title_row).child(search)
}

fn empty_state(s: &App, p: &Pal, has_draft: bool) -> El {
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
        .child(text(heading).font(EMPTY_TITLE).color(p.text).align(Align::Center).wrap());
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
            .on_press(|s: &mut App, tx: &mut Tx| super::open_new_automation(s, None, tx))
            .build(&kit(p))
            .key("automations-empty-cta");
        inner = inner.child(cta);
    }

    col().w_full().grow(1.0).shrink().min_h(0.0).center().child(inner)
}
