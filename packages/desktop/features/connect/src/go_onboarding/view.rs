//! Go onboarding dialog view (`packages/app/src/onboarding/go-dialog.tsx`,
//! `anomalyco/opencode#70447`, `#70448`, `#70467`).

use opencode_i18n::t;
use opencode_ui::dialog::{self as ui_dialog, DialogSize};
use opencode_ui::go_meter::{GoUsage, format_duration, go_rows, progress_track, window_label};
use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::busy_glyph;
use rune::{Cx, El, Spring, TextStyle, Transition, Tx, col, el, icon, row, spacer, text};
use rune_kit::ButtonVariant;
use rune_theme_opencode::icons as ic;

use crate::ui::{self, BODY, Fit, LABEL};
use crate::ConnectHost;

use super::hero;
use super::machine::{GoState, GoWorkspace};
use super::{GoAction, GoOnboarding};

const METER_NUMS: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04).features("\"tnum\"");

/// Modal overlay layer for the Go onboarding dialog (`DialogSize::Normal`, content fit).
pub fn layer<H: ConnectHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    if !s.connect().is_go_onboarding_open() {
        return Vec::new();
    }
    let win = ui::dialog_window(s, cx);
    dialog(s, p, win)
}

pub fn dialog<H: ConnectHost + 'static>(s: &H, p: &Pal, win: [f32; 2]) -> Vec<El> {
    let Some(go) = s.connect().go_onboarding() else {
        return Vec::new();
    };
    let waiting = go.state.is_waiting();
    let content = match &go.state {
        GoState::Intro => intro_view::<H>(p, go.signed_in_name()),
        GoState::SigningIn { .. } => signing_in_view::<H>(p, go.sign_in_help()),
        GoState::Checking { .. } => waiting_view(
            p,
            t!("go.onboarding.checking.title"),
            t!("go.onboarding.checking.body").to_owned(),
            None,
            false,
            vec![action_btn::<H>(p, t!("common.cancel"), GoAction::Cancel, false)],
        ),
        GoState::Checkout(c) => {
            let ws = workspace_name(Some(&c.workspace));
            waiting_view(
                p,
                t!("go.onboarding.checkout.title"),
                t!("go.onboarding.checkout.body", workspace = ws.as_str()),
                Some(ws),
                false,
                vec![
                    action_btn::<H>(p, t!("common.cancel"), GoAction::Cancel, false),
                    action_btn::<H>(p, t!("go.onboarding.checkout.reopen"), GoAction::Reopen, true),
                ],
            )
        }
        GoState::Slow(c) => {
            let ws = workspace_name(Some(&c.workspace));
            let body = format!(
                "{} {}",
                t!("go.onboarding.checkout.slow", workspace = ws.as_str()),
                t!("go.onboarding.checkout.notAdmin")
            );
            waiting_view(
                p,
                t!("go.onboarding.checkout.title"),
                body,
                Some(ws),
                false,
                vec![
                    action_btn::<H>(p, t!("common.cancel"), GoAction::Cancel, false),
                    action_btn::<H>(p, t!("go.onboarding.checkout.reopen"), GoAction::Reopen, true),
                ],
            )
        }
        GoState::Stalled(c) => {
            let ws = workspace_name(Some(&c.workspace));
            let body = format!(
                "{} {}",
                t!("go.onboarding.checkout.slow", workspace = ws.as_str()),
                t!("go.onboarding.checkout.notAdmin")
            );
            waiting_view(
                p,
                t!("go.onboarding.checkout.title"),
                body,
                Some(ws),
                true,
                vec![
                    action_btn::<H>(p, t!("common.cancel"), GoAction::Cancel, false),
                    action_btn::<H>(p, t!("go.onboarding.checkout.checkAgain"), GoAction::CheckAgain, true),
                ],
            )
        }
        GoState::Activating { workspace, .. } => {
            let ws = workspace_name(Some(workspace));
            waiting_view(
                p,
                t!("go.onboarding.activating.title"),
                t!("go.onboarding.activating.body", workspace = ws.as_str()),
                None,
                false,
                vec![action_btn::<H>(p, t!("common.cancel"), GoAction::Cancel, false)],
            )
        }
        GoState::NotAdmin { workspace } => {
            let ws = workspace_name(Some(workspace));
            notice_view(
                p,
                t!("go.onboarding.notAdmin.title", workspace = ws.as_str()),
                t!("go.onboarding.notAdmin.body", workspace = ws.as_str()),
                vec![
                    action_btn::<H>(p, t!("go.onboarding.notAdmin.keepFree"), GoAction::Close, false),
                    action_btn::<H>(p, t!("go.onboarding.notAdmin.switch"), GoAction::SwitchWorkspace, true),
                ],
            )
        }
        GoState::Failed { workspace, .. } => {
            let ws = workspace_name(workspace.as_ref());
            notice_view(
                p,
                t!("go.onboarding.failed.title").to_owned(),
                t!("go.onboarding.failed.body", workspace = ws.as_str()),
                vec![
                    action_btn::<H>(p, t!("common.close"), GoAction::Close, false),
                    action_btn::<H>(p, t!("go.onboarding.failed.retry"), GoAction::Retry, true),
                ],
            )
        }
        GoState::Active { workspace, usage, needs_model_choice, .. } => {
            let ws = workspace_name(Some(workspace));
            let model_name = selected_model_name(s, go);
            let needs_choice = *needs_model_choice || model_name.is_none();
            let primary = if needs_choice {
                action_btn::<H>(p, t!("go.onboarding.active.choose"), GoAction::ChooseModel, true)
            } else {
                action_btn::<H>(p, t!("go.onboarding.active.start"), GoAction::Close, true)
            };
            active_view(
                p,
                ws,
                model_name,
                needs_choice,
                usage.go,
                s.now_minute_ms(),
                vec![action_btn::<H>(p, t!("go.onboarding.active.viewUsage"), GoAction::ViewUsage, false), primary],
            )
        }
        GoState::Cancelled { .. } => return Vec::new(),
    };

    let card = opencode_ui::widgets::dialog_card(p, opencode_ui::widgets::DialogKind::Form)
        .key("go-onboarding")
        .label_static(t!("go.onboarding.intro.title"))
        .clip_soft(0.0)
        .transition(Transition::none())
        .motion(Spring::NONE)
        .child(content)
        .modal_tx(true, move |s: &mut H, tx: &mut Tx| {
            if !waiting {
                super::close(s, tx);
            }
        });

    ui::sized_modal("go-onboarding", p, DialogSize::Normal, Fit::Content, win, card)
}

