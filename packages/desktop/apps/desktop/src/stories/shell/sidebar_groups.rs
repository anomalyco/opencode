//! The storybook's Sidebar › Groups: the Sessions list with two manual groups, and the drop
//! highlight painted while a session row is dragged over one of them (or over the Pinned block).
//! Variants pick the idle groups, a row lifted over a group, or a row lifted to Pinned; R replays.

use rune::{El, Play, col, row};

use crate::App;
use crate::palette::Pal;
use crate::settings::new_navigation::{GroupBy, NavMode};
use crate::shell::navigation::group_drag::{self, GroupDrag, Zone};
use crate::shell::navigation::groups::{self, NavGroup};
use crate::stories::fixture_ids::{THIRD, SIXTH};
use crate::stories::{Story, Trigger, replay};
use crate::tabs::pins::{self, PinColor, PinRef};

const FOURTH: &str = "ses_fx0004aaaaaaaaaaaaaaaaaa";
const FIFTH: &str = "ses_fx0005aaaaaaaaaaaaaaaaaa";

const VARIANTS: &[(&str, usize)] = &[("Groups", 0), ("Drag into a group", 1), ("Drag to Pinned", 2)];

const KEYS: &[Trigger] = &[replay(start)];

fn start(s: &mut App, tx: &mut Play<App>) {
    tx.instant();
    crate::stories::scenes::open_settled(s);
    s.settings.new_navigation.mode = NavMode::Sessions;
    s.settings.new_navigation.running_at_bottom = false;
    s.settings.new_navigation.group_by = GroupBy::None;
    let srv = crate::servers::runtime::active(s).clone();
    let variant = *s.fixture_run.variant;
    pins::update(s, |d| {
        for id in [THIRD, SIXTH, FOURTH] {
            d.unpin(&PinRef::new(srv.clone(), id));
        }
        true
    });
    groups::update(s, |d| {
        let design = NavGroup { id: "grp-design".into(), name: "Design".into(), color: PinColor::Purple };
        let infra = NavGroup { id: "grp-infra".into(), name: "Infra".into(), color: PinColor::Cyan };
        d.create_group(design, &[groups::nav_key(&srv, THIRD), groups::nav_key(&srv, FOURTH)]);
        d.create_group(infra, &[groups::nav_key(&srv, FIFTH), groups::nav_key(&srv, SIXTH)]);
        true
    });
    match variant {
        1 => {
            // Lift a row from Infra over the Design header: its rows and header show the drop wash/ring.
            let uid = row_uid(s, FIFTH);
            *s.kernel.slots.get_mut(&group_drag::GROUP_DRAG) = GroupDrag::Lifted {
                uid,
                key: groups::nav_key(&srv, FIFTH),
                current: Some("grp-infra".into()),
                rect: [12.0, 240.0, 240.0, 28.0],
                dy: 14.0,
                target: Some(Zone::Group("grp-design".into())),
            };
        }
        2 => {
            // Pin one row so the Pinned block is visible, then lift another row over it.
            pins::update(s, |d| {
                d.pin(PinRef::new(srv.clone(), THIRD));
                true
            });
            let uid = row_uid(s, FOURTH);
            *s.kernel.slots.get_mut(&group_drag::GROUP_DRAG) = GroupDrag::Lifted {
                uid,
                key: groups::nav_key(&srv, FOURTH),
                current: Some("grp-design".into()),
                rect: [12.0, 200.0, 240.0, 28.0],
                dy: 10.0,
                target: Some(Zone::Pin),
            };
        }
        _ => {}
    }
    s.wake_at_playback();
}

fn row_uid(s: &App, id: &str) -> String {
    let (_, view) = crate::shell::navigation::cached_view(s);
    view.sections
        .iter()
        .flat_map(|sec| sec.rows.iter())
        .find_map(|r| match r {
            crate::shell::navigation::model::Row::Session(sr) if sr.session.id.as_ref() == id => Some(sr.uid().to_owned()),
            _ => None,
        })
        .unwrap_or_default()
}

/// The Sessions list alone, at the sidebar's width.
fn view(s: &App, p: &Pal) -> El {
    let list = crate::shell::navigation::list::view(s, p);
    let sidebar = col().key("story-sidebar-groups-sidebar").w(280.0).h_full().padding(8.0).fill(p.bg_deep).radius(10.0).child(list);
    row().key("story-sidebar-groups").w_full().h(560.0).padding(16.0).child(sidebar)
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story { path: "Sidebar/Groups", scene: |s| crate::stories::stage(s, view), knobs: &[], keys: KEYS, variants: VARIANTS },
]);
