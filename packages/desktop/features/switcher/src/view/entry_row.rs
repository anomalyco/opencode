//! A palette row's own parts: the row, its words, and a file's path.

use std::borrow::Cow;

use opencode_ui::dialog as dlg;
use opencode_ui::palette::Pal;
use opencode_ui::style::UI;
use rune::{Color, Direction, El, PointerEvent, Spring, Transition, Tx, col, icon, row};
use rune_theme_opencode::{file_icons, icons as ic};

use super::parts::{command_keys, project_of, row_button, session_parts};
use super::snippet::{LINE_H, SNIPPET_GAP, SNIPPET_H, SNIPPET_PAD, SnippetQuery, snippet, snippet_line};
use super::{entry_height, hides_session_description, highlighted, stacked, width_in};
use crate::entries::{Action, Entry};
use crate::{FullTextRow, SwitcherHost};

/// A row's avatar and the 8 after it: the line of context starts under the title.
const LEAD_W: f32 = 16.0 + 8.0;

/// A row (`PaletteRow`): 28 tall, 6 in, 6 pt corners, the hover overlay while highlighted in
/// both schemes (`dialog.css:208-215, 232-234`), its lead and text 8 apart, and its time or keys
/// at the end.
#[allow(clippy::too_many_arguments)]
pub(super) fn entry_row<H: SwitcherHost + 'static>(
    s: &H,
    p: &Pal,
    e: &Entry,
    active: bool,
    q: &str,
    sq: Option<&SnippetQuery>,
    w: f32,
    fulltext: &[FullTextRow],
) -> El {
    let action = e.action.clone();
    let keyed = e.action.clone();
    let hover = e.key.clone();
    let unhide = row_button(s, p, e);
    let r = entry_row_shell(s, p, e, active, q, sq, w, fulltext, unhide)
        .on_key(move |s: &mut H, ev, tx: &mut Tx| crate::row_key(s, &keyed, ev, tx))
        // Only a moving pointer takes the row (`SearchList`'s `onMouseMove`), and not `on_hover`:
        // its commit would animate the highlight's fill from row to row.
        .on_pointer_move_local(move |s: &mut H, ev: PointerEvent, tx: &mut Tx| crate::row_pointer_move(s, &hover, ev, tx))
        .on_press(move |s: &mut H, tx: &mut Tx| crate::run_action(s, action.clone(), tx));
    // A row runs on the click, a release over the row it went down on (`SearchList`'s
    // `onClick`); a session's page starts loading on the press so it's there by then.
    if let Action::Session(id) = &e.action {
        let id = id.clone();
        r.on_drag(move |s: &mut H, d, _: &mut Tx| crate::row_drag(s, &id, d.phase))
    } else {
        r
    }
}

#[allow(clippy::too_many_arguments)]
fn entry_row_shell(
    s: &dyn SwitcherHost,
    p: &Pal,
    e: &Entry,
    active: bool,
    q: &str,
    sq: Option<&SnippetQuery>,
    w: f32,
    fulltext: &[FullTextRow],
    unhide: Option<(El, f32)>,
) -> El {
    let sw = s.switcher();
    let (lead, trailing) = match &e.action {
        Action::Session(id) => session_parts(s, p, e, id, s.project(&e.project), None),
        Action::RemoteSession { server, id } => {
            let remote = sw.remotes.iter().find(|r| r.server == *server);
            session_parts(s, p, e, id, remote.and_then(|r| r.project(&e.project)), remote.and_then(|r| r.session(id)))
        }
        // A project's avatar, as its sessions show it (`SessionTabAvatarView`), plus a check when active in the picker.
        Action::Project { server, id, .. } => (
            Some(s.session_avatar(p, project_of(s, server, &e.project), &e.title, false, false)),
            (crate::scope::picking(s) && crate::scope::is_checked(s, server, id)).then(|| (icon(&ic::CHECK, 16.0).color(p.icon_muted).key("check"), 16.0)),
        ),
        Action::AllProjects => (
            Some(icon(&ic::FOLDER, 16.0).color(p.icon_muted)),
            (crate::scope::picking(s) && sw.filter.is_none()).then(|| (icon(&ic::CHECK, 16.0).color(p.icon_muted).key("check"), 16.0)),
        ),
        Action::NewSession { server, .. } => (Some(s.session_avatar(p, project_of(s, server, &e.project), &e.description, false, false)), None),
        Action::Command(_) => (None, command_keys(p, e, active)),
        Action::File(_) | Action::Setting(_) => (None, None),
    };
    let found_snippet = snippet(e, sq, fulltext);
    let unhide_w = unhide.as_ref().map_or(0.0, |(_, uw)| uw + 8.0);
    let indent = if lead.is_some() { LEAD_W } else { 0.0 };
    let main = match &e.action {
        Action::File(path) => file_main(p, path, q),
        _ => {
            // The row's text: the row less its 8/6 pt sides, the lead and the trailing parts.
            let trailing_w = trailing.as_ref().map_or(0.0, |(_, tw)| tw + 8.0) + unhide_w;
            let text_w = w - 12.0 - 14.0 - trailing_w - indent;
            let archived = e.archived;
            // A row with its line of context keeps to one line: its description beside the title,
            // or none where it would stack.
            let words = if hides_session_description(s, e) {
                Words::Title
            } else {
                match (found_snippet.is_some(), stacked(s, e)) {
                    (false, true) => Words::Stacked,
                    (true, true) => Words::Title,
                    _ => Words::Beside,
                }
            };
            let words = row_text(p, e, q, text_w, archived, words);
            row().key("main").grow(1.0).shrink().min_w(0.0).gap(8.0).center_y().children(lead).child(words)
        }
    };
    let ends = |line: El| line.children(trailing.map(|(el, _)| el)).children(unhide.map(|(el, _)| el));
    let Some(found) = found_snippet else {
        return ends(option_shell(p, e, active, row().h(entry_height(stacked(s, e))).gap(8.0).center_y()).child(main));
    };
    // Two lines on one grid: the title's line is a one-line row's (avatar, words, then the age or
    // the ring at the end), and the line of context starts under the title, its "+n" under the
    // age. A reader hears what matched with the row.
    let title_line = ends(row().key("line").w_full().h(LINE_H).gap(8.0).center_y().child(main));
    let context = snippet_line(p, found).pl(indent).pr(unhide_w);
    option_shell(p, e, active, col().h(SNIPPET_H).pt(SNIPPET_PAD).gap(SNIPPET_GAP))
        .description(found.snippet.text.clone())
        .child(title_line)
        .child(context)
}

