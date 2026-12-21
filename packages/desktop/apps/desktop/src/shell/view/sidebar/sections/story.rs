//! Shell › Whisper sections: the sidebar's side tabs in sections, made up
//! (the fixture's Lumen, Harbor and Tidepool projects): one list, a tab in no section at its top,
//! the Lumen section, a hairline, then more tabs in none. Variants: that list; two tabs selected
//! with the bar showing; a new section being named (one plain field, on the name its tabs share);
//! a folded section whose tab works; and a walkthrough that plays it all through: two tabs apart
//! picked, grouped where the first was (they glide together under a new header), named, carried
//! up above the Lumen section, folded, opened and removed (its tabs stay where they are). R
//! replays; S selects two tabs, G groups them, F folds the first section.

use super::*;
use crate::stories::{Story, Trigger, replay, stage};
use crate::tabs::sections::{self as sec, Section, drag, naming, select};

const VARIANTS: &[(&str, usize)] = &[("Default", 0), ("Multi-selected", 1), ("Naming new section", 2), ("Collapsed section", 3), ("Walkthrough", 4)];

const KEYS: &[Trigger] = &[
    replay(open),
    Trigger { key: 's', label: "Select two tabs", run: |s, play| { play.instant(); pick(s); } },
    Trigger { key: 'g', label: "Group the selection", run: |s, tx| {
        let uids = sec::state(s).selection.uids().to_vec();
        sec::create(s, &uids, tx);
    } },
    Trigger { key: 'f', label: "Fold the first section", run: |s, tx| {
        if let Some(id) = sec::state(s).doc.sections.first().map(|x| x.id.clone()) {
            sec::toggle(s, &id, tx);
        }
    } },
    Trigger { key: 'z', label: "Undo section edit", run: |s, tx| {
        sec::run_undo(s, false, tx);
    } },
    Trigger { key: 'c', label: "Close a grouped tab", run: |s, tx| {
        if let Some(u) = sec::state(s).doc.sections.first().and_then(|x| x.members.first()).cloned() {
            s.close_tab_animated(&u, tx);
        }
    } },
    Trigger { key: 't', label: "Reopen closed tab", run: |s, tx| {
        s.reopen_tab(tx);
    } },
];

const TABS: [(&str, &str); 8] = [
    ("ses_fx0011aaaaaaaaaaaaaaaaaa", "HOME"),
    ("ses_fx0001aaaaaaaaaaaaaaaaaa", "LUMEN TOKENIZER STATS"),
    ("ses_fx0003aaaaaaaaaaaaaaaaaa", "LUMEN ROUTING RULES"),
    ("ses_fx0006aaaaaaaaaaaaaaaaaa", "Deploy preview builds"),
    ("ses_fx0007aaaaaaaaaaaaaaaaaa", "Deploy cold starts"),
    ("ses_fx0008aaaaaaaaaaaaaaaaaa", "Sync engine rewrite"),
    ("ses_fx0009aaaaaaaaaaaaaaaaaa", "Offline cache"),
    ("ses_fx0010aaaaaaaaaaaaaaaaaa", "Release notes draft"),
];

fn uid(s: &App, i: usize) -> String {
    s.tabs.get(i).map(crate::tabs::Tab::uid).unwrap_or_default()
}

fn setup(s: &mut App) {
    crate::open_scene(s);
    s.finish_stream();
    crate::scenes::side_tabs(s);
    let mut tabs = Vec::new();
    for (id, title) in TABS {
        if let Some(info) = s.sessions.iter_mut().find(|x| x.id == id) {
            info.title = Box::from(title);
            tabs.push(crate::tabs::Tab::session(id, title, info.directory.clone()));
        }
    }
    *s.tabs = tabs;
    if let Some(t) = s.tabs.first() {
        *s.route = Route::here(t.id.clone());
    }
    let lumen = vec![uid(s, 1), uid(s, 2)];
    let st = sec::state_mut(s);
    st.doc.sections = vec![Section { id: "story-lumen".into(), name: "Lumen".into(), collapsed: false, members: lumen }];
    st.selection = select::Selection::Empty;
    st.naming = Default::default();
    st.drag = Default::default();
    st.history = Default::default();
}

fn pick(s: &mut App) {
    let (a, b) = (uid(s, 3), uid(s, 4));
    let st = sec::state_mut(s);
    st.selection.step(select::Event::Toggle(&a));
    st.selection.step(select::Event::Toggle(&b));
}

