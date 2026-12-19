//! Desktop host adapter for `opencode-feature-mentions` (`features/mentions`).

pub use opencode_feature_mentions::*;

use std::borrow::Cow;
#[cfg(feature = "perf-monitor")]
use std::collections::HashSet;

use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::client::{Request, Server};
use opencode_kit::mention::UserMention;
use opencode_kit::model::SessionInfo;
use rune::{KeyEvent, PointerPress, TextEdit, Tx};
use session_view::session_chips::SessionRef;

use crate::{App, Route, Source};

pub(crate) static MENTIONS: Slot<Mentions> = Slot::new();
pub(crate) static SESSION_REFS: Slot<refs::Lookups> = Slot::new();

/// Approximate heap bytes retained by [`MENTIONS`] and [`SESSION_REFS`], deduplicating shared
/// session interner handles via `seen_bytes`.
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes(
    app: &App,
    seen_bytes: &mut HashSet<usize>,
    session_bytes: fn(&SessionInfo, &mut HashSet<usize>) -> usize,
) -> usize {
    let mentions = app
        .kernel
        .slots
        .try_untracked(&MENTIONS)
        .map_or(0, |m| m.estimated_bytes(seen_bytes, session_bytes));
    let refs = app
        .kernel
        .slots
        .try_untracked(&SESSION_REFS)
        .map_or(0, |r| r.estimated_bytes(seen_bytes));
    mentions.saturating_add(refs)
}

/// Drops cached mentions and session-ref lookups belonging to `key` (or an equivalent peer)
/// without bumping `Tracked` slots when nothing for `key` is stored.
pub(crate) fn forget_server(app: &mut App, key: &opencode_kit::servers::ServerKey) {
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
            Some(t) if !live || crate::servers::runtime::same_peer_key(&t.server, server) => {
                Some(t.directory.as_str())
            }
            Some(_) => None,
            None => Some(app.draft_dir()),
        },
        Route::Home | Route::Automations => {
            (!live || crate::servers::runtime::is_local_sidecar(server)).then(|| app.draft_dir())
        }
    }
}

/// Resolves a skill `name_or_id` to its canonical id for the active server peer and routed
/// session/composer directory (or fixture skills when not connected to a live server).
pub(crate) fn resolve_skill_id<'a>(app: &'a App, name_or_id: &str) -> Option<&'a str> {
    let server = crate::servers::runtime::active(app);
    if !matches!(*app.source, Source::Live { .. }) {
        return resolve_skill_id_for(app, server, "", name_or_id);
    }
    let dir = composer_dir(app)?;
    resolve_skill_id_for(app, server, dir, name_or_id)
}

impl MentionsHost for App {
    fn mentions(&self) -> &Mentions {
        self.kernel.slots.get(&MENTIONS)
    }

    fn mentions_mut(&mut self) -> &mut Mentions {
        self.kernel.slots.get_mut(&MENTIONS)
    }

    fn session_refs(&self) -> &refs::Lookups {
        self.kernel.slots.get(&SESSION_REFS)
    }

    fn session_refs_mut(&mut self) -> &mut refs::Lookups {
        self.kernel.slots.get_mut(&SESSION_REFS)
    }

    fn composer(&self) -> &TextEdit {
        &self.composer
    }

    fn composer_mut(&mut self) -> &mut TextEdit {
        &mut self.composer
    }

    fn server_key(&self) -> opencode_kit::servers::ServerKey {
        crate::servers::runtime::active(self).clone()
    }

    fn same_peer_key(&self, a: &opencode_kit::servers::ServerKey, b: &opencode_kit::servers::ServerKey) -> bool {
        crate::servers::runtime::same_peer_key(a, b)
    }

    fn active_directory(&self) -> String {
        self.composer_directory()
    }

    fn directory_home(&self, directory: &str) -> String {
        crate::servers::health::home(crate::servers::runtime::active(self))
            .filter(|home| !home.is_empty())
            .unwrap_or_else(|| opencode_kit::path::infer_home(directory))
    }

    fn session_info(&self, id: &str) -> Option<&SessionInfo> {
        self.session_untracked(id)
    }

    fn sessions(&self) -> &[SessionInfo] {
        rune::Tracked::untracked(&self.sessions)
    }

    fn session_active_ms(&self, session: &SessionInfo) -> i64 {
        self.recent_page.active_ms(session)
    }

    fn is_session_live(&self, id: &str) -> bool {
        session_view::TimelineHost::is_session_live(self, id)
    }

    fn project_id_at(&self, dir: &str) -> Option<String> {
        self.project_at(dir).map(|p| p.id.clone())
    }

