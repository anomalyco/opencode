//! The project and session-history browser on desktop (`home/projects/browse-view.tsx`, e85035a36c).
use std::borrow::Cow;

use super::*;
use crate::{servers::runtime, widgets};
use opencode_kit::servers::ServerKey;
use opencode_ui::popover::ViewportWindow;
use rune::{Key, KeyEvent, TextEdit};
use rune_kit::TextInput;
use rustc_hash::FxHashSet;

pub const OVERLAY_ID: &str = "dialog.home_browse";

const ROW_H: f32 = 32.0;
const HEADER_H: f32 = 16.0;
const ROW_GAP: f32 = 2.0;
/// Vertical chrome inside the `Normal` dialog card (`padding(16) * 2 + gap(10) * 2 + UI_MED(16) + TextInput(28)`).
const CARD_CHROME_H: f32 = 16.0 * 2.0 + 10.0 * 2.0 + 16.0 + 28.0;
/// Row-count threshold above which [`view`] collapses offscreen rows into exact-height spacers.
const WINDOW_THRESHOLD: usize = 24;
const SCROLL_KEY: &str = "browse-projects-scroll";
const LIST_KEY: &str = "browse-projects-list";

pub(crate) use crate::projects::home::Browser;

enum Event {
    Browse { restore_focus: Option<String>, restore_composer: bool },
    Project {
        server: ServerKey,
        project: model::Project,
        sessions: Vec<(String, String)>,
        restore_focus: Option<String>,
        restore_composer: bool,
    },
    Close,
}

fn step(state: &mut Browser, event: Event) {
    *state = match event {
        Event::Close => Browser::Closed,
        Event::Browse { restore_focus, restore_composer } => Browser::Projects {
            search: TextEdit::default(),
            selected: 0,
            restore_focus,
            restore_composer,
        },
        Event::Project { server, project, sessions, restore_focus, restore_composer } => Browser::History {
            search: TextEdit::default(),
            server,
            project,
            sessions,
            selected: 0,
            restore_focus,
            restore_composer,
        },
    };
}

fn capture_restore(s: &App, tx: &Tx) -> (Option<String>, bool) {
    match &s.kernel.slots.get(&crate::projects::HOME_STATE).browser {
        Browser::Projects { restore_focus, restore_composer, .. }
        | Browser::History { restore_focus, restore_composer, .. } => (restore_focus.clone(), *restore_composer),
        Browser::Closed => (tx.focused().map(str::to_owned), s.composer.focused),
    }
}

fn dismiss(s: &mut App, restore: bool, tx: &mut Tx) {
    let saved = match &s.kernel.slots.get(&crate::projects::HOME_STATE).browser {
        Browser::Projects { restore_focus, restore_composer, .. }
        | Browser::History { restore_focus, restore_composer, .. } => (restore_focus.clone(), *restore_composer),
        Browser::Closed => (None, false),
    };
    step(&mut s.kernel.slots.get_mut(&crate::projects::HOME_STATE).browser, Event::Close);
    opencode_kernel::AppOverlays::on_overlay_closed(s, OVERLAY_ID);
    tx.instant();
    if !restore {
        return;
    }
    let (return_focus, restore_composer) = saved;
    if restore_composer && s.has_composer() && crate::auto_focus_composer(tx) {
        s.composer.focused = true;
        tx.return_focus("prompt", tx.focus_visible());
    } else if let Some(key) = return_focus {
        tx.return_focus(key, tx.focus_visible());
    }
}

pub(crate) fn close(s: &mut App, tx: &mut Tx) {
    dismiss(s, true, tx);
}

pub(crate) fn open(s: &mut App, tx: &mut Tx) {
    let (restore_focus, restore_composer) = capture_restore(s, tx);
    s.composer.focused = false;
    step(&mut s.kernel.slots.get_mut(&crate::projects::HOME_STATE).browser, Event::Browse {
        restore_focus: restore_focus.clone(),
        restore_composer,
    });
    opencode_kernel::AppOverlays::on_overlay_opened(s, OVERLAY_ID, restore_focus);
    tx.instant();
    tx.focus("browse-query", false);
}

