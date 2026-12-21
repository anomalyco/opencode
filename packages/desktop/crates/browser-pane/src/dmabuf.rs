//! Linux: the engine's dmabuf frames, into each tab's surface. The engine copies every GPU frame
//! into a few dmabufs per tab, sends their descriptors once (`EngineMsg::DmabufPool`), then names
//! the buffer each frame is in (`EngineMsg::DmabufFrame`). Rune imports them on the app's Vulkan
//! device (`rune::native_surface::linux`); the app tells the engine once its GPU has read a frame
//! (`HostMsg::FrameRead`), and the engine writes that buffer again only after. When the app can't
//! show them, it says so (`HostMsg::DmabufFailed`) and the engine reads its frames back to BGRA.
//!
//! Everything goes to the connection the frame came on, never to a later engine's.

use std::collections::{HashMap, VecDeque};
use std::os::fd::OwnedFd;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, TryLockError};

use rune::native_surface::linux::{DRM_FORMAT_ARGB8888, Dmabuf, DmabufBuffer, DmabufPlane, import_target};

use crate::frame::TabSurface;
use crate::protocol::HostMsg;

/// Whether this app imports the engine's dmabufs: it does until an import fails.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Import {
    Wanted,
    Failed,
}

enum ImportEvent {
    Failed,
}

static IMPORT: Mutex<Import> = Mutex::new(Import::Wanted);

/// True when the import just failed, so the engine is told once.
fn step(state: &mut Import, event: ImportEvent) -> bool {
    match (*state, event) {
        (Import::Wanted, ImportEvent::Failed) => {
            *state = Import::Failed;
            true
        }
        (Import::Failed, ImportEvent::Failed) => false,
    }
}

fn dmabuf_disabled_by_env() -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    *DISABLED.get_or_init(|| {
        std::env::var_os("OPENCODE_BROWSER_DISABLE_DMABUF").is_some_and(|value| value == "1")
    })
}

/// The render node an engine started now copies its frames on, when this app imports dmabufs:
/// the GPU Rune draws the window on.
pub(crate) fn device() -> Option<String> {
    // A driver can import a buffer successfully and still display corrupted pixels.
    if dmabuf_disabled_by_env() {
        return None;
    }
    if *IMPORT.lock().unwrap_or_else(PoisonError::into_inner) == Import::Failed {
        return None;
    }
    let target = import_target()?;
    Some(target.render_node.unwrap_or_else(|| "/dev/dri/renderD128".into()))
}

/// Tells the engine on `tx` that its dmabufs can't be shown, once per app.
fn fail(tx: &Sender<HostMsg>, reason: String) {
    if step(&mut IMPORT.lock().unwrap_or_else(PoisonError::into_inner), ImportEvent::Failed) {
        std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("browser: can't show the engine's dmabufs ({reason}); asking for bgra\n")).ok();
    }
    tx.send(HostMsg::DmabufFailed { reason }).ok();
}

/// How the engine's frames have been arriving, so the change is logged once.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Frames {
    None,
    Dmabuf,
    Bgra,
}

impl Frames {
    pub(crate) fn step(&mut self, now: Frames) {
        if *self != now {
            std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("browser: page frames over {}\n", if now == Frames::Dmabuf { "dmabuf" } else { "bgra" })).ok();
            *self = now;
        }
    }
}

/// A buffer set as the engine describes it.
pub(crate) struct PoolInfo {
    pub tab_id: u64,
    pub pool: u64,
    pub buffers: u32,
    pub size: [u32; 2],
    pub stride: u32,
    pub offset: u32,
    pub modifier: u64,
}