fn workspace_name(workspace: Option<&GoWorkspace>) -> String {
    workspace
        .and_then(|w| w.name.as_deref())
        .filter(|n| !n.is_empty())
        .unwrap_or(t!("usage.workspace.fallback"))
        .to_owned()
}

fn selected_model_name<H: ConnectHost>(s: &H, go: &GoOnboarding) -> Option<String> {
    let GoState::Active { model: Some(sel), .. } = &go.state else {
        return None;
    };
    s.models()
        .iter()
        .find(|m| m.provider() == sel.provider_id && m.id() == sel.model_id)
        .map(|m| m.name.to_string())
}

fn action_btn<H: ConnectHost + 'static>(p: &Pal, label: &'static str, value: GoAction, contrast: bool) -> El {
    let variant = if contrast { ButtonVariant::Contrast } else { ButtonVariant::Ghost };
    ui::button(label, variant)
        .on_press(move |s: &mut H, tx: &mut Tx| super::act(s, value, tx))
        .build(&kit(p))
        .key(format!("go-onboarding-{}", value.key()))
}

fn header_group(p: &Pal, title: String, description: Option<String>) -> El {
    let mut head = col()
        .key("go-onboarding-header")
        .w_full()
        .px(16.0)
        .pt(16.0)
        .pb(12.0)
        .gap(4.0)
        .child(text(title).font(ui_dialog::TITLE).color(p.text).wrap());
    if let Some(desc) = description {
        head = head.child(text(desc).font(BODY).color(p.muted).wrap());
    }
    head
}

