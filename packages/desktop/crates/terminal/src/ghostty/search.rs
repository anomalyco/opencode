//! Explicit lifecycle state machine for `libghostty-vt` live search (`vt/search.h`) and its
//! lifetime-bound [`SearchSnapshot`] view.

use std::ffi::c_void;
use std::ptr::NonNull;

use super::{OwnedRaw, OwnedTerminal, SelectionRef};
use crate::ffi::{self, *};

/// Typed owning handle for a `GhosttySearch` created via `ghostty_search_new`.
pub(super) struct SearchHandle(OwnedRaw);

impl SearchHandle {
    fn as_ptr(&self) -> GhosttySearch {
        self.0.as_ptr()
    }

    fn read_viewport_matches(&self, dst: &mut [GhosttySelection]) -> (GhosttyResult, usize) {
        let mut buf = if dst.is_empty() {
            GhosttySelectionBuffer {
                ptr: std::ptr::null_mut(),
                cap: 0,
                len: 0,
            }
        } else {
            GhosttySelectionBuffer {
                ptr: dst.as_mut_ptr(),
                cap: dst.len(),
                len: 0,
            }
        };
        // SAFETY: `self` owns a live `GhosttySearch` handle; `buf.ptr` is either `NULL` with
        // `cap == 0` (size query) or points to `buf.cap` initialized `GhosttySelection` entries.
        #[allow(unsafe_code)]
        let rc = unsafe {
            ffi::ghostty_search_get(
                self.as_ptr(),
                GHOSTTY_SEARCH_DATA_VIEWPORT_MATCHES,
                (&mut buf as *mut GhosttySelectionBuffer).cast::<c_void>(),
            )
        };
        (rc, buf.len)
    }
}

/// Explicit lifecycle state machine for a lazily allocated `GhosttySearch` handle attached to an
/// [`OwnedTerminal`]. Makes the illegal `(null, finding == true)` combination unrepresentable.
pub(super) enum SearchState {
    /// No `GhosttySearch` handle has been allocated yet.
    Uninit,
    /// Handle is allocated and attached to the owning terminal with its needle cleared.
    Idle(SearchHandle),
    /// Handle is allocated and actively tracking a non-empty needle.
    Active(SearchHandle),
}

enum SearchEvent<'a> {
    Clear,
    SetNeedle(&'a str),
    Select { older: bool },
    ReleaseIdle,
}

enum SearchEffect<'a> {
    None,
    ClearNeedle,
    ApplyNeedle(&'a str),
    StepMatch { older: bool },
    Release(SearchHandle),
}

impl SearchState {
    fn handle(&self) -> Option<&SearchHandle> {
        match self {
            Self::Uninit => None,
            Self::Idle(h) | Self::Active(h) => Some(h),
        }
    }

    fn is_active(&self) -> bool {
        matches!(self, Self::Active(_))
    }

    fn step<'a>(
        &mut self,
        event: SearchEvent<'a>,
        new_handle: Option<SearchHandle>,
    ) -> SearchEffect<'a> {
        let prev = std::mem::replace(self, Self::Uninit);
        let (next, effect) = match (prev, event) {
            (state @ (Self::Uninit | Self::Idle(_)), SearchEvent::Clear) => {
                (state, SearchEffect::None)
            }
            (Self::Active(h), SearchEvent::Clear) => (Self::Idle(h), SearchEffect::ClearNeedle),
            (Self::Uninit, SearchEvent::SetNeedle(needle)) => match new_handle {
                Some(h) => (Self::Active(h), SearchEffect::ApplyNeedle(needle)),
                None => (Self::Uninit, SearchEffect::None),
            },
            (Self::Idle(h) | Self::Active(h), SearchEvent::SetNeedle(needle)) => {
                (Self::Active(h), SearchEffect::ApplyNeedle(needle))
            }
            (Self::Active(h), SearchEvent::Select { older }) => {
                (Self::Active(h), SearchEffect::StepMatch { older })
            }
            (state @ (Self::Uninit | Self::Idle(_)), SearchEvent::Select { .. }) => {
                (state, SearchEffect::None)
            }
            (Self::Idle(handle), SearchEvent::ReleaseIdle) => {
                (Self::Uninit, SearchEffect::Release(handle))
            }
            (state @ (Self::Uninit | Self::Active(_)), SearchEvent::ReleaseIdle) => {
                (state, SearchEffect::None)
            }
        };
        *self = next;
        effect
    }
}

