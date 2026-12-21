//! Per-window tracked state slots so features store their own state without adding fields to the
//! host application struct.
//!
//! Every slot wraps its value in [`rune::Tracked`] (or a split `(T, Tracked<()>)` pair for slots
//! declared with [`Slot::new_untracked_mut`]), so reading a slot inside a `rune::region` or
//! `rune::tracked_reads` subscribes to that slot's cell and mutating it invalidates only regions
//! that read it.
//!
//! Slots are addressed by static [`Slot<T>`] handles resolved once per process into a dense `Vec`
//! index: zero `TypeId` hashing on access, safe across multiple windows, and usable from plain
//! `fn(&mut App) -> &mut T` lenses.

use std::any::{Any, type_name};
use std::fmt;
use std::marker::PhantomData;
use std::ops::Index;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune::{Tracked, TrackedToken};

const UNASSIGNED: usize = usize::MAX;
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);

#[cold]
#[inline(never)]
fn assign_slot_index(index: &AtomicUsize) -> usize {
    let candidate = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
    match index.compare_exchange(UNASSIGNED, candidate, Ordering::Relaxed, Ordering::Relaxed) {
        Ok(_) => candidate,
        Err(existing) => existing,
    }
}

/// Typed static handle identifying a per-window [`rune::Tracked`] slot in [`StateSlots`].
///
/// Declare one `static` per slot in the feature's adapter (or feature crate):
///
/// ```ignore
/// static MY_STATE: Slot<MyState> = Slot::new();
/// ```
///
/// Seed it once in `Feature::register` via `builder.register_slot(&MY_STATE)`. Its dense index is
/// resolved once per process and cached in an atomic `usize`, so reads and writes index directly
/// into a `Vec` with zero hashing and work inside plain `fn(&mut App) -> &mut T` lenses.
pub struct Slot<T: 'static> {
    index: AtomicUsize,
    /// When true, [`StateSlots`] stores `(Box<T>, Tracked<()>)` so callers can mutate `T` without
    /// bumping the reactive version via [`StateSlots::try_get_mut_untracked`] /
    /// [`StateSlots::get_or_default_mut_untracked`], while tracked writes still bump the cell.
    untracked_mut: bool,
    // `fn(T) -> T` is invariant in `T` and unconditionally `Send + Sync`, even when `T` is not
    // `Send` or `Sync` (for example UI states holding `Rc` or `RefCell`).
    _marker: PhantomData<fn(T) -> T>,
}

impl<T: 'static> Slot<T> {
    /// Creates a new slot handle. Store in a `static` item so `&'static Slot<T>` can be passed to
    /// [`StateSlots`] and [`crate::KernelBuilder`].
    pub const fn new() -> Self {
        Self { index: AtomicUsize::new(UNASSIGNED), untracked_mut: false, _marker: PhantomData }
    }

    /// Creates a slot handle whose backing entry separates its value from its [`Tracked`] cell so
    /// steady-state polls can borrow `&mut T` without bumping reactive epochs via
    /// [`StateSlots::try_get_mut_untracked`] / [`StateSlots::get_or_default_mut_untracked`], while
    /// tracked methods (`get_mut`, `try_get_mut`, `get_or_default`, `touch`) still invalidate
    /// subscribers normally.
    pub const fn new_untracked_mut() -> Self {
        Self { index: AtomicUsize::new(UNASSIGNED), untracked_mut: true, _marker: PhantomData }
    }

    /// Returns this handle's dense slot index, assigning one once on first use.
    #[inline]
    pub fn index(&self) -> usize {
        let idx = self.index.load(Ordering::Relaxed);
        if idx != UNASSIGNED {
            return idx;
        }
        assign_slot_index(&self.index)
    }
}

impl<T: 'static> Default for Slot<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: 'static> fmt::Debug for Slot<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let idx = self.index.load(Ordering::Relaxed);
        f.debug_struct("Slot")
            .field("type", &type_name::<T>())
            .field("index", &(idx != UNASSIGNED).then_some(idx))
            .finish()
    }
}