/// One connection's buffer sets, by tab id, and its own sender.
pub(crate) struct Pools {
    tabs: HashMap<u64, (u64, Vec<Arc<DmabufBuffer>>)>,
    /// Last intentionally dropped pool id per tab (on hide/close), so an already-in-flight
    /// `DmabufFrame` for that pool releases its slot (`accepted: false`) without falsely tripping
    /// `DmabufFailed` or disarming the engine's first-frame watchdog.
    forgotten: HashMap<u64, u64>,
    /// Latest host-accepted BGRA `CpuFrame` id per tab on this connection, coalescing
    /// `HostMsg::FrameRead { pool: 0, accepted: true }` acks for Linux `State::Readback`.
    acked_bgra: HashMap<u64, u64>,
    tx: Sender<HostMsg>,
}

impl Pools {
    pub(crate) fn new(tx: Sender<HostMsg>) -> Self {
        Self { tabs: HashMap::new(), forgotten: HashMap::new(), acked_bgra: HashMap::new(), tx }
    }

    /// Installs the tab's buffer set. The buffers it replaces come back so the caller can drop
    /// them once the lock is released; every call replaces the tab's entry, should it have one.
    pub(crate) fn add(&mut self, info: PoolInfo, fds: Vec<OwnedFd>) -> Option<Vec<Arc<DmabufBuffer>>> {
        let replaced = self.tabs.remove(&info.tab_id).map(|(_, buffers)| buffers);
        self.forgotten.remove(&info.tab_id);
        self.acked_bgra.remove(&info.tab_id);
        if dmabuf_disabled_by_env() {
            fail(&self.tx, "disabled by OPENCODE_BROWSER_DISABLE_DMABUF=1".into());
            return replaced;
        }
        if fds.len() != info.buffers as usize {
            fail(&self.tx, format!("pool {} came with {} of {} descriptors", info.pool, fds.len(), info.buffers));
            return replaced;
        }
        let buffers = fds.into_iter().map(|fd| {
            let plane = DmabufPlane { fd, offset: info.offset, stride: info.stride, modifier: info.modifier };
            DmabufBuffer::new(plane, info.size, DRM_FORMAT_ARGB8888).map(Arc::new)
        });
        match buffers.collect::<Result<Vec<_>, _>>() {
            Ok(buffers) => match self.tabs.insert(info.tab_id, (info.pool, buffers)) {
                Some((_, old)) => Some(old),
                None => replaced,
            },
            Err(reason) => {
                fail(&self.tx, reason);
                replaced
            }
        }
    }

    /// Frees buffer slot(s) up to `frame_id` of `pool` without reporting an accepted frame
    /// delivery (used when a dmabuf frame is skipped due to a missing surface, pure-CPU skip, or
    /// forgotten pool).
    fn release_slot(tx: &Sender<HostMsg>, tab_id: u64, pool: u64, frame_id: u64) {
        tx.send(HostMsg::FrameRead { tab_id, pool, frame_id, accepted: false }).ok();
    }

    /// Shows frame `frame_id`, in buffer `slot` of `pool`, on `surface`. Returns `true` only
    /// when the frame was accepted onto `surface` (not skipped or failed).
    pub(crate) fn show(&self, surface: Option<&TabSurface>, tab_id: u64, frame_id: u64, pool: u64, slot: u32) -> bool {
        let tx = self.tx.clone();
        // A closed tab or pure-CPU surface reads nothing: release its slot without disarming the
        // engine's first-frame watchdog.
        let Some(surface) = surface else {
            Self::release_slot(&tx, tab_id, pool, frame_id);
            return false;
        };
        let Some(buffer) = self.tabs.get(&tab_id).filter(|(id, _)| *id == pool).and_then(|(_, b)| b.get(slot as usize)) else {
            if self.forgotten.get(&tab_id) == Some(&pool) {
                Self::release_slot(&tx, tab_id, pool, frame_id);
                return false;
            }
            fail(&tx, format!("frame {frame_id} names buffer {slot} of pool {pool}, which the app doesn't have"));
            return false;
        };
        let tx_read = tx.clone();
        match surface.push_gpu_frame(|ns| {
            let frame = Dmabuf::new(buffer.clone()).on_read(move |read| match read {
                Ok(()) => {
                    tx_read.send(HostMsg::FrameRead { tab_id, pool, frame_id, accepted: true }).ok();
                }
                Err(reason) => fail(&tx_read, reason),
            });
            ns.push_dmabuf(frame, frame_id)
        }) {
            Ok(true) => true,
            Ok(false) => {
                Self::release_slot(&tx, tab_id, pool, frame_id);
                false
            }
            Err(reason) => {
                fail(&self.tx, reason);
                false
            }
        }
    }

