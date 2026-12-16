use super::*;
use std::rc::Rc;

use crate::inbox_model::{Entry, InboxStatus, age};
use crate::inbox_order::{Folds, Group, Order};
use crate::restore::{InboxUi, WorkingPlacement};
use crate::tabs::pins::{self, PinRef};
use opencode_i18n::t;

#[cfg(not(target_arch = "wasm32"))]
mod archived_peek_scene;
mod drafts;
mod menu;

pub(crate) use self::drafts::draft_ids;
pub(super) use self::drafts::restore_stamp;
use self::drafts::draft_card;
use self::menu::{open_menu, open_working_menu};

// Inbox: Desktop's Inbox layout in the sidebar (`shell/titlebar/inbox.tsx`): Drafts, Needs
// attention, the pinned and the recent sessions and Archived in a scrolling list, and Working
// on a shelf below it or in the list above Archived.

/// A card's title (`text-[13px] leading-4 font-medium tracking-[-0.04px]`).
const TITLE: TextStyle = TextStyle::new(13.0, 500.0).lh(16.0).tracking(-0.04);
/// The project line under it, and a group's header (`text-[13px] leading-4`).
const LINE: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);
const HEADER: TextStyle = TextStyle::new(13.0, 500.0).lh(16.0);
/// The age (`text-[12px] tabular-nums`).
const AGE: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0).tracking(-0.04).features("\"tnum\"");
/// Show more and Archived: a ghost-muted Button (`button.css`), 13/20, 440.
const BUTTON: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04).features("\"tnum\"");
/// The chevron's turn (`transition-transform`: 150 ms, Tailwind's default ease).
const TURN: Spring = Spring::new(0.15, 0.0);

/// The inbox in the sidebar's list slot. `inset` is the sidebar's start and end padding, which
/// the Working shelf's hairline bleeds across to the panel's edge.
pub(crate) fn inbox(s: &App, p: &Pal, inset: (f32, f32)) -> El {
    // Official `packages/app/src/shell/titlebar/inbox.tsx:538, 731-734` still gates rendering on
    // its 10-second `inbox.loading()` settle machine. We intentionally drop that 10 s spinner gate
    // here so loaded sessions, non-empty cached remote rows, and drafts paint immediately while
    // working roots promote from Working to Needs attention reactively as `/permission` and
    // `/form` land. Show Desktop's `Loader` (`flex justify-center p-2`) only while initial launch
    // is still waiting and there is nothing to show yet.
    if s.live()
        && crate::launch::waiting(s)
        && rune::Tracked::untracked(&s.sessions).is_empty()
        && !s.sidebar_inbox.has_other_server_rows()
        && draft_ids(s).is_empty()
    {
        return col().key("sidebar-inbox").role("list").label_static(t!("settings.general.row.interfaceMode.inbox")).w_full().grow(1.0).shrink().min_h(0.0).child(
            row().key("inbox-loading").w_full().padding(8.0).justify_center().child(rune_kit::Loader::new().build(&crate::palette::kit(p))),
        );
    }
    begin_age_region_pass(s);
    let InboxSnapshot { order, ui, drafts, items, epoch } = InboxSnapshot::of(s);
    // Only the rows in sight are built (a virtual list), whatever Show more shows: each row is
    // its session, and its card reads the session as it stands. The rows' places stand as the
    // groups' gaps did: 2 between cards, 8 under a header, 10 under a group and 2 between groups.
    let n = items.len();
    // The last group's own 10 of padding under it, then the list's 4.
    let pb = if matches!(items.last(), Some(Line::Card { .. } | Line::Draft { .. } | Line::More | Line::Toggle(_))) { 14.0 } else { 4.0 };
    let version = (order.generation, ui, drafts.to_vec());
    let (keys, built, pal) = (Rc::clone(&items), items, *p);
    let (key_order, built_order) = (order.clone(), order.clone());
    let (key_drafts, built_drafts) = (Rc::clone(&drafts), drafts);
    let built_epoch = epoch.clone();
    let list = col()
        .key("content")
        .w_full()
        .pb(pb)
        .growth(rune::GrowthSpec::default())
        .virtual_rows_key_with(
            n,
            // Most rows are a card and the 2 above it.
            CARD_H + 2.0,
            move |_: &App, i, emit| keys[i].emit_key(&key_order, &key_drafts, &epoch, emit),
            move |s: &App, i| {
                let row = el().w_full().pt(space_above(&built, i)).pb(space_below(&built, i)).child(built[i].build(s, &pal, &built_order, &built_drafts, &built_epoch));
                if matches!(built[i], Line::Card { .. }) { row.transition(super::tab_strip::place_change(*s.appearance_state.reduced_motion)) } else { row }
            },
        )
        .virtual_rows_version(version)
        .virtual_overscan(0.5, 0.25);
    col()
        .key("sidebar-inbox")
        .role("list")
        .label_static(t!("settings.general.row.interfaceMode.inbox"))
        .focus_group()
        .w_full().grow(1.0).shrink().min_h(0.0)
        // Home and End go to the inbox's first and last rows, built or not: the arrows' own Home
        // and End reach only the rows built. A row not built is scrolled to, which builds it.
        .on_key(|s: &mut App, ev: &rune::KeyEvent, tx: &mut Tx| {
            if ev.mods != rune::Mods::default() || !matches!(ev.key, rune::Key::Home | rune::Key::End) { return false; }
            let Some((row, key)) = end_key(s, ev.key == rune::Key::End) else { return false };
            // Focus goes on once the scroll has built its row: the next poll (`inbox_model::poll`).
            tx.scroll_into_view(row);
            s.sidebar_inbox.focus_next = Some((key, true));
            tx.wake_after(std::time::Duration::ZERO);
            true
        })
        .on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
            if (s.sidebar_inbox.height - r[3]).abs() > 0.5 { s.sidebar_inbox.height = r[3]; } else { tx.live_only(); }
        })
        .child(
            session_view::scroller::scroller("inbox-scroll")
                .build::<App>(
                    p,
                    super::sidebar::rows::bind_top_anchor(
                        s,
                        col().w_full().shrink().min_h(0.0),
                        |a| a.inbox,
                        |a| &mut a.inbox,
                    ),
                    list,
                )
                .grow(1.0),
        )
        .children((ui.working_placement == WorkingPlacement::Shelf && !order.group(Group::Working).is_empty()).then(|| working(s, p, &order, inset)))
}

