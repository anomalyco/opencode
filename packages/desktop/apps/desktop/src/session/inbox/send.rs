use opencode_kit::client::{Prompt, Write};
use opencode_kit::model::{Delivery, Message, Transcript};
use rune::{TextEdit, Tx};

use crate::pickers::PickerHost as _;
use crate::{App, Route, Source, attachments};

/// How the user asked to submit the composer (`editor.tsx:388-394`, `#63109`, `#63111`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubmitMode {
    #[default]
    Default,
    /// `Mod+Enter` or the alternate-delivery toolbar hint: flips Steer/Queue, or steers the first
    /// queued prompt immediately when the normal-mode composer is empty (`#63111`).
    Alternate,
    /// `Alt+Enter`: queues the prompt at the front of the queue while the session is busy, without
    /// steering, regardless of the follow-up preference (`#63109`).
    QueueFirst,
    /// `Ctrl+Enter` on macOS (`Alt+Shift+Enter` elsewhere), or `Shift+Click` on Send: submits
    /// with default delivery without scrolling a scrolled-up timeline back to the bottom.
    InPlace,
}

// A final transcript can come from the editor too (mixed text or no preview).
// Keep the kind of submission separate from the element it leaves from.
#[derive(Clone, Copy)]
pub(crate) enum PromptOrigin<'a> {
    Editor,
    // The editor may have moved while the session opened or choices loaded.
    Deferred,
    Dictation(Option<&'a str>),
    Comment(Option<&'a str>),
}

impl<'a> PromptOrigin<'a> {
    fn launch_from(self) -> Option<&'a str> {
        match self {
            Self::Editor | Self::Deferred => None,
            Self::Dictation(key) | Self::Comment(key) => key,
        }
    }
}

impl App {
    fn launch_queue_ink(&mut self, session: &str, id: &str, from: &str, tx: &mut Tx) {
        if let Some((ink, landed)) = crate::queue::view::enqueue_target(self, session, id, tx) {
            session_view::composer::launch_queued(from, ink, landed, tx);
        }
    }

    /// Pending attachments belong to the draft before they become files or paths.
    pub(crate) fn composer_draft_is_empty(&self) -> bool {
        let attach = &self.composer_ext.attach;
        let server = crate::servers::runtime::active(self);
        let draft = crate::restore::draft_key_ref(&self.route);
        self.composer.text.trim().is_empty()
            && !attach.any()
            && !self.kernel.slots.get(&crate::quote::QUOTE).any()
            && !attach.has_pending_reads_for(server, draft)
            && !attach.has_pending_uploads_for(server, draft)
            && !attachments::has_pending_for_composer(self)
            && !self.has_pending_draft_blobs()
    }

    pub fn send(&mut self, tx: &mut Tx) {
        self.submit_mode(SubmitMode::Default, tx);
    }

    /// Sends the composer's prompt. While the session is busy it follows the follow-up preference,
    /// or the opposite delivery when `alternate` (`⌘⏎`); see `queue.rs`.
    pub fn submit(&mut self, alternate: bool, tx: &mut Tx) {
        self.submit_mode(if alternate { SubmitMode::Alternate } else { SubmitMode::Default }, tx);
    }

    /// Sends the composer's prompt with explicit [`SubmitMode`] (`Default`, `Alternate`, or
    /// `QueueFirst`).
    pub fn submit_mode(&mut self, mode: SubmitMode, tx: &mut Tx) {
        self.submit_mode_from(mode, PromptOrigin::Editor, tx);
    }

