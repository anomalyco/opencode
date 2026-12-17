//! Owner-server branch metadata requests coordinated from the read-only navigation poll.

use std::collections::hash_map::Entry;

use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;

use super::{Branch, Branches, branch_key};

pub(super) struct CoordinatedRequest {
    pub(super) server: ServerKey,
    pub(super) handle: Server,
    pub(super) dirs: Vec<String>,
}

impl Branches {
    /// Queues owner-server branch metadata loads for rendered New navigation rows. Interior
    /// queuing lets the read-only poll collector request rows without mutating `Tracked` state.
    pub(crate) fn request_owner_dirs(&self, server: &ServerKey, handle: Server, dirs: impl IntoIterator<Item = String>) {
        let mut needed: Vec<String> = dirs
            .into_iter()
            .filter(|dir| {
                !dir.is_empty()
                    && matches!(
                        self.by_dir.get(&branch_key(server, dir)),
                        None | Some(Branch::Observed | Branch::LocalReading)
                    )
            })
            .collect();
        if needed.is_empty() {
            return;
        }
        needed.sort_unstable();
        needed.dedup();
        let mut pending = self.coordinated.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = pending.iter_mut().find(|req| req.server == *server) {
            for dir in needed {
                if !existing.dirs.contains(&dir) {
                    existing.dirs.push(dir);
                }
            }
            existing.handle = handle;
            return;
        }
        pending.push(CoordinatedRequest { server: server.clone(), handle, dirs: needed });
    }

    /// Moves queued owner-server requests into `by_dir`/`queue`, keeping each owning `Server`.
    pub(super) fn drain_owner_requests(&mut self) {
        let coordinated = std::mem::take(&mut *self.coordinated.lock().unwrap_or_else(|e| e.into_inner()));
        for request in coordinated {
            let server = request.server;
            let _ = self.owner_servers.insert(server.clone(), request.handle);
            for dir in request.dirs {
                if dir.is_empty() {
                    continue;
                }
                let k = branch_key(&server, &dir);
                match self.by_dir.entry(k.clone()) {
                    Entry::Vacant(slot) => {
                        slot.insert(Branch::Queued { failures: 0, since: None, skeleton: false });
                        let _ = self.coordinated_keys.insert(k.clone());
                        self.queue.push((k, dir));
                    }
                    Entry::Occupied(mut slot) if matches!(slot.get(), Branch::Observed | Branch::LocalReading) => {
                        slot.insert(Branch::Queued { failures: 0, since: None, skeleton: false });
                        let _ = self.coordinated_keys.insert(k.clone());
                        self.queue.push((k, dir));
                    }
                    Entry::Occupied(_) => {}
                }
            }
        }
    }
}
