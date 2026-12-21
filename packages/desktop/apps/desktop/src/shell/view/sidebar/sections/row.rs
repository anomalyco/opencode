//! A side tab in the sections list: pixel-identical to vertical `TabStrip` (`tab_strip/tab.rs`):
//! 28 pt tall, `px(8) gap(8)`, a 16 pt avatar, `section_head::row_font` (`13 pt / 440`, `400` when
//! open or picked in dark mode) in `p.muted` (`p.text` when open, picked, or hovered) running the full pill width at rest, and an out-of-flow 20 pt status/close
//! slot pinned 4 pt from the pill's end so inactive titles lose zero width.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use super::*;
use crate::session_menu::Target;
use crate::shell::navigation::row::{AgeBucket, Design, LINE_GAP, Shown, TWO_LINE_H, slot_age_el, slot_age_width};
use crate::shell::navigation::row_actions::{ACTION_BTN, ACTION_GAP, ActionRow, action_bar, actions_clear, visible_action_count};
use opencode_feature_settings::new_navigation::RowAction;
use crate::tabs::sections::{self as sec, LIVE};
use opencode_i18n::t;
use opencode_ui::virtual_key::{with_prefixed_key, with_stack_key_parts};
use rune::{Drag, PointerPress};
use rune_kit::shell::TabItemStatus;

/// The slot at a row's end, 4 pt in from it (matching `TabStrip`, `tab-nav.css:4`): a tab's
/// mark, a folded section's, and the button that takes the mark's place under the pointer, all
/// on one column down the list.
pub(super) const SLOT: f32 = 20.0;
const SLOT_GAP: f32 = 2.0;
pub(super) const SLOT_END: f32 = 4.0;
const END_CLEAR: f32 = SLOT + SLOT_END;
const TOUCH_ACTS_END: f32 = SLOT_END + SLOT + SLOT + SLOT_GAP + ACTION_GAP;
const TITLE_FADE: f32 = super::super::section_head::FADE;
/// Row horizontal chrome: 8 pt start pad + 16 pt avatar + 8 pt gap + 8 pt end pad.
const ROW_CHROME_W: f32 = 8.0 + 16.0 + 8.0 + 8.0;
/// Conservative slack so shaped titles near the hover close boundary always keep the dual-node pair.
const TITLE_FIT_SLACK: f32 = 2.0;

/// Shared list-level visual/tracked inputs hoisted once in `sections::list` so per-row
/// `rune::memo` hits keep enclosing subscriptions intact without redundant reads.
#[derive(Clone, Copy)]
pub(super) struct RowCtx<'a> {
    pal_key: (usize, u64, bool, bool, bool, u16),
    icons_ver: (u64, u64),
    scale_bits: u32,
    font_epoch: u64,
    locale_id: &'static str,
    hover_none: bool,
    reduced_motion: bool,
    virtual_band: bool,
    show_hints: bool,
    title_clear_w: f32,
    touch_caps: Option<(u8, u8)>,
    pub(super) current_tab: Option<&'a str>,
    menu_on: Option<&'a Target>,
    /// Show on row and Actions, as Recent's rows take them.
    shown: Shown,
    now_minute_ms: Option<i64>,
    actions: &'a [RowAction],
}