/// A card's height (`InboxSessionCard`, 54pt): the list's estimate for rows it hasn't laid out.
const CARD_H: f32 = 54.0;

/// One row of the inbox's list.
#[derive(Clone, Copy, Debug)]
enum Line {
    Header(Group),
    /// Drafts' header (`sidebar.inbox.section.drafts`).
    Drafts,
    /// The draft tab `drafts[at]`, `pos` of `size`.
    Draft { at: usize, pos: usize, size: usize },
    /// The card of `order.rows[at]` in group `g`, `pos` of `size` there (A11Y: true for rows not built).
    Card { g: Group, at: usize, pos: usize, size: usize },
    /// Show more / Show less under Recent.
    More,
    Empty,
    /// The header of a group that folds: Working in the list, and Archived.
    Toggle(Group),
}

/// The list's rows in order: `drafts` drafts under their header, the open session's card when no
/// group shows it, Needs attention under its header, the pinned and the recent sessions under the
/// Recent header (`opencode#66494`, with Show more), Working when it isn't the shelf (peeking the
/// selected session when collapsed, `opencode#66500`), Archived under its toggle (peeking the
/// selected archived session when collapsed, `opencode#67280`), and the empty line.
fn items(order: &Order, ui: InboxUi, drafts: usize) -> Vec<Line> {
    let mut out = Vec::new();
    if drafts > 0 {
        out.push(Line::Drafts);
        out.extend((0..drafts).map(|at| Line::Draft { at, pos: at + 1, size: drafts }));
    }
    let card = |out: &mut Vec<Line>, g: Group, shows: &[usize]| {
        let size = shows.len();
        out.extend(shows.iter().enumerate().map(|(k, &at)| Line::Card { g, at, pos: k + 1, size }));
    };
    let folds = Folds::from(ui);
    card(&mut out, Group::Current, &order.shows(Group::Current, folds));
    let needs = order.shows(Group::Needs, folds);
    if !needs.is_empty() {
        out.push(Line::Header(Group::Needs));
        card(&mut out, Group::Needs, &needs);
    }
    // Recent shows its visible section header (`inbox.tsx:414-420`, `opencode#66494`).
    let recent = order.shows(Group::Recent, folds);
    if !recent.is_empty() {
        out.push(Line::Header(Group::Recent));
        card(&mut out, Group::Recent, &recent);
        if order.more {
            out.push(Line::More);
        }
    }
    // Between the active and the archived sessions when Working is not the bottom shelf; collapsed,
    // still shows the selected working session (`inbox.tsx:440-450`, `opencode#66500`).
    if ui.working_placement == WorkingPlacement::Inline && !order.group(Group::Working).is_empty() {
        out.push(Line::Toggle(Group::Working));
        let shown = order.shows(Group::Working, folds);
        if !shown.is_empty() {
            card(&mut out, Group::Working, &shown);
        }
    }
    if !order.group(Group::Archived).is_empty() {
        out.push(Line::Toggle(Group::Archived));
        card(&mut out, Group::Archived, &order.shows(Group::Archived, folds));
    }
    if order.is_empty() && drafts == 0 {
        out.push(Line::Empty);
    }
    out
}
/// What the list's row keys carry besides their element: the open session while it stands
/// first as the unheaded current row. A virtual list holds the reader's place when rows come in
/// above the ones in view, so that row coming in at the top of a list at its top would push
/// itself out of sight, where Desktop's list (a page at `scrollTop` 0) shows it. With every
/// row's key new, there's no place to hold and the list stays where it is.
fn epoch(items: &[Line], order: &Order) -> String {
    items.iter().find_map(|l| match l {
        Line::Card { g: Group::Current, at, .. } => Some(order.rows[*at].id.clone()),
        _ => None,
    }).unwrap_or_default()
}

struct InboxSnapshot {
    order: Rc<Order>,
    ui: InboxUi,
    drafts: Rc<[String]>,
    items: Rc<[Line]>,
    epoch: String,
}

