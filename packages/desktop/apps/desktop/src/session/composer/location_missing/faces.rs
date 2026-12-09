//! The location card's compact faces, in the family of the permission dock's monochrome designs
//! (`session_view::dock::compact`): one surface with no footer tray, a 2 pt amber mark as the only
//! colour (Amber edge) or everything on one row (One line), the ask in plain words with the
//! folder shortened (its full path on hover), and compact buttons. A running move says what it
//! opens, spins on the button that started it (which keeps its width) and can be cancelled; a
//! failed one says why on the card. Today's card is `view.rs`; ⌘⇧K › Location dock picks.

use opencode_i18n::t;
use opencode_kit::path::{self, SEPARATORS};
use opencode_ui::palette::Pal;
use rune::{El, col, icon, row, text};
use rune_knobs::{Group, Knob};
use rune_theme_opencode::icons as ic;
use session_view::dock::compact::{self, Look, Press, SMALL, STRONG};

use super::card::{Card, Failure, Source, State};
use super::{CANCEL, CHOOSE, ROOT, Subject, WORKTREE};
use crate::App;

pub const LOCATION_DOCK: Knob = Knob::choice("Location dock", &["Today", "Amber edge", "One line"], 0)
    .about("How a missing session folder asks")
    .hints(&["Two-tone card over a footer tray", "Amber mark, two lines, compact buttons", "Glyph, ask and buttons on one row"]);

pub const GROUP: Group = Group::new("Location dock", "composer", &[LOCATION_DOCK]).under("Question dock");

rune_register::register!(crate::knobs::GROUP_LIST: Group = [GROUP]);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    Today,
    Edge,
    OneLine,
}

pub fn style(s: &App) -> Style {
    match s.diag.knobs.get(&LOCATION_DOCK).round() as usize {
        1 => Style::Edge,
        2 => Style::OneLine,
        _ => Style::Today,
    }
}

/// `~/code/…/last` (or `/tmp/…/last`, `C:\Users\…\last`) once deeper than three folders past the
/// root or `~`, else the path as it is (home as `~`).
pub fn short(s: &App, dir: &str) -> String {
    let dir = s.tilde(crate::servers::runtime::active(s), dir);
    let trimmed = path::trim(&dir);
    let sep = if trimmed.contains('\\') { '\\' } else { '/' };
    let (lead, rest) = if trimmed.strip_prefix('~').is_some_and(|r| r.starts_with(SEPARATORS)) {
        (&trimmed[..2], &trimmed[2..])
    } else if trimmed.len() >= 3 && trimmed.as_bytes()[0].is_ascii_alphabetic() && trimmed.as_bytes()[1] == b':' && trimmed[2..].starts_with(SEPARATORS) {
        (&trimmed[..3], &trimmed[3..])
    } else if trimmed.len() > 2 && (trimmed.starts_with("\\\\") || trimmed.starts_with("//")) && !trimmed[2..].starts_with(SEPARATORS) {
        let Some(s1) = trimmed[2..].find(SEPARATORS).map(|i| 2 + i) else { return dir };
        let share = trimmed[s1..].trim_start_matches(SEPARATORS);
        let s2 = trimmed.len() - share.len();
        let Some(end) = share.find(SEPARATORS).map(|i| s2 + i + 1) else { return dir };
        (&trimmed[..end], &trimmed[end..])
    } else if trimmed.starts_with(SEPARATORS) {
        (&trimmed[..1], &trimmed[1..])
    } else {
        ("", trimmed)
    };
    let parts: Vec<&str> = rest.split(SEPARATORS).filter(|p| !p.is_empty()).collect();
    match parts.as_slice() {
        [first, .., last] if parts.len() > 3 => format!("{lead}{first}{sep}…{sep}{last}"),
        _ => dir,
    }
}

/// The project's own checkout, when the session can obviously go back to it: a Git project whose
/// checkout is another folder than the one that's gone.
pub fn root(s: &App, subject: &Subject) -> Option<(String, String)> {
    let project = subject.project.as_deref().filter(|id| opencode_kit::model::project_git(id))?;
    let dir = s
        .project(project)
        .map(|p| p.directory.clone())
        .filter(|d| !d.is_empty() && !path::same(path::trim(d), path::trim(&subject.directory)))?;
    let name = path::basename(&dir).to_owned();
    Some((dir, name))
}

/// What the card says: its ask, the line under it, each line's hover text when shortened, and
/// whether that line is the failure.
struct Words {
    ask: String,
    ask_help: Option<String>,
    detail: String,
    detail_help: Option<String>,
    failed: bool,
}

fn words(s: &App, subject: &Subject, card: &Card) -> Words {
    let gone = || t!("rune.location.gone").to_owned();
    match &card.state {
        State::Creating { .. } => Words {
            ask: t!("rune.location.creating").to_owned(),
            ask_help: None,
            detail: t!("rune.location.slow").to_owned(),
            detail_help: None,
            failed: false,
        },
        State::Moving { target, .. } | State::Moved { target, .. } => Words {
            ask: t!("rune.location.opening", path = short(s, target)),
            ask_help: Some(target.clone()),
            detail: t!("rune.location.slow").to_owned(),
            detail_help: None,
            failed: false,
        },
        State::Failed { failure, .. } => {
            let detail = match failure {
                Failure::Said(m) => t!("rune.location.failed", error = m),
                Failure::NoReply => t!("rune.location.noReply").to_owned(),
            };
            Words { ask: gone(), ask_help: None, detail_help: Some(detail.clone()), detail, failed: true }
        }
        State::Idle { .. } | State::Picking { .. } => Words {
            ask: gone(),
            ask_help: None,
            detail: short(s, &subject.directory),
            detail_help: Some(subject.directory.clone()),
            failed: false,
        },
    }
}