    fn project_label(&self, session: &SessionInfo) -> String {
        App::project_label(self, session)
    }

    fn is_session_tab_open(&self, id: &str) -> bool {
        let active = crate::servers::runtime::active(self);
        self.tabs
            .iter()
            .any(|t| !t.is_draft() && t.id == id && crate::servers::runtime::same_peer_key(&t.server, active))
    }

    fn sessions_stamp(&self) -> SessionsStamp {
        let (sid, sver) = crate::session_cost::sessions_structural_version(self);
        SessionsStamp {
            sessions: (
                sid,
                sver.wrapping_add(rune::Tracked::version(&self.recent_page)),
            ),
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
            for entry in &region.strip {
                entry.key.as_str().hash(&mut h);
            }
        } else {
            0u8.hash(&mut h);
        }
        let attach = self.composer_ext.attach.queue_tracked();
        // `Tracked::version` does not record a reactive read; dereference `attach` so adding the
        // first attachment wakes cache-hit views, and `self.composer` only while attachments exist
        // (when `attachment_mention_labels` depends on composer pills).
        let has_attachments = !attach.files.is_empty() || !attach.paths.is_empty();
        if has_attachments {
            let _ = &*self.composer;
        }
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
        match &*self.source {
            Source::Live { server, .. } => Some(server.clone()),
            Source::Fixture => None,
        }
    }

    fn send_request(&self, req: Request) {
        if let Source::Live { requests: Some(r), .. } = &*self.source {
            r.send(req).ok();
        }
    }

    fn push_session_info(&mut self, info: SessionInfo) {
        self.sessions.push(info);
    }

    fn fetch_session_info(&self, id: &str) {
        self.fetch_info(id);
    }

    fn open_session(&mut self, id: &str, tx: &mut Tx) {
        self.open(id, tx);
    }

    fn open_file(&mut self, path: &str, tx: &mut Tx) {
        self.open_workspace_file(path, true, None, tx);
    }

    fn open_context_menu(
        &mut self,
        spec: ContextMenuSpec,
        press: PointerPress,
        tx: &mut Tx,
        on_pick: ContextMenuPick,
    ) {
        let mut menu = crate::popup::Menu::new(spec.label).min_width(spec.min_width);
        for item in spec.items {
            let entry = crate::popup::Item::new(item.id, item.label);
            menu = menu.item(match item.icon {
                Some(icon) => entry.icon(icon),
                None => entry,
            });
        }
        crate::popup::open(self, menu, press, tx, move |app: &mut App, picked: Option<&str>, tx: &mut Tx| {
            on_pick(app, picked, tx);
        });
    }

    fn auto_focus_composer(&self, tx: &Tx) -> bool {
        crate::auto_focus_composer(tx)
    }