impl InboxSnapshot {
    fn of(s: &App) -> Self {
        // Touch Inbox's structural tracked deps up front while keeping `RESTORE` and `recent_page`
        // untracked (narrowly covered by `sidebar::region_inputs` via `restore_stamp` / `list_stamp`).
        let _ = (
            &*s.source, &*s.route, &*s.sidebar_inbox, &*s.sidebar_inbox.branches, &*s.running,
            &*s.requests, &*s.pending, &*s.inboxes, &*s.projects, &*s.settings, s.settings_open(),
            &*s.appearance_state.icons,
            s.kernel.slots.get(&crate::permission::PERMISSION_SENT),
            s.kernel.slots.get(&crate::session_menu::MENUS),
            s.kernel.slots.get(&crate::tabs::pins::PINS),
        );
        let order = { let _paused = rune::tracked::Paused::new(); s.inbox_order() };
        let ui = s.kernel.slots.untracked(&crate::restore::RESTORE).inbox;
        let drafts: Rc<[String]> = Rc::from(draft_ids(s));
        let items: Rc<[Line]> = Rc::from(items(&order, ui, drafts.len()));
        let epoch = epoch(&items, &order);
        Self { order, ui, drafts, items, epoch }
    }
}

/// The inbox's first or (`last`) last row a key can reach, in the list or, open, the Working
/// shelf below it: the row to scroll to (the list's own key for one of its rows), and the
/// element to focus.
fn end_key(s: &App, last: bool) -> Option<(String, String)> {
    let snap = InboxSnapshot::of(s);
    let reach = |l: &Line| match l {
        Line::Card { at, .. } => Some(snap.order.rows[*at].key.clone()),
        Line::Draft { .. } => Some(l.element_key(&snap.order, &snap.drafts)),
        Line::More => Some("inbox-more".to_owned()),
        Line::Header(_) | Line::Drafts | Line::Empty | Line::Toggle(_) => None,
    }
    .map(|key| (l.key(&snap.order, &snap.drafts, &snap.epoch), key));
    let shelf: Vec<&crate::inbox_order::Shown> = if snap.ui.working_placement == WorkingPlacement::Shelf {
        snap.order.shows(Group::Working, Folds::from(snap.ui)).into_iter().map(|at| &snap.order.rows[at]).collect()
    } else {
        Vec::new()
    };
    let shelved = |r: &&crate::inbox_order::Shown| (r.key.clone(), r.key.clone());
    if last {
        shelf.last().map(shelved).or_else(|| snap.items.iter().rev().find_map(reach))
    } else {
        snap.items.iter().find_map(reach).or_else(|| shelf.first().map(shelved))
    }
}
/// Scrolls the inbox's row of the session keyed `key` (`Entry::key`) into view, just far enough
/// (`inbox.tsx` `navigate`'s `reveal`: `scrollIntoView({ block: "nearest" })`): a row of the
/// list by the list's own key for it, built or not, else the card on the Working shelf.
pub(crate) fn reveal(s: &App, key: &str, tx: &mut Tx) {
    let snap = InboxSnapshot::of(s);
    let card = format!("ib-{key}");
    let row = snap
        .items
        .iter()
        .find(|l| match l {
            Line::Card { at, .. } => snap.order.rows[*at].key == card,
            Line::Draft { at, .. } => snap.drafts[*at] == key,
            _ => false,
        })
        .map(|l| l.key(&snap.order, &snap.drafts, &snap.epoch));
    tx.scroll_into_view(row.unwrap_or(card));
}

/// The room above row `i`, as the groups' gaps and padding laid it out, less what the row above
/// holds under itself ([`space_below`]).
fn space_above(items: &[Line], i: usize) -> f32 {
    let Some(prev) = i.checked_sub(1).map(|j| items[j]) else { return 0.0 };
    let gap = match (prev, items[i]) {
        // Under a group: its 10 of padding and the list's 2. A group shut is its header alone.
        (Line::Card { .. } | Line::More | Line::Draft { .. } | Line::Toggle(_), Line::Header(_) | Line::Toggle(_)) => 12.0,
        // Drafts' group ends with its own 10 before the open session's card too.
        (Line::Draft { .. }, Line::Card { .. }) => 12.0,
        // Recent has no header: its first card stands a group's room under the cards above it.
        (Line::Card { g: above, .. }, Line::Card { g, .. }) if above != g => 12.0,
        (Line::Header(_) | Line::Drafts | Line::Toggle(_), _) | (_, Line::More) => 8.0,
        _ => 2.0,
    };
    gap - space_below(items, i - 1)
}

/// The room under row `i` that its own row holds: a header keeps 6 of the 8 under it, so the gap
/// stays put when the row after it leaves, rather than that row's 2 growing to 8 as the next comes up.
fn space_below(items: &[Line], i: usize) -> f32 {
    if matches!(items[i], Line::Header(_) | Line::Drafts | Line::Toggle(_)) && i + 1 < items.len() { 6.0 } else { 0.0 }
}

impl Line {
    /// The list's key for the row: `line-` and its group-scoped card key (or element key for
    /// non-cards), plus the list's [`epoch`] when it has one. Scoping cards by group prevents
    /// scroll anchoring from chasing a card across section transitions while [`Self::element_key`]
    /// stays unchanged for DOM identity and focus.
    fn key(&self, order: &Order, drafts: &[String], epoch: &str) -> String {
        let base = match self {
            Line::Card { g, at, .. } => format!("{}\0{}", group_id(*g), order.rows[*at].key),
            _ => self.element_key(order, drafts),
        };
        if epoch.is_empty() {
            return format!("line-{base}");
        }
        format!("line-{base}@{epoch}")
    }

