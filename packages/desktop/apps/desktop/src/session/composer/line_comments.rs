//! Desktop host adapter for `opencode-feature-annotations::line_comments` (`features/annotations`).

pub use opencode_feature_annotations::line_comments::*;

use std::rc::Rc;

use opencode_kernel::{EscapeLayer, Feature, KernelBuilder, Slot};
use opencode_kit::model::CommentOrigin;
use opencode_kit::servers::ServerKey;
use opencode_ui::popup::Menu;
use rune::{El, Tx};
use rune_kit::diff::Side;
use serde_json::Value;

use crate::App;
use crate::quote::comment::{Config, FieldEvent};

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
    let track_boot_read = app.persists();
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
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(server) = crate::servers::runtime::session_server_key(self, session) {
            return Some(server);
        }
        #[cfg(target_arch = "wasm32")]
        if self.session_untracked(session).is_some() {
            return Some(crate::servers::runtime::active(self).clone());
        }
        Some(ServerKey::sidecar())
    }

    fn spot_on_active_server(&self, spot: &Spot) -> bool {
        self.is_active_comment_server(&spot.server)
    }

    fn view_selection_on_other_file(&self, spot: &Spot) -> bool {
        if spot.surface != Surface::Review || !self.spot_on_active_server(spot) {
            return false;
        }
        let Some(sr) = self
            .kernel
            .slots
            .untracked(&crate::review::REVIEW)
            .sessions
            .get(&spot.session)
        else {
            return false;
        };
        let Some(file) = sr.diffs.file_index(&spot.path) else {
            return false;
        };
        sr.diffs.selection().is_some_and(|s| s.file != file)
    }

    fn view_selection(&self, spot: &Spot) -> Option<Range> {
        if !self.spot_on_active_server(spot) {
            return None;
        }
        match spot.surface {
            Surface::Files => self
                .kernel
                .slots
                .get(&crate::files::FILES)
                .sessions
                .get(&spot.session)?
                .docs
                .get(&spot.path)
                .and_then(host::code_doc_selection),
            Surface::Review | Surface::Narrow => {
                let sr = self.kernel.slots.get(&crate::review::REVIEW).sessions.get(&spot.session)?;
                let diffs = if spot.surface == Surface::Review {
                    &sr.diffs
                } else {
                    sr.narrow.diff(&spot.path)?
                };
                host::diff_doc_file_selection(diffs, &spot.path)
            }
        }
    }

    fn set_view_selection(&mut self, spot: &Spot, range: Option<Range>) {
        if !self.spot_on_active_server(spot) {
            return;
        }
        match spot.surface {
            Surface::Files => {
                let want = range.map(|r| Range { start: r.start, end: r.end, side: None, end_side: None });
                let unchanged = self
                    .kernel
                    .slots
                    .untracked(&crate::files::FILES)
                    .sessions
                    .get(&spot.session)
                    .and_then(|w| w.docs.get(&spot.path))
                    .is_none_or(|d| host::code_doc_selection(d) == want);
                if unchanged {
                    return;
                }
                if let Some(d) = self
                    .kernel
                    .slots
                    .get_mut(&crate::files::FILES)
                    .sessions
                    .get_mut(&spot.session)
                    .and_then(|w| w.docs.get_mut(&spot.path))
                {
                    host::set_code_doc_selection(d, range);
                }
            }
            Surface::Review | Surface::Narrow => {
                let want = range.map(|r| {
                    let side = r.side.unwrap_or(Side::New);
                    let end_side = r.end_side.unwrap_or(side);
                    Range {
                        start: r.start,
                        end: r.end,
                        side: Some(side),
                        end_side: (end_side != side).then_some(end_side),
                    }
                });
                let unchanged = self
                    .kernel
                    .slots
                    .untracked(&crate::review::REVIEW)
                    .sessions
                    .get(&spot.session)
                    .and_then(|sr| {
                        if spot.surface == Surface::Review {
                            Some(&sr.diffs)
                        } else {
                            sr.narrow.diff(&spot.path)
                        }
                    })
                    .is_none_or(|diffs| {
                        diffs.file_index(&spot.path).is_none()
                            || host::diff_doc_file_selection(diffs, &spot.path) == want
                    });
                if unchanged {
                    return;
                }
                let Some(sr) = self.kernel.slots.get_mut(&crate::review::REVIEW).sessions.get_mut(&spot.session) else { return };
                let diffs = if spot.surface == Surface::Review {
                    Some(&mut sr.diffs)
                } else {
                    sr.narrow.diff_mut(&spot.path)
                };
                if let Some(diffs) = diffs {
                    host::set_diff_doc_selection(diffs, &spot.path, range);
                }
            }
        }
    }

    fn line_preview(&self, spot: &Spot, range: Range) -> Option<String> {
        if !self.spot_on_active_server(spot) {
            return None;
        }
        match spot.surface {
            Surface::Files => {
                let doc = self.kernel.slots.get(&crate::files::FILES).sessions.get(&spot.session)?.docs.get(&spot.path)?;
                host::code_doc_preview(doc, range)
            }
            Surface::Review | Surface::Narrow => {
                let sr = self.kernel.slots.get(&crate::review::REVIEW).sessions.get(&spot.session)?;
                let diffs = if spot.surface == Surface::Review {
                    &sr.diffs
                } else {
                    sr.narrow.diff(&spot.path)?
                };
                host::diff_doc_preview(diffs, &spot.path, range)
            }
        }
    }

    fn showing_surface(&self, server: &ServerKey, sid: &str, path: &str) -> Option<Surface> {
        if !self.is_active_comment_server(server) {
            return None;
        }
        if self
            .active_file_tab()
            .is_some_and(|(session, p)| session == sid && p.as_deref() == Some(path))
        {
            return Some(Surface::Files);
        }
        let sr = self.kernel.slots.get(&crate::review::REVIEW).sessions.get(sid)?;
        if self.narrow() {
            return sr.narrow.is_open(path).then_some(Surface::Narrow);
        }
        (self.is_review_active() && sr.active_path.as_deref() == Some(path))
            .then_some(Surface::Review)
    }

    fn scroll_to_lines(&mut self, spot: &Spot, range: Range, tx: &mut Tx) {
        if !self.spot_on_active_server(spot) {
            return;
        }
        match spot.surface {
            Surface::Files => {
                if let Some(d) = self
                    .kernel
                    .slots
                    .get_mut(&crate::files::FILES)
                    .sessions
                    .get_mut(&spot.session)
                    .and_then(|w| w.docs.get_mut(&spot.path))
                {
                    host::scroll_code_doc(d, &spot.session, &spot.path, range, tx);
                }
            }
            Surface::Review => {
                if let Some(sr) = self.kernel.slots.get_mut(&crate::review::REVIEW).sessions.get_mut(&spot.session) {
                    host::scroll_diff_doc(&mut sr.diffs, &spot.path, range, tx);
                }
            }
            Surface::Narrow => {}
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
        view::popup_menu_button::<App>(trigger, anchor, menu, on_pick)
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
    fn is_active_comment_server(&self, server: &ServerKey) -> bool {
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
            .register_slot(&LINE_COMMENTS);
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("overlay.quote_editor")
                .with_render(crate::overlays::layer::FLOATING_CHROME, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    crate::quote::editor::view(s, p, cx).into_iter().collect()
                }),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("overlay.quote_toolbar")
                .with_render(crate::overlays::layer::FLOATING_CHROME, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    crate::quote::toolbar(s, p, cx).into_iter().collect()
                })
                .above("overlay.quote_editor"),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("overlay.line_comment_toolbar")
                .with_render(crate::overlays::layer::FLOATING_CHROME, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    selection::toolbar(s, p, cx).into_iter().collect()
                })
                .above("overlay.quote_toolbar"),
        );
        builder.register_escape_layer(
            EscapeLayer::<App>::new(
                "escape.quote",
                crate::overlays::escape_band::CHROME,
                |s| s.kernel.slots.get(&crate::quote::QUOTE).offered(),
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
                |s| matches!(s.kernel.slots.get(&LINE_COMMENTS).selection, selection::State::Settling { .. } | selection::State::Shown(_)),
                |s, _, tx| {
                    selection::dispatch(s, selection::Event::Clear, tx);
                },
            )
            .after("escape.peek"),
        );
        builder.add_setup("annotations.waker", |s, w| {
            crate::quote::setup(s, w.clone());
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