impl<'a> RowCtx<'a> {
    pub(super) fn new(s: &'a App, p: &Pal, show_hints: bool, virtual_band: bool) -> Self {
        // Keep enclosing `sidebar-list` subscribed to async project-icon loads even on per-row hits.
        let _ = &*s.appearance_state.icons;
        let title_clear_w = (*s.sidebar_w - super::super::INSET_START - super::super::INSET_END - ROW_CHROME_W).max(0.0) - END_CLEAR - TITLE_FIT_SLACK;
        let hover_none = session_view::style::hover_none();
        let actions = &s.settings.new_navigation.row_actions;
        let touch_caps = hover_none.then(|| {
            let gutter_w = opencode_ui::scroller::gutter(sec::SCROLL_KEY);
            touch_action_buckets(super::super::effective_w(s), gutter_w, actions.len())
        });
        let reduced_motion = *s.appearance_state.reduced_motion;
        let current_tab = if s.settings_open() { None } else { s.current_tab_str() };
        let menu_on = s.kernel.slots.get(&crate::session_menu::MENUS).on.as_ref();
        let shown = super::look::shown(s);
        let now_minute_ms = shown.time.then(|| s.now_minute_ms());
        Self {
            pal_key: (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            icons_ver: (
                rune::Tracked::id(&s.appearance_state.icons),
                rune::Tracked::version(&s.appearance_state.icons),
            ),
            scale_bits: session_view::scroller::device_scale().to_bits(),
            font_epoch: rune::text::font_epoch(),
            locale_id: opencode_i18n::locale().id(),
            hover_none,
            reduced_motion,
            virtual_band,
            show_hints,
            title_clear_w,
            touch_caps,
            current_tab,
            menu_on,
            shown,
            now_minute_ms,
            actions,
        }
    }
}

/// Returns `true` when `title` is guaranteed to align to the UI's inline-start edge under
/// `Direction::Auto` (same-direction text with no strong opposite-direction characters).
fn title_matches_ui_dir(title: &str) -> bool {
    if opencode_i18n::direction() == opencode_i18n::Direction::Rtl {
        return false;
    }
    !title.chars().any(|c| {
        matches!(
            c,
            '\u{0590}'..='\u{08FF}'
                | '\u{200F}'
                | '\u{202B}'
                | '\u{202E}'
                | '\u{2067}'
                | '\u{FB1D}'..='\u{FDFF}'
                | '\u{FE70}'..='\u{FEFF}'
        )
    })
}
const BADGE_FONT: TextStyle = TextStyle::new(11.0, 560.0).lh(14.0).features("\"tnum\"");

/// `what` centred in the slot, out of flow: the button that shares the slot can't push it aside.
pub(super) fn in_slot(what: El) -> El {
    row().key("mark").absolute(0.0, 0.0).size(SLOT, SLOT).center().a11y_hidden().child(what)
}

/// Status `mark` and its trailing `action` (close/remove) laid out inline-start to inline-end
/// (RTL-aware) when `hover_none()` keeps `action` permanently visible so the two never overlap.
pub(super) fn side_by_side_slot(key: &'static str, mark: El, action: El) -> El {
    row()
        .key(key)
        .size(SLOT * 2.0 + SLOT_GAP, SLOT)
        .gap(SLOT_GAP)
        .center_y()
        .child(
            row()
                .key("mark")
                .size(SLOT, SLOT)
                .center()
                .a11y_hidden()
                .child(mark),
        )
        .child(action)
}

fn touch_action_cap(sidebar_w: f32, gutter_w: f32, has_avatar: bool, max_actions: usize) -> u8 {
    let pill_w =
        (sidebar_w - super::super::INSET_START - super::super::INSET_END - gutter_w).max(0.0);
    let lead_clear = if has_avatar { 8.0 + 16.0 } else { 8.0 };
    let avail = (pill_w - TOUCH_ACTS_END - lead_clear).max(0.0);
    let limit = max_actions.min(u8::MAX as usize);
    let mut cap = 0usize;
    while cap < limit && actions_clear(cap + 1) <= avail {
        cap += 1;
    }
    cap as u8
}

/// Coarse `(with_avatar, without_avatar)` inline action-count caps beside the 42×20 touch
/// status+close pair, so live sidebar drag rebuilds only when a fitting-count threshold crosses.
pub(crate) fn touch_action_buckets(sidebar_w: f32, gutter_w: f32, max_actions: usize) -> (u8, u8) {
    (
        touch_action_cap(sidebar_w, gutter_w, true, max_actions),
        touch_action_cap(sidebar_w, gutter_w, false, max_actions),
    )
}

/// Longest prefix of `actions` with at most `max_visible` visible buttons, plus that visible count.
fn fit_actions<'a>(
    row: &ActionRow<'_>,
    actions: &'a [RowAction],
    max_visible: usize,
) -> (&'a [RowAction], usize) {
    let mut best_len = 0;
    let mut best_count = 0;
    for len in 1..=actions.len() {
        let count = visible_action_count(row, &actions[..len]);
        if count <= max_visible {
            best_len = len;
            best_count = count;
        } else {
            break;
        }
    }
    (&actions[..best_len], best_count)
}

fn row_status(m: &TabMeta<'_>) -> Option<TabItemStatus> {
    if m.muted {
        return None;
    }
    m.raw_mark
        .filter(|st| !m.active || matches!(st, TabItemStatus::Busy | TabItemStatus::Attention))
}

/// What a status draws in a row's slot: the busy glyph, or a status dot.
pub(crate) fn status_mark(p: &Pal, status: TabItemStatus) -> El {
    use session_view::style::{DOT, Dot, status_dot};
    match status {
        TabItemStatus::Busy => session_view::style::tab_busy_glyph(&crate::palette::kit(p), 14.0),
        TabItemStatus::Attention => status_dot(p, Dot::Attention, DOT),
        TabItemStatus::Unread => status_dot(p, Dot::Unread, DOT),
        TabItemStatus::Failed => status_dot(p, Dot::Failed, DOT),
        TabItemStatus::Saved => icon(&ic::CHECK, 14.0).color(p.success),
    }
}

/// Borrowed equivalent of `crate::view::project_or_dir`, avoiding a per-row `String` allocation.
fn project_label<'a>(project: Option<&'a model::Project>, dir: &'a str) -> &'a str {
    if opencode_kit::path::is_scratch(dir) {
        return t!("navigation.section.noProject");
    }
    project.map_or_else(|| opencode_kit::path::basename(dir), |p| p.name.as_str())
}

/// What Show on row puts on a session tab's second line, in Recent's design for the row
/// (`navigation/row/design.rs`): a draft's stays `Plain`, one line.
#[derive(Hash)]
struct Line2<'a> {
    design: Design,
    project: &'a str,
    server: Option<String>,
    age: Option<AgeBucket>,
}

