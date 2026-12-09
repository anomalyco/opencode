use opencode_kit::client::PathAttachment;
use opencode_kit::model::Attachment;
use rune::{KeyEvent, TextEdit, Transition};
pub use session_view::composer::ComposerHost;

use super::narrow::{self, Agent};
use super::*;
use opencode_i18n::t;

pub(super) mod touch;

// ---------------------------------------------------------------------------------------------
// Composer and status bar

/// Precomputed untracked inputs for `composer-dock`, shared with the enclosing `session` page
/// region so global edge-slot updates (4 Hz `window.bottom` / `window.right`) reuse the whole
/// session subtree without double-hashing `composer_surfaces_version`.
pub(super) fn composer_dock_hash(
    s: &App,
    p: &Pal,
    composer_surfaces_ver: u64,
    pill_tip_ver: u64,
    known_session_ver: Option<(&str, u64)>,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let (session_ver, is_child) = match &*s.route {
        Route::Session { id, .. } => (
            Some(known_session_ver.filter(|(k, _)| *k == id).map_or_else(
                || crate::plugin_host::services::session_version(s, id),
                |(_, v)| v,
            )),
            s.session(id).is_some_and(|i| i.parent.is_some()),
        ),
        _ => (None, false),
    };
    // Native desktop never uses the touch composer dock (`packages/app/src/composer/editor/editor.tsx:121-124`).
    let touch = cfg!(target_arch = "wasm32") && session_view::style::touch_controls();
    let touch_server_ver = touch.then(|| (crate::servers::runtime::version(), crate::servers::health::version()));
    let inputs = (
        (p.theme, p.generation, p.dark),
        opencode_i18n::locale().id(),
        session_view::style::dock_w().to_bits(),
        (touch, session_view::style::hover_none(), touch_server_ver),
        (s.narrow(), s.layout.narrow.sm()),
        session_view::scroller::device_scale().to_bits(),
        crate::keymap::overrides::version(),
        crate::speech::listening(s),
        composer_surfaces_ver,
        (pill_tip_ver, crate::plugin_host::services::composer_state::ghost_version(s)),
        (session_ver, is_child),
        rune::Tracked::untracked(&s.composer),
    );
    let mut h = std::hash::DefaultHasher::new();
    inputs.hash(&mut h);
    h.finish()
}

pub(super) fn composer_dock(s: &App, p: &Pal) -> El {
    let hash = composer_dock_hash(
        s,
        p,
        crate::plugin_host::composer_surfaces_version(s),
        crate::plugin_host::ui::tooltip::slot_version_any(s, &["pill:"]),
        None,
    );
    composer_dock_with(s, p, hash)
}

pub(super) fn composer_dock_with(s: &App, p: &Pal, inputs: impl std::hash::Hash) -> El {
    rune::region_with("composer-dock", inputs, || {
        // Child/subagent sessions hide the prompt composer, queue, and free-limit panel, showing
        // only any active question/permission dock (mb-2) above the quiet `SubagentBar`
        // (`packages/app/src/session/composer/session-composer-region.tsx:41,68-111`).
        if let Route::Session { id, .. } = &*s.route
            && s.session(id).is_some_and(|i| i.parent.is_some())
        {
            let dock = session_view::composer::request_dock(s, p).map(|el| el.mb(8.0));
            let status = crate::subagents::reply::status_line(s, p, id);
            return col()
                .key("composer-dock")
                .w_full()
                .center()
                .px(crate::view::DOCK_SIDE)
                .pb(crate::view::DOCK_SIDE)
                .children(dock)
                .children(status);
        }
        // A session whose folder is gone shows its card in the composer's place, and nothing
        // over it (`region.tsx`: `above` hides while `missing()`).
        let missing = crate::location_missing::replaces_composer(s);
        let queue = match &*s.route {
            Route::Session { id, .. } => {
                (!missing).then(|| col().key("queue-room").w_full().items_center().child(crate::queue::panel(s, p, id, s.busy(id))))
            }
            _ => None,
        };
        let body = if missing {
            crate::location_missing::panel(s, p)
        } else if crate::free_limit::replaces_composer(s) {
            crate::free_limit::panel(s, p)
        } else {
            composer(s, p)
        };
        col()
            .key("composer-dock")
            .w_full()
            .center()
            .px(crate::view::DOCK_SIDE)
            .pb(crate::view::DOCK_SIDE)
            .children(queue)
            .child(body)
    })
}

