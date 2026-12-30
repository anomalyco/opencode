//! Where a new session starts, under the composer: Desktop's `NewSessionLocation`
//! (`new-session/view.tsx:274-463`). The project, which opens the project picker; for a Git
//! project, one branch button which opens its worktrees; and the folder, faint at the
//! end, cut in the middle on a separator when it doesn't fit.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use opencode_kit::model::project_git;
use opencode_kit::path;

use super::*;
use opencode_i18n::t;

/// The worktree onboarding's flag (Desktop's `workspace-onboarding`): once a worktree is
/// picked, the dot after `Local` goes for good.
/// Desktop's global `workspace-onboarding` key.
const ONBOARDING: &str = "workspace-onboarding";

/// Text-shaping invalidation key for [`PathFit`]. Pinned `rune` does not publicly expose
/// `TextSystem::text_epoch` on `Cx` or `rune::text`, so `font_epoch()` is paired with locale,
/// the system-fonts toggle, readability stamp, and sanitized display scale.
#[derive(Clone, Copy, PartialEq, Eq)]
struct PathFitKey {
    locale: &'static str,
    readability: u16,
    font_epoch: u64,
    system_fonts: bool,
    scale_bits: u32,
}

/// Pre-shaped `(threshold_w, candidate)` breakpoints for one draft directory, ordered widest-first.
struct PathFit {
    dir: String,
    key: PathFitKey,
    breakpoints: Rc<[(f32, String)]>,
    minimum: f32,
}

thread_local! {
    static USED: Cell<Option<bool>> = const { Cell::new(None) };
    static PATH_FIT: RefCell<Option<Rc<PathFit>>> = const { RefCell::new(None) };
}

/// Cached worktree-onboarding flag (`None` until first read), for `draft_region` inputs.
pub(in crate::shell::view) fn used_state() -> Option<bool> {
    USED.get()
}

/// The row (`view.tsx:321`): at least 36 tall, 8 in and 6 from the end, 12 between the
/// pickers and the folder. `show_folder` is `width > 560.0`: at 560 or less the folder goes
/// (`@max-[560px]:hidden`).
pub(in crate::shell::view) fn location(s: &App, p: &Pal, show_folder: bool) -> El {
    location_for(s, p, show_folder, None)
}

