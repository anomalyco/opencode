//! Scoped in-flight `AbortController` tagging for `wasm32` async `fetch` tasks.
//!
//! A tag installed with [`with_abort_tag_async`] is placed into thread-local storage only for the
//! synchronous duration of each `Future::poll` call and restored as soon as `poll` returns
//! `Pending` or `Ready`, so sibling tasks running on the same thread never inherit another task's
//! tag.

#![cfg(target_arch = "wasm32")]
#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

type TagEntry = (Rc<str>, Rc<Cell<bool>>);

struct ActiveAbort {
    id: u64,
    tag: Rc<str>,
    controller: web_sys::AbortController,
    aborted: Rc<Cell<bool>>,
}

thread_local! {
    static ABORT_TAG: RefCell<Option<TagEntry>> = const { RefCell::new(None) };
    static ACTIVE_ABORTS: RefCell<Vec<ActiveAbort>> = const { RefCell::new(Vec::new()) };
    static NEXT_ABORT_ID: Cell<u64> = const { Cell::new(1) };
}

struct TagScopeGuard(Option<TagEntry>);

impl Drop for TagScopeGuard {
    fn drop(&mut self) {
        ABORT_TAG.with_borrow_mut(|slot| *slot = self.0.take());
    }
}

/// Removes an in-flight `fetch` from `ACTIVE_ABORTS` on completion or drop, and aborts its
/// `AbortController` if the enclosing future is dropped before [`Self::finish`] is called.
pub(crate) struct InFlightAbortGuard {
    id: Option<u64>,
    controller: Option<web_sys::AbortController>,
}

impl InFlightAbortGuard {
    /// Marks the request settled so dropping the guard only unregisters it without aborting.
    pub(crate) fn finish(&mut self) {
        self.controller = None;
    }
}

impl Drop for InFlightAbortGuard {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            ACTIVE_ABORTS.with_borrow_mut(|active| active.retain(|e| e.id != id));
        }
        if let Some(controller) = self.controller.take() {
            controller.abort();
        }
    }
}

/// Returns `true` when the enclosing [`with_abort_tag_async`] scope has already been aborted.
pub(crate) fn is_current_aborted() -> bool {
    ABORT_TAG.with_borrow(|slot| slot.as_ref().is_some_and(|(_, flag)| flag.get()))
}

pub(crate) fn register_in_flight_abort(
    controller: Option<&web_sys::AbortController>,
) -> (InFlightAbortGuard, Option<Rc<Cell<bool>>>) {
    // Clone rather than take so sequential `fetch` calls within one `with_abort_tag_async` scope
    // all share the same tag and abort flag; `TagScopeGuard` clears TLS when `poll` returns.
    let current = ABORT_TAG.with_borrow(Clone::clone);
    let (id, flag) = match (current, controller) {
        (Some((tag, flag)), Some(controller)) => {
            let id = NEXT_ABORT_ID.with(|n| {
                let cur = n.get();
                n.set(cur.wrapping_add(1).max(1));
                cur
            });
            ACTIVE_ABORTS.with_borrow_mut(|active| {
                active.push(ActiveAbort {
                    id,
                    tag,
                    controller: controller.clone(),
                    aborted: Rc::clone(&flag),
                });
            });
            (Some(id), Some(flag))
        }
        (Some((_, flag)), None) => (None, Some(flag)),
        (None, _) => (None, None),
    };
    (InFlightAbortGuard { id, controller: controller.cloned() }, flag)
}

/// Polls `fut` with `tag` attached to every `fetch` started inside its polls; returns
/// `(value, aborted)` where `aborted` is true iff [`abort_tag`]/[`abort_tag_prefix`] fired.
pub async fn with_abort_tag_async<F: Future>(tag: &str, fut: F) -> (F::Output, bool) {
    let flag = Rc::new(Cell::new(false));
    let entry: TagEntry = (Rc::from(tag), Rc::clone(&flag));
    let mut fut = std::pin::pin!(fut);
    let out = std::future::poll_fn(|cx| {
        let prev = ABORT_TAG.with_borrow_mut(|slot| slot.replace((Rc::clone(&entry.0), Rc::clone(&entry.1))));
        let _guard = TagScopeGuard(prev);
        fut.as_mut().poll(cx)
    })
    .await;
    (out, flag.get())
}

/// Aborts every in-flight `fetch` registered under `tag`, returning how many were cancelled.
pub fn abort_tag(tag: &str) -> usize {
    abort_matching(|entry_tag| entry_tag == tag)
}

/// Aborts every in-flight `fetch` whose tag starts with `prefix`, returning how many were cancelled.
pub fn abort_tag_prefix(prefix: &str) -> usize {
    abort_matching(|entry_tag| entry_tag.starts_with(prefix))
}

fn abort_matching(matches: impl Fn(&str) -> bool) -> usize {
    if !ACTIVE_ABORTS.with_borrow(|active| active.iter().any(|e| matches(&e.tag))) {
        return 0;
    }
    let controllers: Vec<web_sys::AbortController> = ACTIVE_ABORTS.with_borrow(|active| {
        active
            .iter()
            .filter(|e| matches(&e.tag))
            .map(|e| {
                e.aborted.set(true);
                e.controller.clone()
            })
            .collect()
    });
    for controller in &controllers {
        controller.abort();
    }
    controllers.len()
}