    pub(crate) fn submit_mode_from(&mut self, mode: SubmitMode, origin: PromptOrigin<'_>, tx: &mut Tx) {
        // Finish before capturing a draft or confirming a queue edit. Dictation
        // resumes here with the original delivery mode and optional preview.
        if matches!(origin, PromptOrigin::Editor | PromptOrigin::Deferred)
            && crate::dictation::submit_mode(self, mode, tx) { return; }
        if crate::location_missing::replaces_composer(self) {
            return;
        }
        let alternate = mode == SubmitMode::Alternate;
        if !self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell() && attachments::stage_incompatible_audio(self) {
            crate::status_toast::say(self, opencode_i18n::t!("rune.send.uploading.title"), opencode_i18n::t!("rune.send.uploading.description"));
            return;
        }
        let confirming_queue = matches!(
            &*self.route,
            Route::Session { id, .. }
                if crate::queue::QueueHost::queue_ops(self)
                    .get(id)
                    .is_some_and(|q| !q.undoing() && q.editing().is_some())
        );
        if confirming_queue || !self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell() {
            let active_server = crate::servers::runtime::active(self);
            let active_draft = crate::restore::draft_key_ref(&self.route);
            let pending_reads = self
                .composer_ext
                .attach
                .has_pending_reads_for(active_server, active_draft);
            let pending_uploads = self
                .composer_ext
                .attach
                .has_pending_uploads_for(active_server, active_draft);
            if pending_reads || self.has_pending_draft_blobs() || attachments::has_pending_for_composer(self) {
                crate::status_toast::say(
                    self,
                    opencode_i18n::t!("rune.send.loadingAttachments.title"),
                    opencode_i18n::t!("rune.send.loadingAttachments.description"),
                );
                return;
            }
            if pending_uploads {
                crate::status_toast::say(
                    self,
                    opencode_i18n::t!("rune.send.uploading.title"),
                    opencode_i18n::t!("rune.send.uploading.description"),
                );
                return;
            }
        }
        // An undo of a queued prompt holds the submit; a queued prompt open in the composer goes
        // back to the queue (Return / Alt+Return) or steers (Mod+Return) instead of a new send
        // (`composer/model.ts:540-560`).
        if let Route::Session { id, .. } = (*self.route).clone()
            && let Some(q) = crate::queue::QueueHost::queue_ops(self).get(&id)
        {
            if q.undoing() {
                return;
            }
            if q.editing().is_some() {
                let from = origin.launch_from().map_or_else(|| self.composer_launch_from(&self.composer.text), str::to_owned);
                match self.confirm_queue_edit(alternate) {
                    crate::queue::ConfirmedEdit::Steered { id: steered } => {
                        let stay_in_place =
                            mode == SubmitMode::InPlace || !self.settings.scroll_to_bottom_on_submit;
                        if stay_in_place {
                            session_view::composer::land_in_place(self, &id, &steered, &from, tx);
                        } else {
                            session_view::composer::land(self, &id, &steered, &from, tx);
                        }
                    }
                    other => {
                        if session_view::TimelineHost::smooth_timeline(self)
                            && !session_view::TimelineHost::reduced_motion(self)
                        {
                            tx.animated();
                            tx.motion(opencode_ui::roll::SLIDE);
                            tx.follow_edge();
                            if let crate::queue::ConfirmedEdit::Queued { id: prompt } = other {
                                self.launch_queue_ink(&id, &prompt, &from, tx);
                            }
                        } else {
                            tx.instant();
                        }
                    }
                }
                return;
            }
        }
        // With no draft to send, Mod+Enter in a normal-mode composer promotes and steers the next
        // queued prompt immediately (`composer/model.ts:562-568`, `#63111`). Plain Enter, Alt+Enter,
        // parked sessions, and shell mode leave the queue alone.
        if mode == SubmitMode::Alternate
            && !self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell()
            && self.composer_draft_is_empty()
            && self.composer_ext.attach.context.is_empty()
        {
            if self.opening.is_none()
                && !self.dock_shown()
                && let Route::Session { id, .. } = (*self.route).clone()
                && self.busy(&id)
            {
                // The row `steer_first` will steer, from the key it shows under: none while a change
                // is on its way or the first row is pending, so no flight launches for nothing.
                if let Some(first) = crate::queue::first_steerable(self, &id) {
                    let from = crate::queue::row_key(crate::queue::QueueHost::queue_ops(self).get(&id), &first);
                    crate::queue::launch_row_steer(self, &id, &from, &first.id, &first.steer_target_key(), tx);
                } else {
                    tx.instant();
                }
                self.steer_first_queued(&id);
            }
            return;
        }
        let typed = !self.composer.text.is_empty();
        rune::marks::mark("send.submit");
        self.record_sent(|s| s.send_prompt(mode, origin, tx));
        rune::marks::mark("send.handled");
        // A narrow window lets go of the composer once it sends (`submit.ts:436`).
        if self.narrow() && typed && self.composer.text.is_empty() {
            self.composer.focused = false;
        }
    }