impl OwnedTerminal {
    /// Starts searching for `needle` (if non-empty) or clears the active search.
    /// Returns `true` when the search state is now active.
    pub(crate) fn find_set_needle(&mut self, needle: Option<&str>) -> bool {
        let event = match needle.filter(|n| !n.is_empty()) {
            Some(n) => SearchEvent::SetNeedle(n),
            None => SearchEvent::Clear,
        };
        let new_handle = if matches!(
            (&self.search, &event),
            (SearchState::Uninit, SearchEvent::SetNeedle(_))
        ) {
            self.alloc_search()
        } else {
            None
        };
        let effect = self.search.step(event, new_handle);
        self.apply_search_effect(effect);
        self.search.is_active()
    }

    /// Moves the selected search match toward older (`older == true`) or newer output.
    /// Returns `true` when a search was active and stepped.
    pub(crate) fn find_select(&mut self, older: bool) -> bool {
        let effect = self.search.step(SearchEvent::Select { older }, None);
        let stepped = matches!(effect, SearchEffect::StepMatch { .. });
        self.apply_search_effect(effect);
        stepped
    }

    /// Whether an inactive (`Idle`) `GhosttySearch` handle is retained and can be freed while idle.
    #[inline]
    pub(crate) fn has_idle_search(&self) -> bool {
        matches!(self.search, SearchState::Idle(_))
    }

    /// Frees an inactive (`Idle`) `GhosttySearch` handle so idle terminals release its C buffers.
    /// Active searches remain attached.
    pub(crate) fn release_idle_search(&mut self) {
        let effect = self.search.step(SearchEvent::ReleaseIdle, None);
        self.apply_search_effect(effect);
    }

    fn alloc_search(&self) -> Option<SearchHandle> {
        let mut raw: GhosttySearch = std::ptr::null_mut();
        // SAFETY: `self` is live and outlives the returned handle because `OwnedTerminal` declares
        // `search` before `raw`; `NULL` selects the default allocator; on success the non-null
        // pointer is paired with its matching destructor `ghostty_search_free`.
        #[allow(unsafe_code)]
        unsafe {
            if ffi::ghostty_search_new(std::ptr::null(), &mut raw, self.as_ptr()) != GHOSTTY_SUCCESS
            {
                return None;
            }
            NonNull::new(raw)
                .map(|ptr| SearchHandle(OwnedRaw::from_non_null(ptr, ffi::ghostty_search_free)))
        }
    }

    fn apply_search_effect(&mut self, effect: SearchEffect<'_>) {
        if let SearchEffect::Release(handle) = effect {
            drop(handle);
            return;
        }
        let Some(search) = self.search.handle() else {
            return;
        };
        let (opt, needle_val) = match effect {
            SearchEffect::None | SearchEffect::Release(_) => return,
            SearchEffect::ClearNeedle => (GHOSTTY_SEARCH_OPT_NEEDLE, None),
            SearchEffect::ApplyNeedle(needle) => (
                GHOSTTY_SEARCH_OPT_NEEDLE,
                Some(GhosttyString {
                    ptr: needle.as_ptr(),
                    len: needle.len(),
                }),
            ),
            SearchEffect::StepMatch { older: true } => (GHOSTTY_SEARCH_OPT_SELECT_NEXT, None),
            SearchEffect::StepMatch { older: false } => (GHOSTTY_SEARCH_OPT_SELECT_PREV, None),
        };
        let value = needle_val
            .as_ref()
            .map_or(std::ptr::null(), |s| (s as *const GhosttyString).cast());
        // SAFETY: `search` is live and attached to `self`, `&mut self` serializes access, and
        // `value` is either `NULL` (clear needle / select match) or a `GhosttyString` whose bytes
        // `ghostty_search_set` copies before returning.
        #[allow(unsafe_code)]
        unsafe {
            let _ = ffi::ghostty_search_set(search.as_ptr(), opt, value);
        }
    }

