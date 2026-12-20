//! Desktop host adapter for `opencode-feature-annotations::line_comments` (`features/annotations`).
//!
//! `LINE_COMMENTS` and lightweight types/predicates remain eagerly registered in `main.wasm`;
//! `dyn LineCommentsHost` / `dyn QuoteHost` coercion, overlays, and feature logic sit behind
//! `#[rune::split("annotations")]` in [`split`].

// `deny` instead of `forbid`: `split` expands `#[rune::split]` with `#[allow(unsafe_code)]`.
#![deny(unsafe_code)]

pub(crate) mod split;

pub use opencode_feature_annotations::line_comments::{
    CommentMenuPick, Discarded, LineComment, LineComments, LineCommentsHost, Mode, Range,
    SavedCommentsLoaded, SessionComments, Spot, Surface, diff_selection, focus,
    focused_comment_id, focused_comment_id_matching, machine,
};

pub mod host {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    pub use opencode_feature_annotations::line_comments::host::Notes;
    pub use opencode_feature_annotations::line_comments::host::{
        code_doc_preview, code_doc_selection, diff_doc_file_selection, diff_doc_preview,
        diff_doc_selection, pose_quiet, pose_quiet_matching, scroll_code_doc, scroll_diff_doc,
        set_code_doc_selection, set_diff_doc_selection,
    };
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub use super::split::vtable::Notes;
}

pub mod selection {
    pub use opencode_feature_annotations::line_comments::selection::{Event, Offer, State};

    use rune::{Cx, El, Tx};
    use session_view::palette::Pal;

    use crate::App;

    pub fn dispatch(s: &mut App, event: Event, tx: &mut Tx) -> bool {
        super::split::selection_dispatch(s, event, tx)
    }

    pub fn toolbar(s: &App, p: &Pal, cx: &mut Cx<App>) -> Option<El> {
        super::split::selection_toolbar(s, p, cx)
    }
}

use std::rc::Rc;

use opencode_kernel::{EscapeLayer, Feature, KernelBuilder, Slot};
use opencode_kit::model::CommentOrigin;
use opencode_kit::servers::ServerKey;
use opencode_ui::popup::Menu;
use rune::{El, Mods, Tx, Waker};
use rune_kit::diff::Side;
use serde_json::Value;

use crate::App;
use crate::quote::comment::{Config, FieldEvent};

#[allow(clippy::too_many_arguments)]
pub fn add_comment_with_id(
    s: &mut App, server: &ServerKey, sid: &str, id: String, file: String,
    selection: Range, comment: String, origin: Option<CommentOrigin>, tx: &mut Tx,
) {
    split::add_comment_with_id(s, split::vtable::AddCommentArgs {
        server: server.clone(), sid: sid.to_owned(), id, file, selection, comment, origin,
    }, tx);
}
pub fn update_comment_by_id(s: &mut App, server: &ServerKey, sid: &str, id: &str, comment: String) -> bool { split::update_comment_by_id(s, server, sid, id, comment) }
pub fn set_focused_comment(s: &mut App, server: &ServerKey, sid: &str, id: Option<&str>, tx: &mut Tx) { split::set_focused_comment(s, server, sid, id, tx); }
pub fn remove_line_comment(s: &mut App, server: &ServerKey, sid: &str, id: &str) { split::remove_line_comment(s, server, sid, id); }
pub fn clear_line_comments(s: &mut App, server: &ServerKey, sid: &str) { split::clear_line_comments(s, server, sid); }
pub fn open_line_comment_card(s: &mut App, key: u64, tx: &mut Tx) { split::open_line_comment_card(s, key, tx); }
pub fn remove_line_comment_card(s: &mut App, key: u64) { split::remove_line_comment_card(s, key); }
pub fn restore_discarded_comment(s: &mut App, d: Discarded, tx: &mut Tx) { split::restore_discarded_comment(s, d, tx); }
pub fn line_comment(s: &mut App, spot: &Spot, event: machine::Event, tx: &mut Tx) { split::line_comment(s, spot, event, tx); }
pub fn line_comment_field(s: &mut App, spot: &Spot, event: FieldEvent, tx: &mut Tx) -> bool { split::line_comment_field(s, spot, event, tx) }
pub fn line_comment_config(s: &App, spot: &Spot) -> Config { split::line_comment_config(s, spot) }
pub fn modifiers(s: &mut App, mods: Mods, tx: &mut Tx) -> bool { split::line_comments_modifiers(s, mods, tx) }
pub fn poll(s: &mut App, tx: &mut Tx) -> bool { split::poll_line_comments(s, tx) }
pub fn poll_saved(s: &mut App) -> bool { split::poll_saved(s) }
pub fn setup(s: &mut App, waker: Waker) { split::setup_waker(s, waker); }

