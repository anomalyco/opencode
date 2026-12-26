//! The right-aligned project filter trigger in the unified search dialog's tab strip (`scope.rs`):
//! `All projects ⌄` when unfiltered, or `[icon] name ×` once narrowed to a project.

use opencode_i18n::t;
use opencode_ui::focus::FocusExt as _;
use opencode_ui::keymap::Bind;
use opencode_ui::palette::Pal;
use opencode_ui::style::UI_SMALL;
use rune::{Direction, El, Spring, Transition, Tx, icon, row, text};
use rune_theme_opencode::icons as ic;

use crate::{SwitcherHost, SwitcherPalette, scope};

const PILL_H: f32 = 24.0;
const PILL_TEXT_MAX_W: f32 = 148.0;

/// Project filter control shown on the right of the tab row when filtering applies.
pub(super) fn trigger<H: SwitcherPalette>(s: &H, p: &Pal) -> Option<El> {
    let host: &dyn SwitcherHost = s;
    let sw = host.switcher();
    if !host.unified_search() || !scope::applies(sw.mode) || sw.is_command_mode(true) || scope::explicit_pick(host) {
        return None;
    }
    let active = scope::active(host);
    if active.is_none() && !scope::has_projects(host) {
        return None;
    }
    let keys = Bind::QuickOpen.keycaps();
    let tip = t!("session.new.project.search");
    let Some(filter) = active else {
        return Some(
            row()
                .key("switcher-scope-trigger")
                .role("button")
                .label_static(t!("home.projects.all"))
                .help(tip)
                .help_keys(keys)
                .h(PILL_H)
                .pl(8.0)
                .pr(4.0)
                .gap(4.0)
                .center_y()
                .radius(6.0)
                .hover(p.hover)
                .hover_group()
                .preserve_focus_on_press(true)
                .focus_inset(p)
                .transition(Transition::none())
                .motion(Spring::NONE)
                .child(text(t!("home.projects.all")).font(UI_SMALL).color(p.muted).group_color(p.text))
                .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted).group_color(p.icon))
                .on_press(|s: &mut H, tx: &mut Tx| scope::open_pick(s, Some(tx))),
        );
    };
    let project = scope::chosen(host, filter);
    let name = scope::name(host, &filter.server, project, &filter.id);
    let lead = host.session_avatar(p, project, &name, false, false);
    let switch_label = format!("{}: {name}", t!("sidebar.view.filter.project"));
    let clear_label = format!("{}: {name}", t!("ui.list.clearFilter"));
    Some(
        row()
            .key("switcher-scope")
            .h(PILL_H)
            .center_y()
            .radius(6.0)
            .fill(p.layer2)
            .shrink()
            .min_w(0.0)
            .child(
                row()
                    .key("switcher-scope-trigger")
                    .role("button")
                    .label(switch_label)
                    .help(tip)
                    .help_keys(keys)
                    .h_full()
                    .pl(4.0)
                    .pr(4.0)
                    .gap(5.0)
                    .center_y()
                    .radius(6.0)
                    .hover(p.hover)
                    .preserve_focus_on_press(true)
                    .focus_inset(p)
                    .transition(Transition::none())
                    .motion(Spring::NONE)
                    .shrink()
                    .min_w(0.0)
                    .child(lead)
                    .child(text(name).font(UI_SMALL).color(p.text).max_w(PILL_TEXT_MAX_W).truncate().dir(Direction::Auto))
                    .on_press(|s: &mut H, tx: &mut Tx| scope::open_pick(s, Some(tx))),
            )
            .child(
                row()
                    .key("switcher-scope-clear")
                    .role("button")
                    .label(clear_label)
                    .size(20.0, 20.0)
                    .mr(2.0)
                    .center()
                    .radius(4.0)
                    .hover(p.hover)
                    .preserve_focus_on_press(true)
                    .focus_inset(p)
                    .transition(Transition::none())
                    .motion(Spring::NONE)
                    .child(icon(&ic::XMARK_SMALL, 12.0).color(p.icon_muted))
                    .on_press(|s: &mut H, tx: &mut Tx| scope::set(s, None, tx)),
            ),
    )
}
