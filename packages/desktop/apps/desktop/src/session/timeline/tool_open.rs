//! A tool step's sidebar button (on its row while hovered) opens what it touched in the side
//! region: an edit or a patch in Changes, scrolled to that change and selected; a read or a
//! write in Files, at the lines read. A press on the row folds the step open inline, as
//! Desktop's does; the button follows how Desktop's file links open (`gui-plugins/src/file/renderer.tsx`, `LinkHandler`): the side region opens
//! if it was shut, the file's tab is added or selected, and the lines are selected and
//! scrolled into view. Here it opens at once, focus stays in the timeline, and the same click
//! or Esc puts the side region back how it was.
//!
//! On split `wasm32` builds, [`relative`], [`action`], [`file_actions`]'s button shell, and `O(1)`
//! showing checks stay eager in `app_bg.wasm`, while [`target`], diff-anchor parsing, snapshot
//! destination resolution, the file-actions popup menu, and side-pane open/dismiss handlers sit
//! behind `#[rune::split("session_overlays")]` in `crate::todos::split`.

use std::collections::HashSet;

use rune::{El, Tx};
use rune_kit::diff::{FileDiff, LineKind, Side, parse};
use serde_json::Value;

use opencode_kit::model::ToolStatus;
use opencode_ui::virtual_key::with_prefixed_key;

use crate::App;
use crate::palette::Pal;
use crate::review::REVIEW_KEY;
#[allow(unused_imports)]
pub use crate::review::{Anchor, Located, locate};

/// Where a step opens.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// Changes, at the change the step made.
    Change { path: String, anchor: Option<Anchor> },
    /// Files, with lines `start..=end` selected.
    File { path: String, lines: Option<(u32, u32)> },
}

impl Target {
    pub fn path(&self) -> &str {
        match self {
            Self::Change { path, .. } | Self::File { path, .. } => path,
        }
    }

    pub fn tooltip(&self) -> &'static str {
        match self {
            Self::Change { .. } => opencode_i18n::t!("rune.timeline.openChangeInSidebar"),
            Self::File { lines: Some(_), .. } => opencode_i18n::t!("rune.timeline.openLinesInSidebar"),
            Self::File { .. } => opencode_i18n::t!("rune.timeline.openFileInSidebar"),
        }
    }
}

/// What a step opened, so the same click or Esc can put things back.
#[derive(Clone, Debug, PartialEq)]
pub struct Opened {
    pub session: String,
    pub step: String,
    pub tab: String,
    /// The tab showing before, or `None` when the side region was shut.
    pub before: Option<String>,
}

/// Where a finished `name` call with `input` and `metadata` opens; `directory` is the session's,
/// which paths are made relative to.
pub fn target(name: &str, status: &ToolStatus, input: &Value, metadata: &Value, directory: &str) -> Option<Target> {
    if *status != ToolStatus::Completed {
        return None;
    }
    let path_of = |v: &Value| v["filePath"].as_str().or(v["path"].as_str()).or(v["file"].as_str()).map(str::to_owned);
    match name {
        "read" => {
            let path = relative(&path_of(input)?, directory)?;
            let offset = input["offset"].as_u64().map(|n| n.max(1) as u32);
            let lines = offset.map(|a| (a, input["limit"].as_u64().map_or(a, |n| a + (n.max(1) as u32) - 1)));
            Some(Target::File { path, lines })
        }
        "write" => Some(Target::File { path: relative(&path_of(input)?, directory)?, lines: None }),
        "edit" | "multiedit" => {
            let path = relative(&path_of(input)?, directory)?;
            let anchor = metadata_anchor(metadata, &path, directory).or_else(|| edit_anchor(input));
            Some(Target::Change { path, anchor })
        }
        "patch" | "apply_patch" => {
            let first = metadata["files"].as_array().and_then(|fs| fs.iter().find_map(|f| path_of(f).or(f["relativePath"].as_str().map(str::to_owned))));
            let raw = first.as_deref().or_else(|| first_patch_file(input["patchText"].as_str()?))?;
            let path = relative(raw, directory)?;
            let anchor = metadata_anchor(metadata, &path, directory).or_else(|| input["patchText"].as_str().and_then(|t| patch_text_anchor(t, &path)));
            Some(Target::Change { path, anchor })
        }
        _ => None,
    }
}

