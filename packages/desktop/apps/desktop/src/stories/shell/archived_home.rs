//! The storybook's Sidebar › Archived sessions: where an archived session is found again from
//! the side tabs. A is what the side tabs ship (`sidebar::archived`): a quiet Archived row under
//! the tabs that opens the archived list in their place (Mail's Archive mailbox). B (an Archived
//! filter in Search sessions) and C (the Inbox sidebar's own Archived fold) are the two not
//! taken, kept to compare. Each starts with three sessions archived. R replays.

use opencode_i18n::t;
use rune::{El, Play, TextStyle, col, icon, row, text};
use rune_theme_opencode::icons as ic;
use rune_kit::shell::TabOrientation;

use crate::App;
use crate::palette::Pal;
use crate::shell::view::sidebar::archived;
use crate::stories::{Story, replay, sid};

const VARIANTS: &[(&str, usize)] = &[
    ("A · Archived row", 0),
    ("A · Opened", 1),
    ("B · Search filter", 2),
    ("C · Inbox fold", 3),
];

const KEYS: &[crate::stories::Trigger] = &[replay(start)];

/// 13/16, as the sidebar's rows.
const ROW: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);
/// The count and the badge: 12/16, tabular.
const SMALL: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0).features("\"tnum\"");

fn start(s: &mut App, tx: &mut Play<App>) {
    s.finish_stream();
    let archived: Vec<String> = s.inbox_archived().iter().map(|a| a.id.clone()).collect();
    for id in archived {
        s.unarchive_session(&id);
    }
    let open = sid(s);
    let three: Vec<String> = s.sessions.iter().filter(|x| x.parent.is_none() && x.id != open).map(|x| x.id.clone()).take(3).collect();
    for id in &three {
        s.archive_session(id, tx);
    }
    crate::status_toast::dismiss(s);
    *s.composer_ext.undos = Default::default();
    s.sidebar_inbox.heard_sessions();
    crate::inbox_model::settle_now(s, tx);
    s.kernel.slots.get_mut(&crate::restore::RESTORE).inbox.archived_expanded = true;
    archived::set_open(s, *s.fixture_run.variant == 1);
    tx.instant();
    // C's Archived fold is at the end of the Inbox's list.
    tx.after(0.3, |_, tx| tx.scroll_to_bottom("inbox-scroll"));
}

fn view(s: &App, p: &Pal) -> El {
    let shown = match *s.fixture_run.variant {
        0 | 1 => sidebar(p, archived::side_tabs(s, p)),
        2 => search(s, p),
        _ => sidebar(p, crate::shell::view::inbox::inbox(s, p, (8.0, 8.0))),
    };
    row().key("story-archived-home").w_full().h(560.0).padding(16.0).child(shown)
}

/// The sidebar's column, at its usual width and fill.
pub(super) fn sidebar(p: &Pal, list: El) -> El {
    col().key("story-archived-sidebar").w(260.0).h_full().padding(8.0).gap(4.0).fill(p.bg_deep).radius(10.0).child(list)
}

/// The side tabs as they stand.
pub(super) fn tabs(s: &App, p: &Pal) -> El {
    col().key("story-archived-tabs").w_full().grow(1.0).min_h(0.0).child(crate::shell::view::tab_strip::tab_strip(s, p, "tabs", TabOrientation::Vertical, None, None))
}

/// An archived session's row: its title muted, Unarchive after it.
fn archived_line(p: &Pal, id: &str, title: &str, badge: bool) -> El {
    let mut line = row()
        .key(format!("story-archived-{id}"))
        .w_full()
        .h(28.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .child(text(title.to_owned()).font(ROW).color(p.muted).truncate().grow(1.0).shrink());
    if badge {
        line = line.child(text(t!("sidebar.inbox.section.archived")).font(SMALL).color(p.faint));
    }
    line.child(text(t!("sidebar.inbox.unarchive")).font(SMALL).color(p.muted))
}

/// B: Search sessions with an Archived filter on, finding archived sessions as it finds the rest.
fn search(s: &App, p: &Pal) -> El {
    let chip = |label: &str, on: bool| {
        let c = row().key(format!("story-archived-chip-{label}")).h(24.0).px(10.0).center_y().radius(12.0).child(text(label.to_owned()).font(SMALL).color(if on { p.text } else { p.muted }));
        if on { c.fill(p.pressed) } else { c.border(1.0, p.border_muted) }
    };
    let field = row()
        .key("story-archived-field")
        .w_full()
        .h(36.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .child(icon(&ic::MAGNIFYING_GLASS, 16.0).color(p.faint))
        .child(text(t!("command.session.search")).font(ROW).color(p.faint));
    let chips = row().key("story-archived-chips").px(12.0).gap(6.0).child(chip(t!("sidebar.inbox.section.recent"), false)).child(chip(t!("sidebar.inbox.section.archived"), true));
    col()
        .key("story-archived-search")
        .w(440.0)
        .padding(8.0)
        .gap(8.0)
        .fill(p.layer1)
        .radius(12.0)
        .border(1.0, p.border_muted)
        .child(field)
        .child(chips)
        .children(s.inbox_archived().iter().map(|a| archived_line(p, &a.id, &a.title, true)))
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Sidebar/Archived sessions", scene: |s| crate::stories::stage(s, view), knobs: &[], keys: KEYS, variants: VARIANTS },
]);