/// The composer. A timeline image dragged onto it attaches, as a file from Finder does; the page
/// takes every other drop (`dropzone`).
pub(super) fn composer(s: &App, p: &Pal) -> El {
    session_view::composer::composer(s, p)
        .on_drop_files(crate::dropzone::drop)
        .accepts_files(session_view::images::drag::is_own)
        .on_drop_hover(crate::dropzone::hover)
}

/// The composer, keyed `{scope}-composer` when `scope` isn't empty (copies on one stage).
pub(crate) fn composer_in(s: &App, p: &Pal, scope: &str) -> El {
    session_view::composer::composer_in(s, p, scope)
}

fn composer_attachment_pairs(app: &App) -> Vec<(String, String)> {
    app.composer_ext
        .attach
        .files
        .iter()
        .map(|f| (opencode_kit::prompt::inline_attachment_key(f), f.name.clone()))
        .chain(app.composer_ext.attach.paths.iter().map(|p| (opencode_kit::prompt::path_attachment_key(&p.path), p.name.clone())))
        .collect()
}

impl session_view::dock::DockHost for App {
    fn dock(&self) -> &session_view::dock::Dock {
        self.kernel.slots.get(&crate::question::QUESTION)
    }
    fn dock_mut(&mut self) -> &mut session_view::dock::Dock {
        self.kernel.slots.get_mut(&crate::question::QUESTION)
    }
    fn dock_pending(&self, id: &str) -> Vec<opencode_kit::model::Pending> {
        self.pending_for(id).into_iter().cloned().collect()
    }
    fn dock_parent(&self, id: &str) -> Option<String> {
        self.session(id).and_then(|i| i.parent.as_deref().map(str::to_owned))
    }
    fn dock_session_label(&self, id: &str) -> Option<String> {
        let info = self.session(id)?;
        let title = info.title.trim();
        if !title.is_empty() {
            return Some(title.to_owned());
        }
        let agent = info.agent.trim();
        (!agent.is_empty()).then(|| opencode_kit::model::capitalize(agent))
    }
    fn dock_auto_accept(&self) -> bool {
        self.settings.auto_accept
    }
    fn dock_question_composer(&self) -> bool {
        // On by default in every build (`settings/model.tsx`, `opencode#68047`).
        self.settings.question_composer()
    }
    fn dock_question_submit(&self) -> session_view::dock::question::SubmitKey {
        match self.settings.question_submit {
            crate::settings::QuestionSubmitKey::Enter => session_view::dock::question::SubmitKey::Enter,
            crate::settings::QuestionSubmitKey::ModEnter => session_view::dock::question::SubmitKey::ModEnter,
        }
    }
    fn dock_reply_permission(&mut self, id: &str, decision: &str) {
        self.reply_permission(id, decision);
    }
    fn dock_submit_form(&mut self, id: &str) {
        self.submit_form(id);
    }
    fn dock_dismiss_form(&mut self, id: &str) {
        self.dismiss_form(id);
    }
    fn dock_save_secret(&mut self, req: session_view::dock::secret::SaveRequest, _tx: &mut Tx) {
        self.save_secret_form(req);
    }
    fn dock_waiting(&self, id: &str) -> bool {
        self.pending.iter().any(|p| p.id() == id)
    }
    fn dock_busy(&self, id: &str) -> bool {
        self.kernel.slots.get(&crate::permission::PERMISSION_SENT).busy(id)
    }
    fn dock_refocus(&self) -> bool {
        self.subagent_page().is_none()
    }
    fn dock_shortcut(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        self.shortcut(ev, tx)
    }
}