pub(crate) fn history(s: &mut App, key: &ServerKey, project: &model::Project, tx: &mut Tx) {
    let (restore_focus, restore_composer) = capture_restore(s, tx);
    let sessions = runtime::with_server(s, key, |s| {
        let mut rows: Vec<_> = s.sessions.iter().filter(|i| !i.is_archived() && i.parent.is_none() && s.project_for_session(i).is_some_and(|p| p.id == project.id)).collect();
        rows.sort_by_key(|i| std::cmp::Reverse(s.recent_page.active_ms(i)));
        rows.into_iter().map(|i| (i.id.to_string(), title_of(i).to_owned())).collect()
    }).unwrap_or_default();
    s.composer.focused = false;
    step(&mut s.kernel.slots.get_mut(&crate::projects::HOME_STATE).browser, Event::Project {
        server: key.clone(),
        project: project.clone(),
        sessions,
        restore_focus: restore_focus.clone(),
        restore_composer,
    });
    opencode_kernel::AppOverlays::on_overlay_opened(s, OVERLAY_ID, restore_focus);
    tx.instant();
    tx.focus("browse-query", false);
}

/// Pre-folded query matching `hay.to_lowercase().contains(&raw.to_lowercase())` without per-row allocations.
struct Query<'a> {
    lower: Cow<'a, str>,
    ascii: bool,
    /// True when `lower` is ASCII without `'i'` or `'k'`: only `'İ'` (`"i\u{307}"`) and `'K'` (`"k"`)
    /// lowercase from non-ASCII into ASCII, so UTF-8 byte scans match non-ASCII haystacks too.
    ascii_safe: bool,
}

impl<'a> Query<'a> {
    fn new(raw: &'a str) -> Self {
        let lower = if raw.is_ascii() && !raw.as_bytes().iter().any(u8::is_ascii_uppercase) {
            Cow::Borrowed(raw)
        } else {
            Cow::Owned(raw.to_lowercase())
        };
        let ascii = lower.is_ascii();
        let ascii_safe = ascii && !lower.bytes().any(|b| matches!(b, b'i' | b'k'));
        Self { lower, ascii, ascii_safe }
    }

    fn matches(&self, hay: &str) -> bool {
        let needle: &str = &self.lower;
        if needle.is_empty() {
            return true;
        }
        // Delegate long queries on long text to `str::contains` (Two-Way) to avoid quadratic scans.
        if needle.len() > 32 && hay.len() > 128 {
            return hay.to_lowercase().contains(needle);
        }
        if self.ascii && (self.ascii_safe || hay.is_ascii()) {
            let nb = needle.as_bytes();
            return hay.as_bytes().windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb));
        }
        // Contextual final sigma (`'Σ'` -> `'ς'` vs `'σ'`) is the only case where
        // `str::to_lowercase` differs from streaming `char::to_lowercase`.
        if !self.ascii && hay.contains('Σ') {
            return hay.to_lowercase().contains(needle);
        }
        let mut chars = hay.chars().flat_map(char::to_lowercase);
        loop {
            let mut probe = chars.clone();
            if needle.chars().all(|nc| probe.next() == Some(nc)) {
                return true;
            }
            if chars.next().is_none() {
                return false;
            }
        }
    }
}

#[derive(Clone, Copy)]
enum BrowseRow<'a> {
    Project { server: &'a ServerKey, project: &'a model::Project },
    Back,
    NewSession { server: &'a ServerKey, directory: &'a str },
    Session { server: &'a ServerKey, id: &'a str, title: &'a str },
}

enum ActivatedRow {
    Project { server: ServerKey, project: model::Project },
    Back,
    NewSession { server: ServerKey, directory: String },
    Session { server: ServerKey, id: String },
}

impl BrowseRow<'_> {
    fn key(self) -> String {
        match self {
            Self::Project { server, project } => format!("browse-{server}-{}", project.id),
            Self::Back => "browse-back".into(),
            Self::NewSession { .. } => "browse-new".into(),
            Self::Session { id, .. } => format!("browse-{id}"),
        }
    }

    fn to_activated(self) -> ActivatedRow {
        match self {
            Self::Project { server, project } => ActivatedRow::Project { server: server.clone(), project: project.clone() },
            Self::Back => ActivatedRow::Back,
            Self::NewSession { server, directory } => ActivatedRow::NewSession { server: server.clone(), directory: directory.to_owned() },
            Self::Session { server, id, .. } => ActivatedRow::Session { server: server.clone(), id: id.to_owned() },
        }
    }
}

#[derive(Clone, Copy)]
enum BrowseItem<'a> {
    Header(&'a str),
    Row(BrowseRow<'a>),
}

struct Collected<'a> {
    items: Vec<BrowseItem<'a>>,
    row_count: usize,
    content_h: f32,
}

