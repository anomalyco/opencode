//! Scene `archived-peek`: the Inbox with Archived shut, peeking its selected archived session
//! (`opencode#67280`).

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