enum SlotEntry {
    Tracked(Box<dyn Any>),
    Split { value: Box<dyn Any>, track: Tracked<()> },
}

enum SlotRef<'a> {
    Tracked(&'a dyn Any),
    Split(&'a dyn Any),
}

impl<'a> SlotRef<'a> {
    #[inline]
    fn from_entry(entry: &'a SlotEntry) -> Self {
        match entry {
            SlotEntry::Tracked(raw) => Self::Tracked(raw.as_ref()),
            SlotEntry::Split { value, .. } => Self::Split(value.as_ref()),
        }
    }

    #[inline]
    #[track_caller]
    fn resolve<T: 'static>(self) -> &'a T {
        match self {
            Self::Tracked(raw) => {
                let cell = downcast_tracked::<T>(raw);
                record_read(Tracked::token(cell));
                Tracked::untracked(cell)
            }
            Self::Split(raw) => downcast_plain::<T>(raw),
        }
    }

    #[inline]
    #[track_caller]
    fn resolve_untracked<T: 'static>(self) -> &'a T {
        match self {
            Self::Tracked(raw) => Tracked::untracked(downcast_tracked::<T>(raw)),
            Self::Split(raw) => downcast_plain::<T>(raw),
        }
    }
}

enum SlotMut<'a> {
    Tracked(&'a mut dyn Any),
    Split(&'a mut dyn Any),
}

impl<'a> SlotMut<'a> {
    #[inline]
    #[track_caller]
    fn resolve<T: 'static>(self) -> &'a mut T {
        match self {
            Self::Tracked(raw) => &mut **downcast_tracked_mut::<T>(raw),
            Self::Split(raw) => downcast_plain_mut::<T>(raw),
        }
    }
}

#[cold]
#[inline(never)]
#[track_caller]
fn missing_slot(name: &'static str, idx: usize) -> ! {
    panic!(
        "StateSlots: slot `{name}` (index {idx}) is not registered; register it in Feature::register via builder.register_slot(&SLOT)"
    )
}

#[cold]
#[inline(never)]
#[track_caller]
fn split_slot_required(name: &'static str) -> ! {
    panic!(
        "StateSlots: untracked mutable access on slot `{name}` requires Slot::new_untracked_mut()"
    )
}

#[cold]
#[inline(never)]
#[track_caller]
fn tracked_cell_unavailable(name: &'static str) -> ! {
    panic!(
        "StateSlots: slot `{name}` uses Slot::new_untracked_mut() and cannot borrow &Tracked<T>"
    )
}

#[cold]
#[inline(never)]
#[track_caller]
fn duplicate_slot(idx: usize) -> ! {
    panic!("StateSlots::get_two_mut called with identical slot index {idx}")
}

#[cold]
#[inline(never)]
#[track_caller]
fn invalid_tracked_slot(name: &'static str) -> ! {
    unreachable!("Slot<{name}> index always maps to Tracked<T>")
}

#[cold]
#[inline(never)]
#[track_caller]
fn invalid_split_slot(name: &'static str) -> ! {
    unreachable!("Slot<{name}> split index always maps to T")
}

#[inline(never)]
fn record_read(token: TrackedToken) {
    token.record();
}

#[inline]
#[track_caller]
fn downcast_tracked<T: 'static>(entry: &dyn Any) -> &Tracked<T> {
    match entry.downcast_ref::<Tracked<T>>() {
        Some(cell) => cell,
        None => invalid_tracked_slot(type_name::<T>()),
    }
}

#[inline]
#[track_caller]
fn downcast_tracked_mut<T: 'static>(entry: &mut dyn Any) -> &mut Tracked<T> {
    match entry.downcast_mut::<Tracked<T>>() {
        Some(cell) => cell,
        None => invalid_tracked_slot(type_name::<T>()),
    }
}

#[inline]
#[track_caller]
fn downcast_plain<T: 'static>(entry: &dyn Any) -> &T {
    match entry.downcast_ref::<T>() {
        Some(val) => val,
        None => invalid_split_slot(type_name::<T>()),
    }
}

