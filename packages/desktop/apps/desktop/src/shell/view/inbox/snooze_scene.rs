//! The same four fixture sessions before and after snoozing, with the group folded or open.

use crate::App;
use crate::layout_state::TabLayout;
use crate::tabs::snooze::For;
use opencode_kit::model::OptTimestamp;

enum Scene {
    Before,
    Collapsed,
    Expanded,
}

fn show(s: &mut App, scene: Scene) {
    crate::scenes::open_settled(s);
    s.settings.tab_layout = TabLayout::Inbox;
    *s.layout = crate::layout_state::Shell::at_rest(TabLayout::Inbox);
    crate::session::meta::flags::set_fixture(s, None, "session_snooze", true);
    s.kernel
        .slots
        .get_mut(&crate::restore::RESTORE)
        .inbox
        .snoozed_expanded = matches!(scene, Scene::Expanded);

    let now = *s.now_ms;
    let working = "ses_fx0006aaaaaaaaaaaaaaaaaa";
    let tomorrow = "ses_fx0007aaaaaaaaaaaaaaaaaa";
    let keep = [
        "ses_fx0001aaaaaaaaaaaaaaaaaa",
        "ses_fx0003aaaaaaaaaaaaaaaaaa",
        working,
        tomorrow,
    ];
    s.sessions.retain(|i| keep.contains(&i.id.as_str()));
    s.running.clear();
    s.running.insert(working.to_owned());
    for info in s.sessions.iter_mut() {
        let preset = if info.id == working {
            info.busy = OptTimestamp::some(now - 95_000);
            info.idle = OptTimestamp::NONE;
            For::Hour
        } else if info.id == tomorrow {
            For::TomorrowMorning
        } else {
            continue;
        };
        if !matches!(scene, Scene::Before) {
            info.set_snoozed_until(OptTimestamp::some(preset.until(now)));
        }
    }
}

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("inbox-snooze-before", |s| show(s, Scene::Before)),
    ("inbox-snooze-collapsed", |s| show(s, Scene::Collapsed)),
    ("inbox-snooze-expanded", |s| show(s, Scene::Expanded)),
]);