    fn emit_key(&self, order: &Order, drafts: &[String], epoch: &str, emit: &mut dyn FnMut(&str)) {
        let parts: [&str; 4] = match self {
            Line::Card { g, at, .. } => ["line-", group_id(*g), "\0", &order.rows[*at].key],
            Line::Header(g) | Line::Toggle(g) => ["line-inbox-", group_id(*g), "-header", ""],
            Line::Drafts => ["line-inbox-drafts-header", "", "", ""],
            Line::Draft { at, .. } => ["line-ib-", &drafts[*at], "", ""],
            Line::More => ["line-inbox-more", "", "", ""],
            Line::Empty => ["line-inbox-empty", "", "", ""],
        };
        let suffix = if epoch.is_empty() { ["", ""] } else { ["@", epoch] };
        let (mut buf, mut len) = ([0u8; 256], 0usize);
        for part in parts.into_iter().chain(suffix) {
            let Some(dst) = len.checked_add(part.len()).and_then(|e| buf.get_mut(len..e)) else { emit(&self.key(order, drafts, epoch)); return; };
            dst.copy_from_slice(part.as_bytes());
            len += part.len();
        }
        if let Ok(s) = std::str::from_utf8(&buf[..len]) { emit(s); }
    }

    fn element_key(&self, order: &Order, drafts: &[String]) -> String {
        match self {
            Line::Header(g) | Line::Toggle(g) => format!("inbox-{}-header", group_id(*g)),
            Line::Drafts => "inbox-drafts-header".into(),
            Line::Draft { at, .. } => format!("ib-{}", drafts[*at]),
            Line::Card { at, .. } => order.rows[*at].key.clone(),
            Line::More => "inbox-more".into(),
            Line::Empty => "inbox-empty".into(),
        }
    }

    fn build(&self, s: &App, p: &Pal, order: &Order, drafts: &[String], current_epoch: &str) -> El {
        match *self {
            Line::Header(g) => header(p, group_id(g), group_label(g)),
            Line::Drafts => header(p, "drafts", t!("sidebar.inbox.section.drafts")),
            Line::Draft { at, pos, size } => match s.tab(&drafts[at]) {
                Some(tab) => draft_card(s, p, tab).position_in_set(pos, size),
                None => el().key(self.element_key(order, drafts)).h(CARD_H),
            },
            Line::Toggle(Group::Archived) => {
                let open = s.kernel.slots.untracked(&crate::restore::RESTORE).inbox.archived_expanded;
                toggle_header(s, p, order, Group::Archived, open, false, App::toggle_inbox_archived)
            }
            Line::Toggle(_) => working_header(s, p, order, s.kernel.slots.untracked(&crate::restore::RESTORE).inbox.working_expanded),
            Line::Card { g, at, pos, size } => {
                let entry = { let _paused = rune::tracked::Paused::new(); s.inbox_entry_of(&order.rows[at].server, &order.rows[at].id) };
                match entry {
                    Some(e) => card(s, p, &e, false, g, current_epoch, Some((pos, size)), None),
                    // Gone since the rows were read: the next reading drops it.
                    None => el().key(self.element_key(order, drafts)).h(CARD_H),
                }
            }
            Line::More => {
                let label = if s.kernel.slots.untracked(&crate::restore::RESTORE).inbox.recent_expanded { t!("sidebar.inbox.showLess") } else { t!("sidebar.inbox.showMore") };
                // Focus stays on the button, which goes to the group's end as Show less, and
                // the list stays where it is (`inbox.tsx`: the same button, its label changed).
                ghost_button(p, "inbox-more", label).on_press(|s: &mut App, tx: &mut Tx| {
                    if !tx.by_keys() { s.inbox_focus.note_pointer(); }
                    tx.instant();
                    let opening = !s.kernel.slots.get(&crate::restore::RESTORE).inbox.recent_expanded;
                    s.toggle_inbox_recent();
                    // That holds while the button's new place is one the list still builds,
                    // about two list heights past the view. Further down the list drops the
                    // row, and its focus would land on the last card built, out of sight, for
                    // the next Return to open. So past a list height and a half of new rows,
                    // focus goes to the first row the press brought, where the button stood.
                    let order = s.inbox_order();
                    let first = order.pinned + crate::inbox_model::RECENT_LIMIT;
                    let brought = order.group(Group::Recent).len().saturating_sub(first);
                    let near = brought as f32 * (CARD_H + 2.0) <= 1.5 * s.sidebar_inbox.height;
                    if opening && !near && let Some(row) = order.group(Group::Recent).get(first) {
                        tx.focus(row.key.clone(), s.inbox_focus.ring());
                    }
                })
            }
            // `px-1.5 py-2`, a block whose words wrap at the sidebar's width (`inbox.tsx:421`).
            // `inbox.tsx`: `text-[13px] leading-4 text-v2-text-text-faint` (no negative tracking).
            Line::Empty => col().key("inbox-empty").w_full().px(6.0).py(8.0).child(text(t!("sidebar.inbox.empty")).font(TextStyle::new(13.0, 440.0).lh(16.0)).color(p.faint).wrap().w_full()),
        }
    }
}

fn group_id(g: Group) -> &'static str {
    match g {
        Group::Current => "current",
        Group::Needs => "needs",
        Group::Recent => "recent",
        Group::Working => "working",
        Group::Archived => "archived",
    }
}

fn group_label(g: Group) -> &'static str {
    match g {
        Group::Needs => t!("sidebar.inbox.section.needsAttention"),
        Group::Working => t!("sidebar.inbox.section.working"),
        Group::Archived => t!("sidebar.inbox.section.archived"),
        Group::Current | Group::Recent => t!("sidebar.inbox.section.recent"),
    }
}