pub(super) fn location_for(s: &App, p: &Pal, show_folder: bool, parked: Option<&str>) -> El {
    let dir = parked.and_then(|id| s.tab(id)).map_or_else(|| s.draft_dir(), |tab| tab.directory.as_str());
    let project = s.project_at(dir);
    let destination = parked.and_then(|id| s.kernel.slots.get(&crate::new_worktree::NEW_WORKTREE).draft_destination(id));
    let creates = if parked.is_some() { destination.is_some() } else { s.draft_creates() };
    let source = if creates { project.map_or(dir, |p| p.directory.as_str()) } else { dir };
    let scope = parked.unwrap_or_default();
    let projectless = dir.is_empty() || path::is_scratch(dir);
    let home = !projectless && s.home_folder().is_some_and(|home| path::same_directory(&home, dir));
    let name = if projectless {
        Cow::Borrowed(t!("session.new.project.trigger.tooltip"))
    } else if home {
        Cow::Borrowed(t!("rune.location.home"))
    } else {
        Cow::Owned(project_or_dir(project, dir))
    };
    let badge = if projectless {
        icon(&ic::FOLDER, 16.0).color(p.icon_muted)
    } else if home {
        icon(&opencode_feature_switcher::project::view::HOUSE, 16.0).color(p.icon_muted)
    } else {
        crate::icons::badge(s, p, project, &name)
    };
    // Desktop's `TRIGGER`: 28 tall, 6 in and 8 from the end, 4 pt corners, muted words that
    // turn base under the pointer with the hover overlay. It opens the location dialog on its
    // projects (`view.tsx:127`).
    let button = trigger(p, &super::header::scoped(scope, "project"), t!("session.new.project.trigger.tooltip"))
        .help(t!("session.new.project.trigger.tooltip"))
        .help_keys(crate::keymap::Bind::SelectProject.keycaps())
        .hover(p.hover)
        .press(p.pressed)
        .on_press(|s: &mut App, tx: &mut Tx| {
            tx.instant();
            s.open_project_switcher();
        })
        .child(badge)
        .child(text(name).font(UI).color(p.muted).group_color(p.text).truncate_fade())
        .child(icon(&ic::CHEVRON_DOWN, 16.0).color(p.icon_muted));
    let server = crate::servers::runtime::active(s);
    let branch = s.sidebar_inbox.branches.get(server, source);
    let settled = !s.live() || s.sidebar_inbox.branches.settled(server, source);
    // `workspace/selector.tsx`: the checkout branch opens the location dialog. Local is a
    // destination in the dialog, not a second button next to the branch.
    let branch = project.filter(|p| project_git(&p.id) || branch.is_some()).map(|project| {
        if creates {
            let current = if let Some(b) = branch {
                crate::new_worktree::TriggerBranch::Branch(b)
            } else if !settled && s.sidebar_inbox.branches.skeleton(server, source) {
                crate::new_worktree::TriggerBranch::Skeleton
            } else if !settled {
                crate::new_worktree::TriggerBranch::Pending
            } else if s.sidebar_inbox.branches.is_detached(server, source) {
                crate::new_worktree::TriggerBranch::Branch("HEAD")
            } else {
                crate::new_worktree::TriggerBranch::Unresolved
            };
            if parked.is_some() {
                let display = destination.flatten().map_or(current, crate::new_worktree::TriggerBranch::Branch);
                return crate::new_worktree::branch_trigger(p, display, false).key(super::header::scoped(scope, "branch"));
            }
            return crate::new_worktree::trigger(s, p, current);
        }
        // Match official `NewSessionLocation` (`new-session/view.tsx:343-364`, `checkout-machine.ts`):
        // wait for `/api/vcs` to settle before showing "No branch", painting a 48×8 skeleton pill
        // only if loading exceeds 250 ms.
        let label = parked.is_none().then(|| s.draft_base()).flatten().or(branch).or_else(|| settled.then(|| t!("session.location.noBranch")));
        let skeleton = label.is_none() && s.sidebar_inbox.branches.skeleton(server, source);
        let a11y = label.unwrap_or_else(|| t!("session.location.worktree"));
        let id = project.id.clone();
        let onboarding = !used();
        let help = if !onboarding { t!("session.location.worktree").to_owned() } else {
            format!("{}\n{}\n{}", t!("workspace.onboarding.title"), t!("workspace.onboarding.description"), t!("session.location.worktree"))
        };
        trigger(p, &super::header::scoped(scope, "location-branch"), a11y).busy(skeleton).max_w(220.0).help(help).help_keys(crate::keymap::Bind::LocationSelect.keycaps())
            .hover(p.hover)
            .press(p.pressed)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                s.open_project_worktrees(&id, tx);
            })
            .child(icon(&ic::BRANCH, 16.0).color(p.icon_muted))
            .children(label.map(|l| text(l).dir(rune::Direction::Auto).font(UI).color(p.muted).group_color(p.text).truncate_fade()))
            .children(skeleton.then(|| el().key("branch-skeleton").size(48.0, 8.0).radius(4.0).fill(p.layer2).a11y_hidden()))
            .children(onboarding.then(|| el().key("workspace-onboarding-dot").size(6.0, 6.0).radius(3.0).fill(p.accent)))
    });
    let pickers = row()
        .key("location-pickers")
        .shrink()
        .min_w(0.0)
        .py(6.0)
        .center_y()
        .children(projectless.then(|| {
            let label = crate::servers::runtime::label(server);
            row().key("projectless-server").h(28.0).px(6.0).gap(6.0).center_y().shrink().min_w(0.0)
                .child(icon(if server.is_sidecar() { &ic::MONITOR } else { &ic::SERVER }, 16.0).color(p.icon_muted))
                .child(text(label).font(UI).color(p.muted).truncate_fade())
        }))
        .child(button)
        .children(branch);
    row()
        .key(super::header::scoped(scope, "location"))
        .w_full()
        .min_h(36.0)
        .pl(8.0)
        .pr(6.0)
        .gap(12.0)
        .center_y()
        .child(pickers)
        .children((show_folder && !projectless).then(|| folder(p, source, scope)))
}

/// A picker in the row, before its look: Desktop's `TRIGGER` (`view.tsx:274-275`).
fn trigger(p: &Pal, key: &str, label: &str) -> El {
    row().key(key).role("button").label(label).focus_default(p).hover_group_focus().h(28.0).pl(6.0).pr(8.0).gap(6.0).center_y().radius(4.0).shrink().min_w(0.0)
}