struct TabMeta<'a> {
    uid: &'a str,
    draft: bool,
    face: crate::view::tab_strip::Face<'a>,
    target: Target,
    marked: bool,
    active: bool,
    picked: bool,
    raw_mark: Option<TabItemStatus>,
    muted: bool,
    has_draft: bool,
    heard: Option<u64>,
    shortcut: Option<usize>,
    line2: Line2<'a>,
    /// The session the hover's actions act on, and the actions turned on; none on a draft or a
    /// drag preview.
    act: Option<(ActionRow<'a>, &'a [RowAction])>,
    single_title_layer: bool,
}

#[allow(clippy::too_many_arguments)]
fn tab_meta<'a>(
    s: &'a App,
    t: &'a crate::tabs::Tab,
    nav_order: &[String],
    active: bool,
    menu_on: Option<&Target>,
    preview_only: bool,
    shown: Shown,
    now_minute_ms: Option<i64>,
    actions: &'a [RowAction],
    grouped: bool,
) -> TabMeta<'a> {
    let st = sec::state(s);
    let uid = t.uid_str();
    let draft = t.is_draft();
    let face = crate::view::tab_strip::face(s, t);
    let target = crate::view::tab_strip::target(s, t);
    let marked = !preview_only && menu_on == Some(&target);
    let picked = st.selection.contains(uid);
    let raw_mark = crate::view::tab_strip::status(s, t);
    let muted = !draft && crate::session_menu::preferences::muted(&t.server, &t.id) && raw_mark != Some(TabItemStatus::Busy);
    let has_draft = !draft && super::super::pins::session_has_draft(s, &t.server, &t.id, active);
    let heard = if draft || preview_only { None } else { s.session_browser_heard(&t.server, &t.id) };
    let shortcut = nav_order.iter().take(9).position(|u| u == uid).map(|i| i + 1);
    let design = if draft { Design::Plain } else { Design::of(shown, grouped, false) };
    let wants_act = !draft && !preview_only && !actions.is_empty();
    let activity = if design.shows_time() || wants_act {
        session_facts(s, &t.server, &t.id).map_or(0, |(activity, _)| activity)
    } else {
        0
    };
    let line2 = Line2 {
        design,
        project: if design.shows_project() { project_label(face.project, face.dir) } else { "" },
        server: design.shows_server().then(|| crate::servers::registry::label_of(s, &t.server)),
        age: now_minute_ms.filter(|_| design.shows_time()).map(|now| AgeBucket::of(now, activity)),
    };
    let act = wants_act.then(|| {
        let row = ActionRow {
            server: &t.server,
            id: &t.id,
            uid,
            activity,
            pinned: false,
            unread: raw_mark == Some(TabItemStatus::Unread),
            // Manual lists open tabs: hiding one would leave its tab open, so it has no Hide.
            hideable: false,
            unhide: false,
        };
        (row, actions)
    });
    TabMeta { uid, draft, face, target, marked, active, picked, raw_mark, muted, has_draft, heard, shortcut, line2, act, single_title_layer: false }
}

fn lookup_facts<'a>(
    id: &str,
    sessions: impl Fn(&str) -> Option<&'a opencode_kit::model::SessionInfo>,
    archived_extra: &[opencode_kit::model::SessionInfo],
    page: &crate::recent_page::Page,
) -> Option<(i64, bool)> {
    let Some(info) = sessions(id) else {
        return archived_extra.iter().find(|a| a.id.as_str() == id).map(|a| (page.time(a), true));
    };
    let mut archived = info.is_archived();
    let mut cur = info.parent.as_deref();
    for _ in 0..32 {
        if archived {
            break;
        }
        let Some(pid) = cur else { break };
        if let Some(parent) = sessions(pid) {
            archived = parent.is_archived();
            cur = parent.parent.as_deref();
        } else {
            // Ancestor is archive-only or missing past the loaded window: never hideable.
            archived = true;
            break;
        }
    }
    Some((page.time(info), archived))
}

/// A session tab's last activity (as Recent dates its row) and whether it (or an ancestor) is
/// archived or missing its ancestor, read on its own server without subscribing across live
/// `sessions` and `sidebar_inbox.archives` (matching `navigation::source`). Returns `None` when
/// the session record is absent (e.g. unloaded or evicted past the archived window).
pub(crate) fn session_facts(s: &App, server: &opencode_kit::servers::ServerKey, id: &str) -> Option<(i64, bool)> {
    let archived_extra: &[opencode_kit::model::SessionInfo] =
        s.sidebar_inbox.state_untracked().archives.get(server).map_or(&[], |a| a.list.as_slice());
    if *server == *s.checkout.active_untracked() {
        let page = rune::Tracked::untracked(&s.recent_page);
        return lookup_facts(id, |sid: &str| s.session_untracked(sid), archived_extra, page);
    }
    let found = s
        .checkout
        .with_parked_nav(server, |link, _, _, _, _| {
            link.with_nav_data(|_, sessions, page, _, _, _, _, _| {
                lookup_facts(id, |sid: &str| sessions.iter().find(|i| i.id.as_str() == sid), archived_extra, page)
            })
        })
        .flatten()
        .flatten();
    found.or_else(|| archived_extra.iter().find(|a| a.id.as_str() == id).map(|a| (a.active_ms(), true)))
}