#[inline]
#[track_caller]
fn downcast_plain_mut<T: 'static>(entry: &mut dyn Any) -> &mut T {
    match entry.downcast_mut::<T>() {
        Some(val) => val,
        None => invalid_split_slot(type_name::<T>()),
    }
}

#[inline]
fn touch_entry_mut(entry: &mut SlotEntry) -> SlotMut<'_> {
    match entry {
        SlotEntry::Tracked(raw) => SlotMut::Tracked(raw.as_mut()),
        SlotEntry::Split { value, track } => {
            Tracked::touch(track);
            SlotMut::Split(value.as_mut())
        }
    }
}

#[inline(never)]
#[track_caller]
fn resolve_slot_mut_touch<'a>(
    slot: &'a mut Option<SlotEntry>,
    idx: usize,
    name: &'static str,
) -> SlotMut<'a> {
    match slot.as_mut() {
        Some(entry) => touch_entry_mut(entry),
        None => missing_slot(name, idx),
    }
}

#[inline(never)]
fn slot_for_insert(entries: &mut Vec<Option<SlotEntry>>, idx: usize) -> &mut Option<SlotEntry> {
    if idx >= entries.len() {
        entries.resize_with(idx + 1, || None);
    }
    &mut entries[idx]
}

#[inline(never)]
fn new_split_entry(value: Box<dyn Any>) -> SlotEntry {
    SlotEntry::Split { value, track: Tracked::new(()) }
}

#[inline]
fn new_entry<T: 'static>(untracked_mut: bool, value: T) -> SlotEntry {
    if untracked_mut {
        new_split_entry(Box::new(value))
    } else {
        SlotEntry::Tracked(Box::new(Tracked::new(value)))
    }
}

#[cold]
fn default_entry<T: Default + 'static>(untracked_mut: bool) -> SlotEntry {
    new_entry(untracked_mut, T::default())
}

fn touch_tracked<T: 'static>(raw: &dyn Any) {
    Tracked::touch(downcast_tracked::<T>(raw));
}

fn tracked_version<T: 'static>(raw: &dyn Any) -> u64 {
    Tracked::version(downcast_tracked::<T>(raw))
}

fn tracked_cell_id<T: 'static>(raw: &dyn Any) -> u64 {
    Tracked::id(downcast_tracked::<T>(raw))
}

/// Per-window heterogeneous store of [`rune::Tracked`] feature states indexed by static
/// [`Slot<T>`] handles.
///
/// Every stored value lives inside a `rune::Tracked<T>` cell (or a split `(T, Tracked<()>)` pair
/// for [`Slot::new_untracked_mut`]) so `rune::region` and `rune::tracked_reads` subscribe on read
/// and invalidate on write identically to a `Tracked<T>` field on the host application struct.
pub struct StateSlots {
    entries: Vec<Option<SlotEntry>>,
    count: usize,
    /// Tracks absent <-> present slot transitions so even a `try_get` on an unregistered lazy slot
    /// inside a `rune::region` invalidates once that slot is inserted.
    presence: Tracked<()>,
}

impl Default for StateSlots {
    fn default() -> Self {
        Self::new()
    }
}

impl StateSlots {
    /// Creates an empty slot table.
    pub fn new() -> Self {
        Self { entries: Vec::new(), count: 0, presence: Tracked::new(()) }
    }

