use super::*;
use std::rc::Rc;

use crate::inbox_model::{Entry, InboxStatus, age};
use crate::inbox_order::{Folds, Group, Order};
use crate::popup::{self, Item, Menu};
use crate::restore::{InboxUi, WorkingPlacement};
use crate::tabs::pins::{self, PinRef};
use opencode_i18n::t;

// ---------------------------------------------------------------------------------------------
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
    if s.sidebar_inbox.loading() {
        // Until the first load settles: Desktop's `Loader`, centred 8 in (`flex justify-center p-2`).
        return col().key("sidebar-inbox").role("list").label_static(t!("settings.general.row.interfaceMode.inbox")).w_full().grow(1.0).shrink().min_h(0.0).child(
            row().key("inbox-loading").w_full().padding(8.0).justify_center().child(rune_kit::Loader::new().build(&crate::palette::kit(p))),
        );
    }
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
        .virtual_rows(
            n,
            // Most rows are a card and the 2 above it.
            CARD_H + 2.0,
            move |_: &App, i| keys[i].key(&key_order, &key_drafts, &epoch).into(),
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
        // The list's own menu, opened anywhere outside a card (`InboxSessionList`'s `menu`).
        .on_secondary_press(|s: &mut App, press: rune::PointerPress, tx: &mut Tx| open_list_menu(s, press, tx))
        .child(scroller(p, "inbox-scroll", list).grow(1.0))
        .children((ui.working_placement == WorkingPlacement::Shelf && !order.group(Group::Working).is_empty()).then(|| working(s, p, &order, inset)))
}

