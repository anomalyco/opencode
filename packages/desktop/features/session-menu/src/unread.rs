//! "Mark as unread", scoped to the server and root session. The server's viewed watermark cannot
//! go backwards (`shell/notifications/notification.tsx`), so it keeps the mark on its own
//! (`experimental.unread`) and this is the app's copy: a mark set here goes to the server, and what
//! the server says lands here (`session::meta::marks`). Windows share
//! the set; SQLite saves it through the existing state writer and `opencode.global.dat` is part
//! of the in-memory boot packet, so first-frame context menus hydrate without waiting on stage B.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use opencode_kit::client::Write;
use opencode_kit::json::__serde::de::Deserialize;
use opencode_kit::servers::ServerKey;

use crate::Menus;
use crate::host::SessionMenuHost;

pub const NAMESPACE: &str = "opencode.global.dat";
pub const KEY: &str = "notification.manual-unread";

type Marks = BTreeMap<String, BTreeSet<String>>;

#[derive(Default)]
enum State {
    #[default]
    Waiting,
    /// Hydrated from the in-memory boot packet before full storage finished opening; reconciled
    /// once `storage_ready()` lands.
    Booted { marks: Marks, generation: u64 },
    /// Mutated by the user while on the boot packet; writes are already queued to storage, so
    /// `HydrateReady` promotes directly to `Ready` without clobbering the live edit.
    BootedDirty { marks: Marks, generation: u64 },
    /// Reconciled with full storage (`storage_ready() == true`).
    Ready { marks: Marks, generation: u64 },
}

enum Event<'a> {
    HydrateBoot(Marks),
    HydrateReady(Marks),
    Set(&'a str, &'a str, bool),
}

fn apply_mark(marks: &mut Marks, server: &str, session: &str, on: bool) -> bool {
    let changed = if on {
        marks.entry(server.to_owned()).or_default().insert(session.to_owned())
    } else {
        marks.get_mut(server).is_some_and(|set| set.remove(session))
    };
    if changed && marks.get(server).is_some_and(BTreeSet::is_empty) {
        marks.remove(server);
    }
    changed
}

impl State {
    fn step(&mut self, event: Event<'_>) -> Option<serde_json::Value> {
        match (std::mem::take(self), event) {
            (Self::Waiting, Event::HydrateBoot(marks)) => {
                *self = Self::Booted { marks, generation: 1 };
            }
            (Self::Waiting, Event::HydrateReady(marks)) => {
                *self = Self::Ready { marks, generation: 1 };
            }
            (Self::Booted { marks, generation }, Event::HydrateReady(stored)) => {
                let generation = if stored == marks { generation } else { generation + 1 };
                *self = Self::Ready { marks: stored, generation };
            }
            (Self::BootedDirty { marks, generation }, Event::HydrateReady(_)) => {
                *self = Self::Ready { marks, generation };
            }
            (Self::Booted { mut marks, generation }, Event::Set(server, session, on)) => {
                if apply_mark(&mut marks, server, session, on) {
                    let value = serde_json::json!(&marks);
                    *self = Self::BootedDirty { marks, generation: generation + 1 };
                    return Some(value);
                }
                *self = Self::Booted { marks, generation };
            }
            (Self::BootedDirty { mut marks, mut generation }, Event::Set(server, session, on)) => {
                let out = apply_mark(&mut marks, server, session, on).then(|| {
                    generation += 1;
                    serde_json::json!(&marks)
                });
                *self = Self::BootedDirty { marks, generation };
                return out;
            }
            (Self::Ready { mut marks, mut generation }, Event::Set(server, session, on)) => {
                let out = apply_mark(&mut marks, server, session, on).then(|| {
                    generation += 1;
                    serde_json::json!(&marks)
                });
                *self = Self::Ready { marks, generation };
                return out;
            }
            (state, _) => {
                *self = state;
            }
        }
        None
    }

    fn generation(&self) -> Option<u64> {
        match self {
            Self::Waiting => None,
            Self::Booted { generation, .. } | Self::BootedDirty { generation, .. } | Self::Ready { generation, .. } => Some(*generation),
        }
    }

    fn has(&self, server: &str, id: &str) -> bool {
        match self {
            Self::Waiting => false,
            Self::Booted { marks, .. } | Self::BootedDirty { marks, .. } | Self::Ready { marks, .. } => {
                marks.get(server).is_some_and(|set| set.contains(id))
            }
        }
    }
}

thread_local! {
    static MANUAL: RefCell<State> = const { RefCell::new(State::Waiting) };
}