/// Which of the inbox's two scroll areas.
/// A plain `overflow-y-auto` area, with `scrollbar.css`'s bar in the gutter it takes while it overflows.
fn scroller(p: &Pal, key: &str, content: El) -> El {
    session_view::scroller::scroller(key).build::<App>(p, col().w_full().shrink().min_h(0.0), content)
}

/// Working sessions, in a shelf pinned below the list: at most 40% of the inbox, behind a
/// full-bleed hairline. Collapsed, still shows the selected working session (`opencode#66500`).
fn working(s: &App, p: &Pal, order: &Order, inset: (f32, f32)) -> El {
    let ui = s.kernel.slots.untracked(&crate::restore::RESTORE).inbox;
    let open = ui.working_expanded;
    let shown = order.shows(Group::Working, Folds::from(ui));
    let mut shelf = col()
        .key("inbox-working").role("group").label_static(t!("sidebar.inbox.section.working"))
        .w_full().gap(8.0).pt(7.0)
        .on_secondary_press(|s: &mut App, press: rune::PointerPress, tx: &mut Tx| open_working_menu(s, press, tx))
        // From 1pt into the sidebar to 1pt short of the panel, past the 8pt gutter (`--sidebar-divider-bleed`).
        .child(el().key("inbox-working-rule").pin(Some(1.0 - inset.0), Some(0.0), Some(1.0 - inset.1 - 8.0), None).h(1.0).fill(p.border_muted))
        .child(working_header(s, p, order, open));
    if s.sidebar_inbox.height > 0.0 { shelf = shelf.max_h(s.sidebar_inbox.height * 0.4); }
    if !shown.is_empty() {
        let reduced_motion = *s.appearance_state.reduced_motion;
        let rows = col().key("content").w_full().gap(2.0).growth(rune::GrowthSpec::default())
            .children(shown.into_iter().filter_map(|at| { let _paused = rune::tracked::Paused::new(); s.inbox_entry_of(&order.rows[at].server, &order.rows[at].id) }).map(|e| card(s, p, &e, true, Group::Working, "", None, Some(reduced_motion))));
        shelf = shelf.child(scroller(p, "inbox-working-rows", rows));
    }
    shelf
}

/// A group's 24pt header: 13/16 medium, muted.
fn header(p: &Pal, id: &str, label: &str) -> El {
    row().key(format!("inbox-{id}-header")).h(24.0).w_full().px(8.0).gap(6.0).center_y().child(text(label).font(HEADER).color(p.muted).truncate())
}

/// The Working header, on the shelf or in the list: its label shimmers while it's shut.
fn working_header(s: &App, p: &Pal, order: &Order, open: bool) -> El {
    toggle_header(s, p, order, Group::Working, open, !open, App::toggle_inbox_working)
        .on_secondary_press(|s: &mut App, press: rune::PointerPress, tx: &mut Tx| open_working_menu(s, press, tx))
}

/// The header of a group that folds (`SectionHeader` with `onToggle`): a toggle whose chevron
/// turns shut, and whose label shimmers when `shimmer`.
fn toggle_header(s: &App, p: &Pal, order: &Order, g: Group, open: bool, shimmer: bool, on_toggle: fn(&mut App)) -> El {
    let label = if shimmer {
        session_view::working::shimmer(s, p, group_label(g), HEADER)
    } else {
        text(group_label(g)).key("label").font(HEADER).color(p.muted).group_color(p.text)
    };
    let chevron = icon(&ic::FILL_TRIANGLE_DOWN, 14.0).key("chevron").color(p.muted).group_color(p.text)
        .icon_rotation(if open { 0.0 } else { -std::f32::consts::FRAC_PI_2 }).mirror_in_rtl().motion(TURN);
    let button = row().key(format!("inbox-{}-header", group_id(g))).role("button").label_static(group_label(g)).expanded(open)
        .h(24.0).w_full().px(8.0).gap(6.0).center_y().radius(6.0).focus_inset(p).hover_group()
        .on_press(move |s: &mut App, tx: &mut Tx| {
            if !tx.by_keys() { s.inbox_focus.note_pointer(); }
            tx.instant();
            on_toggle(s);
        })
        .child(label).child(chevron);
    drafts::folded_header(s, p, order, g, open, button)
}

/// A ghost-muted, full-width Button with its label at the start (`w-full justify-start px-2`).
fn ghost_button(p: &Pal, key: &str, label: &str) -> El {
    row().key(key).role("button").label(label).h(28.0).w_full().px(8.0).gap(6.0).center_y().radius(6.0)
        .focus_inset(p).hover(p.hover).press(p.pressed)
        .child(text(label).font(BUTTON).color(p.muted))
}

fn sub_label(p: &Pal, label: String) -> El {
    text(label).font(LINE).color(p.muted).shrink().min_w(0.0).truncate().dir(rune::Direction::Auto)
}

#[allow(clippy::too_many_arguments)]
fn inbox_card_base(s: &App, p: &Pal, key: String, title: String, project: Option<&model::Project>, name: &str, selected: bool, highlighted: bool, pin: Option<El>, sub: El) -> El {
    // Title and project in their own direction (`inbox.tsx:610`, `:625`).
    let head = row().key("head").w_full().h(16.0).gap(8.0).center_y()
        .child(el().key("avatar").size(16.0, 16.0).center().child(crate::icons::badge(s, p, project, name)))
        .child(text(title.clone()).font(TITLE).color(p.text).grow(1.0).shrink().min_w(0.0).truncate().dir(rune::Direction::Auto))
        .children(pin);
    let card = col().key(key).role("button").label(title).w_full().h(CARD_H).padding(8.0).gap(6.0).radius(6.0)
        .focus_inset(p).focusable(true).focus_selected(selected).child(head).child(sub);
    if highlighted { card.fill(p.pressed) } else { card.hover(p.hover) }
}