/// The list's menu: where Working sessions go (`sidebar.inbox.working.placement`).
fn open_list_menu(s: &mut App, at: rune::PointerPress, tx: &mut Tx) {
    let placed = s.kernel.slots.get(&crate::restore::RESTORE).inbox.working_placement;
    let option = |at: WorkingPlacement, label: &str| Item::new(at.name(), label).radio(placed == at);
    let places = Menu::new(t!("sidebar.inbox.working.placement"))
        .item(option(WorkingPlacement::Shelf, t!("sidebar.inbox.working.shelf")))
        .item(option(WorkingPlacement::Inline, t!("sidebar.inbox.working.inline")));
    let menu = Menu::new(t!("settings.general.row.interfaceMode.inbox")).submenu("working", t!("sidebar.inbox.working.placement"), places);
    tx.instant();
    popup::open(s, menu, at, tx, |s: &mut App, picked, tx| {
        let at = match picked {
            Some("shelf") => WorkingPlacement::Shelf,
            Some("inline") => WorkingPlacement::Inline,
            _ => return,
        };
        tx.instant();
        s.place_inbox_working(at);
    });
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
    /// The list's key for the row: `line-` and its element's, so a key names one element, and
    /// the list's [`epoch`] when it has one.
    fn key(&self, order: &Order, drafts: &[String], epoch: &str) -> String {
        if epoch.is_empty() {
            return format!("line-{}", self.element_key(order, drafts));
        }
        format!("line-{}@{epoch}", self.element_key(order, drafts))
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
                toggle_header(s, p, Group::Archived, open, false, App::toggle_inbox_archived)
            }
            Line::Toggle(_) => working_header(s, p, s.kernel.slots.untracked(&crate::restore::RESTORE).inbox.working_expanded),
            Line::Card { g, at, pos, size } => {
                let entry = { let _paused = rune::tracked::Paused::new(); s.inbox_entry_of(&order.rows[at].server, &order.rows[at].id) };
                match entry {
                    Some(e) => card(s, p, &e, false, g, current_epoch).position_in_set(pos, size),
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
        // From 1pt into the sidebar to 1pt short of the panel, past the 8pt gutter (`--sidebar-divider-bleed`).
        .child(el().key("inbox-working-rule").pin(Some(1.0 - inset.0), Some(0.0), Some(1.0 - inset.1 - 8.0), None).h(1.0).fill(p.border_muted))
        .child(working_header(s, p, open));
    if s.sidebar_inbox.height > 0.0 { shelf = shelf.max_h(s.sidebar_inbox.height * 0.4); }
    if !shown.is_empty() {
        let rows = col().key("content").w_full().gap(2.0).growth(rune::GrowthSpec::default())
            .children(shown.into_iter().filter_map(|at| { let _paused = rune::tracked::Paused::new(); s.inbox_entry_of(&order.rows[at].server, &order.rows[at].id) }).map(|e| card(s, p, &e, true, Group::Working, "").transition(super::tab_strip::place_change(*s.appearance_state.reduced_motion))));
        shelf = shelf.child(scroller(p, "inbox-working-rows", rows));
    }
    shelf
}

/// A group's 24pt header: 13/16 medium, muted.
fn header(p: &Pal, id: &str, label: &str) -> El {
    row().key(format!("inbox-{id}-header")).h(24.0).w_full().px(8.0).gap(6.0).center_y().child(text(label).font(HEADER).color(p.muted).truncate())
}

/// The Working header, on the shelf or in the list: its label shimmers while it's shut.
fn working_header(s: &App, p: &Pal, open: bool) -> El {
    toggle_header(s, p, Group::Working, open, !open, App::toggle_inbox_working)
}

/// The header of a group that folds (`SectionHeader` with `onToggle`): a toggle whose chevron
/// turns shut, and whose label shimmers when `shimmer`.
fn toggle_header(s: &App, p: &Pal, g: Group, open: bool, shimmer: bool, on_toggle: fn(&mut App)) -> El {
    let label = if shimmer {
        session_view::working::shimmer(s, p, group_label(g), HEADER)
    } else {
        text(group_label(g)).key("label").font(HEADER).color(p.muted).group_color(p.text)
    };
    let chevron = icon(&ic::FILL_TRIANGLE_DOWN, 14.0).key("chevron").color(p.muted).group_color(p.text)
        .icon_rotation(if open { 0.0 } else { -std::f32::consts::FRAC_PI_2 }).mirror_in_rtl().motion(TURN);
    row().key(format!("inbox-{}-header", group_id(g))).role("button").label_static(group_label(g)).expanded(open)
        .h(24.0).w_full().px(8.0).gap(6.0).center_y().radius(6.0).focus_inset(p).hover_group()
        .on_press(move |s: &mut App, tx: &mut Tx| {
            if !tx.by_keys() { s.inbox_focus.note_pointer(); }
            tx.instant();
            on_toggle(s);
        })
        .child(label).child(chevron)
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
/// marks, and at the end the status and the age.
fn card(s: &App, p: &Pal, e: &Entry<'_>, in_shelf: bool, group: Group, card_epoch: &str) -> El {
    let info = e.session;
    let selected = s.inbox_selected(e);
    let project = e.project;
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
    let server = crate::servers::runtime::tag(e.server).map(|name| {
        el().key("server").absolute(0.0, 0.0).size(16.0, 16.0).center().label(name.clone()).help(name).help_side(rune::Side::Right).child(icon(&SERVER, 16.0).color(p.icon_muted))
    });
    let mut end = row().key("end").gap(6.0).center_y();
    match e.status {
        InboxStatus::Ready => {}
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
    let key = e.key();
    if e.status == InboxStatus::Working {
        if let Some(since) = e.since {
            let (faint, locale) = (p.faint, opencode_i18n::locale().id());
            end = end.child(rune::region_with(format!("age-{key}"), (since, faint, locale), || {
                let min_ms = s.now_minute_ms();
                let now = if min_ms.saturating_sub(since) >= 60_000 { min_ms } else { s.now_second_ms() };
                text(age(InboxStatus::Working, Some(since), now).unwrap_or_default()).font(AGE).color(faint)
            }));
        }
    } else if let Some(label) = age(e.status, e.since, s.now_minute_ms()) {
        end = end.child(text(label).key("age").font(AGE).color(p.faint));
    }
    let (id, menu_id, sel_press, sel_ctx) = (key.clone(), key.clone(), format!("inbox:{key}"), format!("inbox:{key}"));
    let highlighted = selected || super::sidebar::selection::is_selected(s, &sel_press);
    let archived = info.is_archived();
    // `inbox.tsx` `InboxSessionCard`: a pinned session's pin after its title, muted.
    let pin = pins::state(s).doc.is_pinned(&PinRef::new(e.server.clone(), info.id.clone())).then(|| icon(&PIN, 16.0).key("pin").color(p.icon_muted).label_static(t!("sidebar.recent.pinned")));
    let card_key = format!("ib-{key}");
    let follow_key = card_key.clone();
    let card_epoch = card_epoch.to_owned();
    let sub = row().key("sub").w_full().h(16.0).pl(24.0).gap(8.0).center_y().children(server).child(place).child(end);
    // Follow a focused session card across section/placement/epoch remounts, and rescue focus
    // to a surviving neighbour on removal or section collapse; show ring and scroll only when
    // driven by NAVIGATION keys (`focus-rescue.tsx:58-209`, `inbox.tsx:329`, `opencode#65690`, `opencode#66547`).
    let mut card = inbox_card_base(s, p, card_key, title, project, &name, selected, highlighted, pin, sub)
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
    if matches!(&*s.route, Route::Session { id: r, server } if server == e.server && s.root_of(r) == info.id) {
        card = card.matched(super::tab_strip::active_flight(&key, in_shelf)).matched_crop();
        if let Some(spring) = s.switch_spring() {
            card = card.motion(spring);
        }
    }
    // An archived session is dimmed, but not while it waits on a person: it stands in Needs
    // attention then (`inbox.tsx` `InboxSessionCard`, opencode#66327).
    if archived && !highlighted && !e.waiting() {
        card = card.opacity(0.5);
    }
    card
}

/// A card's right-click menu: Pin (or Unpin), Rename, Export…, the read mark, Archive (or
/// Unarchive), then Delete…, each on the card's server.
fn open_menu(s: &mut App, key: &str, archived: bool, at: rune::PointerPress, tx: &mut Tx) {
    crate::session_menu::hydrate(s);
    let (server, id) = s.inbox_target(key);
    let pin = PinRef::new(server.clone(), id.clone());
    let pinned = pins::state(s).doc.is_pinned(&pin);
    let target = crate::session_menu::Target::on(&server, &id, crate::session_menu::Spot::Row);
    let read = crate::servers::runtime::with_server(s, &server, |s| crate::session_menu::lines(s, &target).into_iter().find_map(|line| match line {
        crate::session_menu::Line::Item(i) if matches!(i.id, "read" | "unread") => Some(Item::new(i.id, i.title)),
        _ => None,
    })).flatten();
    // `inbox.tsx:930-945` (opencode#66576, opencode#67748): Rename, Regenerate title, Pin/Unpin, Mark read/unread, ---, Copy >, Export..., ---, Archive/Unarchive, Delete...
    let regenerating = s.kernel.slots.get(&crate::session_menu::MENUS).generating(&server, &id);
    let subagent = crate::servers::runtime::with_server(s, &server, |s| s.session(&id).is_some_and(|i| i.parent.is_some())).unwrap_or(false);
    let copy_sub = crate::servers::runtime::with_server(s, &server, |s| crate::session_menu::copy::submenu(s, &server, &id)).flatten();
    let mut menu = Menu::new(t!("command.category.session"))
        .item(Item::new("rename", t!("common.rename")).enabled(!regenerating))
        .item(Item::new("regenerate-title", t!("common.regenerateTitle")).enabled(!subagent && !regenerating))
        .item(Item::new("pin", if pinned { t!("sidebar.recent.unpin") } else { t!("sidebar.recent.pin") }))
        .items(read)
        .separator();
    if let Some(crate::session_menu::Line::Sub { id: sub_id, title, menu: sub }) = copy_sub {
        menu = menu.submenu(sub_id, title, sub);
    }
    let menu = menu
        .item(Item::new("export", format!("{}\u{2026}", t!("common.export"))).enabled(!s.exporting(&server, &id)))
        .separator()
        .item(if archived { Item::new("unarchive", t!("sidebar.inbox.unarchive")) } else { Item::new("archive", t!("common.archive")) })
        .item(Item::new("delete", format!("{}…", t!("common.delete"))));
    let key = key.to_owned();
    tx.instant();
    popup::open(s, menu, at, tx, move |s: &mut App, picked, tx| {
        tx.instant();
        match picked {
            // Pins are shared with the other sidebar layouts (`usePins`).
            Some("pin") => pins::update(s, |doc| if pinned { doc.unpin(&pin) } else { doc.pin(pin) }),
            Some("rename") => s.open_rename_dialog(&target),
            Some(action @ ("regenerate-title" | "export" | "read" | "unread")) => crate::session_menu::run(s, &target, action, tx),
            Some(action) if action.starts_with("copy:") => crate::session_menu::run(s, &target, action, tx),
            Some("archive") => s.on_inbox_row(&key, |s, id| s.archive_session(id, tx)),
            Some("unarchive") => s.on_inbox_row(&key, |s, id| s.unarchive_session(id)),
            Some("delete") => {
                let (server, id) = s.inbox_target(&key);
                s.ask_delete_on(&server, &id);
            }
            _ => {}
        }
    });
}

fn composer_holds_untracked(s: &App, r: &crate::restore::Restore, key: &str) -> bool {
    r.shown.as_deref().map_or_else(
        || matches!(rune::Tracked::untracked(&s.route), Route::Session { id, .. } | Route::Draft(id) if id == key),
        |sh| sh == key,
    )
}

fn draft_has_content_untracked(s: &App, key: &str) -> bool {
    let r = s.kernel.slots.untracked(&crate::restore::RESTORE);
    if composer_holds_untracked(s, r, key) {
        let attach = rune::Tracked::untracked(s.composer_ext.attach.queue_tracked());
        return !rune::Tracked::untracked(&s.composer).text.trim().is_empty()
            || !attach.files.is_empty() || !attach.paths.is_empty() || !attach.context.is_empty()
            || s.kernel.slots.untracked(&crate::quote::QUOTE).any();
    }
    r.drafts.contains_key(key) || r.parked.get(key).is_some_and(|p| !p.is_empty())
}

fn draft_text_borrowed<'a>(s: &'a App, r: &'a crate::restore::Restore, id: &str) -> Option<&'a str> {
    if composer_holds_untracked(s, r, id)
        && let Some(edit) = s.kernel.slots.untracked(&crate::queue::QUEUE_OPS).get(id).and_then(|q| q.edit())
    {
        return Some(edit.stash.entry.text.as_str()).filter(|t| !t.trim().is_empty());
    }
    let text = if r.shown.as_deref() == Some(id) { Some(rune::Tracked::untracked(&s.composer).text.as_str()) } else { r.drafts.get(id).map(String::as_str) };
    text.filter(|t| !t.trim().is_empty())
}

fn hash_draft_title(raw: Option<&str>, h: &mut std::hash::DefaultHasher) {
    use std::hash::Hash;
    let first = raw.and_then(|text| text.split(opencode_ui::style::is_line_break).map(str::trim).find(|l| !l.is_empty()));
    first.is_some().hash(h);
    if let Some(line) = first {
        for word in line.split_whitespace() { word.hash(h); }
    }
}

/// Narrow untracked `RESTORE` stamp for `sidebar::region_inputs`, LRU-memoized on version counters
/// with zero allocations: hashes Inbox disclosures/cutoffs plus draft-tab presence and first-line
/// titles so unrelated `restore.persist` writes never invalidate sidebar regions.
pub(super) fn restore_stamp(s: &App) -> u64 {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::hash::{DefaultHasher, Hash, Hasher};
    type Key = ((u64, u64), (u64, u64), (u64, u64), (u64, u64), (u64, u64), (u64, u64), (u64, u64), u8);
    thread_local! { static CACHE: RefCell<VecDeque<(Key, u64)>> = const { RefCell::new(VecDeque::new()) }; }
    if !s.shows_sidebar() { return 0; }
    let is_inbox = s.nav_surface() == crate::tabs::actions::NavSurface::Inbox;
    let slots = &s.kernel.slots;
    let key: Key = (
        (slots.cell_id(&crate::restore::RESTORE), slots.version(&crate::restore::RESTORE)),
        (rune::Tracked::id(&s.composer), rune::Tracked::version(&s.composer)),
        (rune::Tracked::id(s.composer_ext.attach.queue_tracked()), rune::Tracked::version(s.composer_ext.attach.queue_tracked())),
        (slots.cell_id(&crate::quote::QUOTE), slots.version(&crate::quote::QUOTE)),
        (slots.cell_id(&crate::queue::QUEUE_OPS), slots.version(&crate::queue::QUEUE_OPS)),
        (rune::Tracked::id(&s.tabs), rune::Tracked::version(&s.tabs)),
        (rune::Tracked::id(&s.route), rune::Tracked::version(&s.route)),
        u8::from(is_inbox),
    );
    if let Some(hit) = CACHE.with_borrow_mut(|e| { let i = e.iter().position(|(k, _)| *k == key)?; let v = e.remove(i)?; e.push_back(v); Some(v.1) }) {
        return hit;
    }
    let (mut h, r) = (DefaultHasher::new(), slots.untracked(&crate::restore::RESTORE));
    if is_inbox { (r.inbox, &r.inbox_server_cutoffs).hash(&mut h); }
    for t in rune::Tracked::untracked(&s.tabs).iter().filter(|t| t.is_draft()) {
        (t.id.as_str(), draft_has_content_untracked(s, &t.id)).hash(&mut h);
        hash_draft_title(draft_text_borrowed(s, r, &t.id), &mut h);
    }
    let out = h.finish();
    CACHE.with_borrow_mut(|e| { if e.len() >= 4 { e.pop_front(); } e.push_back((key, out)); });
    out
}

/// The inbox lists sessions, not tabs, so drafts get their own group (`inbox.tsx` `drafts`,
/// opencode#65525): the open draft and every other draft tab still holding words, newest first.
/// Without it a draft left for a session can't be reached again from the inbox.
pub(crate) fn draft_ids(s: &App) -> Vec<String> {
    s.tabs
        .iter()
        .rev()
        .filter(|t| t.is_draft() && s.tab_visible(t) && (matches!(&*s.route, Route::Draft(id) if *id == t.id) || draft_has_content_untracked(s, &t.id)))
        .map(|t| t.id.clone())
        .collect()
}

/// `InboxDraftCard`: the draft's first line (else "New session") with its project's avatar, and
/// the project under it; opens the draft, and its right-click menu discards it.
fn draft_card(s: &App, p: &Pal, tab: &crate::tabs::Tab) -> El {
    let selected = matches!(&*s.route, Route::Draft(id) if *id == tab.id);
    let project = (tab.server == crate::servers::runtime::current()).then(|| s.project_at(&tab.directory)).flatten();
    let name = project_or_dir(project, &tab.directory);
    let title = crate::tabs::draft_title(draft_text_borrowed(s, s.kernel.slots.untracked(&crate::restore::RESTORE), &tab.id));
    let (open, menu) = (tab.uid(), tab.uid());
    let sub = row().key("sub").w_full().h(16.0).pl(24.0).center_y().child(sub_label(p, name.clone()));
    inbox_card_base(s, p, format!("ib-{}", tab.id), title, project, &name, selected, selected, None, sub)
        .on_press(move |s: &mut App, tx: &mut Tx| s.select_tab(&open, tx))
        .on_secondary_press(move |s: &mut App, press: rune::PointerPress, tx: &mut Tx| {
            let uid = menu.clone();
            tx.instant();
            popup::open(s, Menu::new(t!("sidebar.inbox.section.drafts")).item(Item::new("discard", t!("sidebar.inbox.discardDraft"))), press, tx, move |s: &mut App, picked, tx| {
                if picked == Some("discard") {
                    tx.instant();
                    s.close_tab(&uid, tx);
                }
            });
        })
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

mod archived_peek_scene {
    use crate::App;
    use crate::layout_state::TabLayout;
    use opencode_kit::model::SessionInfo;

    fn open_archived_peek(s: &mut App) {
        crate::scenes::open_scene(s);
        s.finish_stream();
        s.settings.tab_layout = TabLayout::Inbox;
        *s.layout = crate::layout_state::Shell::at_rest(TabLayout::Inbox);
        let ui = &mut s.kernel.slots.get_mut(&crate::restore::RESTORE).inbox;
        ui.working_expanded = true;
        ui.archived_expanded = false;
        let here = crate::servers::runtime::active(s).clone();
        let t0 = *s.now_ms;
        let dir = s.projects.first().map(|p| p.directory.clone()).unwrap_or_else(|| "/work/demo".into());
        let make = |id: &str, title: &str, updated: i64, archived: Option<i64>| SessionInfo {
            id: id.into(),
            title: title.into(),
            directory: opencode_kit::model::intern_directory(&dir),
            updated,
            idle: opencode_kit::model::OptTimestamp::some(updated),
            viewed: opencode_kit::model::OptTimestamp::some(updated),
            cold: opencode_kit::model::SessionCold::pack(None, None, opencode_kit::model::OptTimestamp::from_option(archived), opencode_kit::model::SessionMetadata::EMPTY),
            ..SessionInfo::default()
        };
        *s.sessions = vec![make("ses_peek_active", "Active session", t0, None)];
        s.sidebar_inbox.archives.entry(here.clone()).or_default().list = vec![
            make("ses_peek_archived_other", "Other archived session", t0 - 150, Some(t0 + 20)),
            make("ses_peek_archived_selected", "Selected archived session", t0 - 50, Some(t0 + 10)),
        ];
        *s.route = crate::Route::Session { id: "ses_peek_archived_selected".into(), server: here };
        s.sidebar_inbox.heard_sessions();
        crate::inbox_model::settle_now(s, &mut rune::Tx::default());
    }

    rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
        ("archived-peek", open_archived_peek),
    ]);
}