/// `path` inside `directory`, relative to it; `None` for any path outside `directory`, UNC or
/// device prefix, drive-letter / drive-relative / NTFS ADS (`:`), `..` traversal in either
/// separator, or trailing dots/spaces in any path component.
pub(crate) fn relative(path: &str, directory: &str) -> Option<String> {
    if path.is_empty()
        || path.starts_with(char::is_whitespace)
        || path.ends_with(char::is_whitespace)
        || browser_policy::is_raw_unc_href(path)
        || path.chars().any(|c| c.is_control() || matches!(c as u32, 0x7f..=0x9f | 0x061c | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060 | 0x2066..=0x2069 | 0xfeff))
    {
        return None;
    }
    let raw_rel = if opencode_kit::path::is_absolute(path) { opencode_kit::path::strip_dir(path, directory)? } else { path };
    // Normalise separators and strip leading `./` / `.\` repeatedly BEFORE checking for drive
    // letters, `:`, absolute/UNC forms, or `..` so `./C:/...`, `.\D:\...`, `.\C:foo`, `./a:ads`
    // can never sneak past the relative-path check.
    let fwd = raw_rel.replace('\\', "/");
    let s = fwd.trim_start_matches("./");
    // Every segment is named, never `.`, `..`, a trailing dot or space, or a device name.
    let bad_seg = |seg: &str| {
        matches!(seg, "" | "." | "..")
            || seg.ends_with(['.', ' '])
            || browser_policy::is_windows_device_name(seg.split('.').next().unwrap_or(seg).trim_end())
    };
    if s.is_empty()
        || s.starts_with('/')
        || s.contains(':')
        || opencode_kit::path::is_absolute(s)
        || browser_policy::is_raw_unc_href(s)
        || browser_policy::is_unc_or_device_path_for(s, true)
        || s.split('/').any(bad_seg)
    {
        return None;
    }
    let rel = crate::review::data::normalize_path(s);
    let bad = rel.is_empty() || rel.starts_with('/') || rel.contains(':') || rel.split('/').any(|p| p == "..");
    (!bad).then_some(rel)
}

/// Whether workspace-relative `rel` is still inside `dir` once resolved: on local live servers
/// the OS has the last word, so a symlink or junction out of the folder is outside it.
pub(crate) fn within(app: &crate::App, dir: &str, rel: &str) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    if app.can_reveal_outside() && app.live() && !dir.is_empty() {
        return browser_policy::verify_within_root(&opencode_kit::path::absolute(dir, rel), dir, false).is_some();
    }
    let _ = (app, dir, rel);
    true
}