    /// Catches the live search up with the terminal and returns a lifetime-bound view over the
    /// current totals, selected match, and viewport matches.
    pub(crate) fn find_snapshot(&mut self) -> Option<SearchSnapshot<'_>> {
        let SearchState::Active(search) = &self.search else {
            return None;
        };
        let search_ptr = search.as_ptr();
        let mut total = 0usize;
        let mut index = 0usize;
        let mut selected = GhosttySelection::default();
        // SAFETY: `search_ptr` is live (`SearchState::Active`) and attached to `self`; `&mut self`
        // serializes access; each out-pointer matches its documented C type; when `SELECTED_MATCH`
        // succeeds, `selected` holds fresh untracked grid refs from `self`.
        #[allow(unsafe_code)]
        let (has_index, selected_match) = unsafe {
            let _ = ffi::ghostty_search_run(search_ptr);
            let _ = ffi::ghostty_search_get(
                search_ptr,
                GHOSTTY_SEARCH_DATA_TOTAL_MATCHES,
                (&mut total as *mut usize).cast(),
            );
            let has_index = ffi::ghostty_search_get(
                search_ptr,
                GHOSTTY_SEARCH_DATA_SELECTED_INDEX,
                (&mut index as *mut usize).cast(),
            ) == GHOSTTY_SUCCESS;
            let has_selected = ffi::ghostty_search_get(
                search_ptr,
                GHOSTTY_SEARCH_DATA_SELECTED_MATCH,
                (&mut selected as *mut GhosttySelection).cast(),
            ) == GHOSTTY_SUCCESS;
            (
                has_index,
                has_selected.then(|| SelectionRef::from_raw(self, selected)),
            )
        };
        let mut matches = Vec::new();
        let (rc, needed) = search.read_viewport_matches(&mut matches);
        if rc == GHOSTTY_OUT_OF_SPACE && needed > 0 {
            matches.resize(needed, GhosttySelection::default());
            let (rc2, filled) = search.read_viewport_matches(&mut matches);
            if rc2 == GHOSTTY_SUCCESS {
                matches.truncate(filled);
            } else {
                matches.clear();
            }
        }
        Some(SearchSnapshot {
            term: self,
            total,
            selected_index: has_index.then_some(index),
            selected_match,
            viewport_matches: matches,
        })
    }
}

/// Lifetime-bound view over the search totals, selected match, and viewport matches produced by
/// [`OwnedTerminal::find_snapshot`]. Borrows the terminal until dropped so no untracked
/// `GhosttyGridRef` inside `viewport_matches` can survive a terminal mutation.
pub(crate) struct SearchSnapshot<'term> {
    term: &'term OwnedTerminal,
    total: usize,
    selected_index: Option<usize>,
    selected_match: Option<SelectionRef<'term>>,
    viewport_matches: Vec<GhosttySelection>,
}

impl<'term> SearchSnapshot<'term> {
    pub(crate) fn total(&self) -> usize {
        self.total
    }

    pub(crate) fn selected_index(&self) -> Option<usize> {
        self.selected_index
    }

    pub(crate) fn selected_match(&self) -> Option<SelectionRef<'term>> {
        self.selected_match
    }

    pub(crate) fn viewport_matches(&self) -> impl Iterator<Item = SelectionRef<'term>> + '_ {
        self.viewport_matches.iter().copied().map(|raw| {
            // SAFETY: Every entry in `viewport_matches` was populated by `ghostty_search_get`
            // from `self.term`'s attached search during `find_snapshot`, and `self.term`
            // remains immutably borrowed for `'term`.
            #[allow(unsafe_code)]
            unsafe {
                SelectionRef::from_raw(self.term, raw)
            }
        })
    }
}
