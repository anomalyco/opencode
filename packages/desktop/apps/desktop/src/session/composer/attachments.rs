//! Desktop host adapter for `opencode-feature-composer-input::attachments`
//! (`features/composer-input`) and kernel registration for `ComposerInputFeature`.
//!
//! On split `wasm32` builds, the `opencode-feature-composer-input` runtime for attachments,
//! dropzone rendering, slash commands, and suggestions (plus all four `dyn *Host` vtables)
//! sits behind `#[rune::split("composer_input")]` in [`split`].

pub(crate) mod split;
pub(crate) mod undo;

pub use opencode_feature_composer_input::attachments::{
    Attach, AttachMut, AttachQueue, AttachRef, AttachmentsHost, ContextFile, Copied, FailKind,
    Failed, MAX_BYTES, MediaStore, PendingHandleEntry, PendingHandlePhase, PendingHandles,
    PreparedImage, identity, inline_images, inputs, mime_for, name_of,
    native_mime, native_mime_for, path_lines, prepare_images, push_unique, reconcile, uploads,
    view_image, viewer,
};
#[cfg(not(target_arch = "wasm32"))]
pub use opencode_feature_composer_input::attachments::{attach_handles, from_path, head};

use std::path::Path;

use opencode_kernel::{CommandEntry, EscapeLayer, Feature, KernelBuilder, OverlayRegistration};
use opencode_kit::client::{PathAttachment, Server};
use rune::{El, Tx};
use session_view::palette::Pal;

use crate::keymap::Bind;
use crate::pickers::{Kind, PickerHost as _};
use crate::{App, Source};

/// `App`-specialized upload toast wrapper.
pub mod toast {
    use rune::El;
    use session_view::palette::Pal;

    use crate::App;

    pub fn card(s: &App, p: &Pal, content_shows: bool) -> El {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (super::split::eager_module().toast_card)(s, p, content_shows)
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = super::split::lazy::ready_tracked(s) {
            (m.toast_card)(s, p, content_shows)
        } else {
            if !s.composer_ext.attach.uploads.is_empty() {
                super::split::lazy::maybe_schedule_background_load(s);
            }
            rune::el().key("upload-toast-empty").inert()
        }
    }
}

impl AttachmentsHost for App {
    fn attach_ref(&self) -> AttachRef<'_> {
        self.composer_ext.attach.as_ref_parts()
    }

    fn attach_mut(&mut self) -> AttachMut<'_> {
        self.composer_ext.attach.as_mut_parts()
    }

    fn composer_directory(&self) -> String {
        App::composer_directory(self)
    }

    fn home_directory(&self) -> Option<&str> {
        (!self.home.is_empty()).then_some(self.home.as_str())
    }

    fn draft_key(&self) -> Option<String> {
        crate::restore::draft_key(&self.route)
    }

    fn active_server(&self) -> opencode_kit::servers::ServerKey {
        crate::servers::runtime::active(self).clone()
    }

    fn live_server(&self) -> Option<Server> {
        match &*self.source {
            Source::Live { server, .. } => Some(server.clone()),
            Source::Fixture => None,
        }
    }

    fn attachment_input(&self) -> opencode_pickers::AttachmentInput {
        App::attachment_input(self)
    }

    fn on_draft_edited(&mut self) {
        self.suggest_edited();
    }

    fn on_attachment_added(&mut self) {
        self.kernel.slots.get_mut(&crate::mentions::MENTIONS).invalidate_cache();
    }

    fn on_attachment_replaced(&mut self, file: &opencode_kit::model::Attachment, path: &str) {
        let old = format!("attachment:{}", opencode_kit::prompt::inline_attachment_key(file));
        if self.composer.pills().any(|(_, id)| id == old) {
            let mut marks = self.composer.marks().to_vec();
            for mark in &mut marks {
                if let rune::Mark::Pill(id) = &mut mark.mark && *id == old {
                    *id = format!("attachment:{}", opencode_kit::prompt::path_attachment_key(path));
                }
            }
            self.composer.set_marks(marks);
        }
        self.kernel.slots.get_mut(&crate::mentions::MENTIONS).invalidate_cache();
        self.suggest_edited();
    }

    fn on_uploads_shown(&mut self) {
        crate::status_toast::uploads_shown(self);
    }

    fn on_upload_auth_failed(&mut self, server: &opencode_kit::servers::ServerKey, status: u16, redirected: bool) {
        crate::reconnect::upload_auth_failed(self, server, status, redirected);
    }

    fn land_upload(&mut self, server: &opencode_kit::servers::ServerKey, draft: Option<&str>, attachment: PathAttachment) {
        App::land_upload(self, server, draft, attachment);
    }

    fn land_inline(&mut self, server: &opencode_kit::servers::ServerKey, draft: Option<&str>, attachment: opencode_kit::model::Attachment) -> bool {
        let redirected = draft.and_then(|k| crate::restore::resolve_promoted_draft(self, server, k));
        let target = redirected.as_deref().or(draft);
        let shown = crate::servers::runtime::same_peer_key(crate::servers::runtime::active(self), server)
            && crate::restore::draft_key(&self.route).as_deref() == target;
        if shown {
            self.on_draft_edited();
        }
        let added = App::land_inline(self, server, target, attachment);
        if shown {
            if added {
                self.on_attachment_added();
            } else {
                crate::status_toast::say(self, opencode_i18n::t!("prompt.toast.attachmentDuplicate.title"), "");
            }
        }
        shown
    }

    fn auto_focus_composer(&self, tx: &Tx) -> bool {
        crate::auto_focus_composer(tx)
    }

    fn focus_composer(&mut self) {
        if self.has_composer() {
            self.composer.focused = true;
        }
    }
}