/// Absolute `path` as the Files viewer keys a file outside the session folder (`/a/b`, `C:/a/b`);
/// `None` for a relative, UNC, device or drive-relative path, a bare root, and anything
/// [`relative`] refuses after the root (`..`, `:`, trailing dots or spaces).
pub(crate) fn outside(path: &str) -> Option<String> {
    let root = match path.as_bytes() {
        [b'/', next, ..] if !matches!(next, b'/' | b'\\') => 1,
        [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic() => 3,
        _ => return None,
    };
    let rest = relative(&path[root..], "")?;
    Some(format!("{}{rest}", path[..root].replace('\\', "/")))
}

/// The first changed line of the step's own diff (`metadata.files[].patch`) for `path`.
fn metadata_anchor(metadata: &Value, path: &str, directory: &str) -> Option<Anchor> {
    let entry = metadata["files"].as_array()?.iter().find(|f| {
        let p = f["file"].as_str().or(f["filePath"].as_str()).or(f["relativePath"].as_str()).unwrap_or("");
        relative(p, directory).as_deref() == Some(path)
    })?;
    let patch = entry["patch"].as_str().or(entry["diff"].as_str())?;
    parse(patch).iter().find_map(first_change)
}

fn first_change(fd: &FileDiff) -> Option<Anchor> {
    let lines = || fd.hunks.iter().flat_map(|h| &h.lines);
    let pick = |kind: LineKind, side: Side| {
        lines()
            .filter(|l| l.kind == kind)
            .find(|l| !l.text.trim().is_empty())
            .or_else(|| lines().find(|l| l.kind == kind))
            .map(|l| Anchor { side, text: l.text.clone(), near: l.number(side) })
    };
    pick(LineKind::Added, Side::New).or_else(|| pick(LineKind::Removed, Side::Old))
}

/// An edit's first new line, from its `oldString` and `newString`.
fn edit_anchor(input: &Value) -> Option<Anchor> {
    let (old, new) = (input["oldString"].as_str().unwrap_or(""), input["newString"].as_str().unwrap_or(""));
    fresh_line(new, old)
        .map(|text| Anchor { side: Side::New, text, near: None })
        .or_else(|| fresh_line(old, new).map(|text| Anchor { side: Side::Old, text, near: None }))
}

/// First non-blank line of `a` not present verbatim in `b`.
/// Keeps up to 8 non-blank lines of `b` on the stack, spilling to SipHash `HashSet` beyond that
/// because `oldString` and `newString` are untrusted session tool inputs.
fn fresh_line(a: &str, b: &str) -> Option<String> {
    const INLINE_LIMIT: usize = 8;
    let mut candidates = a.lines().filter(|l| !l.trim().is_empty()).peekable();
    candidates.peek()?;
    let mut small = [""; INLINE_LIMIT];
    let mut len = 0usize;
    let mut b_lines = b.lines().filter(|l| !l.trim().is_empty());
    for (slot, line) in small.iter_mut().zip(b_lines.by_ref()) {
        *slot = line;
        len += 1;
    }
    let found = match b_lines.next() {
        None => candidates.find(|l| !small[..len].contains(l)),
        Some(ninth) => {
            let mut seen: HashSet<&str> = HashSet::with_capacity(INLINE_LIMIT * 2);
            seen.extend(small);
            seen.insert(ninth);
            seen.extend(b_lines);
            candidates.find(|&l| !seen.contains(l))
        }
    };
    found.map(str::to_owned)
}

/// The files an `apply_patch` patch text adds or updates, in order.
fn patch_file_iter(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter_map(|l| {
        l.strip_prefix("*** Update File: ")
            .or_else(|| l.strip_prefix("*** Add File: "))
            .map(str::trim)
    })
}

/// The first file an `apply_patch` patch text adds or updates.
fn first_patch_file(text: &str) -> Option<&str> {
    patch_file_iter(text).next()
}

/// The first `+` (or else `-`) line in `path`'s section of an `apply_patch` patch text.
fn patch_text_anchor(text: &str, path: &str) -> Option<Anchor> {
    let mut inside = false;
    let (mut added, mut removed) = (None, None);
    for l in text.lines() {
        if let Some(p) = l.strip_prefix("*** ") {
            if inside && (added.is_some() || removed.is_some()) {
                break;
            }
            let named = p.split_once(": ").map(|(_, f)| f.trim());
            inside = named.is_some_and(|f| f == path || f.strip_suffix(path).is_some_and(|head| head.ends_with('/')));
            continue;
        }
        if inside && let Some(t) = l.strip_prefix('+').filter(|t| !t.trim().is_empty()) {
            added = Some(t.to_owned());
            break;
        }
        if inside && removed.is_none() && let Some(t) = l.strip_prefix('-').filter(|t| !t.trim().is_empty()) {
            removed = Some(t.to_owned());
        }
    }
    added.map(|text| Anchor { side: Side::New, text, near: None }).or_else(|| removed.map(|text| Anchor { side: Side::Old, text, near: None }))
}

/// The step's "open in sidebar" button, beside its row while hovered, when the step has somewhere
/// to open: a press on the row itself folds the step open inline, as Desktop's does. An edit,
/// write or patch shows in a card whose individual files have their own actions.
pub fn action(s: &App, p: &Pal, session: &str, call: &session_view::tools::Call) -> Option<El> {
    let (id, name, status) = (call.id, call.name, call.status);
    if name != "read" || *status != ToolStatus::Completed {
        return None;
    }
    let directory = s.session_untracked(session).map(|i| i.directory.as_str()).unwrap_or("");
    let sum = call.summary();
    let raw = sum.input.raw_file_or_path().map(std::borrow::Cow::Borrowed);
    let raw = raw.or_else(|| call.payload.input()["file"].as_str().map(|f| std::borrow::Cow::Owned(f.to_owned())))?;
    let path = relative(&raw, directory)?;
    let offset = sum.input.offset().and_then(|n| u64::try_from(n).ok()).map(|n| u32::try_from(n.max(1)).unwrap_or(u32::MAX));
    let limit = sum.input.limit().and_then(|n| u64::try_from(n).ok());
    let lines = offset.map(|a| (a, limit.map_or(a, |n| a.saturating_add(u32::try_from(n.max(1)).unwrap_or(u32::MAX) - 1))));
    let t = Target::File { path, lines };
    let step = id.to_owned();
    let ink = if s.tool_step_showing(id) { p.text } else { p.icon_muted };
    Some(with_prefixed_key("open-", id, |k| rune::row().key(k))
        .role("button")
        .label(format!("{} {}", crate::turns::tool_title(name), t.path()))
        .help(t.tooltip())
        .size(24.0, 24.0)
        .center()
        .radius(6.0)
        .hover(p.hover)
        .press(p.pressed)
        // It shows while the pointer is anywhere over its tool's row and hides at once as it
        // leaves (`basic-tool.css:200-213`, no transition); hidden, it stays pressable, as
        // Desktop's tool actions do. On the button rather than its glyph, so the row's hover
        // reveals it, not only its own.
        .group_opacity(if session_view::style::hover_none() { 1.0 } else { 0.0 }, 1.0)
        .child(rune::icon(&rune_theme_opencode::icons::SIDEBAR, 14.0).color(ink))
        .on_press({
            let (step, t) = (step.clone(), t.clone());
            move |s: &mut App, tx: &mut Tx| s.open_tool_step(&step, t.clone(), tx)
        })
        // Each click of a double-click presses too: the second shut what the first opened.
        .on_double_press(move |s: &mut App, tx: &mut Tx| {
            if !s.tool_step_showing(&step) {
                s.open_tool_step(&step, t.clone(), tx);
            }
        }))
}

/// After `cd`, a tool can report `foo.ts` for an edit to `subdir/foo.ts`. The
/// step's snapshot still names worktree paths (packages/core/src/session/runner/step.ts).
/// Only use a unique match on a whole path segment, never a filename substring.
fn snapshot_path<'a>(s: &'a App, session: &str, call: &str, rel: &str) -> Option<&'a str> {
    use opencode_kit::model::{Message, Part};
    let transcript = rune::Tracked::untracked(&s.transcripts).get(session)?;
    let step = transcript.messages.iter().rev().find_map(|msg| {
        let a = match msg {
            Message::Assistant(a) => a,
            Message::Note { step, .. } => step.as_ref(),
            _ => return None,
        };
        // Script rows use `change_id(msg, script, index)` in session-view/tools/script.rs.
        let script = call.strip_prefix(a.id.as_str()).and_then(|id| id.strip_prefix('-'));
        a.parts.iter().any(|part| {
            let Part::Tool(tool) = part else { return false };
            call == tool.id.as_ref() || script.is_some_and(|id| {
                id.strip_prefix(&*tool.id).is_some_and(|tail| tail.starts_with("-file-"))
            })
        }).then_some(a)
    })?;
    let mut matches = step.changed().iter().filter(|file| {
        file.strip_suffix(rel).is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('/'))
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first.as_str())
}