    /// Confirms host acceptance of a Linux `CpuFrame` (`pool == 0`) so Linux `State::Readback`
    /// disarms its watchdog only after the host actually decoded and pushed the frame onto the
    /// tab's surface. Coalesced per tab until `frame_id` resets or the tab's pool state resets.
    pub(crate) fn ack_bgra(&mut self, tab_id: u64, frame_id: u64) {
        let needs_ack = self.acked_bgra.get(&tab_id).is_none_or(|&prev| frame_id <= prev);
        if needs_ack {
            if self.tx.send(HostMsg::FrameRead { tab_id, pool: 0, frame_id, accepted: true }).is_ok() {
                if self.acked_bgra.len() >= 512 {
                    self.acked_bgra.clear();
                }
                self.acked_bgra.insert(tab_id, frame_id);
            }
        } else if let Some(prev) = self.acked_bgra.get_mut(&tab_id) {
            *prev = frame_id;
        }
    }

    /// The tab's buffers go while it hides (or switches to BGRA), keeping `forgotten` so an
    /// already-in-flight `DmabufFrame` for that pool releases its slot cleanly without falsely
    /// tripping `DmabufFailed`. The removed buffers come back so the caller can drop them once
    /// the lock is released.
    pub(crate) fn forget(&mut self, tab_id: u64) -> Option<Vec<Arc<DmabufBuffer>>> {
        let (pool_id, buffers) = self.tabs.remove(&tab_id)?;
        self.forgotten.insert(tab_id, pool_id);
        Some(buffers)
    }

    /// The tab closed permanently: drop live buffers, any `forgotten` tombstone, and BGRA ack
    /// state. The removed buffers come back so the caller can drop them once the lock is released.
    pub(crate) fn close(&mut self, tab_id: u64) -> Option<Vec<Arc<DmabufBuffer>>> {
        self.acked_bgra.remove(&tab_id);
        self.forgotten.remove(&tab_id);
        self.tabs.remove(&tab_id).map(|(_, buffers)| buffers)
    }
}

/// What the UI thread asks a tab's pool to do when it can't take the pools lock itself.
#[derive(Clone, Copy, Debug)]
pub(crate) enum PoolOp {
    Forget,
    Close,
}

impl PoolOp {
    fn run(self, pools: &mut Pools, tab_id: u64) -> Option<Vec<Arc<DmabufBuffer>>> {
        match self {
            Self::Forget => {
                pools.acked_bgra.remove(&tab_id);
                pools.forget(tab_id)
            }
            Self::Close => pools.close(tab_id),
        }
    }
}

/// At most this many UI-thread ops queue behind the rx thread's pools lock; a flood waits once.
const MAX_PENDING_OPS: usize = 32;

/// One connection's buffer sets, shared between the rx thread (which installs and shows them) and
/// the UI thread (which forgets them on hide/close). The UI thread never waits on the rx thread's
/// [`Pools`]: the op queues in `pending` instead, and the rx thread applies everything queued there
/// before it handles its next pool, frame or close message, so a forget still lands ahead of any
/// later [`Pools::show`] for that tab.
///
/// Lock order is fixed: `pools` then `pending`, never the other way round, so nothing can deadlock.
/// Each removed buffer leaves the lock inside its `Vec` and is dropped by the caller after.
pub(crate) struct SharedPools {
    pools: Mutex<Pools>,
    pending: Mutex<VecDeque<(u64, PoolOp)>>,
}