/// The muted bell in the slot column, on the first line: `lane` is the slot's height above the
/// first line's foot (the whole slot on a one-line row).
fn muted_bell(p: &Pal, two: bool, lane: f32) -> El {
    let bell = super::super::pins::muted_mark(p);
    if !two {
        return bell;
    }
    el().w(16.0).h_full().child(el().w(16.0).h(lane).center().child(bell))
}

/// A draft tab's 16×16 leading face (`DraftTabItem` in `tab-nav.tsx`, #63089): the pencil icon at
/// rest, snapping immediately to the `1..=9` shortcut keycap while Mod is held.
fn draft_avatar(p: &Pal, active: bool, shortcut: usize, show_hints: bool) -> El {
    if show_hints {
        return crate::icons::shortcut_badge(p, shortcut);
    }
    icon(&crate::view::tab_strip::DRAFT_PENCIL, 16.0).key("tab-icon-face").color(if active { p.icon } else { p.icon_muted })
}

struct PillBuilt {
    pill: El,
    selection_ring: Color,
    /// The pill's height: one line, or two with Show on row.
    row_h: f32,
}

#[allow(clippy::too_many_arguments)]
fn build_pill(
    s: &App,
    p: &Pal,
    m: &TabMeta<'_>,
    uid: Option<&Rc<str>>,
    single_title_layer: bool,
    touch_cap: Option<u8>,
    show_hints: bool,
    hover_none: bool,
    editing: Option<El>,
    lifted: bool,
    drag_count: Option<usize>,
    preview_only: bool,
    bare: bool,
) -> PillBuilt {
    let avatar = match (m.draft, m.shortcut) {
        (true, Some(n)) => draft_avatar(p, m.active, n, show_hints),
        (true, None) => icon(&crate::view::tab_strip::DRAFT_PENCIL, 16.0).color(if m.active { p.icon } else { p.icon_muted }),
        (false, _) => crate::icons::tab_badge(s, p, m.face.project, project_label(m.face.project, m.face.dir), m.shortcut, show_hints),
    };
    let status = row_status(m).map(|st| status_mark(p, st));
    let has_status = status.is_some();
    let is_editing = editing.is_some();
    let has_close = !is_editing && !preview_only && drag_count.is_none();
    // Time alone on row: with no status (or draft, or muted bell) the age takes the end slot,
    // right-aligned to its end and as wide as it reads, handing it to the ✕ under the pointer.
    let meta = if m.active || m.picked { p.muted } else { p.faint };
    let age = m.line2.age.map(AgeBucket::format);
    let slot_age = if is_editing || drag_count.is_some() { None } else { m.line2.design.slot_age(age.as_deref(), has_status || m.has_draft || m.muted) };
    // The age ends where a 16 pt status icon centred in the slot would, as on Recent's rows.
    let age_inset = (SLOT - 16.0) * 0.5;
    let mark_w = slot_age.map_or(SLOT, |a| slot_age_width(a).max(16.0) + age_inset);
    let tail_extra = if hover_none && has_close && (has_status || slot_age.is_some()) { mark_w + SLOT_GAP } else { 0.0 };
    // `end_clear` keeps the title off the ✕; `mark_clear` off whatever the slot shows at rest.
    let end_clear = END_CLEAR + tail_extra;
    let mark_clear = end_clear.max(SLOT_END + mark_w);
    let show_draft = m.has_draft && !is_editing && drag_count.is_none();
    // With no status the draft takes the end slot, as Recent's rows do (#72857), handing it to
    // the ✕ under the pointer; beside a status, or with the ✕ always shown, it sits before the slot.
    let draft_in_slot = show_draft && !has_status && !hover_none && !preview_only;
    let has_mark = has_status || draft_in_slot || slot_age.is_some();
    let show_draft = show_draft && !draft_in_slot;
    let highlighted = m.active || m.picked;
    let font = super::super::section_head::row_font(p, highlighted);
    let ink = super::super::section_head::row_ink(p, highlighted);
    let make_label = || {
        let t = text(m.face.title.clone()).font(font).color(ink);
        let t = if !highlighted { t.group_color(p.text) } else { t };
        t.grow(1.0).shrink().a11y_hidden().dir(rune::Direction::Auto)
    };
    // Actions (Recent's `inline_actions`) show on hover left of the slot's ✕; with none turned on,
    // the row is as it always was.
    let has_avatar = m.draft || (!bare && m.line2.design.tile());
    let acts_end = SLOT_END + SLOT + tail_extra + ACTION_GAP;
    // When the 42×20 touch pair is active, trim trailing inline actions that would collide with
    // the leading avatar at narrow sidebar widths (all actions stay in the row's context menu).
    let acts = m.act.as_ref().filter(|_| has_close).and_then(|(row, actions)| {
        let (shown, count) = match touch_cap.filter(|_| tail_extra > 0.0) {
            Some(cap) => fit_actions(row, actions, usize::from(cap)),
            None => (*actions, visible_action_count(row, actions)),
        };
        Some((action_bar(p, row, shown)?, count))
    });
    let always_acts = acts.is_some() && (m.marked || hover_none);
    let hover_acts = acts.is_some() && !always_acts;
    let title = match editing {
        Some(field) => row().key("title").grow(1.0).shrink().min_w(0.0).child(field),
        None if acts.is_some() => {
            let count = acts.as_ref().map_or(0, |(_, count)| *count);
            // The title fades out before the actions: `emph`, inset past them, takes over from
            // `rest` under the pointer, a swap that never moves the row. Marks in flow after the
            // title (speaker, draft) already hold part of that room.
            let in_flow = match (show_draft, m.heard.is_some()) {
                (true, true) => 8.0 + 16.0 + 18.0 + tail_extra + 8.0 + 16.0,
                (true, false) => 8.0 + 16.0 + 18.0 + tail_extra,
                (false, true) => 8.0 + 16.0 + mark_clear - 8.0,
                (false, false) => 0.0,
            };
            let rest_clear = if in_flow == 0.0 && (has_mark || hover_none) {
                mark_clear
            } else {
                0.0
            };
            let hover_clear = (end_clear + actions_clear(count) - in_flow).max(rest_clear);
            let layer = |key: &'static str, clear: f32| {
                let lane = row().key(key).pin(Some(0.0), Some(0.0), Some(clear), Some(0.0)).center_y();
                if clear > 0.0 {
                    lane.clip_fade_x_linear(0.0, TITLE_FADE).child(make_label().truncate_fade_width(0.0).mr(-clear))
                } else {
                    lane.child(make_label().truncate_fade_width(TITLE_FADE / font.size))
                }
            };
            let title = el().key("title").grow(1.0).shrink().min_w(0.0).h_full();
            if always_acts {
                title.child(layer("emph", hover_clear))
            } else {
                title.child(layer("rest", rest_clear).group_opacity(1.0, 0.0)).child(layer("emph", hover_clear).group_opacity(0.0, 1.0))
            }
        }
        None if show_draft || m.heard.is_some() => {
            row().key("title").grow(1.0).shrink().min_w(0.0).h_full().center_y().child(make_label().truncate_fade_width(TITLE_FADE / font.size))
        }
        None if has_mark || drag_count.is_some() || hover_none => {
            row().key("title").grow(1.0).shrink().min_w(0.0).h_full().center_y().mr(mark_clear)
                .clip_fade_x_linear(0.0, TITLE_FADE).child(make_label().truncate_fade_width(0.0).mr(-mark_clear))
        }
        None if preview_only => {
            row().key("title").grow(1.0).shrink().min_w(0.0).h_full().center_y().child(make_label().truncate_fade_width(TITLE_FADE / font.size))
        }
        // Status-free, same-direction rows whose title cannot reach the hover close slot emit a single
        // text node instead of `rest` + `emph` layers; `.pr(END_CLEAR)` keeps text clear during drag.
        None if single_title_layer => {
            row().key("title").grow(1.0).shrink().min_w(0.0).h_full().pr(END_CLEAR).center_y()
                .child(make_label().truncate_fade_width(TITLE_FADE / font.size))
        }
        None => {
            let rest = row().key("rest").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center_y()
                .child(make_label().truncate_fade_width(TITLE_FADE / font.size)).group_opacity(1.0, 0.0);
            let hov = row().key("emph").pin(Some(0.0), Some(0.0), Some(END_CLEAR), Some(0.0)).center_y()
                .clip_fade_x_linear(0.0, TITLE_FADE).child(make_label().truncate_fade_width(0.0).mr(-END_CLEAR)).group_opacity(0.0, 1.0);
            el().key("title").grow(1.0).shrink().min_w(0.0).h_full().child(rest).child(hov)
        }
    };
    let cut = |e: El| e.transition(rune::Transition::none()).motion_intent(rune::MotionIntent::CUT);
    let tail_box = || el().key("tail").pin(None, Some((super::ROW_H - SLOT) * 0.5), Some(SLOT_END), None).size(SLOT, SLOT);
    let tail = (!is_editing).then(|| match drag_count {
        Some(n) => Some(cut(row().key("drag-count").pin(None, Some(5.0), Some(SLOT_END), None).h(18.0).min_w(18.0).px(5.0)
            .center().radius(9.0).fill(p.bg_accent).a11y_hidden().child(text(n.to_string()).font(BADGE_FONT).color(Color::WHITE)))),
        None if preview_only => status.map(|st| cut(tail_box().child(in_slot(st)))),
        None => {
            let close_uid: Rc<str> = uid.map_or_else(|| Rc::from(m.uid), Rc::clone);
            let close = with_prefixed_key("sec-close-", m.uid, |k| row().key(k))
                .role("button")
                .label(close_tab_label(&m.face.title))
                .focusable(true)
                .size(SLOT, SLOT)
                .center()
                .radius(4.0)
                .focus_inset(p)
                .hover(p.hover)
                .press(p.pressed)
                .on_press(move |s: &mut App, tx: &mut Tx| s.close_tab_animated(&close_uid, tx))
                .child(icon(&ic::XMARK_SMALL, 14.0).color(p.icon_muted));
            match (hover_none, status) {
                (true, Some(st)) => Some(cut(
                    side_by_side_slot("tail", st, close.instant_changes()).pin(
                        None,
                        Some((super::ROW_H - SLOT) * 0.5),
                        Some(SLOT_END),
                        None,
                    ),
                )),
                (_, status) => {
                    let status = status.or_else(|| draft_in_slot.then(|| super::super::pins::draft_mark(p)));
                    let close = if hover_none {
                        close
                    } else {
                        close.group_opacity(0.0, 1.0)
                    };
                    Some(cut(
                        tail_box()
                            .children(status.map(|st| in_slot(st).group_opacity(1.0, 0.0)))
                            .child(close.absolute(0.0, 0.0).instant_changes()),
                    ))
                }
            }
        }
    }).flatten();
    let fill = if m.active || lifted {
        p.pressed
    } else if m.marked {
        p.hover
    } else if m.picked {
        super::look::pick_fill(p)
    } else {
        Color::TRANSPARENT
    };
    let selection_ring = if p.forced { p.text } else { p.q.border_strong };
    // The marks after the title give way to the actions, as Recent's trail does.
    let give_way = |mark: El| match () {
        _ if always_acts => mark.opacity(0.0),
        _ if hover_acts => mark.group_opacity(1.0, 0.0),
        _ => mark,
    };
    let speaker = m.heard.map(|id| give_way(super::super::pins::speaker_mark(p, id).mr(if show_draft { 0.0 } else { mark_clear - 8.0 })));
    let draft_badge = show_draft.then(|| give_way(el().key("draft-badge").size(16.0, 16.0).center().mr(if preview_only && !has_status { 0.0 } else { 18.0 + tail_extra }).child(super::super::pins::draft_mark(p))));
    // Show on row's second line, under the title, as on Recent's rows.
    let design = m.line2.design;
    let line2 = design.second_line(p, m.line2.project, m.line2.server.as_deref(), age.as_deref(), meta);
    let two = line2.is_some();
    let row_h = if two { TWO_LINE_H } else { super::ROW_H };
    let pill = row().w_full().h(row_h).px(8.0).gap(8.0);
    // A two-line row hangs its avatar and slot from the first line, which centres where a
    // one-line row's does (14 pt down), so the slot and actions keep their place.
    let pill = if two { pill.items_start().pt(6.0) } else { pill.center_y() };
    let pill = pill
        .radius(6.0)
        .fill(p.bg_deep)
        .child(super::look::wash(fill))
        // The project's avatar leads only while its name isn't shown, as Recent's tile does.
        .children(has_avatar.then(|| el().size(16.0, 16.0).center().a11y_hidden().child(avatar)));
    let pill = if two {
        let line1 = row().key("line1").w_full().h(16.0).gap(8.0).center_y().child(title).children(speaker).children(draft_badge);
        pill.child(col().key("lines").grow(1.0).shrink().min_w(0.0).gap(LINE_GAP).child(line1).children(line2))
    } else {
        pill.child(title).children(speaker).children(draft_badge)
    };
    let acts = acts.map(|(bar, _)| {
        let bar = bar.pin(None, Some((super::ROW_H - ACTION_BTN) * 0.5), Some(acts_end), None);
        if always_acts { bar } else { bar.group_opacity(0.0, 1.0) }
    });
    // The age sits where the status would, or before the ✕ while it always shows.
    let slot_age = slot_age.map(|a| {
        let end = age_inset + if tail_extra > 0.0 { SLOT_END + SLOT + SLOT_GAP } else { SLOT_END };
        let a = cut(slot_age_el(a, 16.0, meta).h(SLOT).pin(None, Some((super::ROW_H - SLOT) * 0.5), Some(end), None));
        // Wider than the slot, it gives way to actions that always show, which start past the ✕.
        match () {
            _ if tail_extra > 0.0 || !has_close => a,
            _ if always_acts => a.opacity(0.0),
            _ => a.group_opacity(1.0, 0.0),
        }
    });
    let mut pill = pill.children(tail).children(slot_age).children(acts);
    pill = if lifted {
        pill.motion(super::GLIDE).elevate(p.floating)
    } else {
        let motion = if preview_only { super::GLIDE } else { Spring::NONE };
        pill.motion(motion).box_shadow(Pal::ring_in(super::look::pill_ring(p, m.picked)))
    };
    PillBuilt { pill, selection_ring, row_h }
}