impl ComposerHost for App {
    fn composer_docked_actions(&self) -> bool { touch::mounted(self) }
    fn composer_active_option(&self) -> Option<String> {
        // When the commands popover's own search input is active, that combobox carries `active_descendant`
        // (`suggestionsOpen` in `packages/app/src/composer/editor/editor.tsx:121-122`, `opencode#67958`).
        if self.kernel.slots.get(&crate::suggestions::SUGGEST).search.focused {
            return None;
        }
        self.mention_active()
            .map(|k| format!("mention-{k}"))
            .or_else(|| self.directory_active().map(|id| format!("directory-{id}")))
            .or_else(|| self.slash_active().map(|id| format!("command-{id}")))
    }
    fn composer_edit(&self) -> &TextEdit {
        rune::Tracked::untracked(&self.composer)
    }
    fn composer_edit_mut(&mut self) -> &mut TextEdit {
        &mut self.composer
    }
    fn composer_busy(&self) -> bool {
        matches!(&*self.route, Route::Session { id, .. } if self.busy(id))
    }
    fn composer_send(&mut self, tx: &mut Tx) {
        self.send(tx);
    }
    fn composer_send_in_place(&mut self, tx: &mut Tx) {
        self.submit_mode(crate::send::SubmitMode::InPlace, tx);
    }
    fn composer_shift_held(&self) -> bool {
        *self.kernel.slots.get(&crate::attachments::SHIFT_HELD)
    }
    fn composer_alt_held(&self) -> bool {
        *self.kernel.slots.get(&crate::attachments::ALT_HELD)
    }
    fn composer_active_attachment(&self) -> Option<String> {
        crate::mentions::active(self).and_then(|id| id.strip_prefix("attachment:").map(str::to_owned))
    }
    fn composer_mention_attachment(&mut self, key: &str, tx: &mut Tx) {
        let pairs = composer_attachment_pairs(self);
        let labels = crate::mentions::attachment_mention_labels(&pairs, &self.composer);
        let Some(label) = labels.get(key) else { return };
        let range = crate::mentions::query(self)
            .and_then(|q| crate::mentions::active_mention_range(&self.composer, &q));
        crate::mentions::insert_attachment_mention(&mut self.composer, key, label, range);
        self.suggest(crate::suggestions::machine::Event::Close, tx);
        self.suggest_edited();
        self.composer.focused = true;
        tx.instant();
    }
    fn composer_stop(&mut self, tx: &mut Tx) {
        crate::stop::press(self, tx);
    }
    fn composer_attachments(&self) -> &[Attachment] {
        &self.composer_ext.attach.files
    }
    fn composer_remove_attachment(&mut self, id: &str) {
        let removed_keys: Vec<String> = self
            .composer_ext
            .attach
            .files
            .iter()
            .filter(|f| crate::attachments::identity(f) == id)
            .map(opencode_kit::prompt::inline_attachment_key)
            .collect();
        self.composer_ext.attach.files.retain(|f| crate::attachments::identity(f) != id);
        for key in removed_keys {
            crate::mentions::demote_attachment_pills(&mut self.composer, &key);
        }
        self.kernel.slots.get_mut(&crate::mentions::MENTIONS).invalidate_cache();
        self.suggest_edited();
    }
    fn composer_paste_attachment(&mut self, a: Attachment) -> bool {
        let is_image = a.mime.starts_with("image/");
        let should_mention = is_image && !self.composer_shell_mode();
        let existing_key = self
            .composer_ext
            .attach
            .files
            .iter()
            .find(|f| f.bytes == a.bytes && f.media == a.media)
            .map(opencode_kit::prompt::inline_attachment_key);
        let att_key = if let Some(key) = existing_key {
            if !should_mention {
                crate::status_toast::say(self, t!("prompt.toast.attachmentDuplicate.title"), "");
            }
            Some(key)
        } else {
            let key = opencode_kit::prompt::inline_attachment_key(&a);
            self.composer_ext.attach.files.push(a);
            Some(key)
        };
        if should_mention
            && let Some(key) = att_key
        {
            let pairs = composer_attachment_pairs(self);
            let labels = crate::mentions::attachment_mention_labels(&pairs, &self.composer);
            if let Some(label) = labels.get(&key) {
                crate::mentions::insert_attachment_mention(&mut self.composer, &key, label, None);
            }
        }
        self.kernel.slots.get_mut(&crate::mentions::MENTIONS).invalidate_cache();
        self.suggest_edited();
        true
    }
    fn composer_paste_files(&mut self, files: &[std::path::PathBuf]) -> bool {
        let normal = !self.composer_shell_mode();
        for path in files {
            let before_inline = self.composer_ext.attach.files.len();
            let before_paths = self.composer_ext.attach.paths.len();
            let is_image_ext = crate::attachments::native_mime(path).is_some_and(|m| m.starts_with("image/"));
            let path_str = path.to_string_lossy().into_owned();
            let normalized: std::path::PathBuf = path.components().collect();
            let norm_str = normalized.to_string_lossy();
            let existing_dir = self
                .composer_ext
                .attach
                .paths
                .iter()
                .any(|p| (p.path == path_str || p.path == norm_str.as_ref()) && p.mime == opencode_kit::prompt::DIRECTORY_MIME);
            let existing_image_path_key = self
                .composer_ext
                .attach
                .paths
                .iter()
                .find(|p| p.path == path_str && p.mime.starts_with("image/"))
                .map(|p| opencode_kit::prompt::path_attachment_key(&p.path));
            self.attach_path(path);
            let added_image_key = if self.composer_ext.attach.files.len() > before_inline {
                self.composer_ext
                    .attach
                    .files
                    .last()
                    .filter(|f| f.mime.starts_with("image/"))
                    .map(opencode_kit::prompt::inline_attachment_key)
            } else if self.composer_ext.attach.paths.len() > before_paths {
                self.composer_ext
                    .attach
                    .paths
                    .last()
                    .filter(|p| p.mime.starts_with("image/"))
                    .map(|p| opencode_kit::prompt::path_attachment_key(&p.path))
            } else if is_image_ext && !existing_dir {
                existing_image_path_key.or_else(|| {
                    let name = crate::attachments::name_of(path);
                    self.composer_ext
                        .attach
                        .files
                        .iter()
                        .find(|f| f.name == name && f.mime.starts_with("image/"))
                        .map(opencode_kit::prompt::inline_attachment_key)
                })
            } else {
                None
            };
            if normal
                && let Some(key) = added_image_key
            {
                let pairs = composer_attachment_pairs(self);
                let labels = crate::mentions::attachment_mention_labels(&pairs, &self.composer);
                if let Some(label) = labels.get(&key) {
                    crate::mentions::insert_attachment_mention(&mut self.composer, &key, label, None);
                }
            }
        }
        self.kernel.slots.get_mut(&crate::mentions::MENTIONS).invalidate_cache();
        true
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn composer_request_paste(&mut self, tx: &mut Tx) {
        crate::type_to_compose::request_paste_menu(self, tx);
    }
    fn composer_pick_attachment(&mut self, tx: &mut Tx) {
        self.pick_attachment(tx);
    }
    fn composer_path_attachments(&self) -> &[PathAttachment] {
        &self.composer_ext.attach.paths
    }
    fn composer_remove_path_attachment(&mut self, path: &str) {
        self.composer_ext.attach.paths.retain(|f| f.path != path);
        crate::mentions::demote_attachment_pills(&mut self.composer, &opencode_kit::prompt::path_attachment_key(path));
        self.kernel.slots.get_mut(&crate::mentions::MENTIONS).invalidate_cache();
        self.suggest_edited();
    }
    fn composer_uploading(&self) -> Vec<(String, String, u32)> {
        self.composer_ext.attach.uploads.list().iter().map(|u| (u.id.clone(), u.name.clone(), u.percent())).collect()
    }
    fn composer_cancel_upload(&mut self, id: &str) {
        self.cancel_upload(id);
    }
    fn composer_quote_chips(&self, p: &Pal) -> Vec<El> {
        crate::quote_cards::chips(self, p).into_iter().chain(crate::add_selection::chips(self, p)).collect()
    }
    fn composer_secret_chips(&self, p: &Pal) -> Vec<El> {
        crate::session::composer::secrets::chips(self, p)
    }
    fn composer_secret_editor(&self, p: &Pal) -> Option<El> {
        crate::session::composer::secrets::bar_view(self, p)
    }
    fn composer_has_extra_payload(&self) -> bool {
        self.kernel.slots.get(&crate::quote::QUOTE).any()
    }
    /// Desktop's (`composer/model.ts:113-120`): a shell example, a follow-up while the session
    /// works or has prompts queued, else the question.
    fn composer_placeholder(&self) -> String {
        let queued = matches!(&*self.route, Route::Session { id, .. } if self.inbox_for(id).is_some_and(|i| i.queued().next().is_some()));
        if self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell() {
            t!("prompt.placeholder.shell", example = "git status")
        } else if self.composer_busy() || queued {
            t!("ui.promptInput.placeholder.followUp", slash = "/", at = "@")
        } else {
            t!("ui.promptInput.placeholder.normal", slash = "/", at = "@")
        }
    }
    fn composer_ghost_text(&self) -> Option<(&str, &str)> {
        crate::plugin_host::services::composer_state::active_ghost_text(self)
    }
    fn composer_shell_mode(&self) -> bool {
        self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell()
    }
    fn composer_spellcheck(&self) -> bool {
        self.settings.spellcheck
    }
    fn composer_dictating(&self) -> bool {
        crate::dictation::is_active(self)
    }
    /// A session's composer sits on its docks (`region.tsx` passes `borderUnderlay`); the
    /// new-session page's doesn't.
    fn composer_border_underlay(&self) -> bool {
        matches!(*self.route, Route::Session { .. })
    }
    fn composer_editing(&self) -> bool {
        self.queue_editing().is_some()
    }
    fn composer_face(&self, p: &Pal) -> Option<Vec<El>> {
        session_view::dock::face(self, p)
    }
    fn composer_face_transition(&self) -> Transition {
        crate::question::face_transition(self)
    }
    fn composer_face_bare(&self) -> bool {
        session_view::dock::bare(self)
    }
    fn composer_toolbar_items(&self, p: &Pal, scope: &str, queues: bool) -> Vec<El> {
        if scope.is_empty() && self.composer_docked_actions() {
            return session_view::pickers::view::triggers(self, p);
        }
        toolbar_items(self, p, scope, queues)
    }
    fn composer_below_toolbar(&self, p: &Pal) -> Option<El> {
        crate::dictation::status(self, p)
    }
    fn composer_held_height(&self) -> Option<f32> {
        self.kernel.slots.get(&crate::suggestions::SUGGEST).state.held_height()
    }
    fn composer_on_change(&mut self, tx: &mut Tx) {
        tx.follow_edge();
        crate::dictation::dismiss_error(self);
        crate::plugin_host::services::composer_state::on_composer_edit(self);
        crate::tab_hints::cancel(self, tx);
        if self.composer_typed() {
            // The + button and the pickers fade out over 200 ms (`editor.tsx:178-182`).
            tx.animated();
            return;
        }
        crate::quote::typed(self, tx);
        self.suggest_input(tx);
    }
    fn composer_set_hovered(&mut self, hovered: bool) {
        if self.composer_ext.pickers.composer_hovered != hovered {
            self.composer_ext.pickers.composer_hovered = hovered;
        }
    }
    fn composer_on_pill_secondary(&mut self, id: &str, press: rune::PointerPress, tx: &mut Tx) -> bool {
        let Some(sid) = id.strip_prefix("session:") else { return false };
        if !crate::mentions::wire::session_id_ok(sid) {
            return false;
        }
        crate::mentions::refs::open_session_chip_menu(self, sid, press, tx);
        true
    }
    fn composer_on_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        crate::tab_hints::key_down(self, ev, tx);
        // editor.tsx:343, 387-395: on touch, Return writes a line and Mod+Return submits (never stops).
        if ev.key == Key::Enter && self.composer_docked_actions() && !self.composer.is_composing() {
            if ev.mods.cmd || ev.mods.ctrl {
                if !tx.key_repeat() { self.send(tx); }
            } else {
                self.composer.insert("\n");
                self.composer_on_change(tx);
            }
            return true;
        }
        // A plugin's popover or dialog over the page takes Escape though the composer has the
        // keys (session details opens without taking focus), and the new-session page's location
        // keys work from its composer, as Desktop matches command keys on the document.
        if crate::popup::key(self, ev, tx)
            || crate::plugin_host::popover_key(self, ev, tx)
            || crate::plugin_host::dialog_key(self, ev, tx)
            || self.fork_key(ev, tx)
            || self.jump_key(ev, tx)
            || self.suggest_key(ev, tx)
            || self.add_key(ev, tx)
            || self.draft_location_key(ev, tx)
            || crate::knobs::open_key(self, ev, tx)
            || crate::subagents::reply::esc(self, ev, tx)
            || self.queue_edit_key(ev, tx)
            || crate::stop::key(self, ev, tx)
        {
            return true;
        }
        if ev.key == Key::Escape && !self.route_busy() && crate::status_toast::key(self, ev, tx) {
            return true;
        }
        // A recording takes Escape before the page's layers: it throws the dictation away.
        if ev.key == Key::Escape && crate::dictation::is_active(self) && crate::dictation::key(self, ev, tx) {
            return true;
        }
        // Escape closes the topmost layer and the caret stays put: a contenteditable keeps focus
        // on Escape, so Desktop's composer never drops the keys that follow.
        if ev.key == Key::Escape {
            crate::escape::key(self, ev, tx);
            return true;
        }
        if crate::keys::global(self, ev, tx) {
            return true;
        }
        // The prompt keeps ⌘Z and ⇧⌘Z while it has typing to undo or redo; past that they reach
        // the archives, as they would with nothing focused.
        if let Some(redo) = crate::undo::undo_chord(ev) {
            let (undos, redos) = self.composer.history_len();
            if (if redo { redos } else { undos }) == 0 && !self.composer.is_composing() && crate::undo::key(self, ev, tx) {
                return true;
            }
        }
        if crate::keymap::Bind::SubmitFirst.matches_tx(ev, tx) {
            if !tx.key_repeat() {
                self.submit_mode(crate::send::SubmitMode::QueueFirst, tx);
            }
            return true;
        }
        if crate::keymap::Bind::SubmitInPlace.matches_tx(ev, tx) {
            if !tx.key_repeat() {
                self.submit_mode(crate::send::SubmitMode::InPlace, tx);
            }
            return true;
        }
        if crate::keymap::Bind::SubmitAlternate.matches_tx(ev, tx) {
            if !tx.key_repeat() {
                self.submit_mode(crate::send::SubmitMode::Alternate, tx);
            }
            return true;
        }
        if self.shortcut(ev, tx) || self.picker_key(ev, tx) || self.history_key(ev, tx) {
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if crate::type_to_compose::is_paste_key(ev) {
            crate::type_to_compose::request_paste_focused(self, tx);
            return true;
        }
        false
    }
}

/// The items before `submit` in the bar under the editor. In a narrow window its pickers fold, a
/// step at a time (`narrow::Toolbar`), so Send never clips (p263).
fn toolbar_items(s: &App, p: &Pal, scope: &str, queues: bool) -> Vec<El> {
    let selected = s.selection();
    let model = selected.model;
    let effort = if model::is_default_effort(&model.variant) {
        t!("common.default").into()
    } else {
        model::effort_label(&model.variant)
    };
    let agent = s.picker_show_agent().then(|| model::capitalize(&selected.agent));
    let presets = s.picker_model_presets();
    let model_name = s.composer_ext.pickers.model_name(&model);
    let provider = s.composer_ext.pickers.provider_label(&model);
    let model_w = if presets {
        session_view::pickers::presets::view::trigger_label_w(s, |w| narrow::text_w(w, UI))
    } else {
        session_view::pickers::view::model_label_w(&s.diag.knobs, &model, provider.as_deref(), &model_name, |w| narrow::text_w(w, UI))
    };
    let mic = crate::dictation::toolbar(s, p);
    let dictating = crate::dictation::is_active(s);
    let default_effort = model.variant.is_empty() || model.variant == "default";
    let badge = (!presets).then(|| session_view::pickers::view::model_trigger_badge(s, &model.key())).flatten();
    let badge_text = badge.as_ref().map(|(l, _)| l.as_str());
    let fold_with = |effort: Option<&str>| folds(s, scope, agent.as_deref(), model_w, badge_text, effort, mic.is_some(), dictating);
    let fold = fold_with((!presets && s.has_effort()).then_some(effort.as_str()).filter(|_| !default_effort));
    let effort_shows = !presets && s.has_effort() && fold.effort && (!default_effort || fold_with(Some(effort.as_str())) == fold);
    let agent = agent.and_then(|name| match fold.agent {
        Agent::Name => Some(picker_trigger(s, p, Kind::Agent, &name, p.muted, fold.chevrons)),
        Agent::Icon => Some(agent_icon(s, p, &name)),
        Agent::Gone => None,
    });
    let hidden = |el: El| crate::add_menu::shell_hidden(s, el);
    let mut out = vec![crate::add_menu::trigger(s, p)];
    out.extend(agent.map(hidden));
    if presets {
        out.push(hidden(session_view::pickers::presets::view::trigger(s, p, fold.chevrons).shrink().min_w(0.0)));
    } else {
        out.push(hidden(session_view::pickers::view::model_trigger(s, p, &model, provider.as_deref(), &model_name, badge.as_ref().map(|(l, d)| (l.as_str(), *d)), fold.chevrons).shrink().min_w(0.0)));
        if effort_shows {
            out.push(hidden(session_view::pickers::view::effort_trigger(s, p, &model.variant, fold.chevrons)));
        }
        if let Some(sp) = session_view::pickers::view::speed_trigger(s, p, fold.chevrons) {
            out.push(hidden(sp));
        }
    }
    // Shell mode has no other delivery, and its Exit stands where that hint would.
    let actions = if s.kernel.slots.get(&crate::add_menu::ADD_MENU).shell() {
        Some(crate::add_menu::exit_shell_button(p, s.layout.narrow.sm()))
    } else {
        // An open queued prompt's other delivery steers it, whether or not a turn runs
        // (`editor.tsx:1430-1440`).
        let editing = s.queue_editing().is_some() && session_view::composer::ready(s);
        let steer = editing || s.settings.follow_up == crate::settings::FollowUp::Queue;
        let has_queue = !editing
            && matches!(&*s.route, Route::Session { id, .. } if !crate::queue::rows(s, id).is_empty());
        (queues || editing)
            .then(|| crate::queue::alternate_hint_for_room::<App>(p, "room", s.layout.narrow.sm(), steer, has_queue))
            .flatten()
    };
    out.push(spacer().key("room").h(28.0).min_w(0.0).justify_end().center_y().children(actions));
    // Shell mode keeps only Exit beside Send (`editor.tsx:491-528`), unless a dictation runs.
    // It goes and comes back at once, so Exit never lands over it; while it shows, it rides the
    // composer's edge as Send does (an instant-changes slot would jump to where it lands).
    out.extend(mic.filter(|_| (fold.mic && !s.kernel.slots.get(&crate::add_menu::ADD_MENU).shell()) || dictating).map(|m| m.transition(rune::Transition::none())));
    out
}

/// How far the toolbar folds to fit the width the composer had at the last layout.
#[allow(clippy::too_many_arguments)]
fn folds(
    s: &App,
    scope: &str,
    agent: Option<&str>,
    // The model's label's `[no_chevron, chevron]` widths (`model_label_w`).
    model_w: [f32; 2],
    badge: Option<&str>,
    effort: Option<&str>,
    mic: bool,
    dictating: bool,
) -> narrow::Toolbar {
    // Pre-measure every toolbar label once so building the 7-entry fold table is pure arithmetic.
    let shell_w = s.kernel.slots.get(&crate::add_menu::ADD_MENU).shell().then(|| {
        // Exit and its keys (from 640 wide), 6 in and 6 apart, and 10 before Send.
        let keys = if s.layout.narrow.sm() { 6.0 + narrow::text_w(t!("common.key.esc"), UI_SMALL) + 8.0 } else { 0.0 };
        narrow::text_w(t!("ui.promptInput.exitShell"), UI_MED) + keys + 12.0 + 10.0
    });
    let agent_w = agent.map(|name| narrow::text_w(name, UI));
    let badge_w = badge.map_or(0.0, |b| 4.0 + 8.0 + narrow::text_w(b, session_view::pickers::view::TRIGGER_BADGE));
    let model_w = model_w.map(|w| w + badge_w);
    let effort_w = effort.map(|e| narrow::text_w(e, UI));
    let picker_chevrons = session_view::pickers::view::caret_for(&s.diag.knobs, Kind::Model, true).takes_room();
    // A ghost button: 11 in, then the chevron 4 after the label and 7 from the end, or 11.
    let chip = |text_w: f32, chevron: bool| 11.0 + text_w + if chevron { 27.0 } else { 11.0 };
    let need = |k: usize| {
        let t = narrow::Toolbar::after(k);
        let picker_chev = t.chevrons && picker_chevrons;
        // The add button and its 2 pt margin, the room, and Send.
        let (mut sum, mut count) = (30.0 + 0.0 + 28.0_f32, 3usize);
        let mut push = |w: f32| {
            sum += w;
            count += 1;
        };
        if let Some(w) = shell_w {
            push(w);
        }
        if mic && (t.mic || dictating) {
            push(28.0);
        }
        match (agent_w, t.agent) {
            (Some(w), Agent::Name) => push(chip(w, picker_chev)),
            (Some(_), Agent::Icon) => push(28.0),
            _ => {}
        }
        let whole = chip(model_w[usize::from(picker_chev)], picker_chev);
        push(if t.model_whole { whole } else { whole.min(narrow::MODEL_FLOOR) });
        if let Some(w) = effort_w.filter(|_| t.effort) {
            push(chip(w, picker_chev));
        }
        sum + 2.0 * (count - 1) as f32
    };
    // Compare against the 7 fold thresholds inside `layout_with` so continuous pane-resize drags
    // return an unchanged step `0..=6` instead of a raw width, avoiding per-pixel `composer-dock`
    // invalidations and extra Rune layout-convergence view passes (`PASSES = 2`).
    let needs: [f32; narrow::Toolbar::FOLDS + 1] = std::array::from_fn(need);
    let step = rune::memo::layout_with(&super::header::scoped(scope, "composer"), move |r| {
        narrow::steps(Some(r[2] - 16.0), narrow::Toolbar::FOLDS, |k| needs[k])
    })
    .unwrap_or(0);
    narrow::Toolbar::after(step)
}

fn agent_icon(s: &App, p: &Pal, name: &str) -> El {
    session_view::pickers::view::agent_icon(s, p, name)
}

pub(super) fn picker_trigger(s: &App, p: &Pal, kind: Kind, label: &str, color: Color, chevron: bool) -> El {
    session_view::pickers::view::trigger(s, p, kind, label, color, chevron)
}

pub(super) fn status_bar(s: &App, p: &Pal, info: Option<&SessionInfo>) -> El {
    let dir = info.map_or(String::new(), |i| s.tilde(crate::servers::runtime::active(s), &i.directory));
    let live = s.live();
    row()
        .key("status")
        .h(28.0)
        .px(16.0)
        .gap(12.0)
        .center_y()
        .child(icon(&ic::FOLDER, 14.0).color(p.icon_faint))
        .child(text(dir).font(UI_SMALL).color(p.faint).truncate_fade())
        .child(spacer())
        .child(el().size(6.0, 6.0).radius(3.0).fill(if live { p.success } else { p.icon_faint }))
        .child(text((*s.diag.status).clone()).font(UI_SMALL).color(p.faint))
}

mod badge_scenes {
    use std::collections::HashMap;
    use serde_json::json;
    use crate::App;
    use crate::pickers::PickerHost as _;

