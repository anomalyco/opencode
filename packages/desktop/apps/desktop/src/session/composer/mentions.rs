//! Desktop host adapter for `opencode-feature-mentions` (`features/mentions`).
//!
//! `MENTIONS` and `SESSION_REFS` stay registered eagerly in `main.wasm` so unmodified callers
//! reading them directly via `StateSlots` keep working without churn. Lightweight Frame-0 queries
//! (`query`, `active`, `mention_server`, `mention_title`, `bubble_text`, `session_ref_of`,
//! `open_mentioned`, `echo_wire_mentions`, and the unloaded `mention_wire` / `echo_mentions`
//! fallback) run synchronously without forming a `dyn MentionsHost` vtable. The `@` popover view,
//! ranking index, live/fixture search runtime, `/cd` directory search, streaming catalog decoders,
//! session chip context menu, and `dyn MentionsHost` vtable construction sit behind
//! `#[rune::split("mentions")]` in [`split`].

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

mod split;

use std::borrow::Cow;
#[cfg(feature = "perf-monitor")]
use std::collections::HashSet;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use std::ops::Range;
use std::rc::Rc;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_mentions::Skill;
use opencode_feature_mentions::{
    AttachedItem, CatalogStamp, ContextMenuPick, ContextMenuSpec, Mentions, SessionsStamp, Wire, title_of,
};
pub use opencode_feature_mentions::{
    Item, Kind, MentionsHost, active_mention_range, attachment_mention_labels, context_input,
    insert_attachment_mention, remove_attachment_pills, search, shown_path, whole_file_input,
};
use opencode_kernel::{AppEnv, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::client::{Request, Server};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_kit::mention::MentionKind;
use opencode_kit::mention::UserMention;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_kit::model::{Assistant, Message, Notice, NoticeKind, Part};
use opencode_kit::model::{SessionInfo, SharedStr};
use opencode_kit::servers::ServerKey;
use rune::{KeyEvent, PointerPress, TextEdit, Tx};
use session_view::session_chips::SessionRef;

use crate::{App, Route, Source};

pub(crate) static MENTIONS: Slot<Mentions> = Slot::new();
pub(crate) static SESSION_REFS: Slot<refs::Lookups> = Slot::new();

/// Pure wire helpers that stay in `main.wasm` without exposing `dyn MentionsHost` entrypoints.
pub mod wire {
    pub use opencode_feature_mentions::wire::session_id_ok;
}

/// Session chip resolution (synchronous, no `dyn MentionsHost`) and split-gated chip context menu.
pub mod refs {
    pub use opencode_feature_mentions::refs::Lookups;
    use opencode_kernel::AppEnv;
    use opencode_kit::client::Request;
    use rune::{PointerPress, Tx};
    use session_view::session_chips::SessionRef;

    use super::{MENTIONS, SESSION_REFS, split, title_of};
    use crate::{App, Source};

    /// What session `id` is, as loaded or as the `@` search found it; one neither knows is looked
    /// up once, and stays text if the server hasn't it either.
    pub fn session_ref_of(app: &App, id: &str) -> Option<SessionRef> {
        if AppEnv::active_session_id(app) == Some(id) { return None; }
        let server = crate::servers::runtime::active(app);
        let same = crate::servers::runtime::same_peer_key;
        let mentions = app.kernel.slots.get(&MENTIONS);
        let Some(info) = app.session_untracked(id).or_else(|| mentions.found_session_matching(server, id, same)) else {
            let asked = app.kernel.slots.get(&SESSION_REFS).mark_asked_on(
                server,
                id,
                |old| app.session_untracked(old).is_some() || mentions.found_session_matching(server, old, same).is_some(),
                same,
            );
            if asked && let Source::Live { requests: Some(r), .. } = &*app.source {
                r.send(Request::Lookup(id.to_owned())).ok();
            }
            return None;
        };
        if info.is_archived() { return None; }
        let parent = info.parent.as_deref().map(|p| app.session_untracked(p).map(title_of).unwrap_or_default());
        let busy = session_view::TimelineHost::is_session_live(app, id);
        Some(SessionRef { title: info.title.to_string(), parent, busy, updated: if busy { 0 } else { info.updated } })
    }

    /// Opens a composer session pill's context menu at `press`, loading `mentions` if needed.
    pub fn open_session_chip_menu(app: &mut App, id: &str, press: PointerPress, tx: &mut Tx) {
        open_session_chip_menu_from(app, id, press, tx, true);
    }

    pub(super) fn open_session_chip_menu_from(app: &mut App, id: &str, press: PointerPress, tx: &mut Tx, from_composer: bool) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { let _unused = from_composer; (split::eager_module().open_session_chip_menu)(app, id, press, tx); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(app) { (m.open_session_chip_menu)(app, id, press, tx); }
        else { split::lazy::request_chip_menu(app, id, press, tx, from_composer); }
    }
}

/// Split-gated `/cd` directory completion helpers (`App`-specialized to avoid `dyn MentionsHost`).
pub mod directory {
    use rune::Tx;

    use super::split;
    use crate::App;

    pub fn paths(app: &App) -> Vec<String> {
        split::ready_module(app).map_or_else(Vec::new, |m| (m.directory_paths)(app))
    }

    pub fn stale(app: &App, query: &str) -> bool {
        split::ready_module(app).is_none_or(|m| (m.directory_stale)(app, query))
    }

    pub fn sync(app: &mut App, query: Option<&str>, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().directory_sync)(app, query, tx); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(app) { (m.directory_sync)(app, query, tx); }
        else if query.is_some() { split::lazy::on_directory_open(app, tx); }
        else { split::lazy::cancel_directory(app); }
    }

    pub fn close(app: &mut App) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().directory_close)(app); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(app) {
            (m.directory_close)(app);
        } else {
            split::lazy::cancel_directory(app);
            if app.kernel.slots.try_untracked(&crate::suggestions::SUGGEST).is_none_or(|sg| sg.state.context().is_none()) {
                split::lazy::cancel_context(app);
            }
        }
    }
}

