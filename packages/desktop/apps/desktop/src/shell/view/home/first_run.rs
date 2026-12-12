//! First-run model choice card under the new-session composer (`packages/app/src/onboarding/first-run.tsx`,
//! `packages/app/src/new-session/view.tsx`, `opencode#70458`).
//!
//! Shown on a draft tab when the server enables `go_onboarding`, no provider is connected yet, and
//! the user has not dismissed the card. Replaces `NewSessionTips` while visible; the composer stays
//! editable above it.

use std::cell::Cell;

use opencode_kernel::Slot;
use opencode_ui::widgets::{badge, provider_mark};

use super::*;

/// `Persist.global("new-session.go-first-run")`.
const GLOBAL: &str = "opencode.global.dat";
const KEY: &str = "new-session.go-first-run";

pub static GO_FIRST_RUN: Slot<GoFirstRunState> = Slot::new();

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Dismissal {
    #[default]
    Unloaded,
    Open,
    Dismissed,
}

#[derive(Default)]
pub struct GoFirstRunState {
    state: Cell<Dismissal>,
}

impl GoFirstRunState {
    fn is_dismissed(&self) -> bool {
        match self.state.get() {
            Dismissal::Open => false,
            Dismissal::Dismissed => true,
            Dismissal::Unloaded => {
                let dismissed = crate::storage::json(GLOBAL, KEY)
                    .and_then(|v| v["dismissed"].as_bool())
                    == Some(true);
                self.state.set(if dismissed { Dismissal::Dismissed } else { Dismissal::Open });
                dismissed
            }
        }
    }
}

pub(crate) fn dismiss(s: &mut App, tx: &mut Tx) {
    s.kernel.slots.get_mut(&GO_FIRST_RUN).state.set(Dismissal::Dismissed);
    if s.persists() {
        crate::storage::set_json(GLOBAL, KEY, &serde_json::json!({ "dismissed": true }));
    }
    if s.has_composer() && crate::auto_focus_composer(tx) {
        s.composer.focused = true;
    }
    tx.animated();
}

/// The card's only gate (`createGoFirstRun`, `first-run.tsx`): `go_onboarding` enabled at `dir`
/// (or default location when `None`), nothing connected, and not dismissed.
pub(crate) fn visible(s: &App, dir: Option<&str>) -> bool {
    crate::session::meta::flags::go_onboarding_for_dir(s, dir)
        && super::tip::any_connection(s, dir) == Some(false)
        && !s.kernel.slots.get(&GO_FIRST_RUN).is_dismissed()
}

fn open_go(s: &mut App, tx: &mut Tx) {
    let dir = Some(s.draft_dir()).filter(|d| !d.is_empty()).map(str::to_owned);
    s.open_go_onboarding_at(dir, false, tx);
}

fn open_byok(s: &mut App, tx: &mut Tx) {
    s.open_connect(None, false, tx);
}

struct Door {
    key: &'static str,
    title: &'static str,
    body: &'static str,
    action: &'static str,
    primary: bool,
    current: bool,
    lead: El,
    on_press: fn(&mut App, &mut Tx),
}

fn door_row(p: &Pal, door: Door) -> El {
    let title = row()
        .gap(8.0)
        .center_y()
        .child(text(door.title).font(UI_MED).color(p.text))
        .children(door.current.then(|| badge(p, t!("onboarding.start.free.current"))));
    let copy = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(2.0)
        .child(title)
        .child(text(door.body).font(UI).color(p.muted).truncate());
    let action_text = if door.primary {
        text(door.action).font(UI_MED).color(p.text)
    } else {
        text(door.action).font(UI_MED).color(p.muted).group_color(p.text)
    };
    let trailing = row()
        .shrink()
        .gap(2.0)
        .center_y()
        .child(action_text)
        .child(icon(&ic::CHEVRON_RIGHT, 16.0).color(p.icon_muted).mirror_in_rtl());
    row()
        .key(door.key)
        .role("button")
        .label_static(door.title)
        .w_full()
        .min_h(48.0)
        .px(8.0)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .hover_group()
        .on_press(door.on_press)
        .child(row().size(24.0, 24.0).center().child(door.lead))
        .child(copy)
        .child(trailing)
}