pub(crate) static LINE_COMMENTS: Slot<LineComments> = Slot::new();

fn normalize_peer_key(k: &ServerKey) -> ServerKey {
    if !k.is_sidecar()
        && cfg!(target_arch = "wasm32")
        && crate::servers::runtime::same_peer_key(k, &ServerKey::sidecar())
    {
        ServerKey::sidecar()
    } else {
        k.clone()
    }
}

/// Tears down line-comment state for `key`. Always prunes same-turn `COMMENTS_BRIDGE` tracking
/// and cancels any in-flight inline `@` search for `key`. Keeps stored comments, open drafts,
/// and SQLite rows intact on connection replacement (`!permanent`); on permanent removal, drops
/// matching server buckets, queues removed rows for deletion (guarding in-flight boot reads),
/// clears matching selection offers and `plus_quiet`, and prunes discarded-comment undo toasts.
pub(crate) fn forget_server(app: &mut App, key: &ServerKey, permanent: bool, tx: &mut Tx) {
    let same = crate::servers::runtime::same_peer_key;
    crate::plugin_host::services::comments::forget_server(app, key);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    split::forget_server(app, key, permanent);
    if !permanent {
        if app
            .kernel
            .slots
            .try_untracked(&LINE_COMMENTS)
            .is_some_and(|lc| lc.has_server_mention(key, same))
        {
            app.kernel.slots.get_mut(&LINE_COMMENTS).cancel_server_mention(key, same);
        }
        return;
    }
    let track_boot_read = app.persists() && !split::saved_checked_empty(app);
    if app
        .kernel
        .slots
        .try_untracked(&LINE_COMMENTS)
        .is_some_and(|lc| lc.has_server_state(key, same, track_boot_read))
    {
        if app.kernel.slots.untracked(&LINE_COMMENTS).has_server_selection(key, same) {
            selection::dispatch(app, selection::Event::Clear, tx);
        }
        app.kernel
            .slots
            .get_mut(&LINE_COMMENTS)
            .forget_server(key, same, normalize_peer_key, track_boot_read);
    }
    crate::undo::prune_comments_for_server(app, key);
}

impl LineCommentsHost for App {
    fn line_comments(&self) -> &LineComments {
        self.kernel.slots.get(&LINE_COMMENTS)
    }

    fn line_comments_untracked(&self) -> &LineComments {
        self.kernel.slots.untracked(&LINE_COMMENTS)
    }

    fn line_comments_mut(&mut self) -> &mut LineComments {
        self.kernel.slots.get_mut(&LINE_COMMENTS)
    }

    fn active_server(&self) -> ServerKey {
        crate::servers::runtime::active(self).clone()
    }

    fn same_peer_key(&self, a: &ServerKey, b: &ServerKey) -> bool {
        crate::servers::runtime::same_peer_key(a, b)
    }

    fn normalize_peer_key(&self, key: &ServerKey) -> ServerKey {
        normalize_peer_key(key)
    }

    fn legacy_comment_server(&self, session: &str) -> Option<ServerKey> {
        use crate::servers::runtime::same_peer_key;
        let win_id = &rune::Tracked::untracked(&self.window).id;
        if crate::windows::any_other_window_unreported(win_id) {
            return None;
        }
        let mut owner_server: Option<ServerKey> = None;
        let mut observe = |srv: &ServerKey| -> bool {
            match &owner_server {
                None => {
                    owner_server = Some(srv.clone());
                    true
                }
                Some(prev) => same_peer_key(prev, srv),
            }
        };
        for tab in rune::Tracked::untracked(&self.tabs) {
            if !tab.is_draft() && tab.id == session && !observe(&tab.server) {
                return None;
            }
        }
        if let crate::Route::Session { server, id } = rune::Tracked::untracked(&self.route)
            && id == session
            && !observe(server)
        {
            return None;
        }
        for srv in crate::windows::session_shown_servers(session) {
            if !observe(&srv) {
                return None;
            }
        }
        if let Some(server) = owner_server {
            return Some(server);
        }
        if let Some(owner) = self
            .kernel
            .slots
            .try_untracked(&crate::restore::RESTORE)
            .and_then(|r| r.draft_owner(session))
        {
            return Some(owner.clone());
        }
        crate::servers::runtime::unique_session_server_key(self, session)
    }