    fn seed(s: &mut App, free: bool, left: Option<f64>) {
        crate::scenes::open_scene(s);
        s.finish_stream();
        let cost = if free { 0.0 } else { 5.0 };
        let id = if free { "big-pickle" } else { "claude-opus-5" };
        let name = if free { "Big Pickle" } else { "Claude Opus 5" };
        let key = format!("opencode:{id}");
        s.composer_ext.pickers.load_providers(&json!([{ "id": "opencode", "name": "OpenCode" }]));
        s.composer_ext.pickers.load_models(&json!([
            { "id": id, "providerID": "opencode", "name": name, "cost": [{ "input": cost }], "limit": { "context": 200000 } }
        ]));
        s.open_picker(crate::pickers::Kind::Model);
        s.choose_picker(&key);
        if let Some(left) = left {
            let label = opencode_i18n::t!("usage.budget.left", amount = opencode_i18n::usd(left, 2));
            let mut badges = HashMap::new();
            badges.insert(key, (label, left <= 0.0, Some(left)));
            s.plugins.set_model_badges("scene", 0, badges);
        } else {
            s.plugins.clear_model_badges("scene", None);
        }
    }

    rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
        ("composer-badge-free", |s| seed(s, true, None)),
        ("composer-badge-low", |s| seed(s, false, Some(2.5))),
        ("composer-badge-out", |s| seed(s, false, Some(0.5))),
    ]);
}