/// Visual-only tab pill for the floating shell drag overlay (single tab, multi-tab stack, or
/// member row inside a dragged section block).
#[allow(clippy::too_many_arguments)]
pub(super) fn preview_tab(
    s: &App,
    p: &Pal,
    t: &crate::tabs::Tab,
    nav_order: &[String],
    show_hints: bool,
    lifted: bool,
    drag_count: Option<usize>,
    bare: bool,
) -> El {
    let active = !s.settings_open() && s.current_tab_str() == Some(t.uid_str());
    let shown = super::look::shown(s);
    let now_minute_ms = shown.time.then(|| s.now_minute_ms());
    let meta = tab_meta(s, t, nav_order, active, None, true, shown, now_minute_ms, &[], bare);
    let built = build_pill(s, p, &meta, None, false, None, show_hints, session_view::style::hover_none(), None, lifted, drag_count, true, bare);
    let row_h = built.row_h;
    let two = row_h > super::ROW_H;
    let stacked = drag_count.map(|_| {
        el().key("stack")
            .pin(Some(3.0), Some(3.0), Some(3.0), None)
            .h(row_h)
            .radius(6.0)
            .fill(p.bg_deep)
            .box_shadow(Pal::ring_in(built.selection_ring))
            .a11y_hidden()
    });
    let mut wrap = el().w_full().h(row_h).children(stacked).child(built.pill.key("pill"));
    if meta.muted {
        wrap = super::super::pins::marked_slot(wrap, muted_bell(p, two, super::ROW_H), meta.raw_mark);
    }
    wrap
}