    fn spot_on_active_server(&self, spot: &Spot) -> bool {
        self.is_active_comment_server(&spot.server)
    }

    fn view_selection_on_other_file(&self, spot: &Spot) -> bool {
        spot.surface == Surface::Review && self.spot_on_active_server(spot)
            && crate::files::split::ready_module(self).is_some_and(|m| (m.lc_other_file)(self, spot))
    }
    fn view_selection(&self, spot: &Spot) -> Option<Range> {
        self.spot_on_active_server(spot).then(|| crate::files::split::ready_module(self).and_then(|m| (m.lc_view_selection)(self, spot))).flatten()
    }
    fn set_view_selection(&mut self, spot: &Spot, range: Option<Range>) {
        if self.spot_on_active_server(spot) && let Some(m) = crate::files::split::ready_module(self) {
            (m.lc_set_view_selection)(self, spot, range);
        }
    }
    fn selection_resync_stamp(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};

        use rune::Tracked;

        #[inline]
        fn tv<T>(t: &Tracked<T>) -> (u64, u64) {
            (Tracked::id(t), Tracked::version(t))
        }

        if crate::files::split::ready_module(self).is_none() {
            return 1;
        }
        let slots = &self.kernel.slots;
        let d = crate::servers::runtime::desired_stamp(self);
        let files_ver = slots.try_tracked(&crate::files::FILES).map(tv);
        let review_ver = slots.try_tracked(&crate::review::REVIEW).map(tv);
        let has_review = slots
            .try_untracked(&LINE_COMMENTS)
            .is_some_and(LineComments::has_review_mode);
        let mut h = DefaultHasher::new();
        [d.route, d.draft_tabs, d.home, d.settings_pages].hash(&mut h);
        (d.settings_open, d.runtime_ver, files_ver, review_ver, has_review).hash(&mut h);
        [
            Tracked::id(self.checkout.tracked()),
            self.checkout.version(),
            crate::servers::runtime::swap_gen(),
        ]
        .hash(&mut h);
        #[cfg(target_arch = "wasm32")]
        [
            crate::servers::runtime::version(),
            Tracked::id(&self.store),
            Tracked::version(&self.store),
        ]
        .hash(&mut h);
        if has_review {
            let stage = Tracked::untracked(&self.fixture_run.stage).is_some();
            let narrow = Tracked::untracked(&self.layout).narrow.is_narrow() && !stage;
            let on_session = matches!(Tracked::untracked(&self.route), crate::Route::Session { .. });
            (stage, narrow, on_session).hash(&mut h);
            if !narrow && on_session {
                let pane_open = self.side_open() || self.bottom_open() || stage;
                [
                    crate::panels::structural_version(self),
                    tv(&self.tabs),
                    tv(&self.launch),
                    crate::session_cost::sessions_structural_version(self),
                ]
                .hash(&mut h);
                (Tracked::untracked(&self.settings).shared_side_panel, pane_open).hash(&mut h);
                if pane_open {
                    let plugins = Tracked::untracked(&self.plugins);
                    [
                        tv(&self.layout),
                        tv(&self.settings),
                        tv(&self.source),
                        tv(&self.popup),
                        tv(&self.plugins),
                        tv(&self.workspace_panes.browser),
                        tv(&self.workspace_panes.panel_sidebar),
                        tv(&self.gestures.sidebar_drag),
                    ]
                    .hash(&mut h);
                    [
                        slots.untracked(&crate::panels::SIDE).resolved_gen(),
                        crate::plugin_host::epoch(),
                        crate::plugin_host::contrib::epoch(),
                        plugins.renders.get(),
                        crate::plugin_host::surfaces_version(self),
                        crate::surfaces::mcp_apps::panel_version(self),
                    ]
                    .hash(&mut h);
                    (
                        plugins.mcp_calls.borrow().len(),
                        rune_theme_opencode::file_icons::has_registered_pack(),
                        rune_theme_opencode::provider_icons::has_registered_pack(),
                    )
                        .hash(&mut h);
                }
            }
        }
        h.finish().max(2)
    }
    fn line_preview(&self, spot: &Spot, range: Range) -> Option<String> {
        self.spot_on_active_server(spot).then(|| crate::files::split::ready_module(self).and_then(|m| (m.lc_line_preview)(self, spot, range))).flatten()
    }
    fn showing_surface(&self, server: &ServerKey, sid: &str, path: &str) -> Option<Surface> {
        if !self.is_active_comment_server(server) { return None; }
        if self.active_file_tab().is_some_and(|(session, p)| session == sid && p.as_deref() == Some(path)) {
            return Some(Surface::Files);
        }
        crate::files::split::ready_module(self).and_then(|m| (m.lc_showing_review)(self, sid, path))
    }
    fn scroll_to_lines(&mut self, spot: &Spot, range: Range, tx: &mut Tx) {
        if self.spot_on_active_server(spot) && let Some(m) = crate::files::split::ready_module(self) {
            (m.lc_scroll_to_lines)(self, spot, range, tx);
        }
    }

    fn open_comment_source(
        &mut self,
        server: &ServerKey,
        sid: &str,
        path: &str,
        origin: Option<CommentOrigin>,
        tx: &mut Tx,
    ) {
        if !self.is_active_comment_server(server) {
            return;
        }
        match origin {
            Some(CommentOrigin::Review) => {
                self.open_review_for_session(sid, None, None, Some(path), None, tx);
            }
            _ => {
                self.open_workspace_file_source(sid, path, false, None, false, tx);
            }
        }
    }

    fn offer_discarded_comment(&mut self, title: &'static str, discarded: Discarded) {
        crate::undo::offer(self, title, crate::undo::Undoable::Comment(discarded));
    }

    fn wrap_comment_menu_button(
        &self,
        trigger: El,
        anchor: String,
        menu: Menu,
        on_pick: Rc<dyn Fn(&mut dyn LineCommentsHost, Option<&str>, &mut Tx)>,
    ) -> El {
        opencode_feature_annotations::line_comments::view::popup_menu_button::<App>(trigger, anchor, menu, on_pick)
    }

    fn storage_ready(&self) -> bool {
        crate::storage::is_ready()
    }

    fn load_saved_comments(
        &self,
        namespace: &'static str,
        on_loaded: Box<dyn FnOnce(Vec<(String, String)>) + Send>,
    ) {
        crate::storage::with_storage(move |s| {
            let store = s.clone();
            s.state().load(
                &[namespace],
                Some(Box::new(move || {
                    let rows = store
                        .state()
                        .items(namespace)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(k, v)| (k, v.to_string()))
                        .collect();
                    on_loaded(rows);
                })),
            );
        });
    }

    fn save_comments_json(&self, namespace: &'static str, key: &str, value: &Value) {
        crate::storage::set_json(namespace, key, value);
    }

    fn delete_saved_comments(&self, namespace: &'static str, key: &str) {
        crate::storage::delete(namespace, key);
    }
}