fn footer_bar(actions: Vec<El>) -> El {
    let mut bar = row()
        .key("go-onboarding-footer")
        .w_full()
        .px(16.0)
        .pt(12.0)
        .pb(16.0)
        .gap(8.0)
        .center_y()
        .child(spacer());
    for act in actions {
        bar = bar.child(act);
    }
    bar
}

fn intro_footer<H: ConnectHost + 'static>(p: &Pal, status_text: String, start_label: &'static str) -> El {
    // Long locales push the hint onto its own line above the buttons instead of cutting it off.
    let hint_w = rune::text::measure(&status_text, &[], BODY, None).0.ceil();
    let hint = text(status_text)
        .key("go-onboarding-hint")
        .font(BODY)
        .color(p.muted)
        .wrap_anywhere()
        .grow(1.0)
        .flex_basis(hint_w)
        .min_w(0.0);
    let actions = row()
        .key("go-onboarding-intro-actions")
        .gap(8.0)
        .child(action_btn::<H>(p, t!("go.onboarding.intro.notNow"), GoAction::Close, false))
        .child(action_btn::<H>(p, start_label, GoAction::Start, true));
    row()
        .key("go-onboarding-footer")
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .pt(12.0)
        .pb(16.0)
        .gap(8.0)
        .flex_wrap()
        .center_y()
        .justify_end()
        .child(hint)
        .child(actions)
}

fn intro_view<H: ConnectHost + 'static>(p: &Pal, signed_in: Option<String>) -> El {
    let points = [
        ("models", t!("go.onboarding.intro.models")),
        ("limits", t!("go.onboarding.intro.limits")),
        ("keep", t!("go.onboarding.intro.keep")),
    ];
    let mut list = col().key("go-onboarding-points").w_full().px(16.0).pb(8.0).gap(8.0);
    for (k, copy) in points {
        list = list.child(
            row()
                .key(format!("go-point-{k}"))
                .w_full()
                .gap(8.0)
                .child(el().mt(2.0).child(icon(&ic::CIRCLE_CHECK, 16.0).color(p.icon_muted)))
                .child(text(copy).font(BODY).color(p.muted).wrap().grow(1.0).shrink().min_w(0.0)),
        );
    }
    let (status_text, start_label) = match signed_in {
        Some(ws) => (
            t!("go.onboarding.intro.signedIn", workspace = ws),
            t!("go.onboarding.intro.continue"),
        ),
        None => (
            t!("go.onboarding.intro.browser").to_owned(),
            t!("go.onboarding.intro.signIn"),
        ),
    };

    col()
        .key("go-onboarding-intro")
        .w_full()
        .child(el().w_full().px(12.0).pt(12.0).child(hero::view(p)))
        .child(header_group(
            p,
            t!("go.onboarding.intro.title").to_owned(),
            Some(t!("go.onboarding.intro.description").to_owned()),
        ))
        .child(list)
        .child(intro_footer::<H>(p, status_text, start_label))
}

fn signing_in_view<H: ConnectHost + 'static>(p: &Pal, help: Option<bool>) -> El {
    let body = if help.is_some() {
        t!("provider.connect.console.browserFailed").to_owned()
    } else {
        t!("go.onboarding.signingIn.body").to_owned()
    };
    let mut actions = vec![action_btn::<H>(p, t!("common.cancel"), GoAction::Cancel, false)];
    if let Some(copied) = help {
        let copy_label = if copied {
            t!("provider.connect.console.linkCopied")
        } else {
            t!("provider.connect.console.copyLink")
        };
        actions.push(action_btn::<H>(p, copy_label, GoAction::CopySignIn, false));
        actions.push(action_btn::<H>(
            p,
            t!("provider.connect.console.openBrowserAgain"),
            GoAction::OpenSignIn,
            true,
        ));
    }
    waiting_view(p, t!("go.onboarding.signingIn.title"), body, None, false, actions)
}