fn close_tab_label(title: &str) -> String {
    let word = t!("common.closeTab");
    if title.is_empty() {
        word.to_owned()
    } else {
        format!("{word} {title}")
    }
}

#[allow(clippy::too_many_arguments)]
fn build_tab_row(
    s: &App,
    p: &Pal,
    m: &TabMeta<'_>,
    index: usize,
    ctx: RowCtx<'_>,
    place: super::look::Place,
    shift: f32,
    slot_key: &str,
    editing: Option<El>,
) -> El {
    let hidden_by_preview = place.hidden;
    let is_editing = editing.is_some();
    let has_avatar = m.draft || (!place.bare && m.line2.design.tile());
    let touch_cap = ctx.touch_caps.map(|(with_av, no_av)| if has_avatar { with_av } else { no_av });
    let uid: Rc<str> = Rc::from(m.uid);
    let built = build_pill(s, p, m, Some(&uid), m.single_title_layer, touch_cap, ctx.show_hints, ctx.hover_none, editing, false, None, false, place.bare);
    let row_h = built.row_h;
    let anchor: Rc<str> = with_prefixed_key("sec-tab-", m.uid, |k| Rc::from(k));
    let layout_uid = Rc::clone(&uid);
    let show_draft = m.has_draft && !is_editing;
    let mut r = built
        .pill
        .key(&anchor)
        .role("tab")
        .label(m.face.title.clone())
        .focus_selected(m.active)
        .focus_inset(p);
    if m.active {
        r = r.controls("panel-body");
    }
    if m.raw_mark.is_some() || m.muted || show_draft {
        r = r.description(super::super::pins::row_description(m.raw_mark, m.muted, show_draft));
    }
    r = r
        .hover(if m.active || hidden_by_preview || m.marked || is_editing { Color::TRANSPARENT } else { p.hover })
        .hover_group_focus()
        .on_layout_tx(move |s: &mut App, r: [f32; 4], tx: &mut Tx| {
            tx.live_only();
            let mut rects = s.kernel.slots.untracked(&LIVE).rects.borrow_mut();
            with_prefixed_key("row:", &layout_uid, |k| if let Some(entry) = rects.get_mut(k) { *entry = r; } else { rects.insert(k.to_owned(), r); });
        });
    if !is_editing {
        let (press_uid, middle_uid, hover_uid, drag_uid, menu_uid) =
            (Rc::clone(&uid), Rc::clone(&uid), Rc::clone(&uid), Rc::clone(&uid), Rc::clone(&uid));
        let hover_anchor = Rc::clone(&anchor);
        let target = m.target.clone();
        r = r
            .on_press(move |s: &mut App, tx: &mut Tx| sec::press(s, &press_uid, tx))
            .closable_tab(move |s: &mut App, tx: &mut Tx| s.close_tab_animated(&middle_uid, tx))
            .on_double_press(move |s: &mut App, tx: &mut Tx| {
                tx.instant();
                s.begin_rename(&target);
            })
            .on_pointer_move_local(|s: &mut App, p: rune::PointerEvent, tx: &mut Tx| {
                s.preview_pointer_moved([p.window_x, p.window_y], tx);
            })
            .on_hover_change(move |s: &mut App, inside, tx: &mut Tx| {
                s.hover_prefetch(&hover_uid, inside, tx);
                s.preview_hover_at(&hover_uid, &hover_anchor, inside, tx);
            })
            .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| sec::tab_drag(s, &drag_uid, index, d, tx))
            .on_secondary_press(move |s: &mut App, press: PointerPress, tx: &mut Tx| super::menu::tab(s, &menu_uid, press, tx));
    }
    let mut slot = super::apply_row_transition(
        el().key(slot_key).w_full().h(row_h + super::REACH * 2.0).py(super::REACH).motion(super::GLIDE),
        ctx.reduced_motion,
        ctx.virtual_band,
    );
    // A layout switch flies a tab between the titlebar's strip and the sidebar. A tab that just
    // moved within the list (into or out of a section) has no partner to fly from: it fades out
    // where it was and in where it lands (`row_motion`).
    if !place.moved {
        slot = with_stack_key_parts(&[crate::view::tab_strip::MATCHED, "-", m.uid], |k| slot.matched(k));
    }
    slot = slot
        .on_focus_within_change(move |s: &mut App, focused, tx: &mut Tx| {
            sec::on_band_focus(s, &uid, &anchor, focused, tx);
        })
        .child(r);
    if m.muted {
        slot = super::super::pins::marked_slot(slot, muted_bell(p, row_h > super::ROW_H, super::REACH + super::ROW_H), m.raw_mark);
    }
    slot = if place.over { slot.raise() } else { slot };
    if hidden_by_preview {
        slot.opacity(0.0).opacity_motion(rune::Spring::NONE).offset(0.0, 0.0).offset_motion(rune::Anim::INSTANT).motion_intent(rune::MotionIntent::CUT)
    } else {
        slot.opacity(1.0).opacity_motion(rune::Spring::NONE).offset(0.0, shift).motion_intent(rune::MotionIntent::CUT)
    }
}