    fn send_prompt(&mut self, mode: SubmitMode, origin: PromptOrigin<'_>, tx: &mut Tx) {
        let clear_draft = !matches!(origin, PromptOrigin::Comment(_));
        let alternate = mode == SubmitMode::Alternate;
        // Held, not dropped, while the session still opens (`submit.rs`).
        if clear_draft && self.hold_submit(mode) { return; }
        crate::free_limit::on_send(self);
        if self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell() {
            if clear_draft {
                self.flush_pending_draft();
            }
            return self.submit_shell(alternate, tx);
        }
        let prev_key = crate::restore::draft_key(&self.route);
        if clear_draft {
            let active_server = crate::servers::runtime::active(self);
            if self
                .composer_ext
                .attach
                .has_pending_reads_for(active_server, prev_key.as_deref())
                || attachments::has_pending_for_composer(self)
            {
                crate::status_toast::say(
                    self,
                    opencode_i18n::t!("rune.send.loadingAttachments.title"),
                    opencode_i18n::t!("rune.send.loadingAttachments.description"),
                );
                return;
            }
            if self
                .composer_ext
                .attach
                .has_pending_uploads_for(active_server, prev_key.as_deref())
            {
                crate::status_toast::say(
                    self,
                    opencode_i18n::t!("rune.send.uploading.title"),
                    opencode_i18n::t!("rune.send.uploading.description"),
                );
                return;
            }
        }
        if matches!(mode, SubmitMode::Default | SubmitMode::InPlace) && self.retry_restored() {
            if session_view::TimelineHost::smooth_timeline(self)
                && !session_view::TimelineHost::reduced_motion(self)
            {
                tx.animated();
                tx.motion(opencode_ui::roll::SLIDE);
                if mode != SubmitMode::InPlace && self.settings.scroll_to_bottom_on_submit {
                    tx.follow_edge();
                }
            } else {
                tx.instant();
            }
            return;
        }
        if clear_draft
            && (self.has_pending_draft_blobs()
                || prev_key.as_deref().is_some_and(|k| self.retry_unhydrated_draft_blobs(k, true)))
        {
            crate::status_toast::say(
                self,
                opencode_i18n::t!("rune.send.loadingAttachments.title"),
                opencode_i18n::t!("rune.send.loadingAttachments.description"),
            );
            return;
        }
        let wire = self.mention_wire();
        if wire.text.is_empty() && !self.composer_ext.attach.any() && !self.kernel.slots.get(&crate::quote::QUOTE).any() {
            return;
        }
        if self.composer_ext.attach.has_pending_uploads_for(
            crate::servers::runtime::active(self),
            prev_key.as_deref(),
        ) {
            crate::status_toast::say(self, opencode_i18n::t!("rune.send.uploading.title"), opencode_i18n::t!("rune.send.uploading.description"));
            return;
        }
        self.suggest(crate::suggestions::machine::Event::Close, tx);
        let trimmed = wire.text.trim();
        let has_slash_args = trimmed.contains(char::is_whitespace);
        let is_cd = matches!(trimmed.split_whitespace().next(), Some("/cd"));
        if self.run_slash_with_mode(&wire.text, mode, tx) {
            if has_slash_args && !is_cd && self.composer.text.is_empty() {
                if session_view::TimelineHost::smooth_timeline(self)
                    && !session_view::TimelineHost::reduced_motion(self)
                {
                    tx.animated();
                    tx.motion(opencode_ui::roll::SLIDE);
                    tx.follow_edge();
                } else {
                    tx.instant();
                }
            }
            return;
        }
        let sub_mode = match mode { SubmitMode::Default => "default", SubmitMode::Alternate => "alternate", SubmitMode::InPlace => "in-place", SubmitMode::QueueFirst => "queue-first" };
        let sub_sid = self.active_session_id().map(str::to_owned);
        let sub_dir = self.composer_directory();
        let command = self.slash_command(&wire.text);
        // Match official `packages/app/src/composer/submit.ts`: block live non-slash, non-shell
        // prompts when no available model is selected so the composer stays intact and no empty
        // session starts.
        if command.is_none() && matches!(*self.source, Source::Live { .. }) && self.fixture_run.stage.is_none() {
            if matches!(*self.route, Route::Draft(_)) && !self.draft_dir().is_empty() {
                use crate::connect::picker_reads::{DraftChoices, ensure_active};
                use crate::connect::{ConnectHost, PickerList};
                // A deliberate send can recover a failed cold read. A held send only
                // re-enters here once both lists are ready, never on another failure.
                ensure_active(self, &[PickerList::Models, PickerList::Agents], true, tx);
                match self.picker_reads().draft_choices(self.draft_dir()) {
                    DraftChoices::Ready => {}
                    DraftChoices::Loading if clear_draft => return self.hold_for_catalog(mode, tx),
                    DraftChoices::Unavailable => return crate::submit::choices_failed(self),
                    DraftChoices::Loading => {
                        crate::status_toast::say(self, opencode_i18n::t!("common.loading"), opencode_i18n::t!("provider.connect.console.modelsLoading"));
                        return;
                    }
                }
            }
            let resolved = self.picked_choice().1.unwrap_or_else(|| self.selection().model);
            let loaded = self.composer_ext.pickers.models_loaded();
            if resolved.id.is_empty() || (loaded && !self.composer_ext.pickers.is_model_available(&resolved)) {
                crate::status_toast::say(
                    self,
                    opencode_i18n::t!("prompt.toast.modelAgentRequired.title"),
                    opencode_i18n::t!("prompt.toast.modelAgentRequired.description"),
                );
                return;
            }
        }
        // Flush any debounced draft before taking path/context attachments out of the composer
        // so submit hand-off (`hand_off_doc`) journals the complete draft (text + attachments +
        // paths + context + quotes) if the process crashes before the outbox row commits.
        if clear_draft {
            self.flush_pending_draft();
        }
        // Commands take no quotes or selection context; they wait in the composer for the next prompt.
        // Path attachments stay in `attach.paths` until `send_command` moves them into `PendingExec`.
        let mut refs = if command.is_none() { std::mem::take(&mut self.composer_ext.attach.paths) } else { Vec::new() };
        for r in &mut refs {
            r.mentions = wire
                .attachment_mentions
                .get(&opencode_kit::prompt::path_attachment_key(&r.path))
                .cloned()
                .unwrap_or_default();
        }
        let mut quotes = if command.is_none() { self.kernel.slots.get(&crate::quote::QUOTE).quotes() } else { Vec::new() };
        // A file comment attaches its lines (`request.ts:186-207`), before the file context.
        // Comments touching removed diff lines omit the file attachment on all targets (the
        // prompt text carries the path and side, and the working-tree file lacks removed lines
        // and may be large or deleted). Whole-file comments omit `?start=&end=` and skip missing
        // local files.
        let directory = self.composer_directory();
        #[cfg(not(target_arch = "wasm32"))]
        let local = matches!(&*self.source, Source::Live { server, .. } if server.is_local());
        // Reference comments carry `@configAlias/rel` keys: their attached context reads the file
        // from that reference root's path, not the session directory.
        let read_targets: Vec<Option<(String, String)>> = quotes
            .iter()
            .filter_map(|c| c.file())
            .map(|f| crate::line_comments::annotation_read_target(self, &directory, &f.path))
            .collect();
        let commented = quotes
            .iter()
            .filter_map(|c| c.file())
            .zip(read_targets)
            .filter_map(|(f, target)| {
                if f.touches_deletions() {
                    return None;
                }
                let (read_dir, read_path) = target?;
                match f.lines {
                    Some((a, b)) => Some(crate::mentions::context_input(&read_dir, &read_path, a, b)),
                    None => {
                        #[cfg(not(target_arch = "wasm32"))]
                        if local && !std::path::Path::new(&opencode_kit::path::absolute(&read_dir, &read_path)).is_file() {
                            return None;
                        }
                        Some(crate::mentions::whole_file_input(&read_dir, &read_path))
                    }
                }
            });
        let saved_context = if command.is_none() { self.composer_ext.attach.context.clone() } else { Vec::new() };
        let context: Vec<_> = if command.is_none() { commented.chain(crate::add_selection::take(self)).collect() } else { Vec::new() };
        let mut text = match &command {
            Some((_, args)) => args.clone(),
            None => opencode_kit::quote::model_text(&attachments::path_lines(&wire.text, &refs), &quotes),
        };
        let app_ctx = if command.is_none() && clear_draft { crate::surfaces::mcp_apps::take_for_prompt(self, &mut text, &mut quotes) } else { Default::default() };
        // Direct sends from a floating/inline comment field launch from that field; otherwise a
        // prompt of only composer quote chips leaves from its first chip, and any other from `"prompt"`.
        let from = origin.launch_from().map_or_else(|| self.composer_launch_from(&wire.display), str::to_owned);
        let (agent, model) = self.picked_choice();
        let command_paths = if command.is_some() {
            opencode_kit::prompt::path_attachment_inputs(
                &directory,
                &self.composer_ext.attach.paths,
                &wire.attachment_mentions,
            )
        } else {
            Vec::new()
        };
        // The server's user message takes this id, so it replaces the local copy below.
        let prompt = Prompt {
            id: Some(opencode_kit::client::message_id()),
            text: text.clone(),
            files: wire
                .files
                .into_iter()
                .chain(context)
                .chain(command_paths)
                .chain(opencode_kit::prompt::attachment_inputs_with_mentions(
                    &self.composer_ext.attach.files,
                    &wire.attachment_mentions,
                ))
                .collect(),
            agents: wire.agents,
            skills: wire.skills,
            display_text: Some(wire.display.clone()),
            catalog_mentions: wire.catalog_mentions,
            delivery: None,
            attachments: refs,
            command: command.map(|(name, _)| name),
            comments: quotes,
            agent,
            model,
        };
        if prompt.command.is_some() {
            // `send_command` moves `attach.files` and `attach.paths` into `PendingExec` on send so
            // they never leak into the next prompt and restore cleanly if the command fails.
            return self.send_command(prompt, alternate, tx);
        }
        let quotes = prompt.comments.clone();
        let stay_in_place = mode == SubmitMode::InPlace || !self.settings.scroll_to_bottom_on_submit;
        if let Route::Session { id, .. } = (*self.route).clone()
            && (self.busy(&id) || self.steers_waiting(&id))
        {
            let local = prompt.id.clone().unwrap_or_default();
            let was_busy = self.busy(&id);
            // Alt+Enter always queues first while busy (`#63109`); Enter does what Settings ›
            // Follow-up behavior says and ⌘⏎ the other; with no run to queue behind, both send
            // as a steer does.
            let queue_first = mode == SubmitMode::QueueFirst && was_busy;
            let queue = queue_first || ((alternate != (self.settings.follow_up == crate::settings::FollowUp::Queue)) && was_busy);
            if !queue {
                self.note_pick(&local, &prompt);
            }
            self.echo_mentions(&local);
            opencode_kit::mention::set_user_path_attachments(&local, prompt.attachments.clone());
            let queue_card = if queue && wire.display.trim().is_empty() && prompt.comments.is_empty() {
                self.composer_ext.attach.files.iter().find(|f| !f.is_image())
                    .map(|f| (opencode_kit::prompt::inline_attachment_key(f), f.name.clone(), false))
                    .or_else(|| prompt.attachments.first().map(|f| (
                        opencode_kit::prompt::path_attachment_key(&f.path),
                        f.name.clone(),
                        f.mime == opencode_kit::prompt::DIRECTORY_MIME,
                    )))
            } else {
                None
            };
            // Check the actual request before admission moves it into the inbox.
            let typed = matches!(origin, PromptOrigin::Editor) && from == "prompt" && self.session_executing(&id)
                && prompt.files.is_empty() && prompt.attachments.is_empty()
                && prompt.comments.is_empty()
                && prompt.agents.is_empty() && prompt.skills.is_empty() && wire.display == text;
            let admitted = self.admit_with(&id, prompt, if queue { Delivery::Queue } else { Delivery::Steer }, queue_first);
            if admitted {
                if !app_ctx.is_empty() { opencode_kit::model::set_user_comments(&local, quotes); }
                if !queue && !was_busy {
                    self.note_idle_send(&id, &local, false);
                }
                if clear_draft {
                    self.cancel_pending_draft_blobs(&id);
                }
                #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                if !saved_context.is_empty() { crate::queue::split::attach_pending_context(self, &local, saved_context); }
                crate::plugin_host::composer_submitted(self, Some(id.clone()), sub_dir.clone(), sub_mode);
            } else {
                if !saved_context.is_empty() { self.composer_ext.attach.context.extend(saved_context); }
                crate::surfaces::mcp_apps::restore_for_prompt(self, app_ctx);
            }
            if queue {
                // Sent in place, the reader stays where they are.
                if session_view::TimelineHost::smooth_timeline(self)
                    && !session_view::TimelineHost::reduced_motion(self)
                {
                    tx.animated();
                    if !stay_in_place {
                        tx.follow_edge();
                    }
                    tx.motion(opencode_ui::roll::SLIDE);
                    if let Some((file, name, folder)) = queue_card {
                        // The empty editor has no outgoing text. Carry the file surface
                        // out of its scroll clip into the localized queue summary instead.
                        if admitted && crate::queue::QueueHost::tray_flights(self, &id) {
                            crate::queue::transfer::enqueue_card(self, &id, &local, &file, move |p| {
                                session_view::composer::attachments::file_caption(p, &name, folder)
                            }, tx);
                        }
                    } else if admitted {
                        self.launch_queue_ink(&id, &local, &from, tx);
                    }
                } else {
                    tx.instant();
                }
            } else if stay_in_place {
                session_view::composer::land_in_place(self, &id, &local, &from, tx);
            } else if admitted && typed {
                session_view::composer::land_steer(self, &id, &local, &text, tx);
            } else {
                session_view::composer::land(self, &id, &local, &from, tx);
            }
            return;
        }
        // From the new-session page, the session shows at once under an id chosen here.
        let starting = matches!(*self.route, Route::Draft(_));
        let id = match (*self.route).clone() {
            Route::Session { id, .. } => id,
            Route::Draft(_) => opencode_kit::client::session_id(),
            _ => {
                crate::status_toast::say(self, opencode_i18n::t!("rune.composer.openSession"), "");
                return;
            }
        };
        // The local copy shows the files it names by path as cards, as the server's will.
        let refs = prompt.attachments.clone();
        let local = match &*self.source {
            Source::Live { .. } => {
                let local = prompt.id.clone().unwrap_or_default();
                // It runs now, so the server applies its switch before it has the prompt.
                self.note_pick(&local, &prompt);
                let sent = crate::send_failed::Sent::new(&id, &local, crate::prompt_history::Entry::of(&self.composer), self.composer_ext.attach.files.clone(), prompt.attachments.clone(), false).with_prompt(&prompt);
                let staged = self.session(&id).is_some_and(opencode_kit::model::SessionInfo::has_revert);
                let journal = matches!(*self.source, Source::Live {allow_send:true,..}) && self.fixture_run.stage.is_none();
                if starting && journal {
                    // The start runs its phases and hands the prompt to the outbox (`new_session`).
                    let paths=sent.paths.clone();
                    if !self.begin_start(&id, sent, prompt, tx) {
                        self.composer_ext.attach.paths.extend(paths);
                        self.composer_ext.attach.context.extend(saved_context);
                        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                        crate::queue::split::seal_replay_start(self, !matches!(origin, PromptOrigin::Comment(_)));
                        return;
                    }
                } else {
                    let w = if starting {
                        self.start_write(id.clone(), prompt)
                    } else if staged {
                        Write::SendFromRevert { session: id.clone(), prompt }
                    } else {
                        self.send_write(&id, prompt)
                    };
                    if journal {
                        let paths=sent.paths.clone();
                        rune::marks::mark("send.enqueue");
                        if !self.enqueue_prompt(sent,w) {self.composer_ext.attach.paths.extend(paths);self.composer_ext.attach.context.extend(saved_context);crate::surfaces::mcp_apps::restore_for_prompt(self, app_ctx);return;}
                        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                        if !saved_context.is_empty() { crate::queue::split::attach_pending_context(self, &local, saved_context); }
                        rune::marks::mark("send.enqueued");
                    } else {
                        if !self.write(w) {self.composer_ext.attach.paths.extend(sent.paths);self.composer_ext.attach.context.extend(saved_context);crate::surfaces::mcp_apps::restore_for_prompt(self, app_ctx);return;}
                        self.unsent.note(sent);
                        self.composer_ext.attach.echoes.push((id.clone(), local.clone(), text.clone()));
                    }
                    if starting {
                        self.start(&id, tx);
                    }
                }
                if staged {
                    self.commit_staged_revert(&id);
                }
                local
            }
            Source::Fixture => {
                if starting {
                    self.start(&id, tx);
                }
                self.commit_staged_revert(&id);
                let selection = self.selection();
                let send_no = {
                    let slot = self.kernel.slots.get_mut(&crate::app::FIXTURE_SENDS);
                    *slot += 1;
                    *slot
                };
                let reply = format!("msg_zzzzreply{send_no:04}");
                let at = *self.clock;
                self.serve_choice(&id, &prompt, at);
                for e in self.fixture_run.fixture["reply"].as_array().cloned().unwrap_or_default() {
                    let mut d = e["data"].clone();
                    d["sessionID"] = id.clone().into();
                    d["assistantMessageID"] = reply.clone().into();
                    if let Some(call) = d["id"].as_str() {
                        d["id"] = format!("{call}-{send_no:04}").into();
                    }
                    if e["type"] == "session.step.started" {
                        d["agent"] = selection.agent.clone().into();
                        d["model"] = serde_json::json!({"id": selection.model.id, "providerID": selection.model.provider, "variant": selection.model.variant});
                    }
                    self.schedule(at + e["t"].as_f64().unwrap_or(0.0), e["type"].as_str().unwrap_or(""), d);
                }
                let sent = format!("msg_zzzzsent{send_no:04}");
                // A server admits every prompt to its inbox as a steer, then delivers it once
                // the run takes it up, as a live one does.
                let item = serde_json::json!({ "type": "user", "delivery": "steer", "payload": { "text": text, "metadata": { "displayText": wire.display, "catalogMentions": prompt.catalog_mentions } } });
                self.schedule(at + 0.05, "session.inbox.enqueued", serde_json::json!({ "sessionID": id, "inboxID": sent, "item": item }));
                self.schedule(at + 0.7, "session.inbox.delivered", serde_json::json!({ "sessionID": id, "inboxID": sent }));
                self.wake_at_playback();
                sent
            }
        };
        crate::plugin_host::composer_submitted(self, sub_sid.or_else(|| Some(id.clone())), sub_dir, sub_mode);
        // A prompt sent while a stop settles runs next, so its Working shows; keep a stop held for
        // an earlier prompt the server hasn't accepted yet, so it isn't discarded before it lands.
        self.note_idle_send(&id, &local, starting);
        opencode_kit::model::set_user_files(&local, std::mem::take(&mut self.composer_ext.attach.files));
        opencode_kit::mention::set_user_path_attachments(&local, refs);
        self.echo_wire_mentions(&local, wire.marks);
        opencode_kit::model::set_user_comments(&local, quotes);
        self.kernel.slots.get_mut(&crate::quote::QUOTE).take();
        // Like the TUI, sent comments go with the prompt (`submit.ts:413-417`).
        self.clear_line_comments(&id);
        {
            let t = self.transcripts.entry(id.clone()).or_insert_with(|| Transcript::new(id.clone(), vec![]));
            // As the server's copy will read, so a session mention's badge stays put when it lands.
            t.messages.push(Message::User { id: local.clone(), text: wire.text.into() });
        }
        if stay_in_place {
            session_view::composer::land_in_place(self, &id, &local, &from, tx);
        } else {
            session_view::composer::land(self, &id, &local, &from, tx);
        }
        if starting && !session_view::TimelineHost::smooth_timeline(self) {
            tx.settle();
        }
        self.composer.clear();
        if clear_draft {
            if let Some(prev) = prev_key.as_deref().filter(|p| *p != id) {
                self.cancel_pending_draft_blobs(prev);
                self.promote_draft_blobs(prev, &id);
            }
            self.cancel_pending_draft_blobs(&id);
        }
        crate::plugin_host::services::composer_state::on_composer_edit(self);
        rune::marks::mark("send.landed");
    }

