//! What the card draws (`location-missing.tsx`, `location-missing.css`): a raised body with the
//! warning, the folder that is gone and what to do, over a footer tray with Choose worktree (a
//! Git project's), Choose directory and, when the project's own checkout is another folder, Move
//! to it. The button whose move runs reads "Moving session…".

use opencode_i18n::t;
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::style::dock_w;
use rune::{El, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;
use session_view::dock::{Variant, button};

use super::card::{Card, Source};
use super::sync::{Kind, RetryState};
use super::{CHOOSE, PROJECT, RETRY, ROOT, Subject, WORKTREE};
use crate::App;

/// `location-title`: 13 on the base line height at 530.
const TITLE: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0);
/// `location-path`: the code face at 12.
const PATH: TextStyle = TextStyle::new(12.0, 400.0).mono().lh(20.0);
/// `location-description`: 13 at 440.
const COPY: TextStyle = TextStyle::new(13.0, 440.0).lh(20.0);
/// `button-v2`'s label.
const BUTTON: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04).features("\"tnum\"");
/// How far the tray tucks up under the body (`margin-block-start: -9px`).
const TUCK: f32 = 9.0;

/// `SessionLocationMissing`, in the composer's place.
pub(crate) fn panel(s: &App, p: &Pal) -> El {
    // A frame before the poll that mounts its steps still draws what is running or at rest.
    let Some((subject, card)) = super::current(s) else { return el() };
    let (title, description) = match subject.kind {
        Kind::Session => (t!("session.location.unavailable"), t!("session.location.description").to_owned()),
        Kind::Draft => {
            let project = subject.project.as_deref().and_then(|id| s.project(id));
            let name = crate::view::project_or_dir(project, &subject.directory);
            (t!("home.project.missing.title"), t!("home.project.missing.description", name = name))
        }
    };
    let status = row()
        .key("location-status")
        .w_full()
        .items_start()
        .gap(8.0)
        .padding(4.0)
        .child(icon(&ic::WARNING, 16.0).color(p.warning))
        .child(
            col()
                .key("location-details")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(4.0)
                .child(text(title).key("location-title").role("status").font(TITLE).color(p.text).wrap())
                .child(text(subject.directory.clone()).key("location-missing-path").font(PATH).color(p.muted).wrap_anywhere().selectable(true).selection_style(p.field_selection))
                .child(text(description.clone()).key("location-description").font(COPY).color(p.muted).wrap()),
        );
    let glass = opencode_ui::glass::is_active();
    let body_base = col().key("location-body").w_full().padding(8.0).radius(10.0);
    let body = if glass {
        opencode_ui::glass::apply(body_base, opencode_ui::glass::GlassTier::Composer)
    } else {
        body_base.fill(p.bg_base).elevate(p.raised)
    }
    .child(status);

    // The tray (`location-footer`): `layer-01` with a 0.5 border, under the body's bottom edge so
    // the body's shadow falls on it.
    let footer_base = row()
        .key("location-footer")
        .w_full()
        .pb(8.0)
        .px(12.0)
        .gap(8.0)
        .flex_wrap()
        .center_y()
        .justify_end();
    let footer = if glass {
        opencode_ui::glass::apply(footer_base.mt(8.0).pt(8.0).radius(10.0), opencode_ui::glass::GlassTier::Composer)
    } else {
        footer_base
            .mt(-TUCK)
            .pt(16.0)
            .corners([0.0, 0.0, 10.0, 10.0])
            .fill(p.layer1)
            .border_sides([0.5, 0.5, 0.5, 0.5], p.border)
            .border_layout()
            .paint_order(-1)
    };
    let footer = match subject.kind {
        Kind::Session => session_actions(s, p, &subject, &card, footer),
        Kind::Draft => draft_actions(s, p, footer),
    };
    let key = match subject.kind {
        Kind::Session => "session-location-missing",
        Kind::Draft => "draft-location-missing",
    };
    col()
        .key(key)
        .role("group")
        .labelled_by("location-title")
        .description(format!("{} {description}", subject.directory))
        .w_full()
        .max_w(dock_w())
        .child(body)
        .child(footer)
}