fn open(s: &mut App, play: &mut rune::Play<'_, App>) {
    setup(s);
    match *s.fixture_run.variant {
        1 => pick(s),
        2 => {
            pick(s);
            let uids = sec::state(s).selection.uids().to_vec();
            sec::create(s, &uids, play);
        }
        3 => {
            if let Some(first) = sec::state_mut(s).doc.sections.first_mut() {
                first.collapsed = true;
            }
            let working = s.tabs.get(2).map(|t| t.id.clone());
            if let Some(id) = working {
                s.running.insert(id);
            }
            let open = s.tabs.get(5).map(|t| t.id.clone());
            if let Some(id) = open {
                *s.route = Route::here(id);
            }
        }
        _ => {}
    }
    play.instant();
    if *s.fixture_run.variant == 4 {
        let cold = s.tabs.remove(4);
        s.tabs.insert(6, cold);
        walkthrough(play);
    }
}

fn walkthrough(play: &mut rune::Play<'_, App>) {
    play.after(0.55, |s, play| pick_one(s, play, 3));
    play.after(1.15, |s, play| pick_one(s, play, 6));
    play.after(1.85, |s, play| {
        play.animated();
        let uids = sec::state(s).selection.uids().to_vec();
        sec::create(s, &uids, play);
    });
    play.after(3.15, |s, play| {
        sec::naming_step(s, naming::Event::Commit, play);
        play.blur();
        play.animated();
    });
    play.after(3.9, |s, play| carry(s, play, None));
    for (k, dy) in [-12.0, -30.0, -52.0, -76.0, -98.0].into_iter().enumerate() {
        play.after(4.0 + k as f64 * 0.12, move |s, play| carry(s, play, Some(dy)));
    }
    play.after(4.85, |s, play| {
        let now = *s.clock;
        let reduced_motion = *s.appearance_state.reduced_motion;
        if let drag::Effect::Reorder { id, to } = drag::step(&mut sec::state_mut(s).drag, drag::Event::Up { on_self: true, now, reduced_motion }) {
            sec::reorder_section(s, &id, to);
        }
        drag::step(&mut sec::state_mut(s).drag, drag::Event::Press(None));
        play.animated();
    });
    play.after(5.8, fold_new);
    play.after(6.8, fold_new);
    play.after(7.8, |s, play| {
        if let Some(id) = newest(s) {
            sec::remove_section(s, &id, play);
        }
        play.animated();
    });
}

fn carry(s: &mut App, play: &mut rune::Play<'_, App>, dy: Option<f32>) {
    let Some(id) = newest(s) else { return };
    let event = match dy {
        None => drag::Event::DownSection {
            id,
            items: sec::shown_items(s),
            end: super::look::section_style(s),
            start_scroll: 0.0,
            touch: false,
        },
        Some(dy) => drag::Event::MoveSection { dy, scroll_y: 0.0, viewport: None, reduced_motion: *s.appearance_state.reduced_motion },
    };
    drag::step(&mut sec::state_mut(s).drag, event);
    play.animated();
}

fn pick_one(s: &mut App, play: &mut rune::Play<'_, App>, i: usize) {
    play.instant();
    let u = uid(s, i);
    sec::state_mut(s).selection.step(select::Event::Toggle(&u));
}

fn newest(s: &App) -> Option<String> {
    sec::state(s).doc.sections.iter().find(|x| x.id != "story-lumen").map(|x| x.id.clone())
}

fn fold_new(s: &mut App, play: &mut rune::Play<'_, App>) {
    if let Some(id) = newest(s) {
        sec::toggle(s, &id, play);
    }
}

fn view(s: &App, p: &Pal) -> El {
    col()
        .key("story-sections-sidebar")
        .w(*s.sidebar_w)
        .h(440.0)
        .pt(12.0)
        .pl(INSET_START)
        .pr(INSET_END)
        .pb(10.0)
        .radius(10.0)
        .fill(p.bg_deep)
        .box_shadow(Pal::ring_out(p.ring))
        .clip_soft(0.0)
        .child(super::list(s, p, None))
}