/// `place`: whether it flies above the others (its section was just made) or hides behind the
/// overlay drag/settle preview.
pub(super) fn tab_row(
    s: &App,
    p: &Pal,
    t: &crate::tabs::Tab,
    index: usize,
    nav_order: &[String],
    ctx: RowCtx<'_>,
    place: super::look::Place,
) -> El {
    let uid = t.uid_str();
    let mut meta = tab_meta(s, t, nav_order, ctx.current_tab == Some(uid), ctx.menu_on, false, ctx.shown, ctx.now_minute_ms, ctx.actions, place.bare);
    let editing = crate::session_menu_view::field(s, p, &meta.target, UI_MED);
    let has_status = row_status(&meta).is_some();
    let has_slot_age = meta.line2.design.slot_age(meta.line2.age.is_some().then_some(""), has_status || meta.has_draft || meta.muted).is_some();
    meta.single_title_layer = editing.is_none() && !ctx.hover_none && !has_status && !has_slot_age && !meta.has_draft && meta.heard.is_none()
        && ctx.title_clear_w > 0.0
        && meta.act.as_ref().is_none_or(|(row, actions)| visible_action_count(row, actions) == 0)
        && title_matches_ui_dir(&meta.face.title)
        && rune::text::measure(&meta.face.title, &[], super::super::section_head::row_font(p, meta.active || meta.picked), None).0 <= ctx.title_clear_w;
    let shift = if place.hidden { 0.0 } else { sec::state(s).drag.tab_shift(uid) };
    if editing.is_some() || place.hidden || place.over || shift != 0.0 {
        return with_prefixed_key("sec-slot-", uid, |slot_key| {
            build_tab_row(s, p, &meta, index, ctx, place, shift, slot_key, editing)
        });
    }

    let touch_fit_count = ctx.touch_caps.and_then(|(with_av, no_av)| {
        if !has_status && !has_slot_age { return None; }
        let cap = if meta.draft || (!place.bare && meta.line2.design.tile()) {
            with_av
        } else {
            no_av
        };
        meta.act
            .as_ref()
            .map(|(row, actions)| fit_actions(row, actions, usize::from(cap)).1)
    });
    let project_key = meta.face.project.map(|pr| {
        (pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str())
    });
    let mut h = DefaultHasher::new();
    (
        (ctx.pal_key, ctx.icons_ver, ctx.scale_bits, ctx.font_epoch, ctx.locale_id),
        (ctx.hover_none, ctx.reduced_motion, ctx.virtual_band, ctx.show_hints, meta.single_title_layer, touch_fit_count),
        (uid, t.server.as_str(), t.id.as_str(), meta.draft, index, meta.heard, place.bare, place.moved),
        (meta.active, meta.picked, meta.marked, meta.raw_mark, meta.muted, meta.has_draft, meta.shortcut, meta.face.title.as_str(), meta.face.dir, project_key),
        (&meta.line2, meta.act.as_ref().map(|(row, actions)| (row.activity, row.hideable, *actions))),
    )
        .hash(&mut h);
    with_prefixed_key("sec-slot-", uid, |slot_key| {
        rune::memo(slot_key, h.finish(), || build_tab_row(s, p, &meta, index, ctx, place, 0.0, slot_key, None))
    })
}
