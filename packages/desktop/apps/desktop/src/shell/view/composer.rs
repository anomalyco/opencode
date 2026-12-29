use opencode_kit::client::PathAttachment;
use opencode_kit::model::Attachment;
use rune::{KeyEvent, TextEdit, Transition};
pub use session_view::composer::ComposerHost;

use super::*;
use opencode_i18n::t;

mod dock;
mod keys;
mod scroll;
mod toolbar;
pub(super) mod touch;

pub(crate) use dock::composer_dock;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) use dock::composer_in;
pub(crate) use dock::{COMPOSER_EDITOR_REGION, note_draft_title_rendered};
pub(crate) use scroll::{
    EDITOR_SCROLL, forget_editor_scroll, forget_editor_scroll_for, note_editor_scroll_commit,
    note_editor_scroll_narrow_flip, sync_editor_scroll,
};
pub(super) use dock::{
    composer, composer_chrome_stamp_hash, composer_dock_hash, composer_dock_with, composer_retained,
    composer_draft_body_hash, composer_launch_token, draft_title_hash, selected_model_badge,
};

thread_local! {
    /// Set while building a stamped composer body (`dock::composer` / `dock::composer_retained`)
    /// so `App`'s attachment-queue `ComposerHost` getters do not subscribe the enclosing
    /// `region_with` to the window-wide `queue_tracked()` cell, while every external caller
    /// (`ready`, `stopping`, `touch::bar`, and unstamped `composer_in`) stays tracked.
    static ATTACH_QUEUE_UNTRACKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[must_use]
struct AttachQueueUntrackedGuard(bool);

impl AttachQueueUntrackedGuard {
    #[inline]
    fn enter() -> Self {
        Self(ATTACH_QUEUE_UNTRACKED.replace(true))
    }
}

impl Drop for AttachQueueUntrackedGuard {
    #[inline]
    fn drop(&mut self) {
        ATTACH_QUEUE_UNTRACKED.set(self.0);
    }
}

#[inline]
fn attach_queue_untracked() -> bool {
    ATTACH_QUEUE_UNTRACKED.get()
}

#[inline]
fn attach_queue(app: &App) -> &crate::attachments::AttachQueue {
    let cell = app.composer_ext.attach.queue_tracked();
    if attach_queue_untracked() {
        rune::Tracked::untracked(cell)
    } else {
        std::ops::Deref::deref(cell)
    }
}

pub(super) fn composer_submit_flags(s: &App) -> (bool, bool) {
    let text = rune::Tracked::untracked(&s.composer).text.as_str();
    (text.is_empty(), text.trim().is_empty())
}

pub(super) fn multiline_fade_cell(s: &App, session: bool) -> Option<&std::cell::Cell<bool>> {
    let slot = s.kernel.slots.try_untracked(&dock::COMPOSER_EDITOR_REGION)?;
    Some(if session { &slot.last_multiline_fade } else { &slot.last_draft_multiline_fade })
}

pub(super) fn composer_body_submit_flags(s: &App, session: bool, outer: bool) -> Option<(bool, bool)> {
    let fade = !outer && multiline_fade_cell(s, session).is_some_and(std::cell::Cell::get);
    (outer || fade).then(|| composer_submit_flags(s))
}

pub(super) fn note_submit_rendered(s: &App) {
    let Some(slot) = s.kernel.slots.try_untracked(&dock::COMPOSER_EDITOR_REGION) else { return };
    let flags = Some(composer_submit_flags(s));
    match rune::Tracked::untracked(&s.route) {
        Route::Session { .. } => slot.last_submit_flags.set(flags),
        Route::Draft(_) => slot.last_draft_submit_flags.set(flags),
        _ => {}
    }
}

pub(super) fn record_session_chrome_stamp(s: &App, stamp: Option<u64>) {
    note_editor_scroll_commit(s);
    let Some(slot) = s.kernel.slots.try_untracked(&dock::COMPOSER_EDITOR_REGION) else { return };
    slot.last_chrome_stamp.set(stamp);
    if stamp.is_none() {
        slot.last_submit_flags.set(None);
        slot.last_multiline_fade.set(false);
    }
}

fn resolve_retained_change(
    s: &App,
    slot: &dock::ComposerEditorRegion,
) -> Option<(rune::RegionToken, Option<rune::RegionToken>, Option<rune::RegionToken>)> {
    let stamp = Some(dock::composer_chrome_stamp_hash(s));
    let next = composer_submit_flags(s);
    let shell = s.kernel.slots.untracked(&crate::add_menu::ADD_MENU).shell();
    let (editor, submit, prev, outer, fade, sidebar) = match rune::Tracked::untracked(&s.route) {
        Route::Session { id, .. } if slot.last_chrome_stamp.get() == stamp => (
            &slot.region, &slot.submit_region, slot.last_submit_flags.get()?,
            shell || s.busy(id) || queue_editing_for_session(s, id), slot.last_multiline_fade.get(), None,
        ),
        Route::Draft(_) if !super::draft::egg_live(s) && slot.last_draft_chrome_stamp.get() == stamp => {
            let sidebar = (sidebar_shows_draft_title(s)
                && slot.last_draft_title_hash.get() != Some(dock::draft_title_hash(s)))
                .then_some(&slot.sidebar_draft_region);
            (
                &slot.draft_region, &slot.draft_submit_region, slot.last_draft_submit_flags.get()?,
                shell, slot.last_draft_multiline_fade.get(), sidebar,
            )
        }
        _ => return None,
    };
    let submit_tok = if prev != next {
        if outer || (prev.0 != next.0 && fade) { return None; }
        Some(submit.mount_token()?)
    } else {
        None
    };
    let sidebar_tok = match sidebar { Some(r) => Some(r.mount_token()?), None => None };
    Some((editor.mount_token()?, submit_tok, sidebar_tok))
}

/// Inserts an inline `@<label>` mention for a pasted image attachment immediately after any
/// active selection instead of replacing it, so pasting an image (via keyboard or context menu)
/// preserves selected composer text.
fn insert_pasted_image_mention(s: &mut App, key: &str) {
    let pairs = composer_attachment_pairs(s);
    let labels = crate::mentions::attachment_mention_labels(&pairs, &s.composer);
    if let Some(label) = labels.get(key) {
        let at = s.composer.range().1.min(s.composer.text.len());
        crate::mentions::insert_attachment_mention(&mut s.composer, key, label, Some(at..at));
    }
}

/// Checks whether `id` is currently editing a queued prompt without reading `&*app.route`.
#[inline]
pub(super) fn queue_editing_for_session(app: &App, id: &str) -> bool {
    app.kernel
        .slots
        .get(&crate::queue::QUEUE_OPS)
        .for_server(app.checkout.active_untracked())
        .get(id)
        .and_then(|q| q.editing())
        .is_some()
}

// ---------------------------------------------------------------------------------------------
// Composer and status bar

fn sidebar_shows_draft_title(s: &App) -> bool {
    use crate::tabs::actions::NavSurface;
    s.shows_sidebar()
        && (*rune::Tracked::untracked(&s.sidebar_open) || s.peek_state().shown())
        && s.nav_surface() == NavSurface::Sessions
}

fn composer_on_change_guards(s: &App) -> (u64, u64, u64, u64, u64, u64, u64) {
    let slots = &s.kernel.slots;
    (
        dock::dictation_stamp(s),
        crate::plugin_host::services::composer_state::ghost_version(s),
        slots.version(&crate::tab_hints::TAB_HINTS),
        slots.version(&crate::add_menu::ADD_MENU),
        slots.version(&crate::quote::QUOTE),
        slots.version(&crate::suggestions::SUGGEST),
        rune::Tracked::version(s.composer_ext.attach.queue_tracked()),
    )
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
    fn visit_dock_pending(
        &self,
        id: &str,
        f: &mut dyn FnMut(&opencode_kit::model::Pending) -> std::ops::ControlFlow<()>,
    ) {
        // `pending_for` dereferences `Tracked<Vec<Pending>>` (so empty reads stay subscribed) and
        // yields borrowed `&Pending` without cloning entries.
        for p in self.pending_for(id) {
            if f(p).is_break() {
                break;
            }
        }
    }
    fn dock_pending_stamp(&self, id: &str) -> session_view::dock::DockPendingStamp {
        let pending = rune::Tracked::untracked(&self.pending);
        if pending.is_empty() {
            return session_view::dock::DockPendingStamp::Empty;
        }
        let auto_accept = self.auto_accepts(id);
        use std::hash::{Hash, Hasher};
        let mut h = rustc_hash::FxHasher::default();
        (
            rune::Tracked::id(&self.pending),
            rune::Tracked::version(&self.pending),
            crate::session_cost::sessions_lineage_version(self),
            auto_accept,
        )
            .hash(&mut h);
        let perm_sent = self
            .kernel
            .slots
            .try_untracked(&crate::permission::PERMISSION_SENT)
            .map(|s| s.for_server(self.checkout.active_untracked()));
        for p in pending {
            if let opencode_kit::model::Pending::Permission { id: pid, session, .. } = p {
                (session.as_str(), self.auto_accepts(session), perm_sent.is_some_and(|s| s.failed(pid))).hash(&mut h);
            }
        }
        session_view::dock::DockPendingStamp::NonEmpty(h.finish())
    }
    fn dock_parent(&self, id: &str) -> Option<String> {
        self.session_untracked(id).and_then(|i| i.parent.as_deref().map(str::to_owned))
    }
    fn dock_session_label(&self, id: &str) -> Option<String> {
        let info = self.session_untracked(id)?;
        let title = info.title.trim();
        if !title.is_empty() {
            return Some(title.to_owned());
        }
        let agent = info.agent.trim();
        (!agent.is_empty()).then(|| opencode_kit::model::capitalize(agent))
    }
    fn dock_auto_accept(&self, session: &str) -> bool {
        self.auto_accepts(session)
    }
    fn dock_permission_failed(&self, id: &str) -> bool {
        self.kernel
            .slots
            .get(&crate::permission::PERMISSION_SENT)
            .for_server(self.checkout.active_untracked())
            .failed(id)
    }
    fn dock_permission_menu(&self, id: &str, trigger: El) -> El {
        crate::permission::menu_button(self, id, trigger)
    }
    fn dock_automation_schedule(&self, trigger: &opencode_kit::model::AutomationTrigger) -> String {
        crate::automations::format::pending_trigger_label(trigger)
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
    fn dock_waiting(&self, id: &str) -> bool {
        self.pending.iter().any(|p| p.id() == id)
    }
    fn dock_busy(&self, id: &str) -> bool {
        self.kernel
            .slots
            .get(&crate::permission::PERMISSION_SENT)
            .for_server(self.checkout.active_untracked())
            .busy(id)
    }
    fn dock_refocus(&self) -> bool {
        self.subagent_page().is_none()
    }
    fn dock_dictation_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        // A pending sequence owns its next stroke even if that stroke is plain text.
        crate::keys::field_overlay_key(self, ev, tx)
            || crate::key_sequence::field_key(self, ev, tx)
            || crate::dictation::key(self, ev, tx)
    }
    fn dock_shortcut(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        self.shortcut_without_dictation(ev, tx)
    }
    fn dock_server(&self) -> Option<&str> {
        Some(self.checkout.active_untracked().as_str())
    }
}


fn composer_focus_flight_id(s: &App) -> Option<&str> {
    if !rune::Tracked::untracked(&s.settings).full_panel()
        || s.narrow()
        || s.settings_open()
        || !session_view::TimelineHost::smooth_timeline(s)
        || opencode_i18n::direction() == opencode_i18n::Direction::Rtl
    {
        return None;
    }
    let Route::Session { id, .. } = rune::Tracked::untracked(&s.route) else {
        return None;
    };
    let armed = s
        .kernel
        .slots
        .try_untracked(&crate::shell::focus_mode::FOCUS_MODE)
        .is_some_and(|st| (st.is_active() && s.side_open()) || st.tray.is_open());
    armed.then_some(id.as_str())
}

impl ComposerHost for App {
    fn composer_docked_actions(&self) -> bool { touch::mounted(self) }
    fn composer_flight_key(&self) -> Option<String> {
        composer_launch_token(self)
            .map(|draft| format!("draft-composer-launch:{draft}"))
            .or_else(|| composer_focus_flight_id(self).map(|id| format!("focus-composer-flight:{id}")))
    }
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
    fn composer_active_popup(&self) -> Option<&'static str> {
        let suggest = self.kernel.slots.get(&crate::suggestions::SUGGEST);
        if suggest.search.focused {
            return None;
        }
        if self.mention_query().is_some() {
            Some("mentions")
        } else if suggest.state.directory().is_some()
            && !crate::mentions::directory::paths(self).is_empty()
        {
            Some("directory")
        } else if suggest.state.commands().is_some() {
            Some("commands")
        } else {
            None
        }
    }
    fn composer_edit(&self) -> &TextEdit {
        rune::Tracked::untracked(&self.composer)
    }
    fn composer_edit_mut(&mut self) -> &mut TextEdit {
        &mut self.composer
    }
    fn composer_busy(&self) -> bool {
        matches!(rune::Tracked::untracked(&self.route), Route::Session { id, .. } if self.busy(id))
    }
    fn composer_send(&mut self, tx: &mut Tx) {
        self.send(tx);
        crate::shell::focus_mode::on_prompt_sent(self, tx);
    }
    fn composer_send_in_place(&mut self, tx: &mut Tx) {
        self.submit_mode(crate::send::SubmitMode::InPlace, tx);
        crate::shell::focus_mode::on_prompt_sent(self, tx);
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
        &attach_queue(self).files
    }
    fn composer_queue_card_key(&self, file: &str) -> Option<String> {
        Some(self.kernel.slots.untracked(&crate::queue::QUEUE_OPS).next_card_key(file))
    }
    fn composer_remove_attachment(&mut self, id: &str) {
        let files = &mut self.composer_ext.attach.files;
        if let Some(index) = files.iter().position(|f| crate::attachments::identity(f) == id) {
            let file = files.remove(index);
            crate::attachments::undo::remove(self, index, crate::attachments::undo::File::Inline(file));
        }
    }
    fn composer_accepts_images(&self) -> bool {
        !self.composer_ext.pickers.models_loaded() || self.attachment_input().image
    }
    fn composer_stage_pasted_image(
        &mut self,
        mime: &str,
        ext: &str,
        bytes: &[u8],
    ) -> Option<session_view::composer::attachments::PasteOutcome> {
        Some(self.stage_pasted_image(mime, ext, bytes))
    }
    fn composer_stage_pasted_text(
        &mut self,
        text: &str,
    ) -> Option<session_view::composer::attachments::PasteOutcome> {
        Some(self.stage_pasted_text(text))
    }
    fn composer_paste_rejected(&mut self, title: &str, description: &str) {
        crate::status_toast::fail(self, title, description);
    }
    fn composer_paste_attachment(&mut self, a: Attachment) -> bool {
        if !crate::dropzone::accepts_attachments(self) {
            return false;
        }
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
            insert_pasted_image_mention(self, &key);
        }
        self.kernel.slots.get_mut(&crate::mentions::MENTIONS).invalidate_cache();
        self.suggest_edited();
        true
    }
    fn composer_paste_files(&mut self, files: &[std::path::PathBuf]) -> bool {
        if !crate::dropzone::accepts_attachments(self) {
            return false;
        }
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
                insert_pasted_image_mention(self, &key);
            }
        }
        self.kernel.slots.get_mut(&crate::mentions::MENTIONS).invalidate_cache();
        true
    }
    #[cfg(target_arch = "wasm32")]
    fn composer_paste_web_files(&mut self, files: &[rune::WebFile]) -> bool {
        if files.is_empty() || !crate::dropzone::accepts_attachments(self) {
            return false;
        }
        crate::attachments::attach_web_files(self, files.to_vec());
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
        &attach_queue(self).paths
    }
    fn composer_remove_path_attachment(&mut self, path: &str) {
        let paths = &mut self.composer_ext.attach.paths;
        if let Some(index) = paths.iter().position(|f| f.path == path) {
            let file = paths.remove(index);
            crate::attachments::undo::remove(self, index, crate::attachments::undo::File::Path(file));
        }
    }
    fn composer_uploading(&self) -> Vec<(String, String, u32)> {
        let (server, route) = if attach_queue_untracked() {
            (self.checkout.active_untracked(), rune::Tracked::untracked(&self.route))
        } else {
            (crate::servers::runtime::active(self), &*self.route)
        };
        let draft = match route {
            Route::Session { id, .. } | Route::Draft(id) => Some(id.as_str()),
            Route::Home | Route::Automations => None,
        };
        attach_queue(self)
            .upload_cards_for(server, draft)
            .map(|u| (u.id.clone(), u.name.clone(), u.percent()))
            .collect()
    }
    fn composer_cancel_upload(&mut self, id: &str) {
        self.cancel_upload(id);
    }
    fn composer_quote_chips(&self, p: &Pal) -> Vec<El> {
        let mut chips = crate::quote_cards::chips(self, p);
        if !attach_queue(self).context.is_empty() {
            let _paused = attach_queue_untracked().then(rune::tracked::Paused::new);
            chips.extend(crate::add_selection::chips(self, p));
        }
        chips
    }
    fn composer_has_extra_payload(&self) -> bool {
        self.kernel.slots.get(&crate::quote::QUOTE).any()
    }
    /// Desktop's (`composer/model.ts:113-120`): a shell example, a follow-up while the session
    /// works or has prompts queued, else the question.
    fn composer_placeholder(&self) -> String {
        let queued = matches!(rune::Tracked::untracked(&self.route), Route::Session { id, .. } if self.inbox_for(id).is_some_and(|i| i.queued().next().is_some()));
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
        matches!(*rune::Tracked::untracked(&self.route), Route::Session { .. })
    }
    fn composer_editing(&self) -> bool {
        if attach_queue_untracked() {
            matches!(rune::Tracked::untracked(&self.route), Route::Session { id, .. } if queue_editing_for_session(self, id))
        } else {
            self.queue_editing().is_some()
        }
    }
    fn composer_face(&self, p: &Pal) -> Option<Vec<El>> {
        session_view::dock::face(self, p).or_else(|| crate::surfaces::mcp_apps::message_dock(self, p))
    }
    fn composer_face_transition(&self) -> Transition {
        crate::question::face_transition(self)
    }
    fn composer_face_bare(&self) -> bool {
        session_view::dock::bare(self)
    }
    fn composer_toolbar_items(&self, p: &Pal, scope: &str, queues: bool) -> Vec<El> {
        if scope.is_empty() && self.composer_docked_actions() {
            return opencode_pickers::view::triggers(self, p);
        }
        toolbar::items(self, p, scope, queues)
    }
    fn composer_toolbar_trailing(&self, p: &Pal, scope: &str) -> Vec<El> {
        if scope.is_empty() && self.composer_docked_actions() {
            return Vec::new();
        }
        toolbar::trailing(self, p, scope)
    }
    fn composer_before_editor(&self, p: &Pal) -> Option<El> {
        crate::surfaces::mcp_apps::composer_chips(self, p, crate::dictation::preview(self, p))
    }
    fn composer_editor_face(&self, p: &Pal) -> Option<El> {
        crate::dictation::takeover_editor(self, p)
    }
    fn composer_held_height(&self) -> Option<f32> {
        self.kernel.slots.get(&crate::suggestions::SUGGEST).state.held_height()
    }
    fn composer_on_change(&mut self, tx: &mut Tx) {
        if opencode_ui::style::touch_controls() && crate::popup::field_menu_open(self) {
            crate::popup::dismiss(self, tx);
        }
        // A commit can arrive before the sequence's focus poll ever sees the preedit.
        if tx.input_cause() == Some(rune::InputCause::ImeCommit) {
            crate::key_sequence::cancel(self, tx);
        }
        // Keep pinned timeline rows riding the composer edge on animated edits (typing line wraps,
        // `FallbackText::apply` paste, field-menu undo/redo/paste plain, touch Return, and `!`
        // shell mode); instant commits such as suggestion toggles ignore `follow_edge`.
        tx.follow_edge();
        let before = composer_on_change_guards(self);
        if let Some(cause @ (rune::InputCause::Undo | rune::InputCause::Redo)) = tx.input_cause() {
            crate::attachments::undo::sync(self, cause);
        }
        crate::dictation::dismiss_error(self);
        crate::plugin_host::services::composer_state::on_composer_edit(self);
        crate::tab_hints::cancel(self, tx);
        // Only `!` in normal mode without IME preedit transitions `ADD_MENU` to shell mode;
        // skip `composer_typed()` otherwise so plain typing never bumps `ADD_MENU`'s `Tracked`
        // version and preserves `composer-toolbar-items` cache hits.
        if !self.kernel.slots.untracked(&crate::add_menu::ADD_MENU).shell()
            && self.composer.text == "!"
            && self.composer.preedit().is_none()
            && self.composer_typed()
        {
            // The + button and the pickers fade out over 200 ms (`editor.tsx:178-182`).
            tx.animated();
            return;
        }
        crate::quote::typed(self, tx);
        self.suggest_input(tx);
        if !self.composer_docked_actions()
            && !self.settings_open()
            && composer_on_change_guards(self) == before
            && !self.kernel.slots.untracked(&crate::suggestions::SUGGEST).state.is_open()
            && let Some((editor, submit, sidebar)) = self
                .kernel
                .slots
                .try_untracked(&dock::COMPOSER_EDITOR_REGION)
                .and_then(|slot| resolve_retained_change(self, slot))
        {
            tx.retained_only(editor);
            if let Some(tok) = submit { tx.invalidate_region(tok); }
            if let Some(tok) = sidebar { tx.invalidate_region(tok); }
            self.arm_composer_draft_persist(tx);
            if crate::plugin_host::services::composer_state::has_composer_text_observers(self) {
                tx.request_poll();
            }
        }
    }
    fn composer_on_selection(&mut self, tx: &mut Tx) {
        if self.composer_docked_actions()
            || self.settings_open()
            || self.kernel.slots.untracked(&crate::suggestions::SUGGEST).state.is_open()
        {
            return;
        }
        let Some(slot) = self.kernel.slots.try_untracked(&dock::COMPOSER_EDITOR_REGION) else { return };
        let stamp = Some(dock::composer_chrome_stamp_hash(self));
        let token = match rune::Tracked::untracked(&self.route) {
            Route::Session { .. } if slot.last_chrome_stamp.get() == stamp => slot.region.mount_token(),
            Route::Draft(_) if !super::draft::egg_live(self) && slot.last_draft_chrome_stamp.get() == stamp => {
                slot.draft_region.mount_token()
            }
            _ => None,
        };
        if let Some(token) = token { tx.retained_only(token); }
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
        let perf_spans = crate::shell::perf::active_span_handle(self);
        crate::shell::perf::spans::record_opt(
            perf_spans.as_ref(),
            crate::shell::perf::spans::INPUT_ON_KEY,
            Some("composer.on_key"),
            || self.composer_on_key_inner(ev, tx),
        )
    }
}


