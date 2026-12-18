//! The list of automations: a title and the search field over the status groups, each a label
//! over its rows. A search opens Completed, as it may be what holds the match.

use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::model::{AutomationAction, AutomationOutcome, AutomationStatus, AutomationTrigger};
use opencode_ui::palette::{Pal, kit};
use rune::{Color, Direction, El, Span, Spring, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::{ControlSize, IconButton, IconButtonVariant};
use rune_theme_opencode::icons as ic;
use session_view::focus::FocusExt as _;

use crate::App;

use super::AUTOMATIONS;
use super::parts::{BODY, META};
use super::source::{self, Entry};
use super::{detail, find, fit};

pub(super) const HEADING: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0).tracking(-0.04);
const ROW_TITLE: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
const ROW_SUB: TextStyle = TextStyle::new(11.0, 440.0).lh(14.0).tracking(-0.02);
/// How tall [`head`] is: its line, the search field and the gaps under each.
pub(super) const HEAD: f32 = 86.0;

const STATUSES: [AutomationStatus; 3] = [AutomationStatus::Active, AutomationStatus::Paused, AutomationStatus::Done];

/// The page's name with New automation at its end, over the search field. It stays put while
/// the rows under it scroll.
pub(super) fn head(s: &App, p: &Pal, can_create: bool) -> El {
    let title = text(t!("automations.title")).key("automations-title").role("heading").level(1).font(HEADING).color(p.text).truncate();
    let mut line = row().w_full().h(28.0).pl(8.0).center_y().child(title).child(spacer());
    if can_create {
        line = line.child(
            IconButton::new(&ic::PLUS)
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(t!("automations.new"))
                .on_press(|s: &mut App, tx: &mut Tx| super::open_new_automation(s, None, tx))
                .build(&kit(p))
                .key("automations-new")
                .help(t!("automations.new")),
        );
    }
    // Settings' search field, lit all the time: the search is what the list is for.
    let search = super::view::search_field(s, p).radius(8.0).fill(p.hover);
    let search = if s.kernel.slots.get(&AUTOMATIONS).query.focused { search.border(1.0, p.v2.border_focus) } else { search };
    col().w_full().gap(12.0).pb(14.0).child(line).child(search)
}

/// A row's automation and, under a query, the words that say why it matched.
type Line<'a> = (&'a Rc<Entry>, Option<(String, (usize, usize))>);

/// The groups, each a label over its rows. With `room` for them, every group is on screen at
/// once: one with more rows than its share of the room scrolls them under its own label.
/// Without, they scroll as one list.
pub(super) fn groups(s: &App, p: &Pal, filtered: &[&Rc<Entry>], selected: Option<&Rc<Entry>>, room: Option<f32>) -> El {
    let st = s.kernel.slots.get(&AUTOMATIONS);
    let needle = find::needle(s);
    let needle = needle.as_deref();
    let empty = filtered.is_empty().then(|| row().w_full().px(8.0).py(8.0).child(text(t!("automations.empty.filtered")).font(BODY).color(p.faint).wrap()));
    let groups: Vec<(AutomationStatus, usize, Option<Vec<Line>>)> = STATUSES
        .into_iter()
        .filter_map(|status| {
            let entries: Vec<&Rc<Entry>> = filtered.iter().copied().filter(|e| e.row.status == status).collect();
            let open = status != AutomationStatus::Done || st.show_done || needle.is_some();
            let lines = open.then(|| entries.iter().map(|entry| (*entry, needle.and_then(|needle| find::context(s, entry, needle)))).collect());
            (!entries.is_empty()).then_some((status, entries.len(), lines))
        })
        .collect();
    let row_h = 14.0 + ROW_TITLE.line_px() + 3.0 + ROW_SUB.line_px();
    let wants: Vec<f32> = groups
        .iter()
        .map(|(_, _, lines)| lines.as_ref().map_or(0.0, |lines| lines.iter().map(|(_, context)| row_h + 2.0 + if context.is_some() { 3.0 + ROW_SUB.line_px() } else { 0.0 }).sum()))
        .collect();
    let caps = room.map(|room| {
        // Each group's label and the gap after it are on screen whatever its rows take.
        let room = room - groups.len() as f32 * 38.0;
        // The ones that ran come last and matter least: a quarter of the room while the others
        // have rows for the rest, and whatever those leave.
        let Some(done) = groups.iter().position(|(status, ..)| *status == AutomationStatus::Done) else {
            return fit::shares(&wants, room);
        };
        let mut caps = fit::shares(&wants[..done], room - wants[done].min(room * 0.28));
        let used: f32 = wants[..done].iter().zip(&caps).map(|(want, cap)| cap.map_or(*want, |cap| want.min(cap))).sum();
        caps.push((wants[done] > room - used).then_some((room - used).max(72.0)));
        caps
    });
    let mut content = col().key("automations-list").w_full().gap(14.0).children(empty);
    for (i, (status, count, lines)) in groups.into_iter().enumerate() {
        let key = match status {
            AutomationStatus::Active => "auto-group-active",
            AutomationStatus::Paused => "auto-group-paused",
            AutomationStatus::Done => "auto-group-done",
        };
        let group = col().key(key).w_full().gap(2.0).child(group_header(p, status, count, lines.is_some()).mb(2.0));
        let rows = lines.map(|lines| {
            col().w_full().gap(2.0).children(lines.into_iter().map(|(entry, context)| item(s, p, entry, selected.is_some_and(|cur| cur.key == entry.key), needle, context)))
        });
        content = content.child(match &caps {
            Some(caps) => group.shrink().min_h(0.0).children(rows.map(|rows| fit::boxed(p, [key, "-scroll"].concat(), caps[i], rows))),
            None => group.children(rows),
        });
    }
    if caps.is_some() {
        return content.grow(1.0).shrink().min_h(0.0).pb(16.0);
    }
    // A row the keys bring into view stops clear of the fade.
    let viewport = col().w_full().grow(1.0).shrink().min_h(0.0).scroll_fade(rune::ScrollFade::strength(16.0)).scroll_margin(16.0);
    session_view::scroller::scroller("automations-list-scroll").bar(session_view::scroller::Bar::ScrollView).build::<App>(p, viewport, content.pb(48.0))
}