impl SharedPools {
    pub(crate) fn new(pools: Pools) -> Self {
        Self { pools: Mutex::new(pools), pending: Mutex::new(VecDeque::new()) }
    }

    /// The UI thread: drops `tab_id`'s buffers (keeping the `forget` tombstone), or queues the op
    /// when the rx thread holds the lock, and returns without waiting for the rx thread.
    pub(crate) fn request(&self, tab_id: u64, op: PoolOp) {
        let locked = self.pools.try_lock();
        let mut pools = match locked {
            Ok(pools) => pools,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return self.queue(tab_id, op),
        };
        let removed = self.apply(&mut pools, tab_id, op);
        drop(pools);
        drop(removed);
    }

    /// The rx thread: runs `f` on the pools with the UI's queued ops drained first (oldest first),
    /// then drops every removed buffer, `f`'s own included, only once the lock is released.
    pub(crate) fn settle(&self, f: impl FnOnce(&mut Pools) -> Option<Vec<Arc<DmabufBuffer>>>) {
        let mut pools = self.pools.lock().unwrap_or_else(PoisonError::into_inner);
        let mut removed = self.drain(&mut pools);
        if let Some(buffers) = f(&mut pools) {
            removed.push(buffers);
        }
        drop(pools);
        drop(removed);
        // Double-check once `pools` is free: an op the UI thread pushed just after our `drain` and
        // just before its own `try_lock` failed would otherwise wait for the next message. `pending`
        // is only peeked here and dropped before `pools` is taken, so the lock order still holds.
        while {
            let pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            !pending.is_empty()
        } {
            let mut pools = self.pools.lock().unwrap_or_else(PoisonError::into_inner);
            let extra = self.drain(&mut pools);
            drop(pools);
            drop(extra);
        }
    }

    /// The last op per tab wins: an earlier queued op for `tab_id` goes and the newest lands where
    /// it would have. A full queue drops `pending` before it ever waits for `pools`.
    fn queue(&self, tab_id: u64, op: PoolOp) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        pending.retain(|(id, _)| *id != tab_id);
        if pending.len() < MAX_PENDING_OPS {
            pending.push_back((tab_id, op));
            drop(pending);
            // Double-check once the op is queued: if the rx thread left `settle` between our
            // `try_lock` failing and this push, nothing later would wake the op. Taking the lock
            // now means the rx thread's tail check sees the op or this drain runs it.
            let locked = self.pools.try_lock();
            let mut pools = match locked {
                Ok(pools) => pools,
                Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(TryLockError::WouldBlock) => return,
            };
            let removed = self.drain(&mut pools);
            drop(pools);
            drop(removed);
            return;
        }
        drop(pending);
        let mut pools = self.pools.lock().unwrap_or_else(PoisonError::into_inner);
        let removed = self.apply(&mut pools, tab_id, op);
        drop(pools);
        drop(removed);
    }

    fn apply(&self, pools: &mut Pools, tab_id: u64, op: PoolOp) -> Vec<Vec<Arc<DmabufBuffer>>> {
        let mut removed = self.drain(pools);
        if let Some(buffers) = op.run(pools, tab_id) {
            removed.push(buffers);
        }
        removed
    }

    /// Swaps the queued ops out under `pending` (brief, and only ever while `pools` is held) and
    /// applies them to `pools` in the order the UI thread queued them.
    fn drain(&self, pools: &mut Pools) -> Vec<Vec<Arc<DmabufBuffer>>> {
        let queued = {
            let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            core::mem::take(&mut *pending)
        };
        let mut removed = Vec::new();
        for (tab_id, op) in queued {
            if let Some(buffers) = op.run(pools, tab_id) {
                removed.push(buffers);
            }
        }
        removed
    }
}
