//! Status groups in the workbench index. Search reveals matching completed rows.

use std::any::TypeId;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::model::{AutomationAction, AutomationInfo, AutomationOutcome, AutomationStatus, AutomationTrigger};
use opencode_ui::palette::Pal;
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets::BODY;
use rune::{Color, Direction, El, Spring, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use session_view::focus::FocusExt as _;

use super::{AutomationsHost, parts};
use super::source::Entry;

const GROUP_LABEL: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0).tracking(-0.04);
const ROW_TITLE: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
const ROW_SUB: TextStyle = TextStyle::new(11.0, 440.0).lh(14.0).tracking(-0.02);

const STATUSES: [AutomationStatus; 3] = [AutomationStatus::Active, AutomationStatus::Paused, AutomationStatus::Done];

fn select_entry(s: &mut dyn AutomationsHost, target_key: &str, selected: bool, tx: &mut Tx) {
    tx.instant();
    if !selected {
        tx.scroll_to_instant("automations-detail-scroll", 0.0, 0.0);
        tx.scroll_to_instant("automations-result-scroll", 0.0, 0.0);
    }
    s.automations_mut().selected = Some(target_key.to_owned());
}

trait ListOps {
    fn host_type_id(&self) -> TypeId;
    fn done_toggle(&self, p: &Pal, open: bool, count: usize) -> El;
    fn wire_row(&self, row: El, target_key: String, selected: bool) -> El;
    fn scroll(&self, p: &Pal, viewport: El, content: El) -> El;
}

const _: Option<&dyn ListOps> = None;

impl<H: AutomationsHost + 'static> ListOps for H {
    fn host_type_id(&self) -> TypeId {
        TypeId::of::<H>()
    }

    fn done_toggle(&self, p: &Pal, open: bool, count: usize) -> El {
        done_toggle::<H>(p, open, count)
    }

    fn wire_row(&self, row: El, target_key: String, selected: bool) -> El {
        row.on_press(move |s: &mut H, tx: &mut Tx| select_entry(s, &target_key, selected, tx))
    }

    fn scroll(&self, p: &Pal, viewport: El, content: El) -> El {
        session_view::scroller::scroller("automations-list-scroll")
            .bar(session_view::scroller::Bar::ScrollView)
            .build::<H>(p, viewport, content)
    }
}

pub(super) fn pane<H: AutomationsHost + 'static>(s: &H, p: &Pal, viewport: El, filtered: &[&Rc<Entry>], selected: Option<&Rc<Entry>>) -> El {
    pane_inner(s, s, p, viewport, filtered, selected)
}

#[inline(never)]
fn pane_inner(s: &dyn AutomationsHost, ops: &dyn ListOps, p: &Pal, viewport: El, filtered: &[&Rc<Entry>], selected: Option<&Rc<Entry>>) -> El {
    let st = s.automations();
    let has_query = !st.query.text.trim().is_empty();
    let multi_server = st.servers.values().filter(|srv| !srv.rows.is_empty()).count() > 1;
    let mut env_hasher = DefaultHasher::new();
    (
        ops.host_type_id(),
        p.theme,
        p.generation,
        p.dark,
        p.forced,
        p.readable,
        opencode_ui::readability::stamp(),
        rune::text::font_epoch(),
        opencode_i18n::I18N.locale(),
        opencode_i18n::I18N.locale_revision(),
        opencode_i18n::direction() as u8,
    )
        .hash(&mut env_hasher);
    let mut content = col().key("automations-list").w_full();

    if filtered.is_empty() {
        content = content.child(
            row()
                .w_full()
                .px(16.0)
                .py(24.0)
                .justify_center()
                .child(text(t!("automations.empty.filtered")).font(BODY).color(p.faint).wrap()),
        );
    }
    for status in STATUSES {
        let count = filtered.iter().filter(|e| e.row.status == status).count();
        if count == 0 {
            continue;
        }
        let done = status == AutomationStatus::Done;
        let open = !done || st.show_done || has_query;
        let group_key = match status {
            AutomationStatus::Active => "auto-group-active",
            AutomationStatus::Paused => "auto-group-paused",
            AutomationStatus::Done => "auto-group-done",
        };
        let mut section = col().key(group_key).w_full();
        if done {
            section = section.child(ops.done_toggle(p, open, count));
        } else if status != AutomationStatus::Active {
            let label = t!("automations.status.paused");
            let count_text = opencode_i18n::integer(count as i64);
            let full_label = [label, ", ", count_text.as_str()].concat();
            section = section.child(
                row()
                    .key("auto-group-paused-heading")
                    .w_full()
                    .h(32.0)
                    .px(16.0)
                    .center_y()
                    .role("heading")
                    .level(2)
                    .label(full_label.clone())
                    .gap(6.0)
                    // Expose one single-line text run for UIA Document TextPattern without
                    // splitting the two styled labels across lines (avoid `opacity(0.0)`,
                    // which drops the node from the accessibility tree).
                    .child(
                        el().absolute(0.0, 0.0)
                            .w(1.0)
                            .h(1.0)
                            .clip_soft(0.0)
                            .child(text(full_label).color(Color::TRANSPARENT).nowrap()),
                    )
                    .child(text(label).font(GROUP_LABEL).color(p.muted).a11y_hidden())
                    .child(text(count_text).font(ROW_SUB).color(p.faint).a11y_hidden()),
            );
        }
        if status != AutomationStatus::Active {
            section = section.child(parts::rule(p));
        }
        if open {
            for entry in filtered.iter().copied().filter(|e| e.row.status == status) {
                let is_selected = selected.is_some_and(|cur| cur.key == entry.key);
                let running = super::source::is_running(s, entry);
                let version = row_memo_version(&env_hasher, entry, running, is_selected);
                let build = || list_row(p, entry, running, is_selected, ops);
                let row_el = if multi_server {
                    with_prefixed_key("auto-row-", &entry.key, |memo_key| rune::memo(memo_key, version, build))
                } else {
                    rune::memo(&entry.row_key, version, build)
                };
                section = section.child(row_el).child(parts::rule(p));
            }
        }
        content = content.child(section);
    }

    ops.scroll(p, viewport, content)
}