fn on_card_focus_change(s: &mut App, focused: bool, key: &str, group: Group, in_shelf: bool, card_epoch: &str, tx: &mut Tx) {
    use crate::session::inbox::focus::{self, FocusEffect, FocusEvent};
    if s.tab_layout() != crate::layout_state::TabLayout::Inbox { tx.live_only(); return; }
    if focused {
        let order = focus::visible_card_keys(s);
        let _ = focus::step(&mut s.inbox_focus, FocusEvent::Focused { key: key.to_owned(), group, in_shelf, epoch: card_epoch.to_owned(), order, ring: tx.focus_visible() });
        tx.live_only();
        return;
    }
    let suppressed = s.composer.focused || s.settings_open() || s.popup.is_open() || tx.focused() == Some("prompt");
    let snap = InboxSnapshot::of(s);
    let (now_group, now_in_shelf) = focus::card_location(&snap.order, Folds::from(snap.ui), snap.ui.working_placement, key);
    let now_order = focus::visible_card_keys_from(&snap.order, snap.ui, &snap.drafts);
    let effects = focus::step(&mut s.inbox_focus, FocusEvent::Blurred { key, now_group, now_in_shelf, now_epoch: &snap.epoch, now_order: &now_order, suppressed });
    if effects.is_empty() { tx.live_only(); return; }
    for FocusEffect::Focus { key, ring, scroll } in effects {
        if scroll {
            if let Some(entry_key) = key.strip_prefix("ib-") { reveal(s, entry_key, tx); }
            s.sidebar_inbox.focus_next = Some((key.clone(), ring));
            tx.wake_after(std::time::Duration::ZERO);
        }
        tx.focus(key, ring);
    }
}