/// A group's name and count over its rows. Completed is a fold, which a search opens.
fn group_header(p: &Pal, status: AutomationStatus, count: usize, open: bool) -> El {
    let label = match status {
        AutomationStatus::Active => t!("automations.status.active"),
        AutomationStatus::Paused => t!("automations.status.paused"),
        AutomationStatus::Done => t!("automations.status.done"),
    };
    let count = text(opencode_i18n::integer(count as i64)).font(META).color(p.faint);
    let line = row().h(20.0).px(8.0).gap(6.0).center_y();
    if status != AutomationStatus::Done {
        return line.role("heading").level(2).label(label).child(text(label).font(BODY).color(p.muted)).child(count);
    }
    let triangle = icon(&ic::FILL_TRIANGLE_DOWN, 14.0)
        .color(p.icon_muted)
        .group_color(p.icon)
        .icon_rotation(if open { 0.0 } else { -std::f32::consts::FRAC_PI_2 })
        .motion(Spring::NONE)
        .mirror_in_rtl();
    line.key("auto-group-done-toggle")
        .role("button")
        .label(label)
        .expanded(open)
        .self_start()
        .radius(4.0)
        .focus_default(p)
        .hover_group()
        .on_press(|s: &mut App, tx: &mut Tx| {
            tx.instant();
            let st = s.kernel.slots.get_mut(&AUTOMATIONS);
            st.show_done = !st.show_done;
        })
        .child(text(label).font(BODY).color(p.muted).group_color(p.text))
        .child(count)
        .child(triangle)
}

pub(super) fn action_icon(action: &AutomationAction) -> &'static rune::Icon {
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

/// One automation: its name over its schedule, a dot at the name's end while it is live or after
/// it failed and, under a query that matched neither line, the words that held the match.
fn item(s: &App, p: &Pal, entry: &Rc<Entry>, selected: bool, needle: Option<&str>, context: Option<(String, (usize, usize))>) -> El {
    let info = &entry.row;
    let target = Rc::clone(entry);
    let running = source::is_running(s, entry);
    let dot = row_dot(info);
    let status = if running {
        Some(rune_kit::Loader::new().size(12.0).build(&kit(p)))
    } else {
        dot.map(|(danger, tip)| el().size(6.0, 6.0).radius(3.0).fill(if danger { p.danger } else { p.success }).help(tip))
    };
    let name_ink = if selected { p.text } else { p.muted };
    let sub_ink = if selected { p.muted } else { p.faint };
    let title = detail::title(entry);
    let name = text(&*title).font(ROW_TITLE).color(name_ink).group_color(p.text).grow(1.0).shrink().min_w(0.0).truncate().dir(Direction::Auto);
    let sub = text(&entry.trigger).font(ROW_SUB).color(sub_ink).w_full().truncate().dir(Direction::Auto);
    let mut lines = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .child(row().w_full().gap(8.0).center_y().child(find::marked(name, &title, needle, p)).children(status))
        .child(find::marked(sub, &entry.trigger, needle, p));
    if let Some((words, (start, end))) = context {
        lines = lines.child(
            text(words)
                .key("auto-row-context")
                .font(ROW_SUB)
                .color(sub_ink)
                .spans(vec![Span::new(start, end).color(p.accent)])
                .w_full()
                .truncate()
                .dir(Direction::Auto),
        );
    }
    let label = if running {
        [info.name.as_str(), ", ", t!("automations.status.running")].concat()
    } else {
        match dot {
            Some((_, note)) => [info.name.as_str(), ", ", note].concat(),
            None => info.name.clone(),
        }
    };
    row()
        .key(&entry.row_key)
        .role("button")
        .label(label)
        .focus_selected(selected)
        .w_full()
        .px(8.0)
        .py(7.0)
        .gap(8.0)
        .items_start()
        .radius(6.0)
        .focus_inset(p)
        .hover_group()
        .fill(if selected { p.pressed } else { Color::TRANSPARENT })
        .hover(if selected { Color::TRANSPARENT } else { p.hover })
        .on_press(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            if !selected {
                tx.scroll_to_instant("automations-detail-scroll", 0.0, 0.0);
                fit::rewind(tx);
            }
            s.kernel.slots.get_mut(&AUTOMATIONS).selected = Some(target.key.clone());
        })
        .child(row().size(16.0, 16.0).center().child(icon(action_icon(&info.action), 16.0).color(if selected { p.icon } else { p.icon_muted }).group_color(p.icon)))
        .child(lines)
}