/// Matches Rune's 32 MiB encoded clipboard limit (`rune_transfer::clipboard::MAX_IMAGE_BYTES`).
const MAX_STAGED_CLIPBOARD_BYTES: usize = 32 * 1024 * 1024;

#[cfg(target_arch = "wasm32")]
pub fn attach_handles(s: &mut App, handles: Vec<rune::FileHandle>) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (split::eager_module().attach_handles)(s, handles);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = split::ready_module(s) {
        (m.attach_handles)(s, handles);
    } else {
        split::actions::attach_handles(s, handles);
    }
}

#[cfg(target_arch = "wasm32")]
pub fn attach_web_files(s: &mut App, files: Vec<rune::WebFile>) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (split::eager_module().attach_web_files)(s, files);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = split::ready_module(s) {
        (m.attach_web_files)(s, files);
    } else {
        split::actions::attach_web_files(s, files);
    }
}

pub fn upload_clipboard(s: &mut App, name: String, mime: &str, bytes: Vec<u8>) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    (split::eager_module().upload_clipboard)(s, name, mime, bytes);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = split::ready_module(s) {
        (m.upload_clipboard)(s, name, mime, bytes);
    } else {
        split::actions::upload_clipboard(s, name, mime, bytes);
    }
}

pub fn stage_incompatible_audio(s: &mut App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        (split::eager_module().stage_incompatible_audio)(s)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = split::ready_module(s) {
        (m.stage_incompatible_audio)(s)
    } else {
        split::actions::stage_incompatible_audio(s)
    }
}

/// Whether any valid deferred attachment action is waiting for `composer_input` to load.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn has_pending_for_composer(s: &App) -> bool {
    split::lazy::has_pending_attach(s)
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn has_pending_for_composer(_s: &App) -> bool {
    false
}