/// A row's own parts (`PaletteRow`): an option 6 pt round, 8 and 6 in, with the hover overlay
/// while highlighted.
fn option_shell(p: &Pal, e: &Entry, active: bool, shell: El) -> El {
    shell
        .role("option")
        .label(e.title.clone())
        // Selected while highlighted, as official's `aria-selected` option is.
        .focus_selected(active)
        .w_full()
        .pl(8.0)
        .pr(6.0)
        .radius(6.0)
        .fill(if active { p.hover } else { Color::TRANSPARENT })
        // A contrast theme's highlight is an edge, not only a wash it may lose.
        .border(if active && p.forced { 2.0 } else { 0.0 }, p.text)
        // Each row is a `<button>`, so Tab goes from the search field down the rows and wraps in
        // the dialog; one Tab reached shows the highlight's overlay and no ring, and Return or
        // Space runs it (`dialog.css:208-215`). The highlight stays where the keys left it.
        .focusable(true)
        .focus_fill(if active { Color::TRANSPARENT } else { p.hover })
        .no_focus_ring()
        .transition(Transition::none())
        .motion(Spring::NONE)
}

/// `command-palette-row-text`: the title (`palette-menu-title`, 13 at 530) and, 6 after it, the
/// description in `text-faint` taking what is left; with a description the title keeps at most
/// 60% (`dialog.css:217-229`). Both end in an ellipsis. An archived session's are at 70%.
/// Where a row's description goes.
#[derive(Clone, Copy, PartialEq)]
enum Words {
    Beside,
    Stacked,
    Title,
}

fn row_text(p: &Pal, e: &Entry, q: &str, w: f32, archived: bool, words: Words) -> El {
    let fade = |c: Color| if archived { c.alpha(c.a * 0.7) } else { c };
    // Each in its own direction (`dialog.tsx:166-171`, `:236-243`); a project's folder reads left
    // to right, as a file's path does.
    let title = highlighted(&e.title, q, UI, fade(p.text), p.accent).truncate().dir(Direction::Auto);
    let described = if matches!(e.action, Action::Project { .. }) { Direction::Ltr } else { Direction::Auto };
    // At 640 pt or narrower the description goes under the title (`dialog.css:127-138`).
    if words == Words::Stacked {
        return col()
            .key("words")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(1.0)
            .child(title.shrink().min_w(0.0))
            .child(highlighted(&e.description, q, UI, fade(p.faint), p.accent).truncate().shrink().min_w(0.0).dir(described));
    }
    let bare = words == Words::Title;
    let mut words = row().key("words").grow(1.0).shrink().min_w(0.0).gap(6.0).center_y();
    if e.description.is_empty() || bare {
        return words.child(title.shrink().min_w(0.0));
    }
    words = words.child(row().key("title").max_w((w * 0.6).max(0.0)).center_y().child(title.shrink().min_w(0.0)));
    words.child(highlighted(&e.description, q, UI, fade(p.faint), p.accent).truncate().grow(1.0).shrink().min_w(0.0).dir(described))
}

/// Zero-alloc split of a workspace file path into `(display_dir, basename)`, matching
/// `format!("{}/", opencode_kit::path::parent(path))` byte for byte (`getDirectory`: the folder
/// with its trailing `/`, or a bare `"/"` for a file at the root).
pub(super) fn file_parts(path: &str) -> (Cow<'_, str>, &str) {
    let (split_dir, name) = opencode_kit::path::split(path);
    if split_dir.is_empty() {
        return (Cow::Borrowed("/"), name);
    }
    let parent = opencode_kit::path::parent(path);
    if parent.is_empty() {
        return (Cow::Borrowed("/"), name);
    }
    if split_dir.len() == parent.len() + 1 && split_dir.as_bytes()[parent.len()] == b'/' {
        return (Cow::Borrowed(split_dir), name);
    }
    (Cow::Owned(format!("{parent}/")), name)
}

/// A file's row: its coloured `FileIcon` badge, then its folder (`text-muted`, 440, cut first)
/// and name (`text-base`, 440) as one path (`dialog.css:91-114`).
fn file_main(p: &Pal, path: &str, q: &str) -> El {
    let (dir, name) = file_parts(path);
    row()
        .key("main")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(icon(file_icons::file(name), 16.0).key("icon").color(p.text))
        .child(
            row()
                .key("path")
                .shrink()
                .min_w(0.0)
                .center_y()
                // A path reads left to right (`dialog.tsx:152`).
                .dir(Direction::Ltr)
                .child(highlighted(&dir, q, UI, p.muted, p.accent).truncate().shrink().min_w(0.0))
                // The name never gives way (`flex-shrink: 0`).
                .child(highlighted(name, q, UI, p.text, p.accent).min_w(width_in(name, &dlg::first_match_span(name, q, p.accent).into_iter().collect::<Vec<_>>(), UI, Direction::Ltr))),
        )
}