fn ready_generation() -> Option<u64> {
    MANUAL.with_borrow(|state| match state {
        State::Ready { generation, .. } => Some(*generation),
        _ => None,
    })
}

fn parse_marks(value: Option<serde_json::Value>) -> Marks {
    value.and_then(|v| Marks::deserialize(&v).ok()).unwrap_or_default()
}

enum Hydrate {
    None(Option<u64>),
    PromoteDirty,
    ReadBoot,
    ReadReady,
}

fn apply_hydrate(event: Event<'_>) -> Option<u64> {
    MANUAL.with_borrow_mut(|state| {
        state.step(event);
        state.generation()
    })
}

/// Writes `generation` as the observed manual-unread hydration generation on `menus`.
pub fn set_generation(menus: &mut Menus, generation: u64) {
    menus.unread_generation = generation;
}

/// Host-free manual-unread hydration that loads from the boot packet immediately and reconciles
/// once full storage is ready; advances `*generation` and returns `true` when it changes.
pub fn poll_with(
    generation: &mut u64,
    storage_ready: bool,
    boot_readable: bool,
    read_json: &mut dyn FnMut(&str, &str) -> Option<serde_json::Value>,
) -> bool {
    let action = MANUAL.with_borrow(|state| match state {
        State::BootedDirty { .. } if storage_ready => Hydrate::PromoteDirty,
        State::Waiting | State::Booted { .. } if storage_ready => Hydrate::ReadReady,
        State::Waiting if boot_readable => Hydrate::ReadBoot,
        _ => Hydrate::None(state.generation()),
    });
    // Drop the `MANUAL` borrow before invoking `read_json` so re-entrant readers (such as
    // `has_manual` or `current_generation`) never hit a `RefCell` borrow panic; `State::step`
    // preserves any re-entrant transition to `BootedDirty` or `Ready`.
    let next = match action {
        Hydrate::None(next) => next,
        Hydrate::PromoteDirty => apply_hydrate(Event::HydrateReady(Marks::default())),
        Hydrate::ReadBoot => {
            apply_hydrate(Event::HydrateBoot(parse_marks(read_json(NAMESPACE, KEY))))
        }
        Hydrate::ReadReady => {
            apply_hydrate(Event::HydrateReady(parse_marks(read_json(NAMESPACE, KEY))))
        }
    };
    let Some(next) = next else {
        return false;
    };
    if *generation == next {
        return false;
    }
    *generation = next;
    true
}

/// Hydrates manual unread marks from the boot packet immediately and reconciles once full storage
/// is ready; returns `true` when this window's observed generation changed.
pub fn poll(host: &mut dyn SessionMenuHost) -> bool {
    if let Some(generation) = ready_generation() {
        if host.menus().unread_generation == generation {
            return false;
        }
        set_generation(host.menus_mut(), generation);
        return true;
    }
    let storage_ready = host.storage_ready();
    let boot_readable = storage_ready || host.storage_boot_readable();
    let mut generation = host.menus().unread_generation;
    let changed = poll_with(
        &mut generation,
        storage_ready,
        boot_readable,
        &mut |namespace: &str, key: &str| host.storage_read_json(namespace, key),
    );
    if !changed {
        return false;
    }
    set_generation(host.menus_mut(), generation);
    true
}

/// Monotonic manual-unread generation for in-process view caches.
pub fn current_generation() -> u64 {
    MANUAL.with_borrow(|state| state.generation().unwrap_or(0))
}

/// Approximate heap bytes retained by the UI-thread manual-unread mark cache.
pub fn estimated_bytes() -> usize {
    MANUAL.with(|cell| {
        let Ok(state) = cell.try_borrow() else {
            return 0;
        };
        let marks = match &*state {
            State::Waiting => return 0,
            State::Booted { marks, .. }
            | State::BootedDirty { marks, .. }
            | State::Ready { marks, .. } => marks,
        };
        let mut total =
            marks.len().saturating_mul(size_of::<(String, BTreeSet<String>)>().saturating_mul(2));
        for (srv, set) in marks {
            total = total
                .saturating_add(srv.capacity())
                .saturating_add(set.len().saturating_mul(size_of::<String>().saturating_mul(2)));
            for sid in set {
                total = total.saturating_add(sid.capacity());
            }
        }
        total
    })
}

/// Whether the manual unread marks have loaded (`manualReady`).
pub fn ready(host: &dyn SessionMenuHost) -> bool {
    host.menus().unread_generation != 0
}

