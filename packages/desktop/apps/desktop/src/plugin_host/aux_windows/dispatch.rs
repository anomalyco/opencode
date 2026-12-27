//! Auxiliary-window native UI callback routing via Rune's `Script::set_event_router`,
//! `Script::with_event_tag`, and owned deferrable [`RoutedEvent`].
//!
//! Every callback built while rendering an auxiliary window (`onPress`, `onHover`, `onDrag`,
//! `onLink`, `onScroll`, `HostNode` handlers, `ui.virtualList` rows, and JSX `__rune_jsx`
//! elements) captures that window's unique `mailbox_key` tag. When fired from the floating
//! auxiliary display shell, the router defers the owned `RoutedEvent` onto the parent window's
//! `App` via `parent.update(...)` + `cx::enter(parent_app)`, with zero overhead on untagged
//! main-window renders.

use std::cell::RefCell;
use std::rc::Rc;

use rune::{AppHandle, Tx};
use rune_psychoscript::{EventRouter, RoutedEvent, Script};
use rustc_hash::FxHashMap;

use crate::App;
use crate::plugin_host::{cx, requests};

#[derive(Clone)]
struct AuxTarget {
    plugin_id: Rc<str>,
    window_id: String,
    vm_id: u64,
    parent: AppHandle<App>,
}

struct DeferredEvent {
    vm_id: u64,
    event: RoutedEvent,
}

thread_local! {
    /// Active auxiliary-window targets keyed by unique `mailbox_key` (event tag).
    static TARGETS: RefCell<FxHashMap<u64, AuxTarget>> = RefCell::new(FxHashMap::default());
    /// UI-thread queue of deferred `RoutedEvent`s waiting to execute on the parent `App`,
    /// keyed by `mailbox_key` so multiple parent windows and reopens never collide.
    static DISPATCH_QUEUE: RefCell<FxHashMap<u64, Vec<DeferredEvent>>> = RefCell::new(FxHashMap::default());
    /// Shared process-wide `EventRouter` handle reused across all scripts with auxiliary windows.
    static ROUTER: EventRouter = Rc::new(route_event);
}

fn shared_router() -> EventRouter {
    ROUTER.with(Rc::clone)
}

/// Drops any registered target and queued callbacks for a closed, reopened, or reaped auxiliary
/// window (`mailbox_key`).
pub(super) fn clear_dispatched(mailbox_key: u64) {
    TARGETS.with(|t| {
        t.borrow_mut().remove(&mailbox_key);
    });
    DISPATCH_QUEUE.with(|q| {
        q.borrow_mut().remove(&mailbox_key);
    });
}

fn route_event(tag: u64, event: RoutedEvent, tx: Option<&mut Tx>) -> bool {
    let Some(target) = TARGETS.with(|t| t.borrow().get(&tag).cloned()) else {
        return false;
    };
    // Already running inside the owning parent window's `cx::enter` (e.g. `onScroll` delivered
    // during `Script::poll` on the parent): execute synchronously.
    let on_parent = cx::with_app(|app| !super::is_aux(app)).unwrap_or(false);
    if on_parent {
        return event.run(tx);
    }
    // Fired on the lightweight auxiliary display window: defer onto the owning parent `App`.
    DISPATCH_QUEUE.with(|q| {
        q.borrow_mut().entry(tag).or_default().push(DeferredEvent {
            vm_id: target.vm_id,
            event,
        });
    });
    let drain_p = target.plugin_id.to_string();
    let drain_w = target.window_id;
    target.parent.update(move |parent_app: &mut App, parent_tx: &mut Tx| {
        drain_dispatched(parent_app, tag, &drain_p, &drain_w, parent_tx);
    });
    true
}

/// Executes `f` with `script`'s native `EventRouter` attached and `mailbox_key` pushed as the
/// active event tag so every UI callback created during the auxiliary window render routes onto
/// `parent_app` instead of the aux display shell.
pub(super) fn with_event_routing<R>(
    script: &Script,
    mailbox_key: u64,
    plugin_id: Rc<str>,
    window_id: String,
    vm_id: u64,
    parent_app: Option<AppHandle<App>>,
    f: impl FnOnce() -> R,
) -> R {
    let Some(parent) = parent_app else {
        return f();
    };
    TARGETS.with(|t| {
        t.borrow_mut().insert(
            mailbox_key,
            AuxTarget { plugin_id, window_id, vm_id, parent },
        );
    });
    script.set_event_router(Some(shared_router()));
    script.with_event_tag(mailbox_key, f)
}

/// Executes queued auxiliary-window [`RoutedEvent`]s against the owning parent `App`.
fn drain_dispatched(app: &mut App, mailbox_key: u64, plugin_id: &str, window_id: &str, tx: &mut Tx) {
    let events = DISPATCH_QUEUE.with(|q| q.borrow_mut().remove(&mailbox_key).unwrap_or_default());
    if events.is_empty() {
        return;
    }
    let key = (Rc::<str>::from(plugin_id), window_id.to_owned());
    let mut ran = false;
    for item in events {
        // Verify the auxiliary window is still open at this exact `mailbox_key`, plugin, and VM.
        let live_window = app
            .kernel
            .slots
            .get(&super::AUX_MANAGER)
            .entries
            .get(&key)
            .is_some_and(|e| {
                e.phase.mailbox_key() == Some(mailbox_key)
                    && e.vm_id == Some(item.vm_id)
                    && e.phase.is_open()
            });
        if !live_window {
            continue;
        }
        let Some(i) = app.plugins.find(plugin_id) else {
            continue;
        };
        let Some(script) = app.plugins.list[i].adopted_script() else {
            continue;
        };
        if script.vm_id() != Some(item.vm_id) {
            continue;
        }
        if cx::enter(app, || item.event.run(Some(&mut *tx))) {
            ran = true;
        }
    }
    if ran {
        requests::carry_out(app, tx);
        let _ = super::sync_renders(app, tx);
        crate::plugin_host::bump();
        tx.instant();
    }
}