fn selected_index(s: &App) -> Option<usize> {
    match &s.kernel.slots.get(&crate::projects::HOME_STATE).browser {
        Browser::Projects { selected, .. } | Browser::History { selected, .. } => Some(*selected),
        Browser::Closed => None,
    }
}

fn visit_projects<'a>(
    server: &'a ServerKey,
    projects: impl IntoIterator<Item = &'a model::Project>,
    query: &Query<'_>,
    visit: &mut impl FnMut(BrowseItem<'a>) -> bool,
) -> bool {
    for project in projects {
        if !query.matches(&project.name) && !query.matches(&project.directory) {
            continue;
        }
        if !visit(BrowseItem::Row(BrowseRow::Project { server, project })) {
            return false;
        }
    }
    true
}

fn for_each_item<'a>(s: &'a App, mut visit: impl FnMut(BrowseItem<'a>) -> bool) {
    let home = s.kernel.slots.get(&crate::projects::HOME_STATE);
    match &home.browser {
        Browser::Closed => {}
        Browser::Projects { search, .. } => {
            let query = Query::new(&search.text);
            if home.servers.is_empty() {
                visit_projects(runtime::active(s), s.used_projects(), &query, &mut visit);
            } else {
                let multi = home.servers.len() > 1;
                for server in &home.servers {
                    if multi && !visit(BrowseItem::Header(server.label.as_str())) {
                        break;
                    }
                    if !visit_projects(&server.key, &server.projects, &query, &mut visit) {
                        break;
                    }
                }
            }
        }
        Browser::History { search, server, project, sessions, .. } => {
            if !visit(BrowseItem::Row(BrowseRow::Back))
                || !visit(BrowseItem::Row(BrowseRow::NewSession { server, directory: project.directory.as_str() }))
                || sessions.is_empty()
            {
                return;
            }
            let query = Query::new(&search.text);
            let on_active = server == runtime::active(s);
            let archived_ids: Option<FxHashSet<&'a str>> = if on_active {
                let archived = s.inbox_archived();
                (!archived.is_empty()).then(|| archived.iter().map(|a| a.id.as_str()).collect())
            } else {
                None
            };
            let is_archived = |id: &str| {
                on_active
                    && (s.session(id).is_some_and(|i| i.is_archived())
                        || archived_ids.as_ref().is_some_and(|set| set.contains(id)))
            };
            for (id, title) in sessions {
                if is_archived(id) || !query.matches(title) {
                    continue;
                }
                if !visit(BrowseItem::Row(BrowseRow::Session { server, id: id.as_str(), title: title.as_str() })) {
                    break;
                }
            }
        }
    }
}

fn for_each_row<'a>(s: &'a App, mut visit: impl FnMut(BrowseRow<'a>) -> bool) {
    for_each_item(s, |item| match item {
        BrowseItem::Header(_) => true,
        BrowseItem::Row(row) => visit(row),
    });
}

fn collect_items(s: &App) -> Collected<'_> {
    let cap = match &s.kernel.slots.get(&crate::projects::HOME_STATE).browser {
        Browser::History { search, sessions, .. } if search.text.is_empty() => sessions.len().saturating_add(2),
        _ => 0,
    };
    let mut items = Vec::with_capacity(cap);
    let mut row_count = 0usize;
    let mut content_h = 0.0_f32;
    for_each_item(s, |item| {
        if !items.is_empty() {
            content_h += ROW_GAP;
        }
        match item {
            BrowseItem::Header(_) => content_h += HEADER_H,
            BrowseItem::Row(_) => {
                content_h += ROW_H;
                row_count += 1;
            }
        }
        items.push(item);
        true
    });
    Collected { items, row_count, content_h }
}

fn step_row(s: &App, selected: usize, forward: bool) -> Option<(usize, BrowseRow<'_>)> {
    if forward {
        let want = selected.checked_add(1);
        let mut count = 0usize;
        let mut first = None;
        let mut after = None;
        for_each_row(s, |row| {
            if count == 0 {
                first = Some(row);
            }
            if want == Some(count) {
                after = Some(row);
                return false;
            }
            count += 1;
            true
        });
        if let (Some(next), Some(row)) = (want, after) {
            Some((next, row))
        } else {
            first.map(|row| (0, row))
        }
    } else {
        let mut count = 0usize;
        let mut prev = None;
        let mut last = None;
        let mut before = None;
        for_each_row(s, |row| {
            if selected > 0 && count == selected - 1 {
                before = Some(row);
            }
            prev = last;
            last = Some(row);
            let stop = selected > 0 && count == selected;
            count += 1;
            !stop
        });
        if selected == 0 {
            last.map(|row| (count - 1, row))
        } else if count > selected {
            before.map(|row| (selected - 1, row))
        } else if let Some(row) = prev {
            Some((count - 2, row))
        } else {
            last.map(|row| (0, row))
        }
    }
}