impl App {
    pub(super) fn is_active_comment_server(&self, server: &ServerKey) -> bool {
        use crate::servers::runtime::{active, desired, same_peer_key};
        let current = active(self);
        if !same_peer_key(server, current) {
            return false;
        }
        match &*self.route {
            crate::Route::Session { server: rsrv, .. } => same_peer_key(rsrv, current),
            crate::Route::Draft(id) => self
                .tabs
                .iter()
                .find(|t| t.id == *id)
                .map_or_else(
                    || same_peer_key(&crate::projects::home::server(self), current),
                    |t| same_peer_key(&t.server, current),
                ),
            crate::Route::Home | crate::Route::Automations => same_peer_key(&desired(self), current),
        }
    }

    /// Resolves the [`ServerKey`] owning line comments for `sid`: active `Route::Session` first,
    /// open non-draft tab on the active server, loaded session on the active server, any background
    /// non-draft tab, and finally the currently checked-out server.
    pub(crate) fn comment_server_for_session(&self, sid: &str) -> ServerKey {
        use crate::servers::runtime::{active, same_peer_key};
        if let crate::Route::Session { server, id } = &*self.route
            && id == sid
        {
            return server.clone();
        }
        let active_srv = active(self);
        if let Some(tab) = self
            .tabs
            .iter()
            .find(|t| !t.is_draft() && t.id == sid && same_peer_key(&t.server, active_srv))
        {
            return tab.server.clone();
        }
        if self.session_untracked(sid).is_some() {
            return active_srv.clone();
        }
        if let Some(tab) = self.tabs.iter().find(|t| !t.is_draft() && t.id == sid) {
            return tab.server.clone();
        }
        active_srv.clone()
    }