fn full_scene(s: &mut App) {
    setup(s);
    for (id, title) in [
        ("ses_fx0012aaaaaaaaaaaaaaaaaa", "Upgrade 2026 toolchain"),
        ("ses_fx0014aaaaaaaaaaaaaaaaaa", "Cache toolchain in CI"),
        ("ses_fx0015aaaaaaaaaaaaaaaaaa", "Split release workflow"),
        ("ses_fx0016aaaaaaaaaaaaaaaaaa", "Pin linker version"),
    ] {
        if let Some(info) = s.sessions.iter_mut().find(|x| x.id == id) {
            info.title = Box::from(title);
            s.tabs.push(crate::tabs::Tab::session(id, title, info.directory.clone()));
        }
    }
}

/// Windows › Tab into sections: a tab dragged in from another window over this list. The rows
/// past its landing slot open a gap, in the Lumen section over a member row and among the loose
/// tabs; under Group by Project the gap is in the tab's own project's group. A arrives over a
/// row, L leaves the list, D lets go into the gap, and R replays the path and drops.
const INCOMING_VARIANTS: &[(&str, usize)] = &[("Plain sections", 0), ("Group by Project", 1)];

const INCOMING_KEYS: &[Trigger] = &[
    replay(arrive_incoming),
    Trigger { key: 'a', label: "Arrive over a row", run: |s, tx| arrive_at(s, 3, false, tx) },
    Trigger { key: 'l', label: "Leave the list", run: |s, tx| { s.tab_incoming(None, tx); } },
    Trigger { key: 'd', label: "Let go", run: let_go },
];

/// (seconds, tab index in `setup`'s tabs, just below its row's middle) along the replay path.
const INCOMING_PATH: &[(f64, usize, bool)] = &[(0.3, 3, false), (0.7, 3, true), (1.1, 1, false), (1.5, 1, true), (1.9, 5, false)];

fn setup_incoming(s: &mut App) {
    setup(s);
    s.settings.new_navigation.manual_group_by = if *s.fixture_run.variant == 1 {
        crate::settings::new_navigation::ManualGroupBy::Project
    } else {
        crate::settings::new_navigation::ManualGroupBy::None
    };
}

/// The tab that comes in: the fixture's first root session not already among these tabs.
fn from_another_window(s: &App) -> Option<crate::tabs::Tab> {
    s.sessions
        .iter()
        .filter(|x| x.parent.is_none())
        .map(|x| crate::tabs::Tab::session(x.id.clone(), x.title.clone(), x.directory.clone()))
        .find(|t| !s.tabs.iter().any(|x| x.id == t.id))
}

/// A point over `target`'s row (just above or below its middle), in the window points
/// `tab_incoming` takes.
fn incoming_point(s: &App, target: &str, below: bool) -> Option<[f32; 2]> {
    let r = sec::items_window_box(s)?;
    let style = super::look::section_style(s);
    let pill = sec::model::measure(&sec::shown_items(s), style).tab(target)?.pill;
    let mid = (pill[0] + pill[1]) * 0.5 + if below { 4.0 } else { -4.0 };
    let zoom = s.effective_zoom();
    Some([(r[0] + 8.0) * zoom, (r[1] + mid) * zoom])
}

fn arrive_at(s: &mut App, index: usize, below: bool, tx: &mut rune::Tx) {
    let target = uid(s, index);
    let (Some(tab), Some(point)) = (from_another_window(s), incoming_point(s, &target, below)) else { return };
    s.tab_incoming(Some((&tab, point)), tx);
}

fn arrive_incoming(s: &mut App, play: &mut rune::Play<'_, App>) {
    setup_incoming(s);
    s.tab_incoming(None, play);
    for &(at, index, below) in INCOMING_PATH {
        play.after(at, move |s, tx| arrive_at(s, index, below, tx));
    }
    play.after(2.4, let_go);
}

fn let_go(s: &mut App, tx: &mut rune::Play<'_, App>) {
    let Some(tab) = from_another_window(s) else { return };
    let at = match &sec::state(s).drag {
        drag::DragState::Incoming { at, .. } => Some(at.map(|v| v * s.effective_zoom())),
        _ => None,
    };
    s.receive_tab(tab, (None, None), at, tx);
}

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("sidebar-sections", full_scene),
]);

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Shell/Whisper sections", scene: |s| { setup(s); stage(s, view); }, knobs: &[], keys: KEYS, variants: VARIANTS },
    Story { path: "Windows/Tab into sections", scene: |s| { setup_incoming(s); stage(s, view); }, knobs: &[], keys: INCOMING_KEYS, variants: INCOMING_VARIANTS },
]);