fn pick_row(s: &App, selected: usize) -> Option<BrowseRow<'_>> {
    let mut idx = 0usize;
    let mut chosen = None;
    for_each_row(s, |row| {
        chosen = Some(row);
        let stop = idx == selected;
        idx += 1;
        !stop
    });
    chosen
}

fn activate_row(s: &mut App, row: ActivatedRow, tx: &mut Tx) {
    match row {
        ActivatedRow::Project { server, project } => history(s, &server, &project, tx),
        ActivatedRow::Back => open(s, tx),
        ActivatedRow::NewSession { server, directory } => {
            dismiss(s, false, tx);
            runtime::switch(s, &server);
            s.new_session_in(&directory, tx);
        }
        ActivatedRow::Session { server, id } => {
            dismiss(s, false, tx);
            runtime::switch(s, &server);
            s.open(&id, tx);
        }
    }
}

pub(crate) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(selected) = selected_index(s) else {
        return false;
    };
    if ev.key == Key::Escape {
        close(s, tx);
        return true;
    }
    let step_dir = match ev.key {
        Key::Down => Some(true),
        Key::Up => Some(false),
        Key::Text(ref c) if ev.mods.ctrl && !ev.mods.alt && !ev.mods.cmd && c == "n" => Some(true),
        Key::Text(ref c) if ev.mods.ctrl && !ev.mods.alt && !ev.mods.cmd && c == "p" => Some(false),
        _ => None,
    };
    if let Some(forward) = step_dir {
        let target = step_row(s, selected, forward).map(|(next, row)| (next, row.key()));
        if let Some((next, row_key)) = target {
            match &mut s.kernel.slots.get_mut(&crate::projects::HOME_STATE).browser {
                Browser::Projects { selected, .. } | Browser::History { selected, .. } => *selected = next,
                Browser::Closed => {}
            }
            tx.instant();
            tx.scroll_into_view_in(SCROLL_KEY, row_key);
        }
        return true;
    }
    if ev.key == Key::Enter {
        let chosen = pick_row(s, selected).map(BrowseRow::to_activated);
        if let Some(chosen) = chosen {
            activate_row(s, chosen, tx);
        }
        return true;
    }
    false
}

fn option(p: &Pal, key: String, label: &str, active: bool) -> El {
    let mut r = row()
        .key(key)
        .role("option")
        .label(label)
        .focus_selected(active)
        .w_full()
        .h(ROW_H)
        .px(8.0)
        .center_y()
        .radius(6.0)
        .hover(if active { rune::Color::TRANSPARENT } else { p.hover })
        .child(text(label).font(UI).color(p.text).truncate());
    if active {
        r = r.fill(p.hover);
    }
    r
}

fn row_el(p: &Pal, item: BrowseRow<'_>, key: String, active: bool) -> El {
    match item {
        BrowseRow::Project { server, project } => {
            let (server, owned_project) = (server.clone(), project.clone());
            option(p, key, &project.name, active)
                .on_press(move |s: &mut App, tx: &mut Tx| history(s, &server, &owned_project, tx))
        }
        BrowseRow::Back => option(p, key, t!("project.browse.back"), active).on_press(open),
        BrowseRow::NewSession { server, directory } => {
            let (server, directory) = (server.clone(), directory.to_owned());
            option(p, key, t!("project.browse.newSession"), active).on_press(move |s: &mut App, tx: &mut Tx| {
                dismiss(s, false, tx);
                runtime::switch(s, &server);
                s.new_session_in(&directory, tx);
            })
        }
        BrowseRow::Session { server, id, title } => {
            let (server, id) = (server.clone(), id.to_owned());
            option(p, key, title, active).on_press(move |s: &mut App, tx: &mut Tx| {
                dismiss(s, false, tx);
                runtime::switch(s, &server);
                s.open(&id, tx);
            })
        }
    }
}

