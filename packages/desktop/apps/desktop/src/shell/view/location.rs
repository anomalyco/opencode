//! The session header's location (`SessionLocation` in `session-identity-header.tsx`): the
//! project's avatar and name as a button that opens the location card: the project (back to it
//! on Home), its workspace, the branch, the folder, and Edit project.

use std::borrow::Cow;

use crate::popup::MenuButton as _;
use opencode_ui::focus::FocusExt;
use rune::{El, TextStyle, Tx, row, text};
use rune_theme_opencode::icons as ic;

use super::header::crumb;
use crate::App;
use crate::palette::Pal;

/// The trigger's key: the card opens beside it.
pub const TRIGGER: &str = "location-trigger";

/// 13 on 16, as the trigger's `text-[13px] font-normal`: Desktop defines no
/// `--font-weight-normal`, so the label keeps the page's 440 (measured in the shipped app).
const LABEL: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);

pub use super::location_card::Location;

/// The trigger: the 16 pt project avatar, the project's name, and for a session in one of the
/// project's worktrees a slash, the worktree glyph and its name, muted until hovered or open.
/// `collapse` is the header's fit: 1 hides the worktree's name, 2 the project's too.
pub fn trigger(s: &App, p: &Pal, project: Option<&opencode_kit::model::Project>, name: Option<&str>, worktree: Option<&str>, collapse: u8, launch: bool) -> El {
    let open = s.popup.open_at(TRIGGER);
    let ink = if open { p.text } else { p.muted };
    let projectless = name.is_none();
    let name = name.unwrap_or_else(|| opencode_i18n::t!("navigation.section.noProject"));
    let label = match worktree {
        Some(w) => Cow::Owned([name, " / ", w].concat()),
        None => Cow::Borrowed(name),
    };
    let badge = if projectless {
        rune::icon(&ic::FOLDER, 16.0).color(ink).group_color(p.text)
    } else {
        crate::icons::badge(s, p, project, name)
    };
    let mut t = row()
        .key(TRIGGER)
        .role("button")
        .expanded(open)
        .h(28.0)
        .px(6.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .focus_default(p)
        .shrink()
        .min_w(0.0)
        .hover_group()
        .menu_button(TRIGGER, |s: &mut App, tx: &mut Tx| super::location_card::open_card(s, tx))
        .child(crumb(badge.key("location-icon"), launch, 0));
    if !projectless && collapse < 2 {
        t = t.child(crumb(text(name).key("location-project").font(LABEL).color(ink).group_color(p.text).single_line().dir(rune::Direction::Auto), launch, 1));
    }
    if let Some(w) = worktree {
        // `SessionHeaderSeparator gap 0`: the trigger's own gap each side, less the glyph's bearing.
        t = t
            .child(crumb(text("/").key("location-worktree-slash").font(TextStyle::new(13.0, 440.0).lh(16.0)).color(p.icon_faint).mx(-0.5), launch, 2))
            .child(crumb(rune::icon(&ic::OUTLINE_WORKTREE, 16.0).key("location-worktree-icon").color(p.icon_muted), launch, 2));
        if collapse < 1 {
            t = t.child(crumb(text(w).key("location-worktree").font(LABEL).color(ink).group_color(p.text).single_line().dir(rune::Direction::Auto), launch, 2));
        }
    }
    // `session-identity-header.tsx:229,234`: `data-[expanded]:bg-v2-overlay-simple-overlay-hover`,
    // and the location tooltip opens only when the trigger is collapsed (`collapse() > 0`).
    if open {
        t.label(label.into_owned()).fill(p.hover)
    } else if projectless || collapse > 0 {
        let t = t.label(&*label);
        t.help(label.into_owned()).hover(p.hover).press(p.pressed)
    } else {
        t.label(label.into_owned()).hover(p.hover).press(p.pressed)
    }
}

/// The worktree a session in `dir` runs in, by its folder's name: one of the project's worktrees
/// (its root left out) holding `dir` (`worktree()` in `SessionLocation`,
/// `packages/app/src/session/session-identity-header.tsx:140-147`).
pub fn worktree_name(s: &App, project: Option<&opencode_kit::model::Project>, dir: &str) -> Option<String> {
    let project = project?;
    if project.id == "global" || opencode_kit::path::same(opencode_kit::path::trim(&project.directory), opencode_kit::path::trim(dir)) {
        return None;
    }
    // An exact match is necessarily the longest containing worktree (SessionLocation's
    // rule above). Preserve its server spelling; a subfolder still uses the full search.
    if let Some(worktree) = s.project_worktree_at(&project.id, dir)
        && opencode_kit::path::same(opencode_kit::path::trim(&worktree), opencode_kit::path::trim(dir))
    {
        return Some(opencode_kit::path::basename(&worktree).to_owned());
    }
    s.project_worktrees(&project.id, &project.directory)
        .into_iter()
        .filter(|w| opencode_kit::path::contains(w, dir))
        .max_by_key(|w| opencode_kit::path::trim(w).len())
        .map(|w| opencode_kit::path::basename(&w).to_owned())
}