impl App {
    pub fn attach_path(&mut self, path: &Path) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().attach_path)(self, path);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) {
            (m.attach_path)(self, path);
        } else {
            split::actions::attach_path(self, path);
        }
    }

    pub fn poll_uploads(&mut self, tx: &mut Tx) -> bool {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        {
            (split::eager_module().poll_uploads)(self, tx)
        }
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            let split_changed = split::lazy::poll(self, tx);
            let uploads_changed = split::ready_module(self).is_some_and(|m| (m.poll_uploads)(self, tx));
            split_changed || uploads_changed
        }
    }

    pub fn cancel_upload(&mut self, id: &str) {
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().cancel_upload)(self, id);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) {
            (m.cancel_upload)(self, id);
        }
    }

    pub fn pick_attachment(&mut self, tx: &mut Tx) {
        use session_view::dock::DockHost as _;
        if self.dock_shown() {
            let Some(target) = session_view::dock::question::Target::current(self) else { return };
            if self.dock_request().is_some_and(|f| self.dock().reading_images(f.id())) || !target.supported(self) { return; }
            let options = rune::FileDialogOptions {
                title: opencode_i18n::t!("rune.dialog.images").into(),
                filters: vec![(opencode_i18n::t!("rune.dialog.images").into(), ["png", "jpg", "jpeg", "gif", "webp"].map(String::from).into())],
                ..Default::default()
            };
            tx.pick_files(options, move |s: &mut App, result, _tx| match result {
                Ok(Some(files)) => s.dock_read_images(target.clone(), files),
                Ok(None) => {}
                Err(error) => crate::status_toast::fail(s, opencode_i18n::t!("rune.attach.failed"), error.to_string()),
            });
            return;
        }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        (split::eager_module().pick_attachment)(self, tx);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if let Some(m) = split::ready_module(self) {
            (m.pick_attachment)(self, tx);
        } else {
            split::actions::pick_attachment(self, tx);
        }
    }

    /// Uploads clipboard bytes to the server's temp directory as `pasted-<kind>-N.<ext>`, so the
    /// agent receives a server-readable path attachment without blocking editor shaping.
    fn stage_pasted_bytes(
        &mut self,
        kind: &str,
        mime: &str,
        ext: &str,
        bytes: &[u8],
    ) -> session_view::composer::attachments::PasteOutcome {
        use session_view::composer::attachments::{PasteOutcome, next_pasted_name};
        if !crate::dropzone::accepts_attachments(self) {
            return PasteOutcome::Rejected;
        }
        if bytes.len() > MAX_STAGED_CLIPBOARD_BYTES {
            let desc = opencode_i18n::t!("desktop.picker.error.sizeLimit", limit = MAX_STAGED_CLIPBOARD_BYTES >> 20);
            crate::status_toast::fail(self, opencode_i18n::t!("prompt.toast.uploadFailed.title"), desc);
            return PasteOutcome::Rejected;
        }
        let live = self.live();
        let payload = if live { bytes.to_vec() } else { Vec::new() };
        let a = &self.composer_ext.attach;
        let name = next_pasted_name(kind, ext, |name| {
            a.files.iter().any(|f| f.name == name)
                || a.paths.iter().any(|p| p.name == name)
                || a.uploads.list().iter().any(|u| u.name == name)
        });
        upload_clipboard(self, name, mime, payload);
        if live { PasteOutcome::Attached } else { PasteOutcome::Rejected }
    }

    /// Uploads clipboard image bytes to the server's temp directory when the selected model does
    /// not accept inline images, so the agent receives a server-readable path attachment.
    pub(crate) fn stage_pasted_image(
        &mut self,
        mime: &str,
        ext: &str,
        bytes: &[u8],
    ) -> session_view::composer::attachments::PasteOutcome {
        self.stage_pasted_bytes("image", mime, ext, bytes)
    }

    /// Uploads oversized pasted clipboard text to the server's temp directory as `pasted-text-N.txt`.
    pub(crate) fn stage_pasted_text(
        &mut self,
        text: &str,
    ) -> session_view::composer::attachments::PasteOutcome {
        use session_view::composer::attachments::{HARD_TEXT_PASTE_BYTES, PasteOutcome};
        // When staging is unavailable (attachments blocked or no live server), fall back to inline
        // paste below the hard freeze cap so text is never silently dropped; above the cap, surface
        // a failure toast and reject rather than freezing editor shaping.
        if !crate::dropzone::accepts_attachments(self) || !self.live() {
            if text.len() <= HARD_TEXT_PASTE_BYTES {
                return PasteOutcome::Unhandled;
            }
            crate::status_toast::fail(
                self,
                opencode_i18n::t!("rune.attach.failed"),
                opencode_i18n::t!("common.requestFailed"),
            );
            return PasteOutcome::Rejected;
        }
        self.stage_pasted_bytes("text", "text/plain", "txt", text.as_bytes())
    }
}

pub(crate) fn remove_button(p: &Pal, name: &str, w: f32, on: impl Fn(&mut App) + 'static) -> El {
    session_view::composer::attachments::remove_button(p, name, w, on)
}

#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("reply-image", |s| {
        crate::open_scene(s);
        s.finish_stream();
        if let crate::Route::Session { id, .. } = (*s.route).clone()
            && let Some(t) = s.transcripts.get_mut(&id)
        {
            opencode_feature_composer_input::attachments::add_reply_image(t, &s.composer_ext.attach.store);
        }
    }),
]);

fn agent_enabled(s: &App) -> bool {
    s.has_composer() && s.picker_agent_enabled()
}

/// Live Shift key state for `Shift+Click` on the composer's Send button.
pub(crate) static SHIFT_HELD: opencode_kernel::Slot<bool> = opencode_kernel::Slot::new();
/// Live bare-Alt key state for `Alt+Click` to `@`-mention composer attachments (`opencode#68157`).
pub(crate) static ALT_HELD: opencode_kernel::Slot<bool> = opencode_kernel::Slot::new();

