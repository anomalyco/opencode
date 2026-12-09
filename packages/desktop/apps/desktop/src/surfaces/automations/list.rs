//! The list beside the inspector (`packages/app/src/automations/{route,view}.tsx`,
//! `opencode#67373`): Active leads without a header, Paused has a quiet heading, Completed folds
//! behind a disclosure triangle; each row shows its action icon with an optional live/failed dot.

use opencode_i18n::t;
use opencode_kit::model::{AutomationAction, AutomationOutcome, AutomationStatus, AutomationTrigger};
use opencode_ui::palette::Pal;
use opencode_ui::widgets::BODY;
use rune::{Color, Direction, El, Spring, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use session_view::focus::FocusExt as _;

use crate::App;

use super::AUTOMATIONS;
use super::source::Entry;

const GROUP_LABEL: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0).tracking(-0.04);
const ROW_TITLE: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
const ROW_SUB: TextStyle = TextStyle::new(11.0, 440.0).lh(14.0).tracking(-0.02);

const STATUSES: [AutomationStatus; 3] = [AutomationStatus::Active, AutomationStatus::Paused, AutomationStatus::Done];

pub(super) fn pane(s: &App, p: &Pal, viewport: El, filtered: &[&Entry], selected: Option<&Entry>) -> El {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    let has_query = !st.query.text.trim().is_empty();
    let mut content = col().key("automations-list").w_full().gap(16.0);

    if filtered.is_empty() {
        content = content.child(
            row()
                .w_full()
                .px(6.0)
                .py(24.0)
                .justify_center()
                .child(text(t!("automations.empty.filtered")).font(BODY).color(p.faint).wrap()),
        );
    }
    for status in STATUSES {
        let items: Vec<&Entry> = filtered.iter().copied().filter(|e| e.row.status == status).collect();
        if items.is_empty() {
            continue;
        }
        let done = status == AutomationStatus::Done;
        let open = !done || st.show_done || has_query;
        let mut section = col().key(format!("auto-group-{}", status.as_str())).w_full().gap(4.0);
        if done {
            section = section.child(done_toggle(p, open));
        } else if status != AutomationStatus::Active {
            let label = t!("automations.status.paused");
            section = section.child(
                row()
                    .w_full()
                    .h(24.0)
                    .px(6.0)
                    .center_y()
                    .role("heading")
                    .label(label)
                    .child(text(label).font(GROUP_LABEL).color(p.muted)),
            );
        }
        if open {
            for entry in items {
                let is_selected = selected.is_some_and(|cur| cur.key == entry.key);
                let running = super::source::is_running(s, entry);
                section = section.child(list_row(p, entry, running, is_selected));
            }
        }
        content = content.child(section);
    }

    session_view::scroller::scroller("automations-list-scroll").build::<App>(p, viewport, content)
}

fn done_toggle(p: &Pal, open: bool) -> El {
    let label = t!("automations.status.done");
    let triangle = icon(&ic::FILL_TRIANGLE_DOWN, 14.0)
        .color(p.icon_muted)
        .group_color(p.icon)
        .icon_rotation(if open { 0.0 } else { -std::f32::consts::FRAC_PI_2 })
        .motion(Spring::NONE)
        .mirror_in_rtl();
    row()
        .key("auto-group-done-toggle")
        .role("button")
        .label(label)
        .expanded(open)
        .w_full()
        .h(24.0)
        .px(6.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .hover_group()
        .on_press_tx(|s: &mut App, tx: &mut Tx| {
            tx.instant();
            let st = s.kernel.slots.get_mut(&AUTOMATIONS);
            st.show_done = !st.show_done;
        })
        .child(text(label).font(GROUP_LABEL).color(p.muted).group_color(p.text))
        .child(triangle)
}

fn action_icon(action: &AutomationAction) -> &'static rune::Icon {
    match action {
        AutomationAction::Shell { .. } => &ic::TERMINAL,
        AutomationAction::Code { .. } => &ic::CODE_SLASH,
        AutomationAction::Prompt { .. } => &opencode_ui::style::SESSION,
    }
}

fn row_dot(info: &opencode_kit::model::AutomationInfo) -> Option<(bool, &'static str)> {
    if info.last_outcome == Some(AutomationOutcome::Failed) && info.status != AutomationStatus::Done {
        return Some((true, t!("automations.note.failed")));
    }
    if info.status == AutomationStatus::Active && matches!(info.trigger, AutomationTrigger::Event { .. }) {
        return Some((false, t!("automations.note.live")));
    }
    None
}

fn list_row(p: &Pal, entry: &Entry, running: bool, selected: bool) -> El {
    let info = &entry.row;
    let key = entry.key.clone();
    let dot = row_dot(info);
    let icon_color = if selected { p.icon } else { p.icon_muted };
    let ring = if selected { p.layer3 } else { p.bg_base };
    let mut glyph_box = row().size(16.0, 16.0).center().child(if running {
        rune_kit::Loader::new().size(14.0).build(&opencode_ui::palette::kit(p))
    } else {
        icon(action_icon(&info.action), 16.0).color(icon_color).group_color(p.icon)
    });
    if !running
        && let Some((danger, tip)) = dot
    {
        let fill = if danger { p.danger } else { p.success };
        glyph_box = glyph_box.child(
            el().pin(None, Some(-1.0), Some(-2.0), None)
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(fill)
                .border(1.5, ring)
                .help(tip),
        );
    }
    let name_ink = if selected { p.text } else { p.muted };
    let sub_ink = if selected { p.muted } else { p.faint };
    let lines = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(2.0)
        .child(text(info.name.clone()).font(ROW_TITLE).color(name_ink).group_color(p.text).w_full().truncate().dir(Direction::Auto))
        .child(text(entry.trigger.clone()).font(ROW_SUB).color(sub_ink).w_full().truncate().dir(Direction::Auto));

    let label = if running {
        format!("{}, {}", info.name, t!("automations.status.running"))
    } else {
        match dot {
            Some((_, note)) => format!("{}, {note}", info.name),
            None => info.name.clone(),
        }
    };
    row()
        .key(format!("auto-row-{}", info.id))
        .role("button")
        .label(label)
        .focus_selected(selected)
        .w_full()
        .px(6.0)
        .py(6.0)
        .gap(8.0)
        .items_start()
        .radius(6.0)
        .focus_inset(p)
        .hover_group()
        .fill(if selected { p.layer3 } else { Color::TRANSPARENT })
        .hover(if selected { Color::TRANSPARENT } else { p.layer1 })
        .on_press_tx(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            s.kernel.slots.get_mut(&AUTOMATIONS).selected = Some(key.clone());
        })
        .child(glyph_box)
        .child(lines)
}