/// The open `@` list's query (synchronous, no `dyn MentionsHost`).
pub fn query(app: &App) -> Option<String> {
    app.kernel.slots.get(&crate::suggestions::SUGGEST).state.context().map(|l| l.query.clone())
}

/// The highlighted row key in the open `@` list (synchronous, no `dyn MentionsHost`).
pub fn active(app: &App) -> Option<String> {
    app.kernel.slots.get(&crate::suggestions::SUGGEST).state.context().and_then(|l| l.active.id()).map(str::to_owned)
}

/// Approximate heap bytes retained by [`MENTIONS`] and [`SESSION_REFS`], deduplicating shared
/// session interner handles via `seen_bytes`.
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes(
    app: &App,
    seen_bytes: &mut HashSet<usize>,
    session_bytes: fn(&SessionInfo, &mut HashSet<usize>) -> usize,
) -> usize {
    let mentions = app.kernel.slots.try_untracked(&MENTIONS).map_or(0, |m| m.estimated_bytes(seen_bytes, session_bytes));
    let refs = app.kernel.slots.try_untracked(&SESSION_REFS).map_or(0, |r| r.estimated_bytes(seen_bytes));
    mentions.saturating_add(refs)
}

/// Drops cached mentions and session-ref lookups belonging to `key` (or an equivalent peer)
/// without bumping `Tracked` slots when nothing for `key` is stored.
pub(crate) fn forget_server(app: &mut App, key: &ServerKey) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    split::lazy::forget_server(app, key);
    let same = crate::servers::runtime::same_peer_key;
    if app.kernel.slots.try_untracked(&MENTIONS).is_some_and(|m| m.has_server(key, same)) {
        app.kernel.slots.get_mut(&MENTIONS).forget_server(key, same);
    }
    if app.kernel.slots.try_untracked(&SESSION_REFS).is_some_and(|r| r.has_server(key, same)) {
        app.kernel.slots.get_mut(&SESSION_REFS).forget_server(key, same);
    }
}

/// Resolves the active composer directory for the current route and active server peer.
pub(crate) fn composer_dir(app: &App) -> Option<&str> {
    let live = app.live();
    let server = crate::servers::runtime::active(app);
    match &*app.route {
        Route::Session { server: route_server, id } => {
            (!live || crate::servers::runtime::same_peer_key(route_server, server))
                .then(|| app.route_session_dir(route_server, id))
                .flatten()
        }
        Route::Draft(id) => match app.tabs.iter().find(|t| t.is_draft() && t.id == *id) {
            Some(t) if !live || crate::servers::runtime::same_peer_key(&t.server, server) => Some(t.directory.as_str()),
            Some(_) => None,
            None => Some(app.draft_dir()),
        },
        Route::Home | Route::Automations => (!live || crate::servers::runtime::is_local_sidecar(server)).then(|| app.draft_dir()),
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn skills_for_scope<'a>(app: &'a App, server: &ServerKey, dir: &str) -> &'a [Skill] {
    let mentions = app.kernel.slots.get(&MENTIONS);
    if app.live() { mentions.skills_for_matching(server, dir, crate::servers::runtime::same_peer_key) }
    else { mentions.fixture_skills(server) }
}