fn session_actions(s: &App, p: &Pal, subject: &Subject, card: &Card, footer: El) -> El {
    let git = subject.project.as_deref().is_some_and(opencode_kit::model::project_git);
    let live = !card.disabled();
    // Back to the project's own checkout, the likely move when it is another folder than this
    // one: it leads the tray, and Choose directory steps back to quiet.
    let root = root(s, subject);
    let worktree = git.then(|| match card.pending() {
        Some(Source::Worktree) => moving(p, WORKTREE),
        _ => {
            let b = button(p, WORKTREE, t!("session.location.worktree"), Variant::Neutral, None, live);
            if live { b.on_press(super::choose_worktree) } else { b }
        }
    });
    let choose_look = if root.is_some() { Variant::Neutral } else { Variant::Submit };
    let choose = match card.pending() {
        Some(Source::Directory) => moving(p, CHOOSE),
        _ => {
            let b = button(p, CHOOSE, t!("session.location.choose"), choose_look, None, live);
            if live { b.on_press(super::choose_directory) } else { b }
        }
    };
    let back = root.map(|(dir, name)| match card.pending() {
        Some(Source::Root) => moving(p, ROOT),
        _ => {
            let b = button(p, ROOT, &t!("rune.location.moveTo", name = name), Variant::Submit, None, live).help(dir.clone());
            if live { b.on_press(move |s: &mut App, tx: &mut Tx| super::move_to(s, dir.clone(), tx)) } else { b }
        }
    });
    footer.children(worktree).child(choose).children(back)
}

/// Draft recovery actions: keep "Choose project" enabled even while a retry runs so the user can
/// always switch away from a stalled location, and offer "Try again" once connected.
fn draft_actions(s: &App, p: &Pal, footer: El) -> El {
    let choose = button(p, PROJECT, t!("session.new.project.trigger.tooltip"), Variant::Neutral, None, true)
        .on_press(|s: &mut App, tx: &mut Tx| {
            tx.instant();
            s.open_project_switcher();
        });
    let retry = match super::retry_state(s) {
        RetryState::Checking => loading(p, RETRY, t!("dialog.server.add.checking")),
        RetryState::Ready => button(p, RETRY, t!("common.retry"), Variant::Submit, None, true).on_press(super::retry),
        RetryState::Unavailable => button(p, RETRY, t!("common.retry"), Variant::Submit, None, false),
    };
    footer.child(choose).child(retry)
}

/// A button while its move runs (`variant="loading"`): the loader, then "Moving session…", at
/// `session_view::dock::button`'s 28 pt scale so the footer tray never jumps height.
fn moving(p: &Pal, key: &str) -> El {
    loading(p, key, t!("session.location.moving"))
}

fn loading(p: &Pal, key: &str, label: &'static str) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label_static(label)
        .h(28.0)
        .px(12.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(p.layer2)
        .box_shadow(Pal::ring_in(p.border_muted))
        .busy(true)
        .disabled(true)
        .focusable(false)
        .hit()
        .cursor(rune::Cursor::NotAllowed)
        .child(opencode_ui::widgets::loader().size(16.0).color(p.icon_muted).build(&kit(p)))
        .child(text(label).font(BUTTON).color(p.text))
}

/// The project's own checkout, when the session can obviously go back to it: a Git project whose
/// checkout is another folder than the one that's gone. Its folder and its name.
pub(super) fn root(s: &App, subject: &Subject) -> Option<(String, String)> {
    let project = subject.project.as_deref().filter(|id| opencode_kit::model::project_git(id))?;
    let dir = s
        .project(project)
        .map(|p| p.directory.clone())
        .filter(|d| !d.is_empty() && !opencode_kit::path::same(opencode_kit::path::trim(d), opencode_kit::path::trim(&subject.directory)))?;
    let name = opencode_kit::path::basename(&dir).to_owned();
    Some((dir, name))
}