pub(crate) fn view(s: &App, p: &Pal, cx: &rune::Cx<App>) -> Vec<El> {
    let kit = &crate::palette::kit(p);
    let home = s.kernel.slots.get(&crate::projects::HOME_STATE);
    let (edit, hint, selected) = match &home.browser {
        Browser::Closed => return vec![],
        Browser::Projects { search, selected, .. } => (search, t!("session.new.project.search").to_owned(), *selected),
        Browser::History { search, project, selected, .. } => {
            (search, t!("home.sessions.search.placeholder.scoped", scope = &project.name), *selected)
        }
    };
    let collected = collect_items(s);
    let win = widgets::dialog_window(cx, s.effective_zoom());
    let max_vp_h = (widgets::DialogSize::Normal.max_height(win[1], true) - CARD_CHROME_H).max(0.0);
    let scroll_h = collected.content_h.min(max_vp_h);
    let window = (collected.row_count > WINDOW_THRESHOLD)
        .then(|| ViewportWindow::read(SCROLL_KEY, LIST_KEY, scroll_h).clamped(collected.content_h, scroll_h));
    let active_index = (collected.row_count > 0).then(|| selected.min(collected.row_count - 1));
    let mut active_key: Option<String> = None;
    let mut list = col().key(LIST_KEY).w_full().gap(ROW_GAP).role("listbox");
    let mut y = 0.0_f32;
    let mut row_idx = 0usize;
    let mut skipped: Option<(usize, usize)> = None;
    let flush_skipped = |list: El, skipped: &mut Option<(usize, usize)>| -> El {
        let Some((first, count)) = skipped.take() else { return list };
        let spacer_h = count as f32 * ROW_H + count.saturating_sub(1) as f32 * ROW_GAP;
        list.child(
            el().key(format!("browse-gap-{first}"))
                .w_full()
                .h(spacer_h)
                .transition(rune::Transition::none()),
        )
    };
    for (item_idx, item) in collected.items.into_iter().enumerate() {
        if item_idx > 0 {
            y += ROW_GAP;
        }
        match item {
            BrowseItem::Header(label) => {
                list = flush_skipped(list, &mut skipped);
                list = list.child(text(label).key(format!("browse-header-{item_idx}")).font(UI_SMALL).color(p.muted));
                y += HEADER_H;
            }
            BrowseItem::Row(row_item) => {
                let is_active = active_index == Some(row_idx);
                if is_active || window.is_none_or(|w| w.contains(y, ROW_H)) {
                    list = flush_skipped(list, &mut skipped);
                    let row_key = row_item.key();
                    if is_active {
                        active_key = Some(row_key.clone());
                    }
                    list = list.child(row_el(p, row_item, row_key, is_active));
                } else if let Some((_, count)) = &mut skipped {
                    *count += 1;
                } else {
                    skipped = Some((item_idx, 1));
                }
                y += ROW_H;
                row_idx += 1;
            }
        }
    }
    list = flush_skipped(list, &mut skipped);
    let field = TextInput::new(edit)
        .width(None)
        .placeholder(hint.clone())
        .label(hint.clone())
        .selection_style(p.field_selection)
        .active_descendant(active_key)
        .on_edit_opt(|s: &mut App| match &mut s.kernel.slots.get_mut(&crate::projects::HOME_STATE).browser {
            Browser::Projects { search, .. } | Browser::History { search, .. } => Some(search),
            Browser::Closed => None,
        })
        .on_change(|s: &mut App, _: &mut Tx| match &mut s.kernel.slots.get_mut(&crate::projects::HOME_STATE).browser {
            Browser::Projects { selected, .. } | Browser::History { selected, .. } => *selected = 0,
            Browser::Closed => {}
        })
        .on_key(key)
        .build(kit)
        .key("browse-query");
    let mut viewport = col().w_full().min_h(0.0).shrink().clip_soft(0.0);
    if window.is_some() {
        // Opt out of GPU pose-only scroll so `window_layout_with` wakes on band crossings.
        viewport = viewport.on_scroll_offset(|_| {});
    }
    let scroll = session_view::scroller::scroller(SCROLL_KEY).build::<App>(p, viewport, list.label(hint));
    let card = widgets::dialog_card(p, widgets::DialogKind::Form).label_static(t!("project.browse.title")).padding(16.0).gap(10.0)
        .modal_tx(true, close)
        .child(text(t!("project.browse.title")).font(UI_MED).color(p.text)).child(field).child(scroll);
    widgets::sized_modal("browse-projects", p, widgets::DialogSize::Normal, widgets::Fit::Anchored, win, card)
}