fn done_toggle<H: AutomationsHost + 'static>(p: &Pal, open: bool, count: usize) -> El {
    let label = t!("automations.status.done");
    let count_text = opencode_i18n::integer(count as i64);
    let triangle = icon(&ic::FILL_TRIANGLE_DOWN, 14.0)
        .color(p.icon_muted)
        .group_color(p.icon)
        .icon_rotation(if open { 0.0 } else { -std::f32::consts::FRAC_PI_2 })
        .motion(Spring::NONE)
        .mirror_in_rtl()
        .a11y_hidden();
    row()
        .key("auto-group-done-toggle")
        .role("button")
        .label([label, ", ", count_text.as_str()].concat())
        .expanded(open)
        .w_full()
        .h(32.0)
        .px(16.0)
        .gap(6.0)
        .center_y()
        .focus_inset(p)
        .hover_group()
        .on_press(|s: &mut H, tx: &mut Tx| {
            tx.instant();
            let st = s.automations_mut();
            st.show_done = !st.show_done;
        })
        .child(text(label).font(GROUP_LABEL).color(p.muted).group_color(p.text).a11y_hidden())
        .child(text(count_text).font(ROW_SUB).color(p.faint).a11y_hidden())
        .child(triangle)
}

pub(super) fn action_icon(action: &AutomationAction) -> &'static rune::Icon {
    match action {
        AutomationAction::Shell { .. } => &ic::TERMINAL,
        AutomationAction::Code { .. } => &ic::CODE_SLASH,
        AutomationAction::Prompt { .. } => &opencode_ui::style::SESSION,
    }
}

fn row_dot_kind(info: &AutomationInfo) -> Option<bool> {
    if info.last_outcome == Some(AutomationOutcome::Failed) && info.status != AutomationStatus::Done {
        return Some(true);
    }
    if info.status == AutomationStatus::Active && matches!(info.trigger, AutomationTrigger::Event { .. }) {
        return Some(false);
    }
    None
}

fn row_dot(info: &AutomationInfo) -> Option<(bool, &'static str)> {
    row_dot_kind(info).map(|danger| {
        let tip = if danger { t!("automations.note.failed") } else { t!("automations.note.live") };
        (danger, tip)
    })
}

fn row_memo_version(env: &DefaultHasher, entry: &Entry, running: bool, selected: bool) -> u64 {
    let info = &entry.row;
    let action_kind = match &info.action {
        AutomationAction::Shell { .. } => 0u8,
        AutomationAction::Code { .. } => 1u8,
        AutomationAction::Prompt { .. } => 2u8,
    };
    let mut h = env.clone();
    (
        entry.key.as_str(),
        &*entry.name,
        info.name.as_str(),
        &*entry.trigger,
        action_kind,
        row_dot_kind(info),
        running,
        selected,
    )
        .hash(&mut h);
    h.finish()
}

#[inline(never)]
fn list_row(p: &Pal, entry: &Entry, running: bool, selected: bool, ops: &dyn ListOps) -> El {
    let info = &entry.row;
    let dot = row_dot(info);
    let icon_color = if selected { p.icon } else { p.icon_muted };
    let ring = if selected { p.layer3 } else { p.bg_base };
    let mut glyph_box = row().size(16.0, 16.0).center().a11y_hidden().child(if running {
        opencode_ui::widgets::loader().size(14.0).build(&opencode_ui::palette::kit(p))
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
        .gap(4.0)
        .a11y_hidden()
        .child(text(&entry.name).font(ROW_TITLE).color(name_ink).group_color(p.text).w_full().truncate().dir(Direction::Auto))
        .child(text(&entry.trigger).font(ROW_SUB).color(sub_ink).w_full().truncate().dir(Direction::Auto));

    let label = if running {
        [info.name.as_str(), ", ", t!("automations.status.running")].concat()
    } else {
        match dot {
            Some((_, note)) => [info.name.as_str(), ", ", note].concat(),
            None => info.name.clone(),
        }
    };
    // Omit `.key(...)`: `rune::memo` assigns the memo id (`entry.row_key` on one server, or
    // `auto-row-{entry.key}` across multiple servers) as the root element's key.
    let mut item = row()
        .role("button")
        .label(label)
        .focus_selected(selected)
        .w_full()
        .px(16.0)
        .py(11.0)
        .gap(8.0)
        .items_start()
        .focus_inset(p)
        .hover_group()
        .fill(if selected { p.layer3 } else { Color::TRANSPARENT })
        .hover(if selected { Color::TRANSPARENT } else { p.layer1 });
    if !entry.trigger.is_empty() {
        item = item.description(&*entry.trigger);
    }
    ops.wire_row(item, entry.key.clone(), selected).child(glyph_box).child(lines)
}