    /// Returns the highlighted line-comment composer card key when owned by the currently active
    /// routed server (matching equivalent peer keys).
    pub(crate) fn active_line_comment_card_key(&self) -> Option<u64> {
        let server = match &*self.route {
            crate::Route::Session { server, .. } => server.clone(),
            crate::Route::Draft(id) => self
                .tabs
                .iter()
                .find(|t| t.id == *id)
                .map_or_else(|| crate::projects::home::server(self), |t| t.server.clone()),
            crate::Route::Home | crate::Route::Automations => crate::servers::runtime::active(self).clone(),
        };
        if !self.is_active_comment_server(&server) {
            return None;
        }
        self.kernel
            .slots
            .get(&LINE_COMMENTS)
            .active_card_for(&server, crate::servers::runtime::same_peer_key)
    }

    pub fn clear_line_comments(&mut self, sid: &str) {
        let server = self.comment_server_for_session(sid);
        clear_line_comments(self, &server, sid);
    }

    pub(crate) fn restore_discarded_comment(&mut self, d: Discarded, tx: &mut Tx) {
        restore_discarded_comment(self, d, tx);
    }

    pub fn open_line_comment_card(&mut self, key: u64, tx: &mut Tx) {
        open_line_comment_card(self, key, tx);
    }

    pub fn remove_line_comment_card(&mut self, key: u64) {
        remove_line_comment_card(self, key);
    }

    pub fn line_comment(&mut self, spot: &Spot, event: machine::Event, tx: &mut Tx) {
        line_comment(self, spot, event, tx);
    }

    pub fn line_comment_field(&mut self, spot: &Spot, event: FieldEvent, tx: &mut Tx) -> bool {
        line_comment_field(self, spot, event, tx)
    }

    pub fn line_comment_config(&self, spot: &Spot) -> Config {
        line_comment_config(self, spot)
    }

    pub fn remove_line_comment(&mut self, sid: &str, id: &str) {
        let server = self.comment_server_for_session(sid);
        remove_line_comment(self, &server, sid, id);
    }
}

/// Kernel feature registration for timeline/terminal quoting and code/diff line comments.
pub struct AnnotationsFeature;

impl Feature<App> for AnnotationsFeature {
    fn id(&self) -> &'static str {
        "feature.annotations"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder
            .register_slot(&crate::quote::QUOTE)
            .register_slot(&LINE_COMMENTS)
            .register_slot(&split::ANNOTATIONS_SPLIT);
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("overlay.quote_editor")
                .with_is_open(split::is_quote_editor_open)
                .with_render(crate::overlays::layer::FLOATING_CHROME, split::render_quote_editor_overlay),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("overlay.quote_toolbar")
                .with_render(crate::overlays::layer::FLOATING_CHROME, split::render_quote_toolbar_overlay)
                .above("overlay.quote_editor"),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("overlay.line_comment_toolbar")
                .with_render(crate::overlays::layer::FLOATING_CHROME, split::render_line_comment_toolbar_overlay)
                .above("overlay.quote_toolbar"),
        );
        builder.register_escape_layer(
            EscapeLayer::<App>::new(
                "escape.quote",
                crate::overlays::escape_band::CHROME,
                split::is_quote_escape_open,
                |s, _, tx| {
                    tx.instant();
                    crate::quote::dismiss(s, tx);
                },
            )
            .after("escape.comment_selection"),
        );
        builder.register_escape_layer(
            EscapeLayer::<App>::new(
                "escape.comment_selection",
                crate::overlays::escape_band::CHROME,
                split::is_comment_selection_escape_open,
                |s, _, tx| {
                    selection::dispatch(s, selection::Event::Clear, tx);
                },
            )
            .after("escape.peek"),
        );
        builder.add_setup("annotations.waker", |s, w| {
            setup(s, w);
        });
        builder.schedule(crate::tick::stage::INGEST_SESSION_PRE, "quote.poll", |s, now, tx| {
            crate::quote::poll(s, now, tx)
        });
        builder.schedule(crate::tick::stage::INGEST_SESSION_PRE, "line_comments.poll", |s, _, tx| {
            poll(s, tx)
        });
        builder.schedule(
            crate::tick::stage::PERSIST_FLUSH,
            "annotations.poll_saved",
            |s, _, _| s.persists() && poll_saved(s),
        );
    }
}

pub(crate) fn other_file_impl(s: &App, spot: &Spot) -> bool {
    let Some(sr) = s.kernel.slots.untracked(&crate::review::REVIEW).sessions.get(&spot.session) else { return false };
    let Some(file) = sr.diffs.file_index(&spot.path) else { return false };
    sr.diffs.selection().is_some_and(|sel| sel.file != file)
}