/// Resolve on menu open: a session can move while its old timeline rows are cached.
/// Snapshot.diff uses Git paths relative to the active worktree (packages/core/src/snapshot.ts).
fn destination(s: &App, session: &str, file: &session_view::ChangedFile) -> Option<String> {
    use opencode_kit::{machine_path, path};
    use session_view::ChangedFile;
    let info = s.session_untracked(session)?;
    let dir = info.directory.as_str();
    let from_worktree = |raw: &str| {
        let root = crate::review::ReviewHost::session_project_root(s, session)?;
        Some(path::absolute(&root, &relative(raw, &root)?))
    };
    let absolute = match file {
        ChangedFile::Edit { path: raw, call } => {
            if let Some(key) = machine_path::canonical(raw) {
                return Some(key);
            }
            let rel = relative(raw, dir)?;
            if !path::is_absolute(raw) && let Some(snapshot) = snapshot_path(s, session, call, &rel) {
                from_worktree(snapshot)?
            } else {
                path::absolute(dir, &rel)
            }
        }
        ChangedFile::Turn(raw) => from_worktree(raw)?,
    };
    if dir.is_empty() {
        return None;
    }
    if let Some(id) = info.workspace_id() {
        return machine_path::canonical(&format!("{id}:{absolute}"));
    }
    Some(path::strip_dir(&absolute, dir).map(str::to_owned).unwrap_or(absolute))
}