    /// Desktop's `quote.send` (`composer/machine.ts` `quote`, `submit.ts:144-166`): a prompt of
    /// quote `key` alone, with its comment, in the delivery Return doesn't use.
    pub(crate) fn send_quote(&mut self, key: u64, launch_from: Option<&str>, tx: &mut Tx) -> Option<Option<String>> {
        self.send_comment(key, true, launch_from, tx)
    }

    /// Desktop's `comment.send` (`submit.ts:383-409`, `UP-137` `#65264`): sends one attached
    /// quote, browser note, or file/review line comment as its own prompt without disturbing the
    /// composer draft, other attachments, or other file/review line comments. Uses
    /// `SubmitMode::Alternate` when `alternate` is true (timeline/terminal quotes) and
    /// `SubmitMode::Default` when false (browser, file, review comments — Enter's delivery).
    pub(crate) fn send_comment(&mut self, key: u64, alternate: bool, launch_from: Option<&str>, tx: &mut Tx) -> Option<Option<String>> {
        let quote = self.kernel.slots.get(&crate::quote::QUOTE).items.iter().find(|q| q.key == key)?.clone();
        let before = self.newest_send(None);
        // What the composer holds steps aside while the comment goes on its own.
        let composer = std::mem::replace(&mut *self.composer, TextEdit::new(""));
        let saved_lc = self.active_session_id().map(str::to_owned).and_then(|sid| {
            let server = self.comment_server_for_session(&sid);
            let list = self
                .kernel
                .slots
                .get(&crate::line_comments::LINE_COMMENTS)
                .session_matching(&server, &sid, crate::servers::runtime::same_peer_key)?
                .list()
                .to_vec();
            Some((server, sid, list))
        });
        let q = self.kernel.slots.get_mut(&crate::quote::QUOTE);
        let others: Vec<_> = q.items.iter().filter(|q| q.key != key).cloned().collect();
        q.items = vec![quote.clone()];
        let comment = std::mem::take(&mut q.comment);
        let files = std::mem::take(&mut self.composer_ext.attach.files);
        let paths = std::mem::take(&mut self.composer_ext.attach.paths);
        let context = std::mem::take(&mut self.composer_ext.attach.context);
        let mode = if alternate { SubmitMode::Alternate } else { SubmitMode::Default };
        self.send_prompt(mode, PromptOrigin::Comment(launch_from), tx);
        if let Some((server, sid, list)) = saved_lc
            && let Some(session) = self
                .kernel
                .slots
                .get_mut(&crate::line_comments::LINE_COMMENTS)
                .session_mut_matching(&server, &sid, crate::servers::runtime::same_peer_key)
        {
            session.replace_list(list);
        }
        let q = self.kernel.slots.get_mut(&crate::quote::QUOTE);
        let went = q.items.is_empty();
        q.comment = comment;
        q.items = others;
        // In its place, until its send settles.
        let at = q.items.iter().position(|q| q.key > key).unwrap_or(q.items.len());
        q.items.insert(at, quote);
        *self.composer = composer;
        self.composer_ext.attach.files = files;
        self.composer_ext.attach.paths = paths;
        self.composer_ext.attach.context = context;
        went.then(|| self.newest_send(before.as_deref()))
    }