/// The folder at the row's end, as the server names it (`view.tsx:420-460`): it keeps at
/// least half the row or its shortest cut, and shows as much of its start as fits. The path
/// reads left to right in every language, at the end of its own left-to-right box (`dir="ltr"`,
/// `view.tsx:443-454`).
fn folder(p: &Pal, dir: &str, scope: &str) -> El {
    let fit = path_fit(dir);
    let idx = if fit.breakpoints.len() <= 1 {
        0
    } else {
        let breakpoints = Rc::clone(&fit.breakpoints);
        rune::memo::layout_with(&super::header::scoped(scope, "location-path"), move |r| {
            if !r[2].is_finite() || r[2] < 0.0 {
                return 0;
            }
            let avail = r[2] - 6.0;
            if avail <= 0.0 {
                return 0;
            }
            breakpoints
                .iter()
                .position(|(threshold, _)| *threshold <= avail)
                .unwrap_or(breakpoints.len() - 1)
        })
        .unwrap_or(0)
    };
    let shown = fit.breakpoints[idx].1.as_str();
    let min_cap = if fit.minimum.is_finite() && fit.minimum > 0.0 {
        fit.minimum.ceil() + 6.0
    } else {
        6.0
    };
    let min_cap_bits = min_cap.to_bits();
    let min_w = f32::from_bits(
        rune::memo::layout_with(&super::header::scoped(scope, "location"), move |r| {
            if !r[2].is_finite() || r[2] < 0.0 {
                return min_cap_bits;
            }
            let capped = (0.5 * r[2]).round().min(min_cap);
            (if capped == 0.0 { 0.0_f32 } else { capped }).to_bits()
        })
        .unwrap_or(min_cap_bits),
    );
    let path = row()
        .key("location-path-ltr")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .justify_end()
        .center_y()
        .dir(rune::Direction::Ltr)
        .child(text(shown).font(UI).color(p.faint).truncate_head());
    row()
        .key(super::header::scoped(scope, "location-path"))
        .grow(1.0)
        .shrink()
        .min_w(min_w)
        .pr(6.0)
        .justify_end()
        .center_y()
        .child(path)
}

fn path_fit(dir: &str) -> Rc<PathFit> {
    let scale = session_view::scroller::device_scale();
    let key = PathFitKey {
        locale: opencode_i18n::locale().id(),
        readability: opencode_ui::readability::stamp(),
        font_epoch: rune::text::font_epoch(),
        system_fonts: rune::text::system_fonts_enabled(),
        scale_bits: if scale.is_finite() && scale > 0.0 { scale.to_bits() } else { 0 },
    };
    PATH_FIT.with_borrow_mut(|slot| {
        if let Some(cached) = slot.as_ref()
            && cached.key == key
            && cached.dir == dir
        {
            return Rc::clone(cached);
        }
        let built = Rc::new(build_path_fit(dir, key));
        *slot = Some(Rc::clone(&built));
        built
    })
}

fn write_candidate(buf: &mut String, parts: &[&str], lead: usize, sep: &str) {
    buf.clear();
    for &part in &parts[..lead] {
        buf.push_str(part);
        buf.push_str(sep);
    }
    buf.push('…');
    for &part in &parts[parts.len() - 2..] {
        buf.push_str(sep);
        buf.push_str(part);
    }
}

/// Desktop's `fitPath` (`view.tsx:251-272`): pre-shapes every candidate breakpoint from the full
/// path down to the shortest `lead/…/parent/leaf` cut, plus the shortest cut's width.
fn build_path_fit(value: &str, key: PathFitKey) -> PathFit {
    let sep = if value.contains('/') { "/" } else { "\\" };
    let parts: Vec<&str> = value.split(sep).collect();
    let w = |t: &str| super::narrow::text_w(t, UI);
    let first = if parts.first() == Some(&"") { 2 } else { 1 };
    let n = parts.len();
    let full_w = w(value);
    if n <= 2 + first {
        return PathFit {
            dir: value.to_owned(),
            key,
            breakpoints: Rc::from(vec![(full_w, value.to_owned())]),
            minimum: full_w,
        };
    }
    let mut breakpoints = Vec::with_capacity((n - 2 - first) + 1);
    breakpoints.push((full_w, value.to_owned()));
    let mut buf = String::with_capacity(value.len() + '…'.len_utf8());
    for lead in (first..=n - 3).rev() {
        write_candidate(&mut buf, &parts, lead, sep);
        breakpoints.push((w(&buf), buf.clone()));
    }
    let minimum = breakpoints.last().map_or(full_w, |(cand_w, _)| *cand_w);
    PathFit {
        dir: value.to_owned(),
        key,
        breakpoints: Rc::from(breakpoints),
        minimum,
    }
}

/// Whether a worktree has been picked once, read the first time it's asked.
fn used() -> bool {
    USED.get().unwrap_or_else(|| {
        let used = crate::storage::json("opencode.global.dat", ONBOARDING).is_some_and(|v| v["used"].as_bool() == Some(true));
        USED.set(Some(used));
        used
    })
}

/// A worktree, new or not, was picked: the onboarding's dot goes for good.
pub(crate) fn mark_used(s: &App) {
    if used() {
        return;
    }
    USED.set(Some(true));
    if s.persists() {
        crate::storage::set("opencode.global.dat", ONBOARDING, r#"{"used":true}"#.into());
    }
}