/// `InboxSessionCard`: 54pt, two lines. The title, then the project, its worktree and branch
/// marks, and at the end the status and the age. Memoized per card (`ib-{key}`) so changing
/// one session rebuilds only the affected card(s).
#[allow(clippy::too_many_arguments)]
fn card(
    s: &App,
    p: &Pal,
    e: &Entry<'_>,
    in_shelf: bool,
    group: Group,
    card_epoch: &str,
    pos_size: Option<(usize, usize)>,
    shelf_reduced_motion: Option<bool>,
) -> El {
    let info = e.session;
    let selected = s.inbox_selected(e);
    let project = e.project;
    let key = e.key();
    let card_key = format!("ib-{key}");
    let sel_press = format!("inbox:{key}");
    let highlighted = selected || super::sidebar::selection::is_selected(s, &sel_press);
    let archived = info.is_archived();
    let pinned = pins::state(s).doc.is_pinned(&PinRef::new(e.server.clone(), info.id.clone()));
    let has_draft = super::sidebar::pins::session_has_draft(s, e.server, &info.id, selected);
    let server_tag = crate::servers::runtime::tag(e.server);
    let min_ms = s.now_minute_ms();
    let live_age = e.status == InboxStatus::Working
        && e.since.is_some_and(|since| min_ms.saturating_sub(since) < 60_000);
    let age_label = (!live_age)
        .then(|| age(e.status, e.since, min_ms))
        .flatten();
    let routed = matches!(&*s.route, Route::Session { id: r, server } if server == e.server && s.root_of(r) == info.id);
    let switch_spring = routed.then(|| s.switch_spring()).flatten();
    let project_key = project.map(|pr| {
        (pr.id.as_str(), pr.name.as_str(), pr.directory.as_str(), pr.icon.source(&pr.id), pr.icon.color.as_str())
    });
    let row_ver = {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            session_view::scroller::device_scale().to_bits(),
            (rune::Tracked::id(&s.appearance_state.icons), rune::Tracked::version(&s.appearance_state.icons)),
            (key.as_str(), &*info.title, info.directory.as_str(), project_key, server_tag.as_deref()),
            (e.worktree, e.branch, e.status, e.since, live_age, age_label.as_deref(), e.waiting(), archived),
            (selected, highlighted, pinned, has_draft, in_shelf, group, card_epoch, pos_size, shelf_reduced_motion),
            (routed, switch_spring.map(|sp| (sp.duration.to_bits(), sp.bounce.to_bits()))),
        )
            .hash(&mut h);
        h.finish()
    };
    rune::memo(card_key.as_str(), row_ver, || {
        let name = project_or_dir(project, &info.directory);
        let title = crate::tabs::tab_title(&info.title);
        let mut place = row().key("place").grow(1.0).shrink().min_w(0.0).gap(8.0).center_y().clip_x().child(sub_label(p, name.clone()));
        if e.worktree {
            place = place.child(icon(&ic::OUTLINE_WORKTREE, 16.0).key("worktree").color(p.icon_muted).help(info.directory.clone()).help_side(rune::Side::Right));
        }
        if let Some(branch) = e.branch {
            place = place.child(icon(&ic::BRANCH, 16.0).key("branch").color(p.icon_muted).help(branch.to_owned()).help_side(rune::Side::Right));
        }
        // The session's server, where tabs of several servers mix (`servers.tag`): a 16 pt server
        // glyph at the line's start, under the avatar, naming it on hover (`inbox.tsx:617-623`).
        let server = server_tag.map(|name| {
            el().key("server").absolute(0.0, 0.0).size(16.0, 16.0).center().label(name.clone()).help(name).help_side(rune::Side::Right).child(icon(&SERVER, 16.0).color(p.icon_muted))
        });
        let mut end = row().key("end").gap(6.0).center_y();
        if has_draft { end = end.child(super::sidebar::pins::draft_mark_right(p)); }
        match e.status {
            InboxStatus::Ready => {}
            InboxStatus::Queued(count) => {
                end = end.child(text(opencode_i18n::plural!("session.queue.count", count)).key("queued").font(AGE).color(p.muted));
            }
            InboxStatus::Working => end = end.child(activity_ring(p)),
            status => {
                use session_view::style::{DOT, Dot, status_dot};
                let dot = match status {
                    InboxStatus::Approval | InboxStatus::Input => Dot::Attention,
                    InboxStatus::Failed => Dot::Failed,
                    _ => Dot::Unread,
                };
                end = end.child(el().key("dot").child(status_dot(p, dot, DOT)));
            }
        }
        if let Some(since) = e.since.filter(|_| live_age) {
            end = end.child(working_age_leaf(
                s,
                in_shelf,
                &key,
                since,
                p.faint,
                opencode_i18n::locale().id(),
            ));
        } else if let Some(label) = age_label {
            end = end.child(text(label).key("age").font(AGE).color(p.faint));
        }
        let (id, menu_id, sel_ctx) = (key.clone(), key.clone(), sel_press.clone());
        // `inbox.tsx` `InboxSessionCard`: a pinned session's pin after its title, muted.
        let pin = pinned.then(|| icon(&PIN, 16.0).key("pin").color(p.icon_muted).label_static(t!("sidebar.recent.pinned")));
        let follow_key = card_key.clone();
        let card_epoch = card_epoch.to_owned();
        let sub = row().key("sub").w_full().h(16.0).pl(24.0).gap(8.0).center_y().children(server).child(place).child(end);
        // Follow a focused session card across section/placement/epoch remounts, and rescue focus
        // to a surviving neighbour on removal or section collapse; show ring and scroll only when
        // driven by NAVIGATION keys (`focus-rescue.tsx:58-209`, `inbox.tsx:329`, `opencode#65690`, `opencode#66547`).
        let mut card = inbox_card_base(s, p, card_key.clone(), title, project, &name, selected, highlighted, pin, sub)
            .on_focus_change(move |s: &mut App, focused: bool, tx: &mut Tx| {
                on_card_focus_change(s, focused, &follow_key, group, in_shelf, &card_epoch, tx);
            })
            .on_press(move |s: &mut App, tx: &mut Tx| {
                if !tx.by_keys() { s.inbox_focus.note_pointer(); }
                if !super::sidebar::selection::handle_press(s, &sel_press, tx) { s.open_inbox_session(&id, tx); }
            })
            .on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| {
                s.inbox_focus.note_pointer();
                if !super::sidebar::selection::handle_context_menu(s, &sel_ctx, press, tx) { open_menu(s, &menu_id, archived, press, tx); }
            });
        // The routed session's tab becomes this card as the layout switches, Settings open or not
        // (`tab_strip::active_flight`): 28 tall in Side tabs, 54 here; SETTLE, or GLIDE from Top tabs.
        if routed {
            card = card.matched(super::tab_strip::active_flight(&key, in_shelf)).matched_crop();
            if let Some(spring) = switch_spring {
                card = card.motion(spring);
            }
        }
        // An archived session is dimmed, but not while it waits on a person: it stands in Needs
        // attention then (`inbox.tsx` `InboxSessionCard`, opencode#66327).
        if archived && !highlighted && !e.waiting() {
            card = card.opacity(0.5);
        }
        if let Some((pos, size)) = pos_size {
            card = card.position_in_set(pos, size);
        }
        if has_draft { card = card.description(super::sidebar::pins::inbox_draft_description(e.status)); }
        if let Some(reduced_motion) = shelf_reduced_motion {
            card = card.transition(super::tab_strip::place_change(reduced_motion));
        }
        card
    })
}

/// Hard upper bound on per-window working-age retained regions.
const MAX_AGE_REGIONS: usize = 128;

#[derive(Default)]
struct AgeRegionsInner {
    pass: u64,
    /// Per-placement (`0 = list`, `1 = shelf`) retained working-age leaves keyed by session id.
    entries: [rustc_hash::FxHashMap<String, (rune::RetainedRegion, u64)>; 2],
}

impl AgeRegionsInner {
    fn len(&self) -> usize { self.entries[0].len() + self.entries[1].len() }

    fn prune_unmounted(&mut self, max_age: u64) {
        let pass = self.pass;
        for map in &mut self.entries {
            map.retain(|_, (r, seen)| r.is_mounted() || pass.wrapping_sub(*seen) <= max_age);
        }
    }