    fn composer_launch_from(&self, text: &str) -> String {
        match self.kernel.slots.get(&crate::quote::QUOTE).items.first() {
            Some(q) if text.trim().is_empty() => {
                format!("{}/card/title", crate::quote_cards::chip_key(q.key))
            }
            _ => "prompt".to_owned(),
        }
    }

    /// Tracks a live prompt submitted while idle (until promoted) and clears any stop, except one
    /// held for a prompt the server hasn't accepted yet. The server delivers an accepted one
    /// together with this prompt, so its held interrupt would stop this prompt too.
    fn note_idle_send(&mut self, id: &str, local: &str, starting: bool) {
        let (holding, resumes) = {
            let stops = rune::Tracked::untracked(&self.stops);
            let accepted = stops.held_prompt(id).is_some_and(|held| {
                rune::Tracked::untracked(&self.unsent).state(held) == Some(crate::send_failed::State::Accepted)
            });
            (stops.is_holding(id) && !accepted, accepted && stops.held_server_running(id))
        };
        if matches!(*self.source, Source::Live { .. })
            && self.fixture_run.stage.is_none()
            && !starting
            && !local.is_empty()
            && !holding
            && !rune::Tracked::untracked(&self.queue.starts).has(id)
            && !rune::Tracked::untracked(&self.running).contains(id)
        {
            let min_epoch = rune::Tracked::untracked(&self.stops).active_sync.current_epoch().wrapping_add(1);
            self.stops.record_idle_send(id, local, min_epoch);
        }
        if !holding && rune::Tracked::untracked(&self.stops).has(id) {
            self.stops.forget(id);
        }
        if resumes {
            self.running.insert(id.to_owned());
        }
    }