/// Kernel feature registration for composer attachments, dropzone, slash commands, and suggestions.
pub struct ComposerInputFeature;

impl Feature<App> for ComposerInputFeature {
    fn id(&self) -> &'static str {
        "feature.composer_input"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&split::COMPOSER_INPUT_SPLIT);
        builder.register_slot(&SHIFT_HELD);
        builder.register_slot(&ALT_HELD);
        builder.register_slot(&undo::REMOVALS);
        // The composer's commands, after the session's, as Desktop registers them (`composer/commands.tsx:111-161`,
        // mounted after `use-session-commands.tsx`): a palette query lists them in that order.
        builder.add_command(
            CommandEntry::<App>::from_key(
                "model",
                opencode_i18n::key!("command.model.choose"),
                crate::commands::order::MODEL,
                |s, _| s.open_picker(Kind::Model),
            )
            .describe(opencode_i18n::key!("command.model.choose.description"))
            .slash("model")
            .bind_id(Bind::Model.id())
            .when(App::has_composer),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "variant",
                opencode_i18n::key!("command.model.variant.cycle"),
                crate::commands::order::VARIANT,
                |s, tx| s.cycle_picker(Kind::Effort, false, tx),
            )
            .describe(opencode_i18n::key!("command.model.variant.cycle.description"))
            .bind_id(Bind::Variant.id())
            .when(|s| s.has_composer() && s.has_effort()),
        );
        fn run_preset<const N: usize>(s: &mut App, _: &mut Tx) {
            opencode_pickers::presets::actions::switch_to_slot(s, N);
        }
        fn has_preset<const N: usize>(s: &App) -> bool {
            s.has_composer()
                && s.picker_model_presets()
                && opencode_pickers::presets::state::valid_presets(s).len() >= N
        }
        builder.add_command(CommandEntry::<App>::new("model.preset.1", "Switch to favorite 1", crate::commands::order::MODEL_PRESET_1, run_preset::<1>).describe("Use favorite 1 at the effort and speed saved with it").keybind("alt+1").section("models").when(has_preset::<1>));
        builder.add_command(CommandEntry::<App>::new("model.preset.2", "Switch to favorite 2", crate::commands::order::MODEL_PRESET_2, run_preset::<2>).describe("Use favorite 2 at the effort and speed saved with it").keybind("alt+2").section("models").when(has_preset::<2>));
        builder.add_command(CommandEntry::<App>::new("model.preset.3", "Switch to favorite 3", crate::commands::order::MODEL_PRESET_3, run_preset::<3>).describe("Use favorite 3 at the effort and speed saved with it").keybind("alt+3").section("models").when(has_preset::<3>));
        builder.add_command(CommandEntry::<App>::new("model.preset.4", "Switch to favorite 4", crate::commands::order::MODEL_PRESET_4, run_preset::<4>).describe("Use favorite 4 at the effort and speed saved with it").keybind("alt+4").section("models").when(has_preset::<4>));
        builder.add_command(CommandEntry::<App>::new("model.preset.5", "Switch to favorite 5", crate::commands::order::MODEL_PRESET_5, run_preset::<5>).describe("Use favorite 5 at the effort and speed saved with it").keybind("alt+5").section("models").when(has_preset::<5>));
        builder.add_command(CommandEntry::<App>::new("model.preset.6", "Switch to favorite 6", crate::commands::order::MODEL_PRESET_6, run_preset::<6>).describe("Use favorite 6 at the effort and speed saved with it").keybind("alt+6").section("models").when(has_preset::<6>));
        builder.add_command(CommandEntry::<App>::new("model.preset.7", "Switch to favorite 7", crate::commands::order::MODEL_PRESET_7, run_preset::<7>).describe("Use favorite 7 at the effort and speed saved with it").keybind("alt+7").section("models").when(has_preset::<7>));
        builder.add_command(CommandEntry::<App>::new("model.preset.8", "Switch to favorite 8", crate::commands::order::MODEL_PRESET_8, run_preset::<8>).describe("Use favorite 8 at the effort and speed saved with it").keybind("alt+8").section("models").when(has_preset::<8>));
        builder.add_command(CommandEntry::<App>::new("model.preset.9", "Switch to favorite 9", crate::commands::order::MODEL_PRESET_9, run_preset::<9>).describe("Use favorite 9 at the effort and speed saved with it").keybind("alt+9").section("models").when(has_preset::<9>));
        builder.add_command(
            CommandEntry::<App>::from_key(
                "model.speed.fast",
                opencode_i18n::key!("command.model.speed.fast"),
                crate::commands::order::MODEL_SPEED_FAST,
                |s, _| s.toggle_fast_speed(),
            )
            .describe(opencode_i18n::key!("command.model.speed.fast.description"))
            .slash("fast")
            .section("models")
            .when(|s| s.has_composer() && s.picker_model_presets() && s.has_faster_speed()),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "model.speed.cycle",
                opencode_i18n::key!("command.model.speed.cycle"),
                crate::commands::order::MODEL_SPEED_CYCLE,
                |s, tx| s.cycle_picker(Kind::Speed, false, tx),
            )
            .describe(opencode_i18n::key!("command.model.speed.cycle.description"))
            .slash("speed")
            .section("models")
            .when(|s| s.has_composer() && s.has_speeds()),
        );
        // Offered while agent switching is enabled (`settings.show_agent` or a subagent page),
        // matching Desktop's `disabled: !local.agent.visible()` (`composer/commands.tsx:145-161`).
        builder.add_command(
            CommandEntry::<App>::from_key(
                "agent",
                opencode_i18n::key!("command.agent.cycle"),
                crate::commands::order::AGENT,
                |s, tx| s.cycle_picker(Kind::Agent, false, tx),
            )
            .describe(opencode_i18n::key!("command.agent.cycle.description"))
            .slash("agent")
            .bind_id(Bind::Agent.id())
            .when(agent_enabled),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "agent-back",
                opencode_i18n::key!("command.agent.cycle.reverse"),
                crate::commands::order::AGENT_BACK,
                |s, tx| s.cycle_picker(Kind::Agent, true, tx),
            )
            .describe(opencode_i18n::key!("command.agent.cycle.reverse.description"))
            .bind_id(Bind::AgentBack.id())
            .when(agent_enabled),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "focus",
                opencode_i18n::key!("command.input.focus"),
                crate::commands::order::FOCUS,
                |s, tx| {
                    s.focus_composer(tx);
                },
            )
            .bind_id(Bind::FocusInput.id())
            .when(App::has_composer),
        );
        // The composer's `file.attach` and `prompt.stop` (`composer/model.ts`, opencode#64394); their
        // keys stay with the composer's own handlers (`add_menu`, `stop::key`).
        builder.add_command(
            CommandEntry::<App>::from_key("file.attach", opencode_i18n::key!("prompt.action.attachFile"), crate::commands::order::FILE_ATTACH, |s, tx| s.pick_attachment(tx))
                .bind_id(Bind::Attach.id())
                .when(|s| s.has_composer() && !s.kernel.slots.get(&crate::add_menu::ADD_MENU).shell()),
        );
        builder.add_command(
            CommandEntry::<App>::from_key("prompt.stop", opencode_i18n::key!("command.prompt.stop"), crate::commands::order::PROMPT_STOP, |s, tx| crate::stop::press(s, tx))
                .bind_id(Bind::Stop.id())
                .when(|s| matches!(&*s.route, crate::Route::Session { id, .. } if s.busy(id))),
        );
        // The composer's modes (`composer/model.ts:579-599`).
        builder.add_command(
            CommandEntry::<App>::from_key(
                "prompt.mode.toggle",
                opencode_i18n::key!("command.prompt.mode.toggle"),
                crate::commands::order::PROMPT_MODE_TOGGLE,
                |s, tx| {
                    tx.animated();
                    if s.kernel.slots.get(&crate::add_menu::ADD_MENU).shell() { s.exit_shell() } else { s.enter_shell(tx) }
                },
            )
            .bind_id(Bind::PromptModeToggle.id())
            .when(App::has_composer),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "prompt.mode.shell",
                opencode_i18n::key!("command.prompt.mode.shell"),
                crate::commands::order::PROMPT_MODE_SHELL,
                |s, tx| {
                    tx.instant();
                    s.enter_shell(tx);
                },
            )
            .when(|s| s.has_composer() && !s.kernel.slots.get(&crate::add_menu::ADD_MENU).shell()),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "prompt.mode.normal",
                opencode_i18n::key!("command.prompt.mode.normal"),
                crate::commands::order::PROMPT_MODE_NORMAL,
                |s, tx| {
                    tx.instant();
                    s.exit_shell();
                },
            )
            .when(|s| s.has_composer() && s.kernel.slots.get(&crate::add_menu::ADD_MENU).shell()),
        );
        builder.add_command(
            CommandEntry::<App>::from_key(
                "context.addSelection",
                opencode_i18n::key!("command.context.addSelection"),
                crate::commands::order::CONTEXT_ADD_SELECTION,
                |s, tx| s.add_selection(tx),
            )
            .describe(opencode_i18n::key!("command.context.addSelection.description"))
            .bind_id(Bind::AddSelection.id())
            .when(App::can_add_selection),
        );
        let slash_overlay = OverlayRegistration::<App>::new("overlay.slash")
            .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                split::render_slash_overlay(s, cx)
            })
            .above("overlay.mentions");
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        let slash_overlay = slash_overlay
            .with_is_open(split::lazy::is_slash_open)
            .with_key_in(crate::overlays::key_band::POPUP, split::lazy::overlay_key)
            .after_key("overlay.mentions")
            .with_dismiss(split::lazy::dismiss_overlay);
        builder.register_overlay(slash_overlay);
        builder.register_overlay(
            OverlayRegistration::<App>::new("overlay.directory")
                .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                    split::render_directory_overlay(s, cx)
                })
                .above("overlay.slash"),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new("overlay.history_suggestions")
                .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                    split::render_history_overlay(s, cx)
                })
                .above("overlay.directory"),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new("overlay.add_menu")
                .with_is_open(|s| s.kernel.slots.get(&crate::add_menu::ADD_MENU).open())
                .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    crate::add_menu::menu(s, p).into_iter().flatten().collect()
                })
                .above("overlay.history_suggestions"),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new("overlay.attachments.viewer")
                .with_render(crate::overlays::layer::ELEVATED_DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    viewer(s, p, cx)
                })
                .above("plugin.dialog"),
        );
        // Pressing Escape during a file drag clears the dropzone (`attachments.ts:212`).
        builder.register_escape_layer(
            EscapeLayer::<App>::new(
                "escape.dropzone",
                crate::overlays::escape_band::CHROME,
                |s| s.composer_ext.attach.drop.shown(),
                |s, _, tx| crate::dropzone::hover(s, false, tx),
            )
            .after("escape.quote"),
        );
        builder
            .register_slot(&crate::prompt_history::PROMPTS)
            .register_slot(&crate::suggestions::SUGGEST)
            .register_slot(&crate::add_menu::ADD_MENU);
        #[cfg(target_os = "windows")]
        builder.register_slot(&crate::session::composer::win_clipboard::PENDING);
        builder.add_setup("composer_input.attach_waker", |s, waker| {
            s.composer_ext.attach.set_waker(waker.clone());
            split::setup_waker(s, waker);
        });
        builder.add_setup("composer_input.slash_waker", |s, waker| {
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            s.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).slash.set_waker(waker);
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            split::lazy::store_slash_waker(s, waker);
        });
        builder.schedule(
            crate::tick::stage::INGEST_SESSION_PRE,
            "composer_input.dropzone",
            |s, _, tx| crate::dropzone::poll(s, tx),
        );
        // Known: shares `suggestions::SUGGEST` with `mentions.poll`.
        builder
            .schedule(
                crate::tick::stage::DERIVE_COMPOSER,
                "composer_input.commands",
                |s, _, tx| {
                    let changed = s.poll_commands(tx);
                    crate::tick::record_slash_poll_stamp(s);
                    changed
                },
            )
            .after("mentions.poll");
        // Known: shares `suggestions::SUGGEST` with `composer_input.commands` (and reads
        // `search.focused` finalized in `DERIVE_SEARCH`).
        builder
            .schedule(
                crate::tick::stage::DERIVE_COMPOSER,
                "composer_input.suggestions",
                |s, _, tx| s.poll_suggestions(tx),
            )
            .after("composer_input.commands");
        // Precaution: shares `App::toast` with `session_menu.poll_delete`.
        builder
            .schedule(
                crate::tick::stage::DERIVE_COMPOSER,
                "composer_input.uploads",
                |s, _, tx| {
                    let changed = s.poll_uploads(tx);
                    #[cfg(target_os = "windows")]
                    let changed = changed | crate::session::composer::win_clipboard::poll(s, tx);
                    changed
                },
            )
            .after("session_menu.poll_delete");
        builder.schedule(crate::tick::stage::REACT_PANELS, "composer_input.attach", |s, _, _| {
            if s.composer_ext.attach.poll() {
                rune::Tracked::touch(&s.composer_ext.attach.store);
                true
            } else {
                false
            }
        });
    }
}
