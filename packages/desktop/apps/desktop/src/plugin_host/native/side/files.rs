//! Route the native file picker and upload queue to a separate parked draft.
//! The plugin stores only draft identities. Binary data stays in the regular
//! draft store. A worker reads images for the displayed strip and any other
//! files when the prompt is sent.

use opencode_feature_composer_input::attachments::{self, AttachMut, AttachRef, AttachmentsHost};
use opencode_kernel::AppFeedback;
use opencode_kit::client::{PathAttachment, Server};
use opencode_kit::model::{self, Attachment};
use opencode_kit::prompt::{Prompt, inline_attachment_key};
use opencode_kit::servers::ServerKey;
use rune::{ClipboardContent, El, Mark, Tx};
use session_view::composer::{self, attachments as cards};
use session_view::composer::history::Entry;
use opencode_pickers::{AttachmentInput, PickerHost};

use super::{Mode, Pane, find, scope, writable};
use crate::App;
use crate::mentions::{self, MentionsHost};
use crate::palette::Pal;
use crate::plugin_host::{self, cx, editors, services, tasks};
use crate::restore::{Parked, ParkedFile, draft_doc, parked::replace_secondary};
use crate::suggestions::Target as SuggestionTarget;
use services::{Completer, Data, HostCtx, JsResult, Val, arg_data, arg_opt_decode, arg_str, async_method, method, session};

/// Bind file transfers to the side `key` without borrowing the main draft's
/// file lists. Only the transfer runner and notifications belong to the window.
struct Target<'a> {
    app: &'a mut App,
    key: &'a str,
    input: AttachmentInput,
    files: Vec<Attachment>,
    paths: Vec<PathAttachment>,
}

impl AppFeedback for Target<'_> {
    /// Display the attachment `title` and `detail` in this window.
    fn toast_say(&mut self, title: String, detail: String) { self.app.toast_say(title, detail); }
    /// Report the failure `title` and `detail` in this window.
    fn toast_fail(&mut self, title: String, detail: String) { self.app.toast_fail(title, detail); }
}

impl AttachmentsHost for Target<'_> {
    /// Inspect only this selection's files while sharing the transfer queue.
    fn attach_ref(&self) -> AttachRef<'_> {
        let mut parts = self.app.attach_ref();
        parts.files = &self.files;
        parts.paths = &self.paths;
        parts
    }
    /// Direct immediate picks to the side lists and asynchronous picks to the shared runner.
    fn attach_mut(&mut self) -> AttachMut<'_> {
        let mut parts = self.app.attach_mut();
        parts.files = &mut self.files;
        parts.paths = &mut self.paths;
        parts
    }
    /// Open the picker in the parent workspace.
    fn composer_directory(&self) -> String { self.app.composer_directory() }
    /// Tag asynchronous results with this exact draft.
    fn draft_key(&self) -> Option<String> { Some(self.key.to_owned()) }
    /// Keep the original server identity with the upload.
    fn active_server(&self) -> ServerKey { AttachmentsHost::active_server(self.app) }
    /// Use the window's authenticated connection.
    fn live_server(&self) -> Option<Server> { AttachmentsHost::live_server(self.app) }
    /// Determine inline formats from the side model.
    fn attachment_input(&self) -> AttachmentInput { self.input }
    /// Show native transfer progress.
    fn on_uploads_shown(&mut self) { self.app.on_uploads_shown(); }
}

