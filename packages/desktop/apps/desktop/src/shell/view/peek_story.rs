//! Sidebar › Peek: the closed sidebar peeking over a session from either window edge, then
//! sliding back. R replays it; P and L peek and leave by hand, and D docks from the peek.

#![cfg(not(target_arch = "wasm32"))]

use super::*;
use crate::layout_state::PeekEvent;
use crate::stories::{Story, Trigger, replay, stage};

const KEYS: &[Trigger] = &[
    replay(open),
    Trigger { key: 'p', label: "Peek", run: |s, tx| s.queue_peek(at_edge(true), tx) },
    Trigger { key: 'l', label: "Leave", run: leave },
    Trigger { key: 'd', label: "Dock from the peek", run: |s, tx| _ = s.toggle_sidebar(tx) },
];

fn at_edge(inside: bool) -> PeekEvent {
    PeekEvent::Edge { inside, can_peek: true, held: false }
}

fn open(s: &mut App, play: &mut rune::Play<'_, App>) {
    crate::open_scene(s);
    s.finish_stream();
    crate::scenes::side_tabs(s);
    s.settings.sidebar_side = if *s.fixture_run.variant == 5 {
        crate::settings::SidebarSide::End
    } else {
        crate::settings::SidebarSide::Start
    };
    if !matches!(*s.fixture_run.variant, 0 | 5) {
        *s.sidebar_open = true;
        play.instant();
        match *s.fixture_run.variant {
            2 => {
                play.after(0.6, |s, tx| s.set_tab_layout(crate::layout_state::TabLayout::Inbox, tx));
                play.after(1.8, |s, tx| s.set_tab_layout(crate::layout_state::TabLayout::Vertical, tx));
            }
            3 => scroll_lists(s, play),
            4 => overflow(s, play),
            _ => {}
        }
        return;
    }
    *s.sidebar_open = false;
    play.instant();
    play.after(0.6, |s, tx| s.queue_peek(at_edge(true), tx));
    play.after(1.8, leave);
}

/// The measured native gutter appears and disappears a layout after the rows change.
fn overflow(s: &mut App, play: &mut rune::Play<'_, App>) {
    s.tabs.truncate(1);
    s.settings.sidebar_organize = crate::settings::Organize::List;
    s.settings.tab_groups = Some(true);
    crate::tabs::groups::set_mode(s, crate::tabs::groups::Mode::Project);
    play.after(0.6, |s, tx| {
        let dir = (*s.default_dir).clone();
        for n in 1..=24 {
            s.tabs.push(crate::tabs::Tab::session(format!("ses_overflow_{n:02}"), format!("Overflow tab {n}"), dir.clone()));
        }
        tx.animated();
    });
    play.after(1.8, |s, tx| {
        s.tabs.truncate(1);
        tx.animated();
    });
}

/// Two overflowing navigation surfaces: each starts at its own scroll position.
fn scroll_lists(s: &mut App, play: &mut rune::Play<'_, App>) {
    use crate::shell::navigation::{groups::{NavGroup, nav_key}, state_mut};

    let dir = (*s.default_dir).clone();
    for n in 1..=36 {
        let tab = crate::tabs::Tab::session(format!("ses_sidebar_{n:02}"), format!("Sidebar tab {n}"), dir.clone());
        let key = nav_key(&tab.server, &tab.id);
        s.tabs.push(tab);
        let group = format!("sidebar-group-{}", (n - 1) / 3);
        let nav = state_mut(s);
        if n % 3 == 1 {
            nav.groups.doc.groups.push(NavGroup { id: group.clone(), name: format!("Group {}", (n - 1) / 3 + 1), color: crate::tabs::pins::PinColor::Gray });
            nav.collapsed.insert(format!("tabgroup:{group}"));
        }
        nav.groups.doc.membership.insert(key, group);
    }
    s.settings.sidebar_organize = crate::settings::Organize::List;
    s.settings.tab_groups = Some(true);
    crate::tabs::groups::set_mode(s, crate::tabs::groups::Mode::Project);
    play.after(0.5, |_, tx| tx.scroll_to_instant("tab-groups-scroll", 0.0, 160.0));
    play.after(1.2, |s, tx| {
        s.settings.new_navigation.enabled = true;
        s.settings.new_navigation.mode = crate::settings::new_navigation::NavMode::Tabs;
        tx.animated();
    });
    play.after(1.7, |_, tx| tx.scroll_to_instant("nav-tabs-scroll", 0.0, 80.0));
    play.after(2.4, |s, tx| {
        s.settings.new_navigation.enabled = false;
        tx.animated();
    });
    play.after(2.9, |_, tx| tx.scroll_to_instant("tab-groups-scroll", 0.0, 240.0));
}

fn leave(s: &mut App, tx: &mut rune::Play<'_, App>) {
    s.queue_peek(at_edge(false), tx);
    s.queue_peek(PeekEvent::Corridor { inside: false, held: false }, tx);
}

/// A window's shell in small: the sidebar, the panel beside it, the peek's zones and the toggle.
fn view(s: &App, p: &Pal) -> El {
    let page = match &*s.route {
        Route::Session { id, .. } => session_page(s, p, id),
        _ => el(),
    };
    let panel = col()
        .key("peek-panel")
        .grow(1.0)
        .shrink()
        .ml(8.0)
        .mt(chrome().top())
        .mr(8.0)
        .mb(8.0)
        .radius(10.0)
        .fill(p.bg_base)
        .elevate(p.raised)
        .clip_soft(0.0)
        .child(page);
    let root = row()
        .key("peek-window")
        .w(720.0)
        .h(520.0)
        .radius(10.0)
        .fill(p.bg_deep)
        .box_shadow(Pal::ring_out(p.ring))
        .clip_soft(0.0);
    sidebar::with_workspace(s, p, root, panel)
        .children((*s.sidebar_open).then(|| resize_handle(s, sidebar::effective_w(s))))
        .children(chrome().sidebar_header().then(|| sidebar_toggle(s, p, *s.sidebar_open, sidebar::effective_w(s))))
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Sidebar/Peek", scene: |s| stage(s, view), knobs: &[], keys: KEYS, variants: &[("Peek", 0), ("Resize", 1), ("Switch lists", 2), ("Scroll lists", 3), ("Overflow", 4), ("Peek from end", 5)] },
]);