    /// Steers still wait after their run stopped: the server delivers them before any later
    /// prompt, so one sent now waits behind them rather than landing above them. A staged
    /// revert drops them, so a send from it goes straight in.
    pub(crate) fn steers_waiting(&self, id: &str) -> bool {
        !self.session(id).is_some_and(opencode_kit::model::SessionInfo::has_revert) && self.inbox_for(id).is_some_and(|i| i.steering().next().is_some())
    }

    /// Queues a write to the server; false (with a toast that says why) when this build can't write.
    pub fn write(&mut self, w: Write) -> bool {
        match self.offer(w) {
            Ok(sent) => sent,
            Err(Unsent::ReadOnly) => {
                crate::status_toast::fail(self, opencode_i18n::t!("rune.send.nothingSent"), opencode_i18n::t!("rune.jobs.readOnly"));
                false
            }
            Err(Unsent::NoWriter) => {
                crate::status_toast::fail(self, opencode_i18n::t!("rune.send.disconnected"), opencode_i18n::t!("rune.send.nothingSentSentence"));
                false
            }
        }
    }

    /// [`Self::write`] that says nothing itself when the write can't go, and hands back why: for
    /// a write whose own machine says so, once, in its own words.
    pub(crate) fn write_quiet(&mut self, w: Write) -> Result<bool, Unsent> {
        self.offer(w)
    }

    /// Hands `w` to the server's writer: whether it went, or why this window has none to hand it to.
    fn offer(&mut self, w: Write) -> Result<bool, Unsent> {
        if self.fixture_run.stage.is_some() {
            // A story's answers go nowhere; it acts as if they were sent.
            *self.diag.status = "Storybook: not sent".into();
            return Ok(true);
        }
        match &*self.source {
            Source::Live { allow_send: false, .. } => Err(Unsent::ReadOnly),
            Source::Live { writes: Some(tx), .. } => {
                // What a write asks the server for, the window has shown already: the server's
                // other windows draw it too.
                let sent = tx.send(w).is_ok();
                crate::windows::peer::touch(self);
                Ok(sent)
            }
            _ => Err(Unsent::NoWriter),
        }
    }
}

/// Why a write could not be handed to a server.
pub(crate) enum Unsent {
    /// The build may not send.
    ReadOnly,
    /// The window has no writer: no server, or one whose writer isn't attached yet.
    NoWriter,
}