/// The buttons: at rest, Choose directory and (a Git project's) Choose worktree, quiet, then the
/// likely move raised (back to the project's checkout, else the worktree picker, else the folder
/// picker). While a move runs: Cancel, and the button that started it, spinning.
fn buttons(s: &App, p: &Pal, subject: &Subject, card: &Card) -> El {
    let git = subject.project.as_deref().is_some_and(opencode_kit::model::project_git);
    let root = root(s, subject);
    let row_el = row().key("location-buttons").gap(4.0).center_y();
    if card.running() {
        let target = match &card.state {
            State::Moving { target, .. } | State::Moved { target, .. } => Some(target.as_str()),
            _ => None,
        };
        let (key, label, look) = match card.pending() {
            Some(Source::Worktree)
                if target.is_some_and(|t| root.as_ref().is_some_and(|(dir, _)| path::same(path::trim(dir), path::trim(t)))) =>
            {
                let name = root.as_ref().map(|(_, n)| n.clone()).unwrap_or_default();
                (ROOT, t!("rune.location.moveTo", name = name), Look::Raised)
            }
            Some(Source::Worktree) => (WORKTREE, t!("session.location.worktree").to_owned(), if root.is_some() { Look::Quiet } else { Look::Raised }),
            _ => (CHOOSE, t!("session.location.choose").to_owned(), if git { Look::Quiet } else { Look::Raised }),
        };
        let cancel = compact::button(p, CANCEL, t!("common.cancel"), Look::Quiet, Press::Live).on_press_tx(super::cancel);
        return row_el.child(cancel).child(compact::button(p, key, &label, look, Press::Busy));
    }
    let press = if card.disabled() { Press::Off } else { Press::Live };
    let live = press == Press::Live;
    let choose_look = if git { Look::Quiet } else { Look::Raised };
    let choose = compact::button(p, CHOOSE, t!("session.location.choose"), choose_look, press);
    let choose = if live { choose.on_press_tx(super::choose_directory) } else { choose };
    let worktree = git.then(|| {
        let b = compact::button(p, WORKTREE, t!("session.location.worktree"), if root.is_some() { Look::Quiet } else { Look::Raised }, press);
        if live { b.on_press_tx(super::choose_worktree) } else { b }
    });
    let back = root.map(|(dir, name)| {
        let b = compact::button(p, ROOT, &t!("rune.location.moveTo", name = name), Look::Raised, press).help(dir.clone());
        if live { b.on_press_tx(move |s: &mut App, tx: &mut rune::Tx| super::move_to(s, dir.clone(), tx)) } else { b }
    });
    row_el.child(choose).children(worktree).children(back)
}

/// A compact face, in the composer's place.
pub fn panel(s: &App, p: &Pal, subject: &Subject, card: &Card, style: Style) -> El {
    let w = words(s, subject, card);
    let detail_color = if w.failed { p.danger } else { p.muted };
    let said = format!("{}. {}", w.ask, w.detail);
    let surface = compact::surface(p, "session-location-missing").role("group").label(w.ask.clone()).description(said);
    let buttons = buttons(s, p, subject, card);
    let with_help = |el: El, help: Option<String>| match help {
        Some(h) => el.help(h),
        None => el,
    };
    let title = with_help(text(w.ask).key("location-title").role("status").font(STRONG).color(p.text).truncate(), w.ask_help);
    match style {
        Style::OneLine => {
            let glyph = rune::el().key("location-glyph").size(20.0, 20.0).center().child(icon(&ic::WARNING, 16.0).color(p.icon_muted));
            let detail = with_help(
                text(w.detail).key("location-detail").font(compact::BODY).color(detail_color).truncate().grow(1.0).shrink().min_w(0.0),
                w.detail_help,
            );
            let words = row().key("location-words").grow(1.0).shrink().min_w(0.0).gap(8.0).center_y().child(title).child(detail);
            let line = row().key("location-row").w_full().pl(10.0).pr(8.0).py(8.0).gap(8.0).center_y().child(glyph).child(words).child(buttons);
            surface.child(line)
        }
        Style::Edge | Style::Today => {
            let detail = with_help(text(w.detail).key("location-detail").font(SMALL).color(detail_color).wrap(), w.detail_help);
            let words = col().key("location-words").grow(1.0).shrink().min_w(0.0).gap(2.0).child(title).child(detail);
            let line = row()
                .key("location-row")
                .w_full()
                .pr(10.0)
                .py(12.0)
                .gap(14.0)
                .items_start()
                .child(compact::edge_mark(p))
                .child(words)
                .child(buttons.mt(-2.0));
            surface.child(line)
        }
    }
}
