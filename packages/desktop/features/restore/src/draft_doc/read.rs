//! Read saved attachments for the main composer and mounted secondary editors.
//! Secondary editors keep their files in the draft, including during a read.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use opencode_kit::model::Attachment;

use super::{Arrival, BlobStub, UnhydratedKind, address};
use crate::{DehydratedFile, ParkedFile, Restore, RestoreHost};

/// The main composer takes files out of storage and needs their original
/// positions. A preview replaces a matching reference in place.
pub(super) enum Destination {
    Composer { slot: usize, retried: bool },
    Preview,
}

/// Reserve the slots of `files` for main draft `key` in `host`. The `retried`
/// flag records whether Send already requested a second read after a miss.
pub(super) fn dispatch_blob_reads(
    host: &mut dyn RestoreHost,
    key: &str,
    files: Vec<(usize, DehydratedFile)>,
    retried: bool,
) {
    if files.is_empty() { return; }
    let blobs = &mut host.restore_mut().blobs;
    blobs.promoted.remove(key);
    blobs.pending.entry(key.to_owned()).or_default().extend(
        files.iter().map(|(slot, meta)| BlobStub {
            slot: *slot,
            meta: meta.clone(),
            kind: UnhydratedKind::ReadMiss { retried },
        }),
    );
    blobs.revision += 1;
    read(host, key, files.into_iter().map(move |(slot, meta)| (Destination::Composer { slot, retried }, meta)));
}

/// Show the attachments of secondary draft `key` in `host`. Only files whose
/// media type `decodable` can preview need their bytes before submission.
pub fn mount_secondary(host: &mut dyn RestoreHost, key: &str, decodable: fn(&str) -> bool) {
    let Some(draft) = host.restore().parked.get(key) else { return };
    let files: Vec<_> = draft.files.iter().filter_map(|file| match file {
        ParkedFile::Dehydrated(stub) if decodable(&stub.mime) => Some((Destination::Preview, stub.clone())),
        _ => None,
    }).collect();
    if files.is_empty() || !host.restore_mut().secondary.insert(key.to_owned()) { return; }
    read(host, key, files.into_iter());
}

/// Release only disk-confirmed bytes when the strip for `key` leaves `host`.
/// A new attachment can still be waiting for its first durable write.
pub fn unmount_secondary(host: &mut dyn RestoreHost, key: &str) {
    if !host.restore().secondary.contains(key) { return; }
    let restore = host.restore_mut();
    restore.secondary.remove(key);
    if let Some(draft) = restore.parked.get_mut(key) {
        draft.dehydrate_confirmed();
    }
}

/// Apply `bytes` from the stored file `meta` to the displayed draft `key`
/// in `restore`. A removal can shift other files while the read is in flight.
pub(super) fn preview(restore: &mut Restore, key: &str, meta: DehydratedFile, bytes: Vec<u8>) -> bool {
    if !restore.secondary.contains(key) { return false; }
    let Some(draft) = restore.parked.get_mut(key) else { return false };
    let Some(slot) = draft.files.iter_mut().find(|f| matches!(f, ParkedFile::Dehydrated(stub) if *stub == meta))
        else { return false };
    let bytes = Arc::from(bytes);
    restore.blobs.insert_id(address(&bytes), Arc::downgrade(&bytes), meta.blob_id.clone(), true);
    let file = Attachment { name: meta.name, mime: meta.mime, bytes, media: None };
    *slot = ParkedFile::loaded_confirmed(file, Some(meta.blob_id));
    true
}

/// Ask the storage worker for `files` belonging to draft `key` and wake
/// `host` as each result arrives, without blocking the editor.
fn read(
    host: &dyn RestoreHost,
    key: &str,
    files: impl Iterator<Item = (Destination, DehydratedFile)> + Send + 'static,
) {
    let blobs = &host.restore().blobs;
    let (arrived, has_arrived) = (blobs.arrived.clone(), blobs.has_arrived.clone());
    let wake = host.waker();
    let key = key.to_owned();
    host.with_storage(Box::new(move |s| {
        for (target, meta) in files {
            let (arrived, has_arrived, wake, draft) =
                (arrived.clone(), has_arrived.clone(), wake.clone(), key.clone());
            let id = meta.blob_id.clone();
            s.documents().get_blob(&id, Box::new(move |bytes| {
                arrived.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(Arrival::Read { draft, target, meta, bytes });
                has_arrived.store(true, Ordering::Release);
                if let Some(w) = wake { w(); }
            }));
        }
    }));
}
