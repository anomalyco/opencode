//! Scoped in-flight `AbortController` tagging for `wasm32` JSPI fibers.
//!
//! A tag installed with [`with_abort_tag`] attaches to `fetch` calls started synchronously inside
//! its scope and suspends while the fiber waits on a JS promise, so sibling fibers running on the
//! same thread never inherit another task's tag.

#![cfg(target_arch = "wasm32")]
#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct ActiveAbort {
    id: u64,
    tag: String,
    controller: web_sys::AbortController,
    aborted: Rc<Cell<bool>>,
}

thread_local! {
    static ABORT_TAG: RefCell<Option<(String, Rc<Cell<bool>>)>> = const { RefCell::new(None) };
    static ACTIVE_ABORTS: RefCell<Vec<ActiveAbort>> = const { RefCell::new(Vec::new()) };
    static NEXT_ABORT_ID: Cell<u64> = const { Cell::new(1) };
}

struct TagScopeGuard(Option<(String, Rc<Cell<bool>>)>);

impl Drop for TagScopeGuard {
    fn drop(&mut self) {
        ABORT_TAG.with_borrow_mut(|slot| *slot = self.0.take());
    }
}

/// Suspends `ABORT_TAG` while a JSPI fiber waits so sibling fibers never inherit its tag.
pub(crate) struct InFlightAbortGuard {
    id: Option<u64>,
    saved_tag: Option<(String, Rc<Cell<bool>>)>,
}

impl Drop for InFlightAbortGuard {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            ACTIVE_ABORTS.with_borrow_mut(|active| active.retain(|e| e.id != id));
        }
        if let Some(tag) = self.saved_tag.take() {
            ABORT_TAG.with_borrow_mut(|slot| *slot = Some(tag));
        }
    }
}

pub(crate) fn register_in_flight_abort(
    controller: Option<&web_sys::AbortController>,
) -> (InFlightAbortGuard, Option<Rc<Cell<bool>>>) {
    let saved_tag = ABORT_TAG.with_borrow_mut(Option::take);
    let (id, flag) = match (&saved_tag, controller) {
        (Some((tag, flag)), Some(controller)) => {
            let id = NEXT_ABORT_ID.with(|n| {
                let cur = n.get();
                n.set(cur.wrapping_add(1).max(1));
                cur
            });
            ACTIVE_ABORTS.with_borrow_mut(|active| {
                active.push(ActiveAbort {
                    id,
                    tag: tag.clone(),
                    controller: controller.clone(),
                    aborted: Rc::clone(flag),
                });
            });
            (Some(id), Some(Rc::clone(flag)))
        }
        (Some((_, flag)), None) => (None, Some(Rc::clone(flag))),
        (None, _) => (None, None),
    };
    (InFlightAbortGuard { id, saved_tag }, flag)
}

/// Runs `f` with `tag` attached to any `fetch` started synchronously inside it; returns
/// `(value, aborted)` where `aborted` is true iff [`abort_tag`]/[`abort_tag_prefix`] fired.
pub fn with_abort_tag<R>(tag: &str, f: impl FnOnce() -> R) -> (R, bool) {
    let flag = Rc::new(Cell::new(false));
    let prev = ABORT_TAG.with_borrow_mut(|slot| slot.replace((tag.to_owned(), Rc::clone(&flag))));
    let _guard = TagScopeGuard(prev);
    (f(), flag.get())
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
