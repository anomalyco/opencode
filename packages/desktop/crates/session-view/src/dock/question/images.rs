//! Image drafts share the custom answer's lifetime, selection and field key.
use opencode_kit::model::Attachment;
use rune::{ClipboardContent, Tx};

use super::{BoundRequest, DockHost, asking_for, ensure_dock_mut, ops, place};
use crate::composer::attachments;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    bound: BoundRequest,
    key: String,
    multi: bool,
}

#[derive(Default)]
pub(super) struct Reads {
    batches: Vec<Batch>,
    // A later choice or uncheck wins over the outstanding attachment.
    pub(super) activate: bool,
}

enum Batch {
    Pending,
    Ready(Result<Vec<Attachment>, String>),
}

impl super::Dock {
    pub fn reading_images(&self, id: &str) -> bool {
        self.reading.keys().any(|k| k.strip_prefix(id).is_some_and(|r| r.starts_with('/')))
    }
}

impl Target {
    pub fn current<S: DockHost>(s: &S) -> Option<Self> {
        let bound = s.dock().rendered_for(super::DockKind::Question)?;
        if !s.dock_images(&bound.id) || s.dock_busy(&bound.id) || s.dock().is_minimized(&bound.id) {
            return None;
        }
        let f = asking_for(s, &bound)?;
        let tab = place(s, &f).0;
        f.fields[tab].custom.then(|| Self {
            bound: (*bound).clone(),
            key: f.key(tab),
            multi: f.multi(tab),
        })
    }

    pub fn supported<S: DockHost>(&self, s: &mut S) -> bool {
        if s.dock_accepts_images(&self.bound.session) {
            return true;
        }
        s.composer_paste_rejected(
            opencode_i18n::t!("rune.attach.failed"),
            "The model asking this question does not support images.",
        );
        false
    }

    pub fn begin<S: DockHost>(&self, s: &mut S) -> Option<usize> {
        if Self::current(s).as_ref() != Some(self) || !self.supported(s) {
            return None;
        }
        let reads = s.dock_mut().reading.entry(self.key.clone()).or_default();
        reads.activate = true;
        reads.batches.push(Batch::Pending);
        Some(reads.batches.len() - 1)
    }

    // File reads and clipboard callbacks can complete out of order. Keep their original
    // order, and let forgetting the form discard all outstanding deliveries.
    pub fn finish<S: DockHost>(&self, s: &mut S, index: usize, result: Result<Vec<Attachment>, String>, tx: &mut Tx) {
        let d = s.dock_mut();
        let Some(reads) = d.reading.get_mut(&self.key) else { return };
        reads.batches[index] = Batch::Ready(result);
        if reads.batches.iter().any(|batch| matches!(batch, Batch::Pending)) {
            return;
        }
        let Some(reads) = d.reading.remove(&self.key) else { return };
        let id = &self.bound.id;
        if s.dock_server() != self.bound.server.as_deref() || !s.dock_waiting(id) || s.dock_busy(id) {
            return;
        }
        let here = Self::current(s).as_ref() == Some(self);
        let d = s.dock_mut();
        let prefix = format!("{id}/");
        let mut total: usize = d.images.iter().filter(|(k, _)| k.starts_with(&prefix))
            .flat_map(|(_, files)| files).map(|file| file.bytes.len()).sum();
        let mut list = d.images.get(&self.key).cloned().unwrap_or_default();
        let before = list.len();
        let mut error = None;
        for batch in reads.batches {
            let files = match batch {
                Batch::Ready(Ok(files)) => files,
                Batch::Ready(Err(e)) => { error = Some(e); continue; }
                Batch::Pending => unreachable!(),
            };
            for file in files {
                if list.iter().any(|a| a.bytes == file.bytes) {
                    continue;
                }
                if !attachments::has_image_magic(&file.mime, &file.bytes) {
                    error = Some("Choose a PNG, JPEG, GIF or WebP image.".to_owned());
                    continue;
                }
                if total + file.bytes.len() > attachments::MAX_BYTES {
                    error = Some(opencode_i18n::t!("desktop.picker.error.sizeLimit", limit = attachments::MAX_BYTES >> 20));
                    continue;
                }
                total += file.bytes.len();
                list.push(file);
            }
        }
        if list.len() > before {
            d.images.insert(self.key.clone(), list);
            if reads.activate {
                super::mark_custom(d, &self.key, self.multi);
                if here && let Some(f) = asking_for(s, &self.bound) {
                    let tab = place(s, &f).0;
                    ops::question_cancel_confirm(s, tx);
                    let d = ensure_dock_mut(s.dock_mut(), &f);
                    d.note_interacted(id);
                    super::step(&mut d.state, super::Event::ActiveOption(None));
                    ops::question_enter_field(s, &f, tab);
                    tx.focus("q-input", false);
                    tx.animated();
                    tx.follow_edge();
                }
            }
        }
        if let Some(error) = error && self.bound.matches_context(s) {
            s.composer_paste_rejected(opencode_i18n::t!("rune.attach.failed"), &error);
        }
    }

    pub(crate) fn remove<S: DockHost>(&self, s: &mut S, id: &str) {
        if Self::current(s).as_ref() != Some(self) {
            return;
        }
        let d = s.dock_mut();
        let Some(files) = d.images.get_mut(&self.key) else {
            return;
        };
        files.retain(|file| crate::images::identity(file) != id);
        if files.is_empty() {
            d.images.remove(&self.key);
            if d.typed.get(&self.key).is_none_or(|edit| edit.text.trim().is_empty()) {
                d.custom.remove(&self.key);
            }
        }
    }
}

pub(super) fn paste<S: DockHost>(s: &mut S, content: &ClipboardContent, tx: &mut Tx) -> bool {
    let Some(target) = Target::current(s) else { return false };
    if attachments::is_rich_text_paste(content) {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if !content.files().is_empty() {
        s.dock_read_images(target, content.files().iter().map(rune::FileHandle::from_path).collect());
        return true;
    }
    if let Some(image) = content.image() {
        let Some(index) = target.begin(s) else { return true };
        attach_clipboard(s, target, index, "image/png", "png", image.png().into(), tx);
        return true;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((format, mime, ext)) = attachments::clipboard_image_format(content.offered_types()) {
        let Some(index) = target.begin(s) else { return true };
        tx.read_clipboard_format(format, move |s: &mut S, data, tx| {
            if let Some(bytes) = data {
                attach_clipboard(s, target, index, mime, ext, bytes.into(), tx);
            } else {
                target.finish(s, index, Err(opencode_i18n::t!("rune.sendFailed.reason.attachmentUnreadable").into()), tx);
            }
        });
        return true;
    }
    false
}

fn attach_clipboard<S: DockHost>(
    s: &mut S,
    target: Target,
    index: usize,
    mime: &str,
    ext: &str,
    bytes: std::sync::Arc<[u8]>,
    tx: &mut Tx,
) {
    let files = s.dock().images.get(&target.key).map_or(&[][..], Vec::as_slice);
    let name = attachments::next_pasted_image_name(files, ext);
    target.finish(
        s,
        index,
        Ok(vec![Attachment {
            name,
            mime: mime.into(),
            bytes,
            media: None,
        }]),
        tx,
    );
}