/// The sessions on `server` manually marked unread.
pub fn marked(server: &ServerKey) -> Vec<String> {
    MANUAL.with_borrow(|state| match state {
        State::Waiting => Vec::new(),
        State::Booted { marks, .. } | State::BootedDirty { marks, .. } | State::Ready { marks, .. } => {
            marks.get(server.as_str()).into_iter().flatten().cloned().collect()
        }
    })
}

/// Whether `(server, id)` is manually marked unread in the thread-local cache, without checking a
/// window's observed `unread_generation`.
pub fn has_manual(server: &ServerKey, id: &str) -> bool {
    MANUAL.with_borrow(|state| state.has(server.as_str(), id))
}

/// Whether `(server, id)` is manually marked unread.
pub fn manual(host: &dyn SessionMenuHost, server: &ServerKey, id: &str) -> bool {
    host.menus().unread_generation != 0 && has_manual(server, id)
}

/// Host side effects requested by [`set_with`] outside the `MANUAL` `RefCell` borrow.
pub enum StoreOp<'a> {
    Poll,
    /// Tells `server`.
    Send { server: &'a ServerKey, root: &'a str, on: bool },
    Write { namespace: &'static str, key: &'static str, value: &'a serde_json::Value },
    TouchPeers,
}

/// Host side effects requested by [`read_with`] outside the `MANUAL` `RefCell` borrow.
pub enum ReadOp<'a> {
    Store(StoreOp<'a>),
    MarkViewed(&'a str),
}

fn dispatch_host(host: &mut dyn SessionMenuHost, op: StoreOp<'_>) {
    match op {
        StoreOp::Poll => {
            poll(host);
        }
        StoreOp::Write { namespace, key, value } => host.storage_write_json(namespace, key, value),
        StoreOp::TouchPeers => host.touch_peers(),
        StoreOp::Send { server, root, on } => {
            host.with_server(server, &mut |host| {
                host.write_server_quiet(Write::MarkUnread { session: root.to_owned(), on });
            });
        }
    }
}

/// Keeps what `server` said of `root`'s mark without a [`SessionMenuHost`], invoking `on_op` only
/// after releasing the `MANUAL` `RefCell` borrow; `true` when it changed.
pub fn landed_with(server: &ServerKey, root: &str, on: bool, on_op: &mut dyn FnMut(StoreOp<'_>)) -> bool {
    on_op(StoreOp::Poll);
    let Some(value) = MANUAL.with_borrow_mut(|state| state.step(Event::Set(server.as_str(), root, on))) else {
        return false;
    };
    on_op(StoreOp::Write { namespace: NAMESPACE, key: KEY, value: &value });
    on_op(StoreOp::Poll);
    on_op(StoreOp::TouchPeers);
    true
}

/// Keeps what `server` said of `root`'s mark; `true` when it changed.
pub fn landed(host: &mut dyn SessionMenuHost, server: &ServerKey, root: &str, on: bool) -> bool {
    landed_with(server, root, on, &mut |op| dispatch_host(host, op))
}

/// Sets or clears the manual-unread mark for `(server, root)` without a [`SessionMenuHost`],
/// invoking `on_op` only after releasing the `MANUAL` `RefCell` borrow.
pub fn set_with(server: &ServerKey, root: &str, on: bool, on_op: &mut dyn FnMut(StoreOp<'_>)) {
    if landed_with(server, root, on, on_op) {
        on_op(StoreOp::Send { server, root, on });
    }
}

/// Sets or clears the manual-unread mark for `(server, root)`, here and on the server.
pub fn set(host: &mut dyn SessionMenuHost, server: &ServerKey, root: &str, on: bool) {
    set_with(server, root, on, &mut |op| dispatch_host(host, op));
}

/// Marks `root` as read on `server` without a [`SessionMenuHost`], clearing any manual unread mark
/// and emitting [`ReadOp::MarkViewed`] outside the `MANUAL` `RefCell` borrow.
pub fn read_with(server: &ServerKey, root: &str, on_op: &mut dyn FnMut(ReadOp<'_>)) {
    set_with(server, root, false, &mut |op| on_op(ReadOp::Store(op)));
    on_op(ReadOp::MarkViewed(root));
}

/// Marks `id`'s root session as read on the currently checked-out server (clearing any manual
/// unread mark and advancing the server's viewed watermark if unread, `markRead`).
pub fn read(host: &mut dyn SessionMenuHost, id: &str) {
    let root = host.root_of(id).to_owned();
    let server = host.active_server();
    read_with(&server, &root, &mut |op| match op {
        ReadOp::Store(store) => dispatch_host(host, store),
        ReadOp::MarkViewed(root_id) => host.mark_viewed(root_id),
    });
}
