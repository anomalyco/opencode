//! Files move with a bundled side question, including a command queued behind a cold Web plugin.
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use opencode_kit::client::{FileInput, Prompt};
use opencode_kit::prompt::{DIRECTORY_MIME, attachment_inputs, inline_attachment_key};
use opencode_kit::servers::ServerKey;
use opencode_plugin_runtime::js::{HostCtx, Val, json_into_data};
use rune::Tx;

use super::{SlashRun, cx, run_with_on_ran};
use crate::App;
use crate::rewind::SavedDraft;
use crate::servers::runtime::{active, same_peer_key};

pub(crate) struct SlashSubmission {
    pub images: Option<Rc<SlashImages>>,
    pub on_ran: Box<dyn FnOnce(&mut App)>,
}

impl SlashSubmission {
    pub(super) fn commit(self, app: &mut App) {
        // A cold plugin may wake after the user has already started another draft.
        if let Some(images) = &self.images
            && !images.unchanged(app)
        {
            images.remaining.take();
        }
        (self.on_ran)(app);
        if let Some(images) = self.images {
            images.consume(app);
        }
    }
}

pub(crate) struct SlashImages {
    files: Vec<FileInput>,
    server: ServerKey,
    session: String,
    draft: SavedDraft,
    remaining: RefCell<Option<SavedDraft>>,
}

fn image_path(path: &str, mime: &str) -> bool {
    mime != DIRECTORY_MIME && (mime.starts_with("image/")
        || crate::attachments::native_mime(Path::new(path)).is_some_and(|m| m.starts_with("image/")))
}

impl SlashImages {
    pub(crate) fn capture(app: &App) -> Option<Rc<Self>> {
        let session = app.active_session_id()?;
        let mut files = app.mention_wire().files;
        files.retain(|f| image_path(&f.name, f.mime.as_deref().unwrap_or_default()));
        // A slash prefix, quotes and one-shot instructions all shift the original UTF-16 offsets.
        for file in &mut files { file.mention = None; }
        let attach = &app.composer_ext.attach;
        let images: Vec<_> = attach.files.iter().filter(|f| f.is_image()).cloned().collect();
        files.extend(attachment_inputs(&images));
        for path in attach.paths.iter().filter(|p| image_path(&p.path, &p.mime)) {
            let file = crate::mentions::whole_file_input(&app.composer_directory(), &path.path);
            if !files.iter().any(|f| f.uri == file.uri) { files.push(file); }
        }
        if files.is_empty() { return None; }
        let draft = app.capture_draft(session);
        let mut remaining = draft.clone();
        remaining.entry = Default::default();
        Some(Rc::new(Self {
            files,
            server: active(app).clone(),
            session: session.to_owned(),
            draft,
            remaining: RefCell::new(Some(remaining)),
        }))
    }

    fn consume(&self, app: &mut App) {
        let pending = &mut app.composer_ext.attach;
        pending.files.retain(|f| !self.draft.files.iter().any(|sent| {
            sent.is_image() && inline_attachment_key(sent) == inline_attachment_key(f)
        }));
        pending.paths.retain(|p| !self.draft.paths.iter().any(|sent| {
            image_path(&sent.path, &sent.mime) && sent.path == p.path
        }));
        if let Some(remaining) = self.remaining.borrow_mut().as_mut() {
            *remaining = app.capture_draft(&self.session);
        }
    }

    fn unchanged(&self, app: &App) -> bool {
        same_peer_key(&self.server, active(app))
            && app.active_queue_edit_stash(&self.session).is_none()
            && self.remaining.borrow().as_ref().is_some_and(|draft| app.capture_draft(&self.session).same_words(draft))
    }

    pub(crate) fn restore(&self, app: &mut App) {
        if self.unchanged(app) {
            app.apply_draft(&self.session, self.draft.clone());
        }
    }

    pub(super) fn args(self: &Rc<Self>, ctx: &mut HostCtx<'_>) -> (Val, Val) {
        let mut body = Prompt { files: self.files.clone(), ..Default::default() }.body();
        let files = json_into_data(body["files"].take()).to_val(ctx);
        let recovery = RefCell::new(Some(self.clone()));
        let finish = ctx.new_local_fn("opencode.btw.finish", move |_, args| {
            if let Some(images) = recovery.take()
                && args.get(0).as_bool() != Some(true)
            {
                cx::ask(&Rc::from("btw"), cx::Request::RestoreBtwDraft(images));
            }
            Ok(Val::UNDEFINED)
        });
        (files, finish)
    }
}

/// Runs plugin slash command `id` with `input`, invoking `on_ran` only once execution succeeds
/// (immediately on synchronous success, or after replay if queued while loading on `wasm32`).
/// When `restore_input` is `Some`, queued `wasm32` cancellation/failure restores that original
/// unexpanded text instead of `input`.
pub(crate) fn run_slash_then(
    app: &mut App,
    id: &str,
    input: &str,
    restore_input: Option<&str>,
    images: Option<Rc<SlashImages>>,
    tx: &mut Tx,
    on_ran: impl FnOnce(&mut App) + 'static,
) -> SlashRun {
    run_with_on_ran(app, id, Some(input), restore_input, tx, Some(SlashSubmission { images, on_ran: Box::new(on_ran) }))
}