fn waiting_view(
    p: &Pal,
    title: &'static str,
    body: String,
    workspace: Option<String>,
    idle: bool,
    actions: Vec<El>,
) -> El {
    let mut details = col().w_full().grow(1.0).shrink().min_w(0.0).gap(8.0).child(
        text(body).font(BODY).color(p.muted).wrap(),
    );
    if let Some(ws) = workspace {
        details = details.child(
            row()
                .key("go-onboarding-workspace")
                .gap(6.0)
                .center_y()
                .child(text(t!("go.onboarding.checkout.workspace")).font(BODY).color(p.muted))
                .child(ui::badge(p, ws)),
        );
    }
    let mut body_row = row().key("go-onboarding-waiting-body").w_full().px(16.0).pb(8.0).gap(12.0);
    if !idle {
        body_row = body_row.child(el().size(20.0, 20.0).pt(2.0).center().child(busy_glyph(&kit(p), 16.0)));
    }
    body_row = body_row.child(details);

    col()
        .key("go-onboarding-waiting")
        .w_full()
        .child(header_group(p, title.to_owned(), None))
        .child(body_row)
        .child(footer_bar(actions))
}

fn notice_view(p: &Pal, title: String, body: String, actions: Vec<El>) -> El {
    col()
        .key("go-onboarding-notice")
        .w_full()
        .child(header_group(p, title, None))
        .child(col().w_full().px(16.0).pb(8.0).child(text(body).font(BODY).color(p.muted).wrap()))
        .child(footer_bar(actions))
}

fn active_view(
    p: &Pal,
    workspace: String,
    model_name: Option<String>,
    needs_choice: bool,
    go: Option<GoUsage>,
    now_ms: i64,
    actions: Vec<El>,
) -> El {
    let mut model_copy = col().grow(1.0).shrink().min_w(0.0).gap(2.0);
    if !needs_choice
        && let Some(name) = model_name
    {
        model_copy = model_copy.child(text(name).font(LABEL).color(p.text).truncate());
    }
    let model_sub = if needs_choice {
        t!("go.onboarding.active.chooseBody")
    } else {
        t!("go.onboarding.active.selected")
    };
    model_copy = model_copy.child(text(model_sub).font(BODY).color(p.muted).wrap());

    let model_card = row()
        .key("go-onboarding-model-card")
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(12.0)
        .center_y()
        .radius(8.0)
        .fill(p.bg_base)
        .border(0.5, p.border)
        .child(ui::provider_mark("opencode", p.icon))
        .child(model_copy);

    let meters_card = go.map(|usage| {
        let mut box_el = col()
            .key("go-onboarding-meters")
            .w_full()
            .px(16.0)
            .py(16.0)
            .gap(16.0)
            .radius(8.0)
            .fill(p.bg_base)
            .border(0.5, p.border);
        for r in go_rows(&usage) {
            let used = t!("usage.go.used", percent = r.meter.percent.round() as i64);
            let resets = t!("usage.go.resetsIn", duration = format_duration(r.meter.resets_at, now_ms));
            let stat = format!("{used} · {resets}");
            box_el = box_el.child(
                col()
                    .key(format!("go-meter-{:?}", r.window))
                    .w_full()
                    .gap(8.0)
                    .child(
                        row()
                            .w_full()
                            .gap(12.0)
                            .center_y()
                            .child(text(window_label(r.window)).font(LABEL).color(p.text).grow(1.0).shrink().min_w(0.0).truncate())
                            .child(text(stat).font(METER_NUMS).color(p.muted)),
                    )
                    .child(progress_track(p, r.meter.percent, r.meter.limited)),
            );
        }
        box_el
    });

    let body = col()
        .key("go-onboarding-active-body")
        .w_full()
        .px(12.0)
        .pb(8.0)
        .gap(12.0)
        .child(model_card)
        .children(meters_card)
        .child(el().w_full().px(4.0).child(text(t!("go.onboarding.active.where")).font(BODY).color(p.muted).wrap()));

    col()
        .key("go-onboarding-active")
        .w_full()
        .child(header_group(
            p,
            t!("go.onboarding.active.title").to_owned(),
            Some(t!("go.onboarding.active.body", workspace = workspace)),
        ))
        .child(body)
        .child(footer_bar(actions))
}