/// The file row has its own disclosure. Its sibling menu opens the current workspace file,
/// including when the displayed patch is historical. Keep resolution and disk I/O off render.
pub fn file_actions(s: &App, p: &Pal, session: &str, file: session_view::ChangedFile, row: &str) -> Option<El> {
    use crate::popup;
    use opencode_i18n::t;
    use opencode_ui::focus::FocusExt;

    let info = s.session_untracked(session)?;
    // Workspace-qualified paths use the machine file viewer. A server without
    // that route cannot open them; never substitute a local file of the same name.
    if info.workspace_id().is_some() && !crate::session::meta::flags::flag(s, session, "machines") {
        return None;
    }
    let path = match &file {
        session_view::ChangedFile::Edit { path, .. } if !crate::files::data::is_machine_file(path) => {
            relative(path, &info.directory)?;
            path
        }
        session_view::ChangedFile::Edit { path, .. } | session_view::ChangedFile::Turn(path) => path,
    };
    let session = session.to_owned();
    let anchor = format!("file-actions-{session}-{row}");
    let title = t!("plugin.file.view.actions");
    // Match the model picker's more button and packages/ui/src/icons/catalog.ts (outline-dots).
    let button = rune::el()
        .key(anchor.clone())
        .role("button")
        .label(format!("{title}: {path}"))
        .help(title)
        .focusable(true)
        .focus_default(p)
        .size(24.0, 24.0)
        .radius(6.0)
        .center()
        .hover(p.hover)
        .press(p.pressed)
        .child(rune::icon(&rune_theme_opencode::icons::OUTLINE_DOTS, 16.0).color(p.icon_muted));
    Some(popup::menu_button(button, anchor.clone(), move |s: &mut App, tx| {
        crate::todos::split::open_file_actions(s, &session, &anchor, &file, tx);
    }))
}

pub(crate) fn open_file_actions_impl(
    s: &mut App,
    session: &str,
    anchor: &str,
    file: &session_view::ChangedFile,
    tx: &mut Tx,
) {
    use crate::popup::{self, Item, Menu};
    use opencode_i18n::t;

    let Some(path) = destination(s, session, file) else { return };
    let title = t!("plugin.file.view.actions");
    let mut menu = Menu::new(title)
        .min_width(176.0)
        .item(Item::new("open", t!("ui.sessionReview.openFile")).icon(&rune_theme_opencode::icons::OPEN_FILE));
    if can_reveal(s, session, &path) {
        let manager = crate::open_in::finder_label(s);
        menu = menu.item(Item::new("reveal", t!("plugin.file.view.reveal", app = manager)));
    }
    let Some(info) = s.session_untracked(session) else { return };
    let directory = info.directory.share();
    let workspace = info.workspace_id().map(str::to_owned);
    let session = session.to_owned();
    popup::open_drawn(s, menu, anchor.to_owned(), tx, move |s, pick, tx| {
        let Some(pick) = pick else { return };
        // Don't use an open menu after a move, including a change to a remote
        // workspace with the same directory name.
        let Some(info) = s.session_untracked(&session) else { return };
        if info.directory != directory || info.workspace_id() != workspace.as_deref() {
            return;
        }
        match pick {
            "open" => {
                // Machine files are not watched. Refresh an existing tab just as an
                // agent preview would, without requesting a first read twice.
                let reload = crate::files::data::is_machine_file(&path)
                    && crate::files::split::ready_module(s)
                        .is_some_and(|m| (m.prepare_preview_reload)(s, &session, &path));
                s.open_workspace_file_viewer(&session, &path, false, None, true, tx);
                if reload {
                    crate::files::split::read_file(s, &session, &path, true);
                }
            }
            "reveal" if can_reveal(s, &session, &path) => s.open_in_at(crate::open_in::FINDER, &path),
            _ => {}
        }
    });
}