pub(crate) fn view_selection_impl(s: &App, spot: &Spot) -> Option<Range> {
    match spot.surface {
        Surface::Files => s.kernel.slots.get(&crate::files::FILES).sessions.get(&spot.session)?.docs.get(&spot.path).and_then(host::code_doc_selection),
        Surface::Review | Surface::Narrow => {
            let sr = s.kernel.slots.get(&crate::review::REVIEW).sessions.get(&spot.session)?;
            let diffs = if spot.surface == Surface::Review { &sr.diffs } else { sr.narrow.diff(&spot.path)? };
            host::diff_doc_file_selection(diffs, &spot.path)
        }
    }
}

pub(crate) fn set_view_selection_impl(s: &mut App, spot: &Spot, range: Option<Range>) {
    match spot.surface {
        Surface::Files => {
            let want = range.map(|r| Range { start: r.start, end: r.end, side: None, end_side: None });
            let unchanged = s.kernel.slots.untracked(&crate::files::FILES).sessions.get(&spot.session)
                .and_then(|w| w.docs.get(&spot.path)).is_none_or(|d| host::code_doc_selection(d) == want);
            if !unchanged && let Some(d) = s.kernel.slots.get_mut(&crate::files::FILES).sessions.get_mut(&spot.session).and_then(|w| w.docs.get_mut(&spot.path)) {
                host::set_code_doc_selection(d, range);
            }
        }
        Surface::Review | Surface::Narrow => {
            let want = range.map(|r| {
                let side = r.side.unwrap_or(Side::New);
                let end_side = r.end_side.unwrap_or(side);
                Range { start: r.start, end: r.end, side: Some(side), end_side: (end_side != side).then_some(end_side) }
            });
            let unchanged = s.kernel.slots.untracked(&crate::review::REVIEW).sessions.get(&spot.session)
                .and_then(|sr| if spot.surface == Surface::Review { Some(&sr.diffs) } else { sr.narrow.diff(&spot.path) })
                .is_none_or(|diffs| diffs.file_index(&spot.path).is_none() || host::diff_doc_file_selection(diffs, &spot.path) == want);
            if unchanged { return; }
            let Some(sr) = s.kernel.slots.get_mut(&crate::review::REVIEW).sessions.get_mut(&spot.session) else { return };
            let diffs = if spot.surface == Surface::Review { Some(&mut sr.diffs) } else { sr.narrow.diff_mut(&spot.path) };
            if let Some(diffs) = diffs { host::set_diff_doc_selection(diffs, &spot.path, range); }
        }
    }
}

pub(crate) fn line_preview_impl(s: &App, spot: &Spot, range: Range) -> Option<String> {
    match spot.surface {
        Surface::Files => host::code_doc_preview(s.kernel.slots.get(&crate::files::FILES).sessions.get(&spot.session)?.docs.get(&spot.path)?, range),
        Surface::Review | Surface::Narrow => {
            let sr = s.kernel.slots.get(&crate::review::REVIEW).sessions.get(&spot.session)?;
            let diffs = if spot.surface == Surface::Review { &sr.diffs } else { sr.narrow.diff(&spot.path)? };
            host::diff_doc_preview(diffs, &spot.path, range)
        }
    }
}

pub(crate) fn showing_review_impl(s: &App, sid: &str, path: &str) -> Option<Surface> {
    let sr = s.kernel.slots.get(&crate::review::REVIEW).sessions.get(sid)?;
    if s.narrow() { return sr.narrow.is_open(path).then_some(Surface::Narrow); }
    (s.is_review_active() && sr.active_path.as_deref() == Some(path)).then_some(Surface::Review)
}

pub(crate) fn scroll_to_lines_impl(s: &mut App, spot: &Spot, range: Range, tx: &mut Tx) {
    match spot.surface {
        Surface::Files => {
            if let Some(d) = s.kernel.slots.get_mut(&crate::files::FILES).sessions.get_mut(&spot.session).and_then(|w| w.docs.get_mut(&spot.path)) {
                host::scroll_code_doc(d, &spot.session, &spot.path, range, tx);
            }
        }
        Surface::Review => {
            if let Some(sr) = s.kernel.slots.get_mut(&crate::review::REVIEW).sessions.get_mut(&spot.session) {
                host::scroll_diff_doc(&mut sr.diffs, &spot.path, range, tx);
            }
        }
        Surface::Narrow => {}
    }
}