/// Resolves a skill `name_or_id` to its canonical id for the active server peer and routed
/// session/composer directory (or fixture skills when not connected to a live server).
pub(crate) fn resolve_skill_id<'a>(app: &'a App, name_or_id: &str) -> Option<&'a str> {
    let server = crate::servers::runtime::active(app);
    let dir = if app.live() { composer_dir(app)? } else { "" };
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { (split::eager_module().resolve_skill_id_for)(app, server, dir, name_or_id) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = split::ready_module(app) { (m.resolve_skill_id_for)(app, server, dir, name_or_id) }
    else { skills_for_scope(app, server, dir).iter().find(|sk| sk.id == name_or_id || sk.name == name_or_id).map(|sk| sk.id.as_str()) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn conversation_visible(s: &App) -> bool {
    !s.window.is_settings()
        && !s.settings_open()
        && match &*s.route {
            Route::Session { id, .. } => {
                (!s.narrow() || s.narrow_view() == crate::narrow::CONVERSATION)
                    && s.displayed_session(id) == Some(id.as_str())
            }
            _ => false,
        }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn timeline_visible(s: &App, tracked: bool) -> bool {
    if tracked { conversation_visible(s) }
    else { let _paused = rune::tracked::Paused::new(); conversation_visible(s) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn composer_visible(s: &App, tracked: bool) -> bool {
    let check = || {
        !s.window.is_settings()
            && !s.settings_open()
            && s.composer_mounted()
            && !s.dock_shown()
            && !crate::location_missing::replaces_composer(s)
            && match &*s.route {
                Route::Session { .. } => conversation_visible(s),
                Route::Draft(_) => true,
                Route::Home | Route::Automations => false,
            }
    };
    if tracked { check() } else { let _paused = rune::tracked::Paused::new(); check() }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn line_has_session_link(line: &str, id: &str) -> bool {
    if !line.contains("://") { return false; }
    let b = line.as_bytes();
    let (mut i, len) = (0, b.len());
    while i < len {
        if b[i] == b'\\' && i + 1 < len && b[i + 1].is_ascii_punctuation() { i += 2; continue; }
        if b[i] == b'`' {
            let n = b[i..].iter().take_while(|&&c| c == b'`').count();
            i = line[i + n..].find(&line[i..i + n]).map_or(i + n, |c| i + n + c + n);
            continue;
        }
        if b[i..].starts_with(b"://") {
            let start = line[..i].char_indices()
                .rfind(|&(_, c)| !(c.is_ascii_alphanumeric() || c == '-'))
                .map_or(0, |(idx, c)| idx + c.len_utf8());
            let tail = i + 3;
            let end = line[tail..]
                .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\'' | '`' | '\\'))
                .map_or(len, |idx| tail + idx);
            if crate::deep_links::message_session(&line[start..end]) == Some(id) { return true; }
            i = tail;
            continue;
        }
        i += 1;
    }
    false
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn markdown_has_session_link(text: &str, id: &str) -> bool {
    if !text.contains("://") { return false; }
    let mut fence: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        let run = |c: char| trimmed.chars().take_while(|&x| x == c).count();
        if let Some((c, n)) = fence {
            if indent < 4 && run(c) >= n && trimmed[run(c)..].trim().is_empty() { fence = None; }
            continue;
        }
        if indent < 4 && (run('`') >= 3 || run('~') >= 3) {
            let c = if run('`') >= 3 { '`' } else { '~' };
            fence = Some((c, run(c)));
            continue;
        }
        if line_has_session_link(line, id) { return true; }
    }
    false
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn markdown_has_session_ref(text: &str, id: &str) -> bool {
    (text.contains("ses_") && opencode_kit::mention::find_session_ids(text).into_iter().any(|(_, sid)| sid == id))
        || markdown_has_session_link(text, id)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn plain_has_session_ref(text: &str, id: &str) -> bool {
    text.contains("ses_")
        && (opencode_kit::mention::session_tokens(text).into_iter().any(|(_, sid)| sid == id)
            || opencode_kit::mention::plain_session_ids(text).into_iter().any(|(_, sid)| sid == id))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn user_text_has_session_ref(text: &str, id: &str) -> bool {
    if session_view::user_markdown::active_on(text) { markdown_has_session_ref(text, id) }
    else { plain_has_session_ref(text, id) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn notice_has_session_ref(n: &Notice, id: &str) -> bool {
    matches!(&n.kind, NoticeKind::Finished(f) if f.child.as_deref() == Some(id))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn assistant_has_session_ref(a: &Assistant, id: &str) -> bool {
    let need = |may_have: bool| may_have || !id.starts_with("ses_");
    a.parts.iter().any(|part| match part {
        Part::Text { text } => need(text.may_have_session_id()) && markdown_has_session_ref(&text.as_cow(), id),
        Part::Reasoning { text, .. } => need(text.may_have_session_id()) && markdown_has_session_ref(&text.as_cow(), id),
        Part::Tool(tool) => {
            let sum = tool.payload.summary();
            sum.subagent_session() == Some(id) || sum.error().is_some_and(|e| markdown_has_session_ref(e, id))
        }
    })
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn timeline_chip_present(s: &App, id: &str, tracked: bool) -> bool {
    if !timeline_visible(s, tracked) { return false; }
    let route = if tracked { &*s.route } else { rune::Tracked::untracked(&s.route) };
    let Route::Session { id: sid, .. } = route else { return false };
    if s.session_untracked(sid).is_some_and(|i| i.fork_source() == Some(id) || i.parent.as_deref() == Some(id)) {
        return true;
    }
    let need = |may_have: bool| may_have || !id.starts_with("ses_");
    let transcripts = if tracked { &*s.transcripts } else { rune::Tracked::untracked(&s.transcripts) };
    let in_transcript = transcripts.get(sid.as_str()).is_some_and(|t| {
        t.messages.iter().any(|msg| match msg {
            Message::User { text, .. } => need(text.may_have_session_id()) && text.with_str(|st| user_text_has_session_ref(st, id)),
            Message::Assistant(a) => assistant_has_session_ref(a, id),
            Message::Note { step, .. } => assistant_has_session_ref(step, id),
            Message::Notice(n) => notice_has_session_ref(n, id),
            Message::Compaction(_) => false,
        })
    });
    if in_transcript { return true; }
    let inboxes = if tracked { &*s.inboxes } else { rune::Tracked::untracked(&s.inboxes) };
    inboxes.get(sid.as_str()).is_some_and(|ib| {
        ib.items.iter().any(|item| user_text_has_session_ref(&item.text, id))
            || ib.waiting_notices().any(|n| notice_has_session_ref(n, id))
    })
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn attachment_mime<'a>(app: &'a App, att_id: &str) -> Option<&'a str> {
    let attach = &app.composer_ext.attach;
    attach.files.iter().find(|f| opencode_kit::prompt::inline_attachment_key(f) == att_id).map(|f| f.mime.as_str())
        .or_else(|| attach.paths.iter().find(|p| opencode_kit::prompt::path_attachment_key(&p.path) == att_id).map(|p| p.mime.as_str()))
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn is_directory_attachment(app: &App, att_id: &str) -> bool {
    attachment_mime(app, att_id) == Some(opencode_kit::prompt::DIRECTORY_MIME)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn patch_directory_marks(app: &App, text: &str, pills: &[(Range<usize>, &str)], marks: &mut [UserMention], for_wire: bool) {
    if !pills.iter().any(|(_, id)| id.strip_prefix("attachment:").is_some_and(|k| is_directory_attachment(app, k))) {
        return;
    }
    let (_, _, inside) = opencode_feature_mentions::wire::inside_trimmed(text, pills);
    let mut flat: Vec<(usize, Range<usize>, &str)> = inside.enumerate().map(|(i, (r, id))| (i, r.clone(), *id)).collect();
    if for_wire { flat.sort_unstable_by_key(|(idx, r, _)| (r.start, *idx)); }
    let (mut at, mut mark_idx) = (0usize, 0usize);
    for (_, range, id) in flat {
        if for_wire && range.start < at { continue; }
        let kind = id.split_once(':').map_or("", |(k, _)| k);
        if (!for_wire || kind != "session") && opencode_kit::mention::mention_kind_for(id, &text[range.clone()]).is_some() {
            if let Some(att_id) = id.strip_prefix("attachment:")
                && is_directory_attachment(app, att_id)
                && let Some(mark) = marks.get_mut(mark_idx)
            {
                mark.kind = MentionKind::Directory;
            }
            mark_idx += 1;
        }
        if for_wire { at = range.end; }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn mention_wire_unloaded(app: &App) -> Wire {
    if app.composer.pills().next().is_none() {
        let trimmed = app.composer.text.trim();
        return Wire { text: trimmed.to_owned(), display: trimmed.to_owned(), ..Default::default() };
    }
    let pills: Vec<(Range<usize>, &str)> = app.composer.pills().collect();
    let dir = app.composer_directory();
    let skills = skills_for_scope(app, crate::servers::runtime::active(app), &dir);
    let mut out = opencode_feature_mentions::wire::wire_with(
        &app.composer.text,
        &pills,
        &dir,
        |id| skills.iter().find(|s| s.id == id).map_or_else(|| id.to_owned(), |s| s.name.clone()),
        |att_id| attachment_mime(app, att_id).is_some_and(|m| m.starts_with("image/")),
    );
    patch_directory_marks(app, &app.composer.text, &pills, &mut out.marks, true);
    out
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn echo_mentions_unloaded(app: &App, id: &str) {
    if app.composer.pills().next().is_none() {
        opencode_kit::mention::set_user_mentions(id, Vec::new());
        return;
    }
    let pills: Vec<(Range<usize>, &str)> = app.composer.pills().collect();
    let mut marks = opencode_feature_mentions::badge::echo_with(&app.composer.text, &pills, |att_id| {
        attachment_mime(app, att_id).is_some_and(|m| m.starts_with("image/"))
    });
    patch_directory_marks(app, &app.composer.text, &pills, &mut marks, false);
    opencode_kit::mention::set_user_mentions(id, marks);
}

impl MentionsHost for App {
    fn catalog_stamp(&self) -> Option<CatalogStamp> {
        let (catalog, subagents) = (&self.composer_ext.pickers.catalog, self.settings.subagent_model_mentions());
        (subagents || self.settings.catalog_mentions())
            .then(|| CatalogStamp { subagents, id: rune::Tracked::id(catalog), version: rune::Tracked::version(catalog) })
    }
    fn mention_projects(&self) -> &[opencode_kit::model::Project] { &self.projects }
    fn mention_models(&self) -> &[opencode_kit::model::Model] { &self.composer_ext.pickers.catalog.models }
    fn project_image(&self, directory: &str, dark: bool) -> Option<rune::Pixels> {
        session_view::TimelineHost::mention_project_image(self, directory, dark)
    }
    fn mentions(&self) -> &Mentions { self.kernel.slots.get(&MENTIONS) }
    fn mentions_mut(&mut self) -> &mut Mentions { self.kernel.slots.get_mut(&MENTIONS) }
    fn session_refs(&self) -> &refs::Lookups { self.kernel.slots.get(&SESSION_REFS) }
    fn composer(&self) -> &TextEdit { &self.composer }
    fn composer_mut(&mut self) -> &mut TextEdit { &mut self.composer }
    fn server_key(&self) -> ServerKey { crate::servers::runtime::active(self).clone() }
    fn same_peer_key(&self, a: &ServerKey, b: &ServerKey) -> bool { crate::servers::runtime::same_peer_key(a, b) }
    fn active_directory(&self) -> String { self.composer_directory() }

    fn directory_home(&self, directory: &str) -> String {
        crate::servers::health::home(crate::servers::runtime::active(self))
            .filter(|home| !home.is_empty())
            .unwrap_or_else(|| opencode_kit::path::infer_home(directory))
    }

    fn session_info(&self, id: &str) -> Option<&SessionInfo> { self.session_untracked(id) }
    fn sessions(&self) -> &[SessionInfo] { rune::Tracked::untracked(&self.sessions) }
    fn session_active_ms(&self, session: &SessionInfo) -> i64 { self.recent_page.active_ms(session) }
    fn is_session_live(&self, id: &str) -> bool { session_view::TimelineHost::is_session_live(self, id) }
    fn project_id_at(&self, dir: &str) -> Option<String> { self.project_at(dir).map(|p| p.id.clone()) }
    fn project_label(&self, session: &SessionInfo) -> String { App::project_label(self, session) }

    fn is_session_tab_open(&self, id: &str) -> bool {
        let active = crate::servers::runtime::active(self);
        self.tabs.iter().any(|t| !t.is_draft() && t.id == id && crate::servers::runtime::same_peer_key(&t.server, active))
    }

    fn sessions_stamp(&self) -> SessionsStamp {
        let (sid, sver) = crate::session_cost::sessions_structural_version(self);
        SessionsStamp {
            sessions: (sid, sver.wrapping_add(rune::Tracked::version(&self.recent_page))),
            projects: (rune::Tracked::id(&self.projects), rune::Tracked::version(&self.projects)),
            tabs_version: rune::Tracked::version(&self.tabs),
            tabs_len: self.tabs.len(),
        }
    }

    fn context_stamp(&self) -> (u64, u64, u64) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let (side_id, side_ver) = crate::panels::structural_version(self);
        let mut h = DefaultHasher::new();
        (side_id, side_ver, self.kernel.slots.untracked(&crate::panels::SIDE).resolved_gen()).hash(&mut h);
        if let Some(region) = self.resolve_side_region() {
            (1u8, region.session_id.as_str(), region.active.as_deref(), region.strip.len()).hash(&mut h);
            for entry in &region.strip { entry.key.as_str().hash(&mut h); }
        } else {
            0u8.hash(&mut h);
        }
        let attach = self.composer_ext.attach.queue_tracked();
        // `Tracked::version` does not record a reactive read; dereference `attach` so adding the
        // first attachment wakes cache-hit views, and `self.composer` only while attachments exist
        // (when `attachment_mention_labels` depends on composer pills).
        if !attach.files.is_empty() || !attach.paths.is_empty() { let _ = &*self.composer; }
        (
            h.finish().max(1),
            rune::Tracked::id(attach) ^ rune::Tracked::version(attach).rotate_left(17),
            rune::Tracked::id(&self.composer) ^ rune::Tracked::version(&self.composer).rotate_left(17),
        )
    }

    fn side_tab_keys(&self) -> Option<(Vec<String>, Option<String>)> {
        let region = self.resolve_side_region()?;
        Some((region.strip.iter().map(|e| e.key.clone()).collect(), region.active.clone()))
    }

    fn live_server(&self) -> Option<Server> {
        match &*self.source { Source::Live { server, .. } => Some(server.clone()), Source::Fixture => None }
    }

    fn send_request(&self, req: Request) {
        if let Source::Live { requests: Some(r), .. } = &*self.source { r.send(req).ok(); }
    }

    fn push_session_info(&mut self, info: SessionInfo) { self.sessions.push(info); }
    fn fetch_session_info(&self, id: &str) { self.fetch_info(id); }
    fn open_session(&mut self, id: &str, tx: &mut Tx) { self.open(id, tx); }

    fn open_context_menu(&mut self, spec: ContextMenuSpec, press: PointerPress, tx: &mut Tx, on_pick: ContextMenuPick) {
        let mut menu = crate::popup::Menu::new(spec.label).min_width(spec.min_width);
        for item in spec.items {
            let entry = crate::popup::Item::new(item.id, item.label);
            menu = menu.item(match item.icon { Some(icon) => entry.icon(icon), None => entry });
        }
        crate::popup::open(self, menu, press, tx, move |app: &mut App, picked: Option<&str>, tx: &mut Tx| {
            on_pick(app, picked, tx);
        });
    }

    fn auto_focus_composer(&self, tx: &Tx) -> bool { crate::auto_focus_composer(tx) }

    fn mention_attachments(&self) -> Vec<AttachedItem> {
        let attach = &self.composer_ext.attach;
        let mut out = Vec::with_capacity(attach.files.len() + attach.paths.len());
        for f in &attach.files {
            let preview = attach.store.image_sized(f, 32.0).filter(|img| img.error().is_none()).map(|img| img.pixels().clone());
            out.push(AttachedItem {
                id: opencode_kit::prompt::inline_attachment_key(f),
                filename: f.name.clone(), detail: String::new(), mime: f.mime.clone(), preview,
            });
        }
        for p in &attach.paths {
            out.push(AttachedItem {
                id: opencode_kit::prompt::path_attachment_key(&p.path),
                filename: p.name.clone(), detail: p.path.clone(), mime: p.mime.clone(), preview: None,
            });
        }
        out
    }

    fn mention_query(&self) -> Option<&str> {
        self.kernel.slots.get(&crate::suggestions::SUGGEST).state.context().map(|l| l.query.as_str())
    }

    fn mention_active(&self) -> Option<&str> {
        self.kernel.slots.get(&crate::suggestions::SUGGEST).state.context().and_then(|l| l.active.id())
    }

    fn refresh_suggestions(&mut self, tx: &mut Tx) { App::refresh_suggestions(self, tx); }
    fn suggest_pointed(&mut self, key: &str, tx: &mut Tx) { App::suggest_pointed(self, key, tx); }
    fn suggest_pick(&mut self, key: &str, tx: &mut Tx) { App::suggest_pick(self, key, tx); }
    fn suggest_search_mut(&mut self) -> &mut TextEdit { &mut self.kernel.slots.get_mut(&crate::suggestions::SUGGEST).search }
    fn suggest_query(&mut self, tx: &mut Tx) { App::suggest_query(self, tx); }
    fn suggest_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool { App::suggest_key(self, ev, tx) }
    fn open_mentions_popover(&mut self, tx: &mut Tx) { self.open_context(tx); }
    fn dismiss_suggestions(&mut self, tx: &mut Tx) { self.suggest(crate::suggestions::machine::Event::Close, tx); }
    fn plugin_mention_items(&self, query: &str) -> Vec<Item> { crate::plugin_host::services::mentions::query_items(self, query) }

    fn on_mention_inserted(&mut self, item: &Item) {
        if item.key.starts_with("plugin:")
            && let Some(note) = crate::plugin_host::services::mentions::take_note(self, &item.key)
        {
            self.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                crate::plugin_host::services::mentions::attach_note(s, note, tx);
            }));
        }
    }
}

impl App {
    /// Non-empty directory for session `(server, id)`: reads `session_untracked(id)` only when
    /// `!self.live()` or `same_peer_key(server, active(self))`, falling back to the matching
    /// non-draft `(server, id)` tab's non-empty directory.
    pub(crate) fn route_session_dir(&self, server: &ServerKey, id: &str) -> Option<&str> {
        (!self.live() || crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(self)))
            .then(|| self.session_untracked(id).map(|s| s.directory.as_str()).filter(|d| !d.is_empty()))
            .flatten()
            .or_else(|| {
                self.tabs.iter()
                    .find(|t| !t.is_draft() && crate::servers::runtime::same_peer_key(&t.server, server) && t.id == id)
                    .map(|t| t.directory.as_str())
                    .filter(|d| !d.is_empty())
            })
    }

    /// The composer's directory: the open session's, or where a new one starts.
    pub fn composer_directory(&self) -> String { composer_dir(self).unwrap_or_default().to_owned() }

    /// There's a server to search; the fixture's files and sessions are searched here.
    pub(crate) fn mention_server(&self) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { self.live() }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { self.live() || split::lazy::is_loading_or_pending(self) }
    }

    /// The open `@` list's query.
    pub fn mention_query(&self) -> Option<String> { query(self) }

    /// The highlighted row.
    pub fn mention_active(&self) -> Option<String> { active(self) }

    /// The popover's rows (`contextList`), shared without deep-cloning cached items.
    pub fn mention_items_shared(&self) -> Rc<[Item]> {
        split::ready_module(self).map_or_else(|| Rc::<[Item]>::from([]), |m| (m.mention_items_shared)(self))
    }

    /// The popover's rows (`contextList`).
    pub fn mention_items(&self) -> Vec<Item> {
        split::ready_module(self).map_or_else(Vec::new, |m| (m.mention_items)(self))
    }

    /// Replaces the `@query` before the caret with the picked row's pill.
    pub fn pick_mention(&mut self, key: &str) {
        if let Some(m) = split::ready_module(self) { (m.pick)(self, key); }
    }

    /// The open list's searches follow its query, and the directory's catalog is read once it opens.
    pub(crate) fn sync_mention_search(&mut self, tx: &mut Tx) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().sync_search)(self, tx); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) {
            (m.sync_search)(self, tx);
        } else {
            let open = self.kernel.slots.try_untracked(&crate::suggestions::SUGGEST).is_some_and(|sg| sg.state.context().is_some());
            if open { split::lazy::on_context_open(self, tx); } else { split::lazy::cancel_context(self); }
        }
    }

    /// Takes in what the searches answered and the timers that came due.
    pub fn poll_mentions(&mut self, tx: &mut Tx) -> bool {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        let split_changed = split::lazy::poll(self, tx);
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        let split_changed = false;
        let Some(m) = split::ready_module(self) else { return split_changed };
        let mentions = (m.poll)(self, tx);
        let directories = (m.directory_poll)(self, tx);
        split_changed || mentions || directories
    }

    /// The prompt's text and mentions for what's in the composer.
    pub fn mention_wire(&self) -> Wire {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().mention_wire)(self) }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        split::ready_module(self).map_or_else(|| mention_wire_unloaded(self), |m| (m.mention_wire)(self))
    }

    /// A session's title for a mention of it: a loaded session's, or one the `@` search found.
    pub fn mention_title(&self, id: &str) -> Option<String> {
        let server = crate::servers::runtime::active(self);
        self.session_untracked(id).or_else(|| self.kernel.slots.get(&MENTIONS).found_session(server, id)).map(title_of)
    }

    /// Records the composer's mentions for the prompt about to leave as message `id`.
    pub fn echo_mentions(&self, id: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { (split::eager_module().echo_mentions)(self, id); }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) { (m.echo_mentions)(self, id); }
        else { echo_mentions_unloaded(self, id); }
    }

    /// Records `Wire::marks` for message `id`, whose echo shows `Wire::text`.
    pub fn echo_wire_mentions(&self, id: &str, marks: Vec<UserMention>) {
        opencode_kit::mention::set_user_mentions(id, marks);
    }

    /// Opens the session a prompt's badge mentions.
    pub fn open_mentioned(&mut self, id: &str, tx: &mut Tx) {
        if self.session_untracked(id).is_none() {
            let server = crate::servers::runtime::active(self);
            let found = self.kernel.slots.get(&MENTIONS).found_session(server, id).cloned();
            let from = AppEnv::active_session_id(self).and_then(|open| self.session_untracked(open)).cloned().unwrap_or_default();
            self.sessions.push(found.unwrap_or(SessionInfo {
                id: SharedStr::new(id), project: from.project, directory: from.directory, ..Default::default()
            }));
            self.fetch_info(id);
        }
        self.open(id, tx);
    }

    /// Message `id`'s rendered bubble text, borrowing `body` when it holds no `@` mentions.
    pub fn bubble_text<'a>(&self, id: &str, body: &'a str) -> Cow<'a, str> {
        if !body.contains('@') && !body.contains("ses_") { return Cow::Borrowed(body); }
        let marks = opencode_kit::mention::user_mentions(id);
        Cow::Owned(opencode_kit::mention::mention_bubble(body, &marks, |sid| self.mention_title(sid)).0)
    }

    /// What session `id` is, as loaded or as the `@` search found it.
    pub fn session_ref_of(&self, id: &str) -> Option<SessionRef> { refs::session_ref_of(self, id) }

    /// The chip's menu at the pointer: Copy Session ID.
    pub fn open_session_chip_menu(&mut self, id: &str, press: PointerPress, tx: &mut Tx) {
        refs::open_session_chip_menu_from(self, id, press, tx, false);
    }
}

/// Kernel feature registration for `@` mentions waker wiring.
pub struct MentionsFeature;

impl Feature<App> for MentionsFeature {
    fn id(&self) -> &'static str { "feature.mentions" }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder
            .register_slot(&split::MENTIONS_SPLIT)
            .register_slot(&MENTIONS)
            .register_slot(&SESSION_REFS);
        let overlay = OverlayRegistration::<App>::new("overlay.mentions")
            .with_is_open(split::is_open)
            .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| split::render_overlay(s, cx))
            .above("overlay.todos");
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        let overlay = overlay
            // `POPUP` band (after `overlay.popup`) lets Escape cancel a pending chip menu or
            // pending/stale `@` overlay before lower-priority dialogs or session actions.
            .with_key_in(crate::overlays::key_band::POPUP, split::lazy::overlay_key)
            .after_key("overlay.popup")
            .with_dismiss(split::lazy::dismiss_overlay);
        builder.register_overlay(overlay);
        builder.add_setup("mentions.waker", split::setup_waker);
        builder.schedule(crate::tick::stage::DERIVE_COMPOSER, "mentions.poll", |s, _, tx| s.poll_mentions(tx));
    }
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
mod chip_stories {
    //! Timeline › Session chips (scene `session-chips`): a reply naming its subagent's session id
    //! as plain text and in inline code, one the server doesn't have, and the same id in a code
    //! block. The known ids read as the session's title; the rest stay as written. R replays.

    use opencode_kit::model::Message;
    use rune::Play;

    use crate::App;
    use crate::fixture_ids::CHILD;
    use crate::stories::{replay, sid};

    const ASK: &str = "msg_zzzzsessionchips0";
    const REPLY: &str = "msg_zzzzsessionchips1";
    /// A well-formed id no session has.
    const GONE: &str = "ses_fx999900aaaaaaaaaaaaaaaaaa";

    fn words() -> String {
        format!(
            "The review ran in {CHILD} and came back clean; its notes are in `{CHILD}`. The first attempt, {GONE}, was deleted.\n\nTo keep its transcript:\n\n```sh\nopencode export {CHILD}\n```\n"
        )
    }

    /// The open session with Kit's question and the finished reply.
    fn scene(s: &mut App) {
        crate::scenes::open_scene(s);
        s.finish_stream();
        let id = sid(s);
        if let Some(t) = s.transcripts.get_mut(&id) {
            t.messages.push(Message::User { id: ASK.into(), text: "Did the review pass?".into() });
        }
        crate::genui::demo::stream(s, REPLY, &words(), 0.0);
        while let Some((_, ty, data)) = s.fixture_run.playback.pop_front() {
            s.apply_event(&ty, &data);
        }
    }

    fn open(s: &mut App, tx: &mut Play<App>) {
        tx.instant();
        scene(s);
    }

    rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
        crate::stories::Story::session("Timeline/Session chips", &[replay(open)]),
    ]);

    rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [("session-chips", scene)]);
}