    fn mention_attachments(&self) -> Vec<AttachedItem> {
        let attach = &self.composer_ext.attach;
        let mut out = Vec::with_capacity(attach.files.len() + attach.paths.len());
        for f in &attach.files {
            let preview = attach
                .store
                .image_sized(f, 32.0)
                .filter(|img| img.error().is_none())
                .map(|img| img.pixels().clone());
            out.push(AttachedItem {
                id: opencode_kit::prompt::inline_attachment_key(f),
                filename: f.name.clone(),
                detail: String::new(),
                mime: f.mime.clone(),
                preview,
            });
        }
        for p in &attach.paths {
            out.push(AttachedItem {
                id: opencode_kit::prompt::path_attachment_key(&p.path),
                filename: p.name.clone(),
                detail: p.path.clone(),
                mime: p.mime.clone(),
                preview: None,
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

    fn refresh_suggestions(&mut self, tx: &mut Tx) {
        App::refresh_suggestions(self, tx);
    }

    fn suggest_pointed(&mut self, key: &str, tx: &mut Tx) {
        App::suggest_pointed(self, key, tx);
    }

    fn suggest_pick(&mut self, key: &str, tx: &mut Tx) {
        App::suggest_pick(self, key, tx);
    }

    fn suggest_search_mut(&mut self) -> &mut TextEdit {
        &mut self.kernel.slots.get_mut(&crate::suggestions::SUGGEST).search
    }

    fn suggest_query(&mut self, tx: &mut Tx) {
        App::suggest_query(self, tx);
    }

    fn suggest_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        App::suggest_key(self, ev, tx)
    }

    fn open_mentions_popover(&mut self, tx: &mut Tx) {
        self.open_context(tx);
    }

    fn dismiss_suggestions(&mut self, tx: &mut Tx) {
        self.suggest(crate::suggestions::machine::Event::Close, tx);
    }

    fn plugin_mention_items(&self, query: &str) -> Vec<Item> {
        crate::plugin_host::services::mentions::query_items(self, query)
    }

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
    pub(crate) fn route_session_dir(
        &self,
        server: &opencode_kit::servers::ServerKey,
        id: &str,
    ) -> Option<&str> {
        (!self.live()
            || crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(self)))
            .then(|| self.session_untracked(id).map(|s| s.directory.as_str()).filter(|d| !d.is_empty()))
            .flatten()
            .or_else(|| {
                self.tabs
                    .iter()
                    .find(|t| {
                        !t.is_draft()
                            && crate::servers::runtime::same_peer_key(&t.server, server)
                            && t.id == id
                    })
                    .map(|t| t.directory.as_str())
                    .filter(|d| !d.is_empty())
            })
    }

    /// The composer's directory: the open session's, or where a new one starts.
    pub fn composer_directory(&self) -> String {
        composer_dir(self).unwrap_or_default().to_owned()
    }

    /// There's a server to search; the fixture's files and sessions are searched here.
    pub(crate) fn mention_server(&self) -> bool {
        is_server(self)
    }

    /// The open `@` list's query.
    pub fn mention_query(&self) -> Option<String> {
        query(self)
    }

    /// The highlighted row.
    pub fn mention_active(&self) -> Option<String> {
        active(self)
    }

    /// The popover's rows (`contextList`), shared without deep-cloning cached items.
    pub fn mention_items_shared(&self) -> std::rc::Rc<[Item]> {
        mention_items_shared(self)
    }

    /// The popover's rows (`contextList`).
    pub fn mention_items(&self) -> Vec<Item> {
        mention_items(self)
    }

    /// Replaces the `@query` before the caret with the picked row's pill.
    pub fn pick_mention(&mut self, key: &str) {
        pick(self, key);
    }

    /// The open list's searches follow its query, and the directory's catalog is read once it opens.
    pub(crate) fn sync_mention_search(&mut self, tx: &mut Tx) {
        sync_search(self, tx);
    }

    /// Takes in what the searches answered and the timers that came due.
    pub fn poll_mentions(&mut self, tx: &mut Tx) -> bool {
        let mentions = poll(self, tx);
        let directories = crate::mentions::directory::poll(self, tx);
        mentions || directories
    }

    /// The prompt's text and mentions for what's in the composer.
    pub fn mention_wire(&self) -> Wire {
        mention_wire(self)
    }

    /// A session's title for a mention of it: a loaded session's, or one the `@` search found.
    pub fn mention_title(&self, id: &str) -> Option<String> {
        mention_title(self, id)
    }

    /// Records the composer's mentions for the prompt about to leave as message `id`.
    pub fn echo_mentions(&self, id: &str) {
        echo_mentions(self, id);
    }

    /// Records `Wire::marks` for message `id`, whose echo shows `Wire::text`.
    pub fn echo_wire_mentions(&self, id: &str, marks: Vec<UserMention>) {
        echo_wire_mentions(id, marks);
    }

    /// Opens the session a prompt's badge mentions.
    pub fn open_mentioned(&mut self, id: &str, tx: &mut Tx) {
        open_mentioned(self, id, tx);
    }

    /// Message `id`'s rendered bubble text, borrowing `body` when it holds no `@` mentions.
    pub fn bubble_text<'a>(&self, id: &str, body: &'a str) -> Cow<'a, str> {
        bubble_text(self, id, body)
    }

    /// What session `id` is, as loaded or as the `@` search found it.
    pub fn session_ref_of(&self, id: &str) -> Option<SessionRef> {
        session_ref_of(self, id)
    }

    /// The chip's menu at the pointer: Copy Session ID.
    pub fn open_session_chip_menu(&mut self, id: &str, press: PointerPress, tx: &mut Tx) {
        open_session_chip_menu(self, id, press, tx);
    }
}

/// Kernel feature registration for `@` mentions waker wiring.
pub struct MentionsFeature;

impl Feature<App> for MentionsFeature {
    fn id(&self) -> &'static str {
        "feature.mentions"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder
            .register_slot(&MENTIONS)
            .register_slot(&SESSION_REFS);
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("overlay.mentions")
                .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    view(s, p, cx).into_iter().collect()
                })
                .above("overlay.todos"),
        );
        builder.add_setup("mentions.waker", |s, w| s.kernel.slots.get_mut(&MENTIONS).set_waker(w));
        builder.schedule(crate::tick::stage::DERIVE_COMPOSER, "mentions.poll", |s, _, tx| {
            s.poll_mentions(tx)
        });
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