fn can_reveal(s: &App, session: &str, path: &str) -> bool {
    s.active_session_id() == Some(session)
        && s.can_open_in()
        && !crate::files::data::is_virtual(path)
        && !crate::files::reply::is_remote_session(s, Some(session))
}

pub(crate) fn tool_step_target_impl(s: &App, id: &str) -> Option<Target> {
    let sid = s.active_session_id()?;
    let directory = s.session(sid).map(|i| i.directory.as_str()).unwrap_or("");
    s.transcripts.get(sid)?.messages.iter().find_map(|m| match m {
        opencode_kit::model::Message::Assistant(a) => a.parts.iter().find_map(|p| match p {
            opencode_kit::model::Part::Tool(t) if &*t.id == id => {
                target(&t.name, &t.status, &t.payload.input(), &t.payload.metadata(), directory)
            }
            _ => None,
        }),
        _ => None,
    })
}

pub(crate) fn press_tool_step_impl(s: &mut App, id: &str, tx: &mut Tx) {
    if let Some(t) = tool_step_target_impl(s, id) {
        open_tool_step_impl(s, id, t, tx);
    }
}

pub(crate) fn open_tool_step_impl(s: &mut App, step: &str, target: Target, tx: &mut Tx) {
    // The timeline narrows or widens with the side region; the pressed row stays put.
    tx.keep_on_screen(format!("tool-{step}"));
    if s.tool_step_showing(step) {
        let _closed = dismiss_tool_step_impl(s, tx);
        return;
    }
    let Some(sid) = s.active_session_id().map(str::to_owned) else { return };
    let was = crate::panels::panes_shown(s);
    // A chain of steps opened one after another still goes back to where it began.
    let before = match s.workspace_panes.tool_open.take().filter(|o| s.showing(o)) {
        Some(o) => o.before,
        None if s.side_open() => s.resolve_side_region().and_then(|r| r.active.clone()),
        None => None,
    };
    let tab = match target {
        Target::Change { path, anchor } => {
            crate::files::split::open_change(s, &sid, &path, anchor.as_ref(), tx)
        }
        Target::File { path, lines } => {
            s.open_workspace_file_at(&path, false, lines, tx);
            crate::files::data::file_tab_key(&path)
        }
    };
    // Focus stays in the timeline, as a link's click leaves it.
    if s.kernel.slots.try_untracked(&crate::panels::SIDE).is_some_and(|slot| slot.focus.is_focused()) {
        s.kernel.slots.get_mut(&crate::panels::SIDE).focus.blur();
    }
    *s.workspace_panes.tool_open = Some(Opened { session: sid, step: step.to_owned(), tab, before });
    // Once more over the whole open: a closed side region flies open on `SIDE_SPRING` even
    // after a second tab or a scroll to a line asked for `tx.instant()`; an open one switches
    // tabs at once.
    crate::panels::state::finish_show_pane_tab(s, was, tx);
}