/// First-run choice card rendered under the new-session composer when visible.
pub(crate) fn card(s: &App, p: &Pal) -> Option<El> {
    let dir = Some(s.draft_dir()).filter(|d| !d.is_empty());
    if !visible(s, dir) {
        return None;
    }
    let header = row()
        .key("go-first-run-header")
        .w_full()
        .h(28.0)
        .pl(8.0)
        .center_y()
        .justify_between()
        .child(text(t!("onboarding.start.title")).font(UI).color(p.muted))
        .child(
            row()
                .key("go-first-run-dismiss")
                .role("button")
                .label_static(t!("common.dismiss"))
                .help(t!("common.dismiss"))
                .size(24.0, 24.0)
                .center()
                .radius(4.0)
                .focus_inset(p)
                .hover(p.hover)
                .press(p.pressed)
                .on_press(dismiss)
                .child(icon(&ic::CLOSE, 16.0).color(p.icon_muted)),
        );
    let doors = [
        Door {
            key: "go-first-run-go",
            title: t!("onboarding.start.go.title"),
            body: t!("onboarding.start.go.body"),
            action: t!("onboarding.start.go.action"),
            primary: true,
            current: false,
            lead: provider_mark("opencode-go", p.icon),
            on_press: open_go,
        },
        Door {
            key: "go-first-run-free",
            title: t!("onboarding.start.free.title"),
            body: t!("onboarding.start.free.body"),
            action: t!("onboarding.start.free.action"),
            primary: false,
            current: true,
            lead: provider_mark("opencode", p.icon),
            on_press: dismiss,
        },
        Door {
            key: "go-first-run-byok",
            title: t!("onboarding.start.byok.title"),
            body: t!("onboarding.start.byok.body"),
            action: t!("onboarding.start.byok.action"),
            primary: false,
            current: false,
            lead: icon(&ic::KEYBOARD, 16.0).color(p.icon_muted),
            on_press: open_byok,
        },
    ];
    let mut box_el = col()
        .key("go-first-run")
        .role("group")
        .label_static(t!("onboarding.start.title"))
        .w_full()
        .mt(12.0)
        .gap(4.0)
        .radius(12.0)
        .border(0.5, p.border)
        .fill(p.bg_base)
        .padding(6.0)
        .child(header);
    for door in doors {
        box_el = box_el.child(door_row(p, door));
    }
    Some(box_el)
}

#[cfg(not(target_arch = "wasm32"))]
mod scenes {
    use opencode_kit::integration::Integration;

    use super::{Dismissal, GO_FIRST_RUN};
    use crate::App;

    fn first_run_go(s: &mut App) {
        s.new_session(&mut rune::Tx::default());
        let dir = Some(s.draft_dir()).filter(|d| !d.is_empty()).map(str::to_owned);
        s.composer_ext.pickers.catalog.mutate_models(|models| {
            models.retain(|m| m.provider() == "opencode" && m.free());
        });
        let row = |id: &str, name: &str| Integration { id: id.into(), name: name.into(), ..Default::default() };
        s.seed_catalogs(vec![row("opencode-go", "OpenCode Go"), row("opencode", "OpenCode")], vec![]);
        crate::session::meta::flags::set_fixture(s, dir, "go_onboarding", true);
        crate::session::meta::go_arm::set_fixture_arm(crate::connect::go_onboarding::GoArm::On);
        s.kernel.slots.get_mut(&GO_FIRST_RUN).state.set(Dismissal::Open);
    }

    rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
        ("draft-first-run-go", first_run_go),
    ]);
}