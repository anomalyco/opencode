//! Explicit lifecycle state machine for `libghostty-vt` live search (`vt/search.h`) and its
//! lifetime-bound [`SearchSnapshot`] view.

use std::ffi::c_void;
use std::ptr::NonNull;

use super::{OwnedRaw, OwnedTerminal, SelectionRef};
use crate::ffi::{self, *};

/// Maximum retained `GhosttySelection` scratch capacity kept across snapshots and needle changes.
const MAX_SCRATCH_CAP: usize = 1024;

/// Inputs that uniquely determine the result of `ffi::ghostty_search_run`, including viewport
/// position because `libghostty-vt` computes viewport matches during the last run feed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct SearchRunKey {
    written: u64,
    search_gen: u64,
    grid_gen: u64,
    cols: u16,
    rows: u16,
    scrollbar_offset: u64,
    scrollbar_total: u64,
}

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

    fn fill_viewport_matches(&self, scratch: &mut Vec<GhosttySelection>) -> bool {
        let cap = scratch.capacity();
        scratch.clear();
        if cap > 0 {
            scratch.resize(cap, GhosttySelection::default());
        }
        let (rc, count) = self.read_viewport_matches(scratch);
        let ok = if rc == GHOSTTY_SUCCESS {
            scratch.truncate(count.min(scratch.len()));
            true
        } else {
            scratch.clear();
            if rc == GHOSTTY_OUT_OF_SPACE && count > 0 {
                scratch.resize(count, GhosttySelection::default());
                let (rc2, filled) = self.read_viewport_matches(scratch);
                if rc2 == GHOSTTY_SUCCESS {
                    scratch.truncate(filled.min(scratch.len()));
                    true
                } else {
                    scratch.clear();
                    false
                }
            } else {
                false
            }
        };
        if scratch.capacity() > MAX_SCRATCH_CAP && scratch.len() <= MAX_SCRATCH_CAP {
            scratch.shrink_to(MAX_SCRATCH_CAP);
        }
        ok
    }
}

/// Explicit lifecycle state machine for a lazily allocated `GhosttySearch` handle attached to an
/// [`OwnedTerminal`]. Makes the illegal `(null, finding == true)` combination unrepresentable.
pub(super) enum SearchState {
    /// No `GhosttySearch` handle has been allocated yet.
    Uninit,
    /// Handle is allocated and attached to the owning terminal with its needle cleared.
    Idle {
        handle: SearchHandle,
        search_gen: u64,
    },
    /// Handle is allocated and actively tracking a non-empty needle.
    Active {
        handle: SearchHandle,
        search_gen: u64,
        last_run: Option<SearchRunKey>,
        scratch: Vec<GhosttySelection>,
    },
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
            Self::Idle { handle, .. } | Self::Active { handle, .. } => Some(handle),
        }
    }

    fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }

    fn step<'a>(
        &mut self,
        event: SearchEvent<'a>,
        new_handle: Option<SearchHandle>,
    ) -> SearchEffect<'a> {
        let prev = std::mem::replace(self, Self::Uninit);
        let (next, effect) = match (prev, event) {
            (state @ (Self::Uninit | Self::Idle { .. }), SearchEvent::Clear) => {
                (state, SearchEffect::None)
            }
            (Self::Active { handle, search_gen, .. }, SearchEvent::Clear) => (
                Self::Idle {
                    handle,
                    search_gen: search_gen.wrapping_add(1),
                },
                SearchEffect::ClearNeedle,
            ),
            (Self::Uninit, SearchEvent::SetNeedle(needle)) => match new_handle {
                Some(handle) => (
                    Self::Active {
                        handle,
                        search_gen: 1,
                        last_run: None,
                        scratch: Vec::new(),
                    },
                    SearchEffect::ApplyNeedle(needle),
                ),
                None => (Self::Uninit, SearchEffect::None),
            },
            (Self::Idle { handle, search_gen }, SearchEvent::SetNeedle(needle)) => (
                Self::Active {
                    handle,
                    search_gen: search_gen.wrapping_add(1),
                    last_run: None,
                    scratch: Vec::new(),
                },
                SearchEffect::ApplyNeedle(needle),
            ),
            (
                Self::Active {
                    handle,
                    search_gen,
                    mut scratch,
                    ..
                },
                SearchEvent::SetNeedle(needle),
            ) => {
                scratch.clear();
                if scratch.capacity() > MAX_SCRATCH_CAP {
                    scratch.shrink_to(0);
                }
                (
                    Self::Active {
                        handle,
                        search_gen: search_gen.wrapping_add(1),
                        last_run: None,
                        scratch,
                    },
                    SearchEffect::ApplyNeedle(needle),
                )
            }
            (
                Self::Active {
                    handle,
                    search_gen,
                    scratch,
                    ..
                },
                SearchEvent::Select { older },
            ) => (
                Self::Active {
                    handle,
                    search_gen: search_gen.wrapping_add(1),
                    last_run: None,
                    scratch,
                },
                SearchEffect::StepMatch { older },
            ),
            (state @ (Self::Uninit | Self::Idle { .. }), SearchEvent::Select { .. }) => {
                (state, SearchEffect::None)
            }
            (Self::Idle { handle, .. }, SearchEvent::ReleaseIdle) => {
                (Self::Uninit, SearchEffect::Release(handle))
            }
            (state @ (Self::Uninit | Self::Active { .. }), SearchEvent::ReleaseIdle) => {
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

    /// Monotonic generation of the active search, or `None` when not searching.
    #[inline]
    pub(crate) fn find_gen(&self) -> Option<u64> {
        match self.search {
            SearchState::Active { search_gen, .. } => Some(search_gen),
            SearchState::Uninit | SearchState::Idle { .. } => None,
        }
    }

    /// Whether an inactive (`Idle`) `GhosttySearch` handle is retained and can be freed while idle.
    #[inline]
    pub(crate) fn has_idle_search(&self) -> bool {
        matches!(self.search, SearchState::Idle { .. })
    }

    /// Approximate Rust-heap bytes retained by the active search's viewport-match scratch buffer.
    #[inline]
    pub(crate) fn search_scratch_bytes(&self) -> usize {
        match &self.search {
            SearchState::Active { scratch, .. } => scratch
                .capacity()
                .saturating_mul(std::mem::size_of::<GhosttySelection>()),
            SearchState::Uninit | SearchState::Idle { .. } => 0,
        }
    }

    /// Frees an inactive (`Idle`) `GhosttySearch` handle so idle terminals release its C buffers.
    /// Active searches remain attached.
    pub(crate) fn release_idle_search(&mut self) {
        let effect = self.search.step(SearchEvent::ReleaseIdle, None);
        self.apply_search_effect(effect);
    }

    /// Releases retained viewport-match scratch capacity while an active search sits idle.
    pub(crate) fn trim_search_scratch(&mut self) {
        if let SearchState::Active { scratch, .. } = &mut self.search
            && scratch.capacity() > 0
        {
            scratch.clear();
            scratch.shrink_to(0);
        }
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

    /// Catches the live search up with the terminal when `(written, search_gen, grid_gen, cols,
    /// rows, scrollbar_offset, scrollbar_total)` changed, then returns a lifetime-bound view over
    /// the current totals, selected match, and viewport matches backed by the reusable scratch
    /// buffer.
    pub(crate) fn find_snapshot(
        &mut self,
        written: u64,
        grid_gen: u64,
        cols: u16,
        rows: u16,
        scrollbar_offset: u64,
        scrollbar_total: u64,
    ) -> Option<SearchSnapshot<'_>> {
        let SearchState::Active {
            handle,
            search_gen,
            last_run,
            scratch,
        } = &mut self.search
        else {
            return None;
        };
        let search_ptr = handle.as_ptr();
        let run_key = SearchRunKey {
            written,
            search_gen: *search_gen,
            grid_gen,
            cols,
            rows,
            scrollbar_offset,
            scrollbar_total,
        };
        let need_run = *last_run != Some(run_key);
        let mut total = 0usize;
        let mut index = 0usize;
        let mut selected = GhosttySelection::default();
        // SAFETY: `search_ptr` is live (`SearchState::Active`) and attached to `self`; `&mut self`
        // serializes access; each out-pointer matches its documented C type; `selected` is only
        // exposed through `SearchSnapshot`, which keeps `self` immutably borrowed for its lifetime.
        #[allow(unsafe_code)]
        let (ran_ok, has_index, has_selected) = unsafe {
            let ran_ok = !need_run || ffi::ghostty_search_run(search_ptr) == GHOSTTY_SUCCESS;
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
            (ran_ok, has_index, has_selected)
        };
        let matches_ok = handle.fill_viewport_matches(scratch);
        let complete = ran_ok && matches_ok;
        // Record `last_run` only after both the run and viewport-match read succeed; on read
        // failure `libghostty-vt` can drop internal results and needs a fresh feed to recover.
        *last_run = complete.then_some(run_key);
        let term: &OwnedTerminal = self;
        let viewport_matches = match &term.search {
            SearchState::Active { scratch, .. } => scratch.as_slice(),
            SearchState::Uninit | SearchState::Idle { .. } => &[],
        };
        Some(SearchSnapshot {
            term,
            total,
            selected_index: has_index.then_some(index),
            selected_match: has_selected.then_some(selected),
            viewport_matches,
            complete,
        })
    }
}

/// Lifetime-bound view over the search totals, selected match, and viewport matches produced by
/// [`OwnedTerminal::find_snapshot`]. Borrows the terminal until dropped so no untracked
/// `GhosttyGridRef` inside `selected_match` or `viewport_matches` can survive a terminal mutation.
pub(crate) struct SearchSnapshot<'term> {
    term: &'term OwnedTerminal,
    total: usize,
    selected_index: Option<usize>,
    selected_match: Option<GhosttySelection>,
    viewport_matches: &'term [GhosttySelection],
    complete: bool,
}

impl<'term> SearchSnapshot<'term> {
    pub(crate) fn is_complete(&self) -> bool {
        self.complete
    }

    pub(crate) fn total(&self) -> usize {
        self.total
    }

    pub(crate) fn selected_index(&self) -> Option<usize> {
        self.selected_index
    }

    fn wrap(&self, raw: GhosttySelection) -> SelectionRef<'term> {
        // SAFETY: `raw` was populated by `ghostty_search_get` from `self.term`'s attached search
        // during `find_snapshot`, and `self.term` remains immutably borrowed for `'term`.
        #[allow(unsafe_code)]
        unsafe {
            SelectionRef::from_raw(self.term, raw)
        }
    }

    pub(crate) fn selected_match(&self) -> Option<SelectionRef<'term>> {
        self.selected_match.map(|raw| self.wrap(raw))
    }

    pub(crate) fn viewport_matches(&self) -> impl Iterator<Item = SelectionRef<'term>> + '_ {
        self.viewport_matches.iter().copied().map(|raw| self.wrap(raw))
    }
}