pub(crate) fn dismiss_tool_step_impl(s: &mut App, tx: &mut Tx) -> bool {
    let Some(o) = s.workspace_panes.tool_open.take().filter(|o| s.showing(o)) else { return false };
    crate::files::split::cancel_review_opens(s);
    if o.tab.starts_with("file:") {
        crate::files::split::cancel_file_opens(s, None);
    }
    tx.keep_on_screen(format!("tool-{}", o.step));
    // Back to the tab it showed: a tab switch, at once (`select_side_tab`); or shut, as the
    // region's toggle does: on `SIDE_SPRING`.
    if let Some(tab) = o.before {
        s.select_side_tab(&tab, tx);
    } else {
        s.session_side_mut(&o.session).visibility.step(false);
    }
    if s.kernel.slots.try_untracked(&crate::panels::SIDE).is_some_and(|slot| slot.focus.is_focused()) {
        s.kernel.slots.get_mut(&crate::panels::SIDE).focus.blur();
    }
    true
}

impl App {
    /// Where step `id` of the open session opens, as its row would.
    pub fn tool_step_target(&self, id: &str) -> Option<Target> {
        crate::todos::split::tool_step_target(self, id)
    }

    /// Presses step `id`'s row.
    pub fn press_tool_step(&mut self, id: &str, tx: &mut Tx) {
        crate::todos::split::press_tool_step(self, id, tx);
    }

    /// Whether step `step`'s view is what the side region shows now.
    pub fn tool_step_showing(&self, step: &str) -> bool {
        self.workspace_panes.tool_open.as_ref().is_some_and(|o| o.step == step && self.showing(o))
    }

    fn showing(&self, o: &Opened) -> bool {
        self.active_session_id() == Some(o.session.as_str())
            && self.side_open()
            && self.resolve_side_region().and_then(|r| r.active.clone()).as_deref() == Some(o.tab.as_str())
    }

    /// Opens `target` for step `step`; pressed again while it shows, puts the side region back.
    pub fn open_tool_step(&mut self, step: &str, target: Target, tx: &mut Tx) {
        if self.tool_step_showing(step) {
            tx.keep_on_screen(format!("tool-{step}"));
            let _closed = self.dismiss_tool_step(tx);
            return;
        }
        crate::todos::split::open_tool_step(self, step, target, tx);
    }

    /// Scrolls Changes to `path` and selects its change; false when Changes doesn't list it.
    pub fn focus_review_change(&mut self, sid: &str, path: &str, anchor: Option<&Anchor>, tx: &mut Tx) -> bool {
        crate::files::split::ready_module(self).is_some_and(|m| (m.focus_review_change)(self, sid, path, anchor, tx))
    }

    /// A tool step's view is open in the side region (the escape stack's `ToolStep` layer).
    pub(crate) fn tool_view_open(&self) -> bool {
        self.workspace_panes.tool_open.as_ref().is_some_and(|o| self.showing(o))
            || crate::todos::split::has_pending_tool_open(self)
    }

    /// Esc while a step's view shows: puts the side region back. True when it did.
    pub fn dismiss_tool_step(&mut self, tx: &mut Tx) -> bool {
        if self.workspace_panes.tool_open.as_ref().is_some_and(|o| self.showing(o)) {
            return crate::todos::split::dismiss_tool_step(self, tx);
        }
        crate::todos::split::cancel_pending_tool_open(self, tx)
    }
}

pub(crate) fn open_change_impl(s: &mut App, sid: &str, path: &str, anchor: Option<&Anchor>, tx: &mut Tx) -> String {
    s.show_pane_tab(tx, |s| s.show_side_tab(sid, REVIEW_KEY, None));
    s.ensure_session_review(sid);
    let Some(sr) = s.kernel.slots.get_mut(&crate::review::REVIEW).sessions.get_mut(sid) else { return REVIEW_KEY.to_owned() };
    if sr.defer_focus(path, anchor, None) { return REVIEW_KEY.to_owned(); }
    if crate::review::focus_change(s, sid, path, anchor, tx) { return REVIEW_KEY.to_owned(); }
    let line = anchor.and_then(|a| a.near).map(|n| (n, n));
    s.open_workspace_file_at(path, false, line, tx);
    crate::files::data::file_tab_key(path)
}