    /// Inserts or replaces the tracked value in `slot`.
    ///
    /// If `slot` is already populated, writes through its existing [`Tracked`] cell in place
    /// (preserving its cell id and bumping its version). If vacant, allocates a new [`Tracked`]
    /// cell and notifies presence subscribers.
    pub fn insert<T: 'static>(&mut self, slot: &'static Slot<T>, value: T) {
        let idx = slot.index();
        if let Some(existing) = self.entry_mut_touch(idx) {
            *existing.resolve::<T>() = value;
        } else {
            self.finish_vacant_insert(idx, new_entry(slot.untracked_mut, value));
        }
    }

    /// Returns a shared reference to the value in `slot`, recording a [`Tracked`] read in any
    /// active `rune::region` or `rune::tracked_reads`.
    ///
    /// Panics if `slot` has not been registered in this `StateSlots`.
    #[inline]
    #[track_caller]
    pub fn get<T: 'static>(&self, slot: &'static Slot<T>) -> &T {
        let idx = slot.index();
        match self.entry_ref(idx) {
            Some(entry) => entry.resolve::<T>(),
            None => missing_slot(type_name::<T>(), idx),
        }
    }

    /// Returns a mutable reference to the value in `slot`, bumping its [`Tracked`] cell version.
    ///
    /// Panics if `slot` has not been registered in this `StateSlots`.
    #[inline]
    #[track_caller]
    pub fn get_mut<T: 'static>(&mut self, slot: &'static Slot<T>) -> &mut T {
        let idx = slot.index();
        match self.entry_mut_touch(idx) {
            Some(entry) => entry.resolve::<T>(),
            None => missing_slot(type_name::<T>(), idx),
        }
    }

    /// Returns a shared reference to `slot` if present (recording a [`Tracked`] read), or `None`
    /// if absent (subscribing to slot presence so a later insert still invalidates the region).
    #[inline]
    pub fn try_get<T: 'static>(&self, slot: &'static Slot<T>) -> Option<&T> {
        Some(self.try_entry_ref(slot.index())?.resolve::<T>())
    }

    /// Returns a mutable reference to `slot` if present, bumping its [`Tracked`] cell version.
    #[inline]
    pub fn try_get_mut<T: 'static>(&mut self, slot: &'static Slot<T>) -> Option<&mut T> {
        Some(self.entry_mut_touch(slot.index())?.resolve::<T>())
    }

    /// Returns a mutable reference to `slot` if present without bumping its [`Tracked`] cell
    /// version or the global mutation epoch.
    ///
    /// Panics if `slot` was not constructed with [`Slot::new_untracked_mut`].
    #[inline]
    #[track_caller]
    pub fn try_get_mut_untracked<T: 'static>(&mut self, slot: &'static Slot<T>) -> Option<&mut T> {
        if !slot.untracked_mut {
            split_slot_required(type_name::<T>());
        }
        match self.entry_mut_untracked(slot.index())? {
            SlotMut::Split(raw) => Some(downcast_plain_mut::<T>(raw)),
            SlotMut::Tracked(_) => split_slot_required(type_name::<T>()),
        }
    }

    /// Returns a mutable reference to `slot`, inserting `T::default()` if absent, and bumps its
    /// [`Tracked`] cell version.
    #[inline]
    pub fn get_or_default<T: Default + 'static>(&mut self, slot: &'static Slot<T>) -> &mut T {
        self.entry_or_insert_mut_touch(slot.index(), slot.untracked_mut, default_entry::<T>)
            .resolve::<T>()
    }

    /// Returns an untracked mutable reference to `slot`, inserting `T::default()` if absent
    /// without bumping `slot`'s [`Tracked`] version when already populated.
    ///
    /// Panics if `slot` was not constructed with [`Slot::new_untracked_mut`].
    #[inline]
    #[track_caller]
    pub fn get_or_default_mut_untracked<T: Default + 'static>(
        &mut self,
        slot: &'static Slot<T>,
    ) -> &mut T {
        if !slot.untracked_mut {
            split_slot_required(type_name::<T>());
        }
        match self.entry_or_insert_mut(slot.index(), true, default_entry::<T>) {
            SlotEntry::Split { value, .. } => downcast_plain_mut::<T>(value.as_mut()),
            SlotEntry::Tracked(_) => split_slot_required(type_name::<T>()),
        }
    }

    /// Returns an untracked shared reference to `slot`, inserting `T::default()` if absent
    /// without bumping `slot`'s [`Tracked`] version when already populated.
    #[inline]
    pub fn get_or_default_untracked<T: Default + 'static>(&mut self, slot: &'static Slot<T>) -> &T {
        self.entry_or_insert_ref_untracked(slot.index(), slot.untracked_mut, default_entry::<T>)
            .resolve_untracked::<T>()
    }

    /// Returns a shared reference to `slot` without recording a [`Tracked`] read (matches
    /// [`Tracked::untracked`]).
    ///
    /// Panics if `slot` has not been registered.
    #[inline]
    #[track_caller]
    pub fn untracked<T: 'static>(&self, slot: &'static Slot<T>) -> &T {
        let idx = slot.index();
        match self.entry_ref_untracked(idx) {
            Some(entry) => entry.resolve_untracked::<T>(),
            None => missing_slot(type_name::<T>(), idx),
        }
    }

    /// Non-panicking [`Self::untracked`]: returns `None` without recording any read when absent.
    #[inline]
    pub fn try_untracked<T: 'static>(&self, slot: &'static Slot<T>) -> Option<&T> {
        Some(self.entry_ref_untracked(slot.index())?.resolve_untracked::<T>())
    }

    /// Swaps the underlying [`Tracked`] cell of `slot` with `other` without bumping either cell's
    /// reactive version (used by per-server checkout swaps).
    #[inline]
    #[track_caller]
    pub fn swap_tracked<T: 'static>(&mut self, slot: &'static Slot<T>, other: &mut Tracked<T>) {
        let Some(entry) = self.entry_mut_untracked(slot.index()) else {
            return;
        };
        match entry {
            SlotMut::Tracked(raw) => {
                std::mem::swap(downcast_tracked_mut::<T>(raw), other);
            }
            SlotMut::Split(_) => tracked_cell_unavailable(type_name::<T>()),
        }
    }

    /// Marks `slot` changed without borrowing it mutably (for interior mutability; matches
    /// [`Tracked::touch`]).
    ///
    /// Panics if `slot` has not been registered.
    #[inline]
    #[track_caller]
    pub fn touch<T: 'static>(&self, slot: &'static Slot<T>) {
        let idx = slot.index();
        if !self.touch_idx(idx, touch_tracked::<T>) {
            missing_slot(type_name::<T>(), idx);
        }
    }

    /// Returns the write count of `slot`'s [`Tracked`] cell (matches [`Tracked::version`]).
    ///
    /// Panics if `slot` has not been registered.
    #[inline]
    #[track_caller]
    pub fn version<T: 'static>(&self, slot: &'static Slot<T>) -> u64 {
        let idx = slot.index();
        match self.version_idx(idx, tracked_version::<T>) {
            Some(version) => version,
            None => missing_slot(type_name::<T>(), idx),
        }
    }

    /// Returns the cell id of `slot`'s [`Tracked`] cell (matches [`Tracked::id`]).
    ///
    /// Panics if `slot` has not been registered.
    #[inline]
    #[track_caller]
    pub fn cell_id<T: 'static>(&self, slot: &'static Slot<T>) -> u64 {
        let idx = slot.index();
        match self.cell_id_idx(idx, tracked_cell_id::<T>) {
            Some(id) => id,
            None => missing_slot(type_name::<T>(), idx),
        }
    }

    /// Returns the underlying [`Tracked`] cell for `slot`.
    ///
    /// Panics if `slot` has not been registered or uses [`Slot::new_untracked_mut`].
    #[inline]
    #[track_caller]
    pub fn tracked<T: 'static>(&self, slot: &'static Slot<T>) -> &Tracked<T> {
        let idx = slot.index();
        match self.entry_ref_untracked(idx) {
            Some(SlotRef::Tracked(raw)) => downcast_tracked::<T>(raw),
            Some(SlotRef::Split(_)) => tracked_cell_unavailable(type_name::<T>()),
            None => missing_slot(type_name::<T>(), idx),
        }
    }

    /// Returns the underlying [`Tracked`] cell for `slot`, if present and backed by `Tracked<T>`.
    #[inline]
    pub fn try_tracked<T: 'static>(&self, slot: &'static Slot<T>) -> Option<&Tracked<T>> {
        match self.entry_ref_untracked(slot.index()) {
            Some(SlotRef::Tracked(raw)) => Some(downcast_tracked::<T>(raw)),
            Some(SlotRef::Split(_)) | None => None,
        }
    }

    /// Borrows two distinct registered slots mutably at the same time, bumping both cells'
    /// [`Tracked`] versions.
    ///
    /// Panics if `a` and `b` refer to the same slot index or either slot is not registered.
    #[track_caller]
    pub fn get_two_mut<A: 'static, B: 'static>(
        &mut self,
        a: &'static Slot<A>,
        b: &'static Slot<B>,
    ) -> (&mut A, &mut B) {
        let ia = a.index();
        let ib = b.index();
        if ia == ib {
            duplicate_slot(ia);
        }
        if ia < ib {
            let (lo, hi) = self.entry_split_mut(ia, ib, type_name::<A>(), type_name::<B>());
            let ra = resolve_slot_mut_touch(lo, ia, type_name::<A>()).resolve::<A>();
            let rb = resolve_slot_mut_touch(hi, ib, type_name::<B>()).resolve::<B>();
            (ra, rb)
        } else {
            let (lo, hi) = self.entry_split_mut(ib, ia, type_name::<B>(), type_name::<A>());
            let rb = resolve_slot_mut_touch(lo, ib, type_name::<B>()).resolve::<B>();
            let ra = resolve_slot_mut_touch(hi, ia, type_name::<A>()).resolve::<A>();
            (ra, rb)
        }
    }

    /// Removes and drops the value in `slot` (bumping its [`Tracked`] cell on drop and notifying
    /// presence subscribers). Returns `true` if a value was present.
    pub fn remove<T: 'static>(&mut self, slot: &'static Slot<T>) -> bool {
        self.remove_idx(slot.index())
    }

    /// Returns `true` if `slot` is currently populated, subscribing to slot presence.
    #[inline]
    pub fn contains<T: 'static>(&self, slot: &'static Slot<T>) -> bool {
        self.contains_idx(slot.index())
    }

    /// Number of occupied slots.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Returns `true` when no slots are stored.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Drops all stored slots.
    pub fn clear(&mut self) {
        if self.count > 0 {
            self.entries.clear();
            self.count = 0;
            Tracked::touch(&self.presence);
        }
    }

    /// Approximate heap bytes owned by the slot table itself (excluding boxed feature state
    /// payloads, which each feature attributes separately).
    pub fn estimated_bytes(&self) -> usize {
        self.entries.capacity().saturating_mul(size_of::<Option<SlotEntry>>())
    }

    #[inline(never)]
    fn entry_ref(&self, idx: usize) -> Option<SlotRef<'_>> {
        match self.entries.get(idx)?.as_ref()? {
            SlotEntry::Tracked(raw) => Some(SlotRef::Tracked(raw.as_ref())),
            SlotEntry::Split { value, track } => {
                record_read(Tracked::token(track));
                Some(SlotRef::Split(value.as_ref()))
            }
        }
    }

    #[inline(never)]
    fn try_entry_ref(&self, idx: usize) -> Option<SlotRef<'_>> {
        let found = self.entry_ref(idx);
        if found.is_none() {
            record_read(Tracked::token(&self.presence));
        }
        found
    }

    #[inline(never)]
    fn entry_ref_untracked(&self, idx: usize) -> Option<SlotRef<'_>> {
        Some(SlotRef::from_entry(self.entries.get(idx)?.as_ref()?))
    }

    #[inline(never)]
    fn entry_mut_touch(&mut self, idx: usize) -> Option<SlotMut<'_>> {
        Some(touch_entry_mut(self.entries.get_mut(idx)?.as_mut()?))
    }

    #[inline(never)]
    fn entry_mut_untracked(&mut self, idx: usize) -> Option<SlotMut<'_>> {
        match self.entries.get_mut(idx)?.as_mut()? {
            SlotEntry::Tracked(raw) => Some(SlotMut::Tracked(raw.as_mut())),
            SlotEntry::Split { value, .. } => Some(SlotMut::Split(value.as_mut())),
        }
    }

    #[inline(never)]
    fn finish_vacant_insert(&mut self, idx: usize, entry: SlotEntry) {
        let cell = slot_for_insert(&mut self.entries, idx);
        if cell.is_none() {
            *cell = Some(entry);
            self.count += 1;
            Tracked::touch(&self.presence);
        }
    }

    #[inline(never)]
    fn entry_or_insert_mut(
        &mut self,
        idx: usize,
        untracked_mut: bool,
        make: fn(bool) -> SlotEntry,
    ) -> &mut SlotEntry {
        let count = &mut self.count;
        let presence = &self.presence;
        slot_for_insert(&mut self.entries, idx).get_or_insert_with(|| {
            let entry = make(untracked_mut);
            *count += 1;
            Tracked::touch(presence);
            entry
        })
    }

    #[inline(never)]
    fn entry_or_insert_mut_touch(
        &mut self,
        idx: usize,
        untracked_mut: bool,
        make: fn(bool) -> SlotEntry,
    ) -> SlotMut<'_> {
        touch_entry_mut(self.entry_or_insert_mut(idx, untracked_mut, make))
    }

    #[inline(never)]
    fn entry_or_insert_ref_untracked(
        &mut self,
        idx: usize,
        untracked_mut: bool,
        make: fn(bool) -> SlotEntry,
    ) -> SlotRef<'_> {
        SlotRef::from_entry(self.entry_or_insert_mut(idx, untracked_mut, make))
    }

    #[inline(never)]
    fn touch_idx(&self, idx: usize, touch_fn: fn(&dyn Any)) -> bool {
        match self.entries.get(idx).and_then(Option::as_ref) {
            Some(SlotEntry::Tracked(raw)) => {
                touch_fn(raw.as_ref());
                true
            }
            Some(SlotEntry::Split { track, .. }) => {
                Tracked::touch(track);
                true
            }
            None => false,
        }
    }

    #[inline(never)]
    fn version_idx(&self, idx: usize, version_fn: fn(&dyn Any) -> u64) -> Option<u64> {
        match self.entries.get(idx)?.as_ref()? {
            SlotEntry::Tracked(raw) => Some(version_fn(raw.as_ref())),
            SlotEntry::Split { track, .. } => Some(Tracked::version(track)),
        }
    }

    #[inline(never)]
    fn cell_id_idx(&self, idx: usize, id_fn: fn(&dyn Any) -> u64) -> Option<u64> {
        match self.entries.get(idx)?.as_ref()? {
            SlotEntry::Tracked(raw) => Some(id_fn(raw.as_ref())),
            SlotEntry::Split { track, .. } => Some(Tracked::id(track)),
        }
    }

    #[inline(never)]
    #[track_caller]
    fn entry_split_mut(
        &mut self,
        ilo: usize,
        ihi: usize,
        lo_name: &'static str,
        hi_name: &'static str,
    ) -> (&mut Option<SlotEntry>, &mut Option<SlotEntry>) {
        if ihi >= self.entries.len() {
            missing_slot(hi_name, ihi);
        }
        let (left, right) = self.entries.split_at_mut(ihi);
        let lo = match left.get_mut(ilo) {
            Some(slot) => slot,
            None => missing_slot(lo_name, ilo),
        };
        (lo, &mut right[0])
    }

    #[inline(never)]
    fn remove_idx(&mut self, idx: usize) -> bool {
        if let Some(entry) = self.entries.get_mut(idx)
            && entry.take().is_some()
        {
            self.count -= 1;
            Tracked::touch(&self.presence);
            return true;
        }
        false
    }

    #[inline(never)]
    fn contains_idx(&self, idx: usize) -> bool {
        record_read(Tracked::token(&self.presence));
        self.entries.get(idx).is_some_and(Option::is_some)
    }
}

impl<T: 'static> Index<&'static Slot<T>> for StateSlots {
    type Output = T;

    #[inline]
    #[track_caller]
    fn index(&self, slot: &'static Slot<T>) -> &T {
        self.get(slot)
    }
}

impl fmt::Debug for StateSlots {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateSlots").field("len", &self.count).finish()
    }
}