pub(super) fn picker_trigger(s: &App, p: &Pal, kind: Kind, label: &str, color: Color, chevron: bool) -> El {
    opencode_pickers::view::trigger(s, p, kind, label, color, chevron)
}

pub(super) fn status_bar(s: &App, p: &Pal, info: Option<&SessionInfo>) -> El {
    let dir = info.map_or(String::new(), |i| s.tilde(crate::servers::runtime::active(s), &i.directory));
    let live = s.live();
    let connected = live && !crate::reconnect::down(s) && !crate::launch::offline(s);
    let conn_label = if connected { t!("dialog.provider.connected") } else { t!("rune.send.disconnected") };
    row()
        .key("status")
        .role("contentinfo")
        .h(28.0)
        .px(16.0)
        .gap(12.0)
        .center_y()
        .child(icon(&ic::FOLDER, 14.0).color(p.icon_faint))
        .child(text(dir).font(UI_SMALL).color(p.faint).truncate_fade())
        .child(spacer())
        .child(el().role("status").label_static(conn_label).size(6.0, 6.0).radius(3.0).fill(if live { p.success } else { p.icon_faint }))
        .child(text((*s.diag.status).clone()).font(UI_SMALL).color(p.faint))
}

#[cfg(not(target_arch = "wasm32"))]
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
