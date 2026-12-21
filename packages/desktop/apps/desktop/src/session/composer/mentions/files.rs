//! File suggestions belong to the editor that opened the mention picker.

use opencode_feature_mentions::AttachedItem;
use opencode_kit::model::Attachment;
use opencode_kit::prompt::{inline_attachment_key, path_attachment_key};

use crate::App;
use crate::restore::ParkedFile;

/// List attachments from `app` for a secondary draft `scope` or the main editor
/// when `scope` is absent. A saved file can be mentioned before its bytes load.
pub(super) fn items(app: &App, scope: Option<&str>) -> Vec<AttachedItem> {
    let attach = &app.composer_ext.attach;
    let inline = |file: &Attachment, id| AttachedItem {
        id,
        filename: file.name.clone(),
        detail: String::new(),
        mime: file.mime.clone(),
        preview: attach.store.image_sized(file, 32.0)
            .filter(|img| img.error().is_none())
            .map(|img| img.pixels().clone()),
    };
    let parked;
    let mut out = Vec::new();
    let paths = if let Some(scope) = scope {
        let Some(draft) = app.draft_parked(scope) else { return out };
        parked = draft;
        for (index, file) in parked.files.iter().enumerate() {
            let id = format!("slot:{index}");
            out.push(match file {
                ParkedFile::Loaded { attachment, .. } => inline(attachment, id),
                ParkedFile::Dehydrated(stub) => AttachedItem {
                    id, filename: stub.name.clone(), mime: stub.mime.clone(), detail: String::new(), preview: None,
                },
            });
        }
        &parked.paths
    } else {
        out.extend(attach.files.iter().map(|f| inline(f, inline_attachment_key(f))));
        &attach.paths
    };
    out.extend(paths.iter().map(|p| AttachedItem {
        id: path_attachment_key(&p.path),
        filename: p.name.clone(), detail: p.path.clone(), mime: p.mime.clone(), preview: None,
    }));
    out
}