/// Apply `add` to the owning `key` in window `app`. File handles may arrive
/// after a tab change; they must never be redirected to the active editor.
fn receive(app: &mut App, key: &str, add: impl FnOnce(&mut Target<'_>)) {
    let Some(pane) = find(app, key).filter(|p| p.binding.mode == Mode::Ready && writable(app, p)) else { return };
    let input = app.pickers().attachment_input(&pane.selection.model);
    let mut target = Target { app, key, input, files: Vec::new(), paths: Vec::new() };
    add(&mut target);
    let Target { files, paths, .. } = target;
    if files.is_empty() && paths.is_empty() { return; }
    let mut draft = app.draft_parked(key).unwrap_or_default();
    for file in files {
        if !draft.files.iter().any(|f| f.as_loaded() == Some(&file)) {
            draft.files.push(ParkedFile::loaded(file));
        }
    }
    for path in paths {
        if !draft.paths.iter().any(|p| p.path == path.path) { draft.paths.push(path); }
    }
    let server = AttachmentsHost::active_server(app);
    replace_secondary(app, server, key.to_owned(), draft);
}

/// Check for in-flight file reads or transfers for `key` in `app`.
pub(super) fn pending(app: &App, key: &str) -> bool {
    let server = crate::servers::runtime::active(app);
    let queue = &app.composer_ext.attach;
    queue.has_pending_reads_for(server, Some(key)) || queue.has_pending_uploads_for(server, Some(key))
}

/// Open the same native file dialog as the main composer for `key` in palette `p`.
pub(super) fn button(p: &Pal, key: &str) -> El {
    let key = key.to_owned();
    composer::attach_button::<App>(p).on_press(move |app: &mut App, tx: &mut Tx| {
        let key = key.clone();
        tx.pick_files(attachments::pick_attachment_options(app), move |app: &mut App, result, tx| {
            receive(app, &key, |target| {
                attachments::handle_picked_file_handles(target, result.map_err(|e| e.to_string()), tx);
            });
            if find(app, &key).is_some() { tx.focus(format!("prompt-{key}"), false); }
        });
    })
}

/// Route pasted `content` to `key` in `app` during `tx`. Ordinary and rich
/// text are left to the native editor.
pub(super) fn paste(app: &mut App, key: &str, content: &ClipboardContent, tx: &mut Tx) -> bool {
    if cards::is_rich_text_paste(content) { return false; }
    if !content.files().is_empty() {
        receive(app, key, |target| {
            for path in content.files() { attachments::attach_path(target, path); }
        });
    } else if let Some(image) = content.image() {
        let bytes = image.png();
        receive(app, key, |target| {
            let mime = "image/png";
            if target.input.image && cards::valid_image_bytes(mime, bytes) {
                target.files.push(Attachment { name: "pasted-image.png".into(), mime: mime.into(), bytes: bytes.into(), media: None });
            } else {
                attachments::upload_clipboard(target, "pasted-image.png".into(), mime, bytes.to_vec());
            }
        });
    } else {
        return false;
    }
    tx.follow_edge();
    true
}

/// Render `draft` in the shared strip with palette `p`, using only `pane`'s
/// upload progress and active reference in window `app`.
pub(super) fn chips(app: &App, p: &Pal, pane: &Pane, draft: &Parked) -> Option<El> {
    let key = &pane.scope;
    let server = crate::servers::runtime::active(app);
    let active = app.mention_scope().filter(|scope| *scope == key)
        .and_then(|_| app.mention_active()?.strip_prefix("attachment:").map(str::to_owned));
    let strip = cards::chips_for(app, p, cards::EmbeddedChips {
        scope: key,
        files: draft.files.iter().map(|f| match f {
            ParkedFile::Loaded { attachment, .. } => cards::InlineChip::Loaded(attachment),
            ParkedFile::Dehydrated(stub) => cards::InlineChip::Saved(&stub.name),
        }).collect(),
        paths: &draft.paths,
        uploading: app.composer_ext.attach.upload_cards_for(server, Some(key))
            .map(|u| (u.id.clone(), u.name.clone(), u.percent())).collect(),
        active, fades: &pane.fades, edit: (pane.binding.mode == Mode::Ready).then_some(edit_chip),
    })?;
    // Only the rendered strip needs previews. Search and background tabs
    // read the same filenames without loading the files into memory.
    let mount = key.clone();
    let unmount = key.clone();
    Some(strip.on_mount(move |app: &mut App, tx| {
        draft_doc::mount_secondary(app, &mount, session_view::images::decodable);
        tx.live_only();
    }).on_unmount(move |app: &mut App, tx| {
        draft_doc::unmount_secondary(app, &unmount);
        tx.live_only();
    }))
}

/// Apply `action` for attachment `id` in the side draft `key` of window `app`.
/// Publish changed references during `tx` even when the words did not change.
fn edit_chip(app: &mut App, key: &str, action: cards::ChipAction, id: &str, tx: &mut Tx) {
    let Some(editor) = find(app, key).filter(|p| writable(app, p) && p.binding.mode == Mode::Ready)
        .and_then(|p| p.binding.editor) else { return };
    match action {
        cards::ChipAction::Mention => {
            app.target_suggestions(SuggestionTarget::Embedded { scope: key.into(), editor });
            let pairs = app.mention_attachments().into_iter().map(|f| (f.id, f.filename)).collect::<Vec<_>>();
            let query = app.mention_query();
            let edit = editors::get_mut(app, "btw", editor);
            let labels = mentions::attachment_mention_labels(&pairs, edit);
            let Some(label) = labels.get(id) else { return };
            let range = query.and_then(|q| mentions::active_mention_range(edit, &q));
            mentions::insert_attachment_mention(edit, id, label, range);
            app.suggest_drop();
            tx.focus(format!("prompt-{key}"), false);
        }
        cards::ChipAction::Remove => {
            let Some(mut draft) = app.draft_parked(key) else { return };
            let index = id.strip_prefix("slot:").and_then(|s| s.parse::<usize>().ok());
            if let Some(i) = index.filter(|i| *i < draft.files.len()) {
                draft.files.remove(i);
            } else if let Some(path) = id.strip_prefix("path:") {
                draft.paths.retain(|f| f.path != path);
            } else {
                return;
            }
            let edit = editors::get_mut(app, "btw", editor);
            // This editor can still reference files that have not been read
            // from storage. Preserve their labels when removing a binding.
            let target = format!("attachment:{id}");
            let mut marks = edit.marks().to_vec();
            marks.retain(|m| !matches!(&m.mark, Mark::Pill(key) if key == &target));
            // Disk-backed files have no lasting memory address. Keep the
            // remaining references aligned with the saved file order.
            if let Some(removed) = index {
                for mark in &mut marks {
                    if let Mark::Pill(key) = &mut mark.mark
                        && let Some(i) = key.strip_prefix("attachment:slot:").and_then(|s| s.parse::<usize>().ok())
                        && i > removed
                    {
                        *key = format!("attachment:slot:{}", i - 1);
                    }
                }
            }
            edit.set_marks(marks);
            let server = AttachmentsHost::active_server(app);
            replace_secondary(app, server, key.to_owned(), draft);
            app.kernel.slots.get_mut(&mentions::MENTIONS).invalidate_cache();
            if app.mention_scope() == Some(key) { app.refresh_suggestions(tx); }
        }
    }
    plugin_host::input_changed(app, "btw", editor, tx);
    tx.instant();
}

/// Register the draft bridge on `obj` in the bundled side plugin's `ctx`.
pub(super) fn attach(ctx: &mut HostCtx<'_>, obj: Val) -> JsResult<()> {
    method(ctx, obj, "SideFiles", |ctx, args| {
        let key = scope(&arg_str(ctx, args, 0)?, &arg_str(ctx, args, 1)?, &arg_str(ctx, args, 2)?);
        let name = cx::with_app(|app| {
            if pending(app, &key) { return None; }
            let draft = app.draft_parked(&key).unwrap_or_default();
            Some(match draft.files.first() {
                Some(ParkedFile::Loaded { attachment, .. }) => attachment.name.clone(),
                Some(ParkedFile::Dehydrated(file)) => file.name.clone(),
                None => draft.paths.first().map_or_else(String::new, |p| p.name.clone()),
            })
        }).flatten();
        Ok(name.map_or(Val::NULL, |s| ctx.new_str(&s)))
    });
    async_method(ctx, obj, "SendSidePromptAsync", |ctx, args, done| {
        let server = arg_str(ctx, args, 0)?;
        let key = scope(&server, &arg_str(ctx, args, 1)?, &arg_str(ctx, args, 2)?);
        let side = arg_str(ctx, args, 3)?;
        let directory = arg_str(ctx, args, 4)?;
        let outgoing = arg_data(ctx, args, 5)?.to_json();
        let choice: Option<serde_json::Value> = arg_opt_decode(ctx, args, 6, "side selection")?;
        cx::with_app(|app| {
            let server = session::resolve_server_key(&server);
            let Some(srv) = session::live_server(app, &server)
                .filter(|_| app.can_write() && !pending(app, &key)) else {
                done.complete(Data::Nil);
                return;
            };
            // The editor can already belong to a different tab. Resolve the
            // saved selection in the original folder, never against that editor.
            let Some(entry) = Entry::from_json(&outgoing) else { done.complete(Data::Nil); return };
            let draft = app.draft_parked(&key).unwrap_or_default();
            if draft.is_empty() && outgoing["file"].as_str().is_some_and(|s| !s.is_empty()) {
                done.complete(Data::Nil);
                return;
            }
            let wire = opencode_feature_mentions::wire::draft_wire(app, &server, &directory, &entry.text, &entry.pills, &[]);
            let command = outgoing["command"].as_str().and_then(|name| {
                crate::slash::parse_slash(&wire.text).filter(|(typed, _)| *typed == name)
                    .map(|(_, words)| (name.to_owned(), words.to_owned()))
            });
            // The plugin already applied the selection before checking permissions.
            // Commands use it from the session and leave path attachments in the draft.
            let prompt = if command.is_some() {
                Prompt::default()
            } else {
                Prompt {
                    id: outgoing["id"].as_str().map(str::to_owned),
                    agent: choice.as_ref().and_then(|c| c["agent"].as_str()).map(str::to_owned),
                    model: choice.as_ref().map(|c| model::ModelRef::parse(&c["model"])).filter(|m| !m.is_empty()),
                    attachments: draft.paths, comments: draft.quotes, ..Default::default()
                }
            };
            // Save the plugin's outgoing ID before the server can accept it.
            // After a lost receipt the plugin can then recognize that exact
            // message in history instead of restoring its text as a new draft.
            crate::storage::with_storage(opencode_storage::Storage::checkpoint_drafts);
            Delivery { srv, side, prompt, wire, command, files: draft.files.into_iter(), loaded: Vec::new(), done }.resume();
        });
        Ok(())
    })
}

/// A single side request awaiting zero or more local binary reads, in file order.
struct Delivery {
    srv: Server,
    side: String,
    prompt: Prompt,
    wire: opencode_feature_mentions::Wire,
    command: Option<(String, String)>,
    files: std::vec::IntoIter<ParkedFile>,
    loaded: Vec<Attachment>,
    done: Completer,
}

impl Delivery {
    /// Preserve order across asynchronous reads, failing the entire submission
    /// if a saved attachment is unavailable. Never hand binary data to JavaScript.
    fn resume(mut self) {
        for file in self.files.by_ref() {
            match file {
                ParkedFile::Loaded { attachment, .. } => self.loaded.push(attachment),
                ParkedFile::Dehydrated(stub) => {
                    crate::storage::with_storage(move |storage| {
                        storage.documents().get_blob(&stub.blob_id, Box::new(move |bytes| {
                            let Some(bytes) = bytes else { self.done.complete(Data::Nil); return };
                            self.loaded.push(Attachment {
                                name: stub.name, mime: stub.mime, bytes: bytes.into(), media: None,
                            });
                            self.resume();
                        }));
                    });
                    return;
                }
            }
        }
        tasks::run_async(async move {
            for (i, file) in self.loaded.iter().enumerate() {
                if let Some(mentions) = self.wire.attachment_mentions.remove(&format!("slot:{i}")) {
                    self.wire.attachment_mentions.insert(inline_attachment_key(file), mentions);
                }
            }
            let prompt = self.wire.prompt(self.prompt, &self.loaded, self.command);
            if prompt.command.is_some() {
                self.done.complete(match self.srv.send(&self.side, &prompt).await {
                    Ok(_) => Data::Bool(true),
                    // A rejected browser fetch also covers a lost response after
                    // delivery. Commands have no stable identifier for a retry.
                    #[cfg(target_arch = "wasm32")]
                    Err(error) if matches!(error.kind, opencode_kit::wire_error::WireKind::Unreachable(_)) => Data::Bool(false),
                    Err(error) if !error.failed_for_sure() => Data::Bool(false),
                    Err(error) => Data::String(error.to_string()),
                });
                return;
            }
            let path = format!("/api/session/{}/prompt", self.side);
            let mut body = prompt.body();
            body["metadata"]["sideDraft"] = self.side.into();
            self.done.complete(match self.srv.write("POST", &path, Some(body)).await {
                Ok(_) => Data::Bool(true),
                Err(error) => Data::String(error.to_string()),
            });
        });
    }
}
