//! Non-generic code-block wrap override cache and [`CodeSourceRef`] / [`CodeWrap`] helpers
//! outlined from [`super`].

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use opencode_kit::model::SharedStr;

use super::{CodeSourceRef, CodeWrap, active_code_source, assistant_part, intern_scope};

const OVERRIDES_CACHE_LEN: usize = 8;

struct OverridesCacheEntry {
    scope: Rc<str>,
    row_stamp: u64,
    has_unwrap: bool,
    map_len: usize,
    map_ptr: usize,
    overrides: Option<Rc<HashMap<String, bool>>>,
}

struct OverridesCache {
    slots: [Option<OverridesCacheEntry>; OVERRIDES_CACHE_LEN],
    next: usize,
}

thread_local! {
    static OVERRIDES_CACHE: RefCell<OverridesCache> = const {
        RefCell::new(OverridesCache {
            slots: [const { None }; OVERRIDES_CACHE_LEN],
            next: 0,
        })
    };
    static OVERRIDES_REST_HOOK: Cell<bool> = const { Cell::new(false) };
}

pub(super) mod ops {
    use std::collections::HashMap;

    use opencode_kit::model::Transcript;

    use crate::TimelineHost;

    pub(in crate::style::wrap) trait WrapOps: 'static {
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript));
        fn code_wrap_overrides(&self) -> Option<&HashMap<String, bool>>;
        fn code_wrap_row_info(&self, row_key: &str) -> (u64, bool);
        fn wrap_code_blocks(&self) -> bool;
    }

    const _: Option<&dyn WrapOps> = None;

    impl<S: TimelineHost> WrapOps for S {
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) {
            let _ = <S as TimelineHost>::with_transcript(self, session, f);
        }

        fn code_wrap_overrides(&self) -> Option<&HashMap<String, bool>> {
            <S as TimelineHost>::code_wrap_overrides(self)
        }

        fn code_wrap_row_info(&self, row_key: &str) -> (u64, bool) {
            <S as TimelineHost>::code_wrap_row_info(self, row_key)
        }

        fn wrap_code_blocks(&self) -> bool {
            <S as TimelineHost>::wrap_code_blocks(self)
        }
    }
}

fn clear_overrides_cache_on_rest() {
    OVERRIDES_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                cache.slots = [const { None }; OVERRIDES_CACHE_LEN];
                cache.next = 0;
            }
        })
        .ok();
}

fn ensure_overrides_rest_hook() {
    OVERRIDES_REST_HOOK
        .try_with(|done| {
            if !done.replace(true) {
                rune::register_thread_rest_hook(clear_overrides_cache_on_rest);
            }
        })
        .ok();
}

/// Returns cached `<scope>:*` wrap overrides without scanning the global map on every rebuild.
/// `for_each_code_wrap_row` indexes every `:` prefix (including `-m-`, `-v-`, and `-md-` scopes),
/// so `(0, false)` skips the scan (relying on the 64-bit `DefaultHasher` wrapping sum, where a
/// non-empty all-wrapped row collides with `0` at `~2^-64`, matching `code_wrap_session_stamp`).
fn scoped_wrap_overrides(
    s: &dyn ops::WrapOps,
    scope: &str,
    scope_rc: &Rc<str>,
) -> Option<Rc<HashMap<String, bool>>> {
    let m = s.code_wrap_overrides().filter(|m| !m.is_empty())?;
    let (row_stamp, has_unwrap) = s.code_wrap_row_info(scope);
    if row_stamp == 0 && !has_unwrap {
        return None;
    }
    let map_len = m.len();
    let map_ptr = std::ptr::from_ref(m).addr();
    if let Some(hit) = OVERRIDES_CACHE
        .try_with(|cell| {
            cell.try_borrow().ok().and_then(|cache| {
                cache.slots.iter().flatten().find_map(|e| {
                    (e.row_stamp == row_stamp
                        && e.has_unwrap == has_unwrap
                        && e.map_len == map_len
                        && e.map_ptr == map_ptr
                        && e.scope.as_ref() == scope)
                        .then(|| e.overrides.as_ref().map(Rc::clone))
                })
            })
        })
        .ok()
        .flatten()
    {
        return hit;
    }
    let mut scoped = HashMap::new();
    for (k, &on) in m {
        if k.strip_prefix(scope).is_some_and(|r| r.starts_with(':')) {
            scoped.insert(k.clone(), on);
        }
    }
    let overrides = (!scoped.is_empty()).then(|| Rc::new(scoped));
    ensure_overrides_rest_hook();
    OVERRIDES_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                let idx = cache
                    .slots
                    .iter()
                    .position(|slot| {
                        slot.as_ref()
                            .is_some_and(|e| e.map_ptr == map_ptr && e.scope.as_ref() == scope)
                    })
                    .unwrap_or_else(|| {
                        let i = cache.next;
                        cache.next = (i + 1) % OVERRIDES_CACHE_LEN;
                        i
                    });
                cache.slots[idx] = Some(OverridesCacheEntry {
                    scope: Rc::clone(scope_rc),
                    row_stamp,
                    has_unwrap,
                    map_len,
                    map_ptr,
                    overrides: overrides.as_ref().map(Rc::clone),
                });
            }
        })
        .ok();
    overrides
}

#[inline(never)]
pub(super) fn code_source_for_part(
    s: &dyn ops::WrapOps,
    session: &str,
    message: &str,
    part: usize,
    len: usize,
    expected_epoch: u64,
) -> Option<CodeSourceRef> {
    let mut append_epoch = None;
    s.visit_transcript(session, &mut |t| {
        append_epoch = assistant_part(t, message, part).and_then(|(epoch, text)| {
            (epoch.get() == expected_epoch && text.len() >= len).then_some(epoch)
        });
    });
    let append_epoch = append_epoch?;
    Some(CodeSourceRef {
        session: SharedStr::new(session),
        message: SharedStr::new(message),
        part,
        start: 0,
        end: len,
        append_epoch,
    })
}

#[inline(never)]
pub(super) fn code_wrap_of(s: &dyn ops::WrapOps, scope: &str) -> CodeWrap {
    let scope_rc = intern_scope(scope);
    let overrides = scoped_wrap_overrides(s, scope, &scope_rc);
    CodeWrap {
        default: s.wrap_code_blocks(),
        scope: scope_rc,
        overrides,
        overflow_frame: None,
        source: active_code_source(scope),
    }
}
