//! What a row shows around its words: a session's avatar and age, a command's keys, and the
//! Unhide and Unarchive buttons.

use opencode_i18n::t;
use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use opencode_ui::focus::FocusExt as _;
use opencode_ui::keycap::{self, Size as KeycapSize, Tone as KeycapTone};
use opencode_ui::keymap::caps as keymap_caps;
use opencode_ui::palette::Pal;
use opencode_ui::style::{Dot, UI, activity_ring, background_glyph};
use rune::{El, Tx, row, text};

use super::{META, width_in};
use crate::entries::{Action, Entry};
use crate::{SwitcherHost, SwitcherMode, ui_direction};

/// Project `id` on `server`: the window's own, or another server's the search read.
pub(super) fn project_of<'a>(s: &'a dyn SwitcherHost, server: &ServerKey, id: &str) -> Option<&'a Project> {
    if *server == s.active_server() {
        return s.project(id);
    }
    s.switcher().remotes.iter().find(|r| r.server == *server).and_then(|r| r.project(id))
}

fn unhide_target(s: &dyn SwitcherHost, e: &Entry) -> Option<(ServerKey, String)> {
    if !matches!(s.switcher().mode, SwitcherMode::Sessions | SwitcherMode::Archived | SwitcherMode::QuickOpen) {
        return None;
    }
    let (server, id) = match &e.action {
        Action::Session(id) => (s.active_server(), id.clone()),
        Action::RemoteSession { server, id } => (server.clone(), id.clone()),
        _ => return None,
    };
    s.is_session_hidden(&server, &id).then_some((server, id))
}

fn ghost_button_shell(p: &Pal, key: &'static str, label: &'static str) -> (El, f32) {
    let w = rune::text::measure(label, &[], UI, None).0 + 16.0;
    let button = row()
        .key(key)
        .role("button")
        .label(label.to_owned())
        .w(w)
        .h(24.0)
        .px(8.0)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .hover(p.hover)
        .press(p.pressed)
        .child(text(label.to_owned()).font(UI).color(p.muted));
    (button, w)
}

/// A hidden session's Unhide, a small ghost-muted button after its row in the session search
/// (`DialogSessionSearch`'s `unhide`): it brings the session back to Recent and closes the dialog.
/// An archived session's row has Unarchive there instead, as the Inbox's archived row has it in
/// its menu (`inbox.tsx:1105`): the session is listed again and the dialog stays on the rest.
pub(super) fn row_button<H: SwitcherHost + 'static>(s: &H, p: &Pal, e: &Entry) -> Option<(El, f32)> {
    if let Some((server, id)) = unhide_target(s, e) {
        let (shell, w) = ghost_button_shell(p, "unhide", t!("sidebar.recent.unhide"));
        return Some((shell.on_press(move |s: &mut H, tx: &mut Tx| crate::unhide_and_close(s, &server, &id, tx)), w));
    }
    let (server, id) = crate::unarchive::unarchive_target(s, e)?;
    let (shell, w) = ghost_button_shell(p, "unarchive", t!("sidebar.inbox.unarchive"));
    Some((shell.on_press(move |s: &mut H, tx: &mut Tx| crate::unarchive::unarchive_row(s, &server, &id, tx)), w))
}

/// A session's project avatar, with the unread dot on its corner, and its age, or the activity
/// ring while it works (`PaletteSessionRow`).
pub(super) fn session_parts(s: &dyn SwitcherHost, p: &Pal, e: &Entry, id: &str, project: Option<&Project>, remote: Option<&SessionInfo>) -> (Option<El>, Option<(El, f32)>) {
    let (marks, open) = match &e.action {
        Action::RemoteSession { server, .. } => (s.remote_session_marks(server, id, remote), false),
        _ => (crate::cached_session_marks(s, id), remote.is_none() && s.is_session_open(id)),
    };
    // The open session reads itself, so only a request waiting in it marks it. Another server's
    // session is unread as its server last said.
    let dot = if marks.busy {
        None
    } else if marks.attention {
        Some(Dot::Attention)
    } else if marks.unread && !open {
        Some(Dot::Unread)
    } else {
        None
    };
    let avatar = s.session_avatar(p, project, &e.description, false, dot);
    if marks.busy || marks.background {
        let glyph = if marks.busy { activity_ring(p) } else { background_glyph(p, 14.0) };
        let meta = row().key("meta").size(14.0, 16.0).center().child(glyph);
        return (Some(avatar), Some((meta, 14.0)));
    }
    let meta = e.updated.map(|at| {
        let ago = relative_time(s.now_minute_ms(), at);
        let w = width_in(&ago, &[], META, ui_direction());
        // The full date shows on hover (`Tooltip` over `command-palette-meta`).
        let full = opencode_i18n::date::format(opencode_i18n::date::Style::MonthDayYearTime, opencode_ui::style::moment(rune::LocalTime::at(at)));
        (text(ago).key("meta").font(META).color(p.muted).help(full), w)
    });
    (Some(avatar), meta)
}

/// `getRelativeTime` (`shell/time.ts`): "Just now", "5m ago", "3h ago", "2d ago", then the local
/// date ("Nov 3", with its year when not this year's).
pub fn relative_time(now: i64, then: i64) -> String {
    let (s, m, h, d) = {
        let s = (now - then).div_euclid(1000);
        (s, s.div_euclid(60), s.div_euclid(3600), s.div_euclid(86_400))
    };
    match () {
        _ if s < 60 => t!("common.time.justNow").into(),
        _ if m < 60 => t!("common.time.minutesAgo.short", count = m),
        _ if h < 24 => t!("common.time.hoursAgo.short", count = h),
        _ if d < 7 => t!("common.time.daysAgo.short", count = d),
        _ => {
            let (at, today) = (rune::LocalTime::at(then), rune::LocalTime::at(now));
            let style = if at.year == today.year { opencode_i18n::date::Style::MonthDay } else { opencode_i18n::date::Style::MonthDayYear };
            opencode_i18n::date::format(style, opencode_ui::style::moment(at))
        }
    }
}

/// A command's chord as Compact Square keycap chips, and their laid-out width.
pub(super) fn command_keys(p: &Pal, e: &Entry, active: bool) -> Option<(El, f32)> {
    // A chord Settings › Shortcuts bound the command shows one keycap per stroke (opencode#64395).
    let chord = match e.action {
        Action::Command(id) => opencode_ui::keymap::sequence::first(id),
        _ => None,
    };
    let caps = match (chord, e.hint, e.chord) {
        (Some(strokes), _, _) => opencode_ui::keymap::sequence::caps(&strokes),
        (_, Some(bind), _) if !bind.keycaps().is_empty() => bind.keycaps(),
        (_, _, Some(chord)) => keymap_caps(chord),
        _ => return None,
    };
    let tone = if active { KeycapTone::Selected } else { KeycapTone::Row };
    let w = keycap::chord_width(&caps, KeycapSize::Md);
    Some((keycap::chord(p, &caps, KeycapSize::Md, tone).key("hint"), w))
}