    fn enforce_cap(&mut self, max_len: usize) {
        if self.len() <= max_len { return; }
        self.prune_unmounted(0);
        let pass = self.pass;
        while self.len() > max_len {
            let victim = self
                .entries
                .iter()
                .enumerate()
                .flat_map(move |(slot, map)| {
                    map.iter()
                        .filter(move |(_, (_, seen))| *seen != pass)
                        .map(move |(k, (r, seen))| (r.is_mounted(), *seen, slot, k))
                })
                .min_by_key(|&(mounted, seen, _, _)| (mounted, seen))
                .map(|(_, _, slot, k)| (slot, k.clone()));
            let Some((slot, key)) = victim else { break };
            self.entries[slot].remove(&key);
        }
    }
}

/// Per-window working-age [`rune::RetainedRegion`] cache in [`opencode_kernel::StateSlots`] so
/// closed windows release their entries automatically.
#[derive(Default)]
pub(crate) struct AgeRegions(std::cell::RefCell<AgeRegionsInner>);

impl AgeRegions {
    /// Sweeps unmounted working-age regions and shrinks slack table capacity during reclaim.
    pub(crate) fn trim(&self) {
        let Ok(mut state) = self.0.try_borrow_mut() else { return };
        for map in &mut state.entries {
            map.retain(|_, (region, _)| region.is_mounted());
            map.shrink_to_fit();
        }
    }

    /// Owned heap bytes retained by this window's working-age region cache.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        let Ok(state) = self.0.try_borrow() else { return 0 };
        state.entries.iter().fold(0usize, |acc, map| {
            let table = map.capacity().saturating_mul(size_of::<String>() + size_of::<(rune::RetainedRegion, u64)>() + 1);
            let keys = map.keys().fold(0usize, |kacc, k| kacc.saturating_add(k.capacity()));
            acc.saturating_add(table).saturating_add(keys)
        })
    }
}

/// Static slot handle registering per-window [`AgeRegions`] in `kernel::build`.
pub(crate) static AGE_REGIONS: opencode_kernel::Slot<AgeRegions> = opencode_kernel::Slot::new();

/// Advances the per-pass generation, sweeps unmounted handles every pass, and enforces `<= 128`.
fn begin_age_region_pass(s: &App) {
    let Some(slot) = s.kernel.slots.try_untracked(&AGE_REGIONS) else { return };
    let mut state = slot.0.borrow_mut();
    state.pass = state.pass.wrapping_add(1);
    state.prune_unmounted(1);
    state.enforce_cap(MAX_AGE_REGIONS);
}

fn working_age_now(s: &App, since: i64) -> i64 {
    if (*s.now_ms).saturating_sub(since) >= 60_000 {
        s.now_minute_ms().max(since.saturating_add(60_000))
    } else {
        s.now_second_ms()
    }
}

/// Isolated 1 Hz working-age leaf (`< 60 s`) backed by a per-window `RetainedRegion` so reading
/// `NOW_SECOND` never propagates into `card`, `"sidebar-list"`, or `"sidebar-contents"`. Disarms
/// its 1 Hz subscription right at the exact 60-second boundary without jumping backwards.
fn working_age_leaf(s: &App, in_shelf: bool, key: &str, since: i64, faint: Color, locale: &'static str) -> El {
    let fallback = || {
        let now = working_age_now(s, since);
        el().key(format!("age-{key}")).child(text(age(InboxStatus::Working, Some(since), now).unwrap_or_default()).font(AGE).color(faint))
    };
    let Some(slot) = s.kernel.slots.try_untracked(&AGE_REGIONS) else { return fallback() };
    let mut state = slot.0.borrow_mut();
    let (pass, bucket) = (state.pass, usize::from(in_shelf));
    let build = |region: &rune::RetainedRegion| {
        el().key(format!("age-{key}")).retained(region, move |s: &App, _cx: &mut rune::Cx<App>| {
            let now = working_age_now(s, since);
            rune::memo("age-text", (since, now, faint, locale), || {
                text(age(InboxStatus::Working, Some(since), now).unwrap_or_default()).font(AGE).color(faint)
            })
        })
    };
    if let Some((region, last_seen)) = state.entries[bucket].get_mut(key) {
        *last_seen = pass;
        return build(region);
    }
    if state.len() >= MAX_AGE_REGIONS {
        state.enforce_cap(MAX_AGE_REGIONS - 1);
        if state.len() >= MAX_AGE_REGIONS {
            drop(state);
            return fallback();
        }
    }
    let (region, _) = state.entries[bucket].entry(key.to_owned()).or_insert_with(|| (rune::RetainedRegion::new(), pass));
    build(region)
}

/// Desktop's `pin` glyph (`packages/ui/src/icons/catalog.ts`).
static PIN: Icon = Icon {
    name: "pin",
    view: 16.0,
    body: r#"<path d="M9.5 2.5L13.5 6.5M10.5 3.5L7.5 6.5H5.5L9.5 10.5V8.5L12.5 5.5M7.5 8.5L2.5 13.5" stroke-linecap="round" stroke-linejoin="round" stroke="currentColor"/>"#,
};

/// Desktop's `server` glyph (`additional-icons.ts`), on a 20 pt grid drawn at 16.
static SERVER: Icon = Icon {
    name: "server",
    view: 20.0,
    body: r#"<rect x="3.35547" y="1.92969" width="13.2857" height="16.1429" stroke="currentColor"/><rect x="3.35547" y="11.9297" width="13.2857" height="6.14286" stroke="currentColor"/><rect x="12.8555" y="14.2852" width="1.42857" height="1.42857" fill="currentColor"/><rect x="10" y="14.2852" width="1.42857" height="1.42857" fill="currentColor"/>"#,
};
