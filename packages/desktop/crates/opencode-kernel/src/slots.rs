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

use rune::Tracked;

const UNASSIGNED: usize = usize::MAX;
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);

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
        self.assign()
    }

    #[cold]
    fn assign(&self) -> usize {
        let candidate = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
        match self.index.compare_exchange(
            UNASSIGNED,
            candidate,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => candidate,
            Err(existing) => existing,
        }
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

#[cold]
#[inline(never)]
#[track_caller]
fn missing_slot<T>(idx: usize) -> ! {
    panic!(
        "StateSlots: slot `{}` (index {idx}) is not registered; register it in Feature::register via builder.register_slot(&SLOT)",
        type_name::<T>()
    )
}

#[cold]
#[inline(never)]
#[track_caller]
fn split_slot_required<T>() -> ! {
    panic!(
        "StateSlots: untracked mutable access on slot `{}` requires Slot::new_untracked_mut()",
        type_name::<T>()
    )
}

#[cold]
#[inline(never)]
#[track_caller]
fn tracked_cell_unavailable<T>() -> ! {
    panic!(
        "StateSlots: slot `{}` uses Slot::new_untracked_mut() and cannot borrow &Tracked<T>",
        type_name::<T>()
    )
}

#[inline]
fn downcast_tracked<T: 'static>(entry: &dyn Any) -> &Tracked<T> {
    match entry.downcast_ref::<Tracked<T>>() {
        Some(cell) => cell,
        None => unreachable!("Slot<{}> index always maps to Tracked<T>", type_name::<T>()),
    }
}

#[inline]
fn downcast_tracked_mut<T: 'static>(entry: &mut dyn Any) -> &mut Tracked<T> {
    match entry.downcast_mut::<Tracked<T>>() {
        Some(cell) => cell,
        None => unreachable!("Slot<{}> index always maps to Tracked<T>", type_name::<T>()),
    }
}

#[inline]
fn downcast_plain<T: 'static>(entry: &dyn Any) -> &T {
    match entry.downcast_ref::<T>() {
        Some(val) => val,
        None => unreachable!("Slot<{}> split index always maps to T", type_name::<T>()),
    }
}

#[inline]
fn downcast_plain_mut<T: 'static>(entry: &mut dyn Any) -> &mut T {
    match entry.downcast_mut::<T>() {
        Some(val) => val,
        None => unreachable!("Slot<{}> split index always maps to T", type_name::<T>()),
    }
}

#[inline]
fn entry_get<T: 'static>(entry: &SlotEntry) -> &T {
    match entry {
        SlotEntry::Tracked(raw) => &**downcast_tracked::<T>(raw.as_ref()),
        SlotEntry::Split { value, track } => {
            let _unit: &() = track;
            downcast_plain::<T>(value.as_ref())
        }
    }
}

#[inline]
fn entry_get_mut<T: 'static>(entry: &mut SlotEntry) -> &mut T {
    match entry {
        SlotEntry::Tracked(raw) => &mut **downcast_tracked_mut::<T>(raw.as_mut()),
        SlotEntry::Split { value, track } => {
            Tracked::touch(track);
            downcast_plain_mut::<T>(value.as_mut())
        }
    }
}

#[inline]
fn entry_untracked<T: 'static>(entry: &SlotEntry) -> &T {
    match entry {
        SlotEntry::Tracked(raw) => Tracked::untracked(downcast_tracked::<T>(raw.as_ref())),
        SlotEntry::Split { value, .. } => downcast_plain::<T>(value.as_ref()),
    }
}

#[inline]
fn new_entry<T: 'static>(slot: &'static Slot<T>, value: T) -> SlotEntry {
    if slot.untracked_mut {
        SlotEntry::Split { value: Box::new(value), track: Tracked::new(()) }
    } else {
        SlotEntry::Tracked(Box::new(Tracked::new(value)))
    }
}

#[track_caller]
fn borrow_ordered<'a, Lo: 'static, Hi: 'static>(
    entries: &'a mut [Option<SlotEntry>],
    ilo: usize,
    ihi: usize,
) -> (&'a mut Lo, &'a mut Hi) {
    if ihi >= entries.len() {
        missing_slot::<Hi>(ihi);
    }
    let (left, right) = entries.split_at_mut(ihi);
    let rlo = match left.get_mut(ilo).and_then(Option::as_mut) {
        Some(entry) => entry_get_mut::<Lo>(entry),
        None => missing_slot::<Lo>(ilo),
    };
    let rhi = match right[0].as_mut() {
        Some(entry) => entry_get_mut::<Hi>(entry),
        None => missing_slot::<Hi>(ihi),
    };
    (rlo, rhi)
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
        if idx >= self.entries.len() {
            self.entries.resize_with(idx + 1, || None);
        }
        if let Some(existing) = self.entries[idx].as_mut() {
            *entry_get_mut::<T>(existing) = value;
        } else {
            self.entries[idx] = Some(new_entry(slot, value));
            self.count += 1;
            Tracked::touch(&self.presence);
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
        match self.entries.get(idx).and_then(Option::as_ref) {
            Some(entry) => entry_get::<T>(entry),
            None => missing_slot::<T>(idx),
        }
    }

    /// Returns a mutable reference to the value in `slot`, bumping its [`Tracked`] cell version.
    ///
    /// Panics if `slot` has not been registered in this `StateSlots`.
    #[inline]
    #[track_caller]
    pub fn get_mut<T: 'static>(&mut self, slot: &'static Slot<T>) -> &mut T {
        let idx = slot.index();
        match self.entries.get_mut(idx).and_then(Option::as_mut) {
            Some(entry) => entry_get_mut::<T>(entry),
            None => missing_slot::<T>(idx),
        }
    }

    /// Returns a shared reference to `slot` if present (recording a [`Tracked`] read), or `None`
    /// if absent (subscribing to slot presence so a later insert still invalidates the region).
    #[inline]
    pub fn try_get<T: 'static>(&self, slot: &'static Slot<T>) -> Option<&T> {
        let idx = slot.index();
        match self.entries.get(idx).and_then(Option::as_ref) {
            Some(entry) => Some(entry_get::<T>(entry)),
            None => {
                let _ = &*self.presence;
                None
            }
        }
    }

    /// Returns a mutable reference to `slot` if present, bumping its [`Tracked`] cell version.
    #[inline]
    pub fn try_get_mut<T: 'static>(&mut self, slot: &'static Slot<T>) -> Option<&mut T> {
        let idx = slot.index();
        self.entries.get_mut(idx).and_then(Option::as_mut).map(entry_get_mut::<T>)
    }

    /// Returns a mutable reference to `slot` if present without bumping its [`Tracked`] cell
    /// version or the global mutation epoch.
    ///
    /// Panics if `slot` was not constructed with [`Slot::new_untracked_mut`].
    #[inline]
    #[track_caller]
    pub fn try_get_mut_untracked<T: 'static>(&mut self, slot: &'static Slot<T>) -> Option<&mut T> {
        if !slot.untracked_mut {
            split_slot_required::<T>();
        }
        let idx = slot.index();
        self.entries.get_mut(idx).and_then(Option::as_mut).map(|entry| match entry {
            SlotEntry::Split { value, .. } => downcast_plain_mut::<T>(value.as_mut()),
            SlotEntry::Tracked(_) => split_slot_required::<T>(),
        })
    }

    #[cold]
    #[inline(never)]
    fn insert_default<T: Default + 'static>(&mut self, slot: &'static Slot<T>, idx: usize) {
        if idx >= self.entries.len() {
            self.entries.resize_with(idx + 1, || None);
        }
        if self.entries[idx].is_none() {
            self.entries[idx] = Some(new_entry(slot, T::default()));
            self.count += 1;
            Tracked::touch(&self.presence);
        }
    }

    /// Returns a mutable reference to `slot`, inserting `T::default()` if absent, and bumps its
    /// [`Tracked`] cell version.
    #[inline]
    pub fn get_or_default<T: Default + 'static>(&mut self, slot: &'static Slot<T>) -> &mut T {
        let idx = slot.index();
        if self.entries.get(idx).is_none_or(Option::is_none) {
            self.insert_default::<T>(slot, idx);
        }
        match self.entries[idx].as_mut() {
            Some(entry) => entry_get_mut::<T>(entry),
            None => unreachable!("slot populated immediately above"),
        }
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
            split_slot_required::<T>();
        }
        let idx = slot.index();
        if self.entries.get(idx).is_none_or(Option::is_none) {
            self.insert_default::<T>(slot, idx);
        }
        match self.entries[idx].as_mut() {
            Some(SlotEntry::Split { value, .. }) => downcast_plain_mut::<T>(value.as_mut()),
            Some(SlotEntry::Tracked(_)) => split_slot_required::<T>(),
            None => unreachable!("slot populated immediately above"),
        }
    }

    /// Returns an untracked shared reference to `slot`, inserting `T::default()` if absent
    /// without bumping `slot`'s [`Tracked`] version when already populated.
    #[inline]
    pub fn get_or_default_untracked<T: Default + 'static>(&mut self, slot: &'static Slot<T>) -> &T {
        let idx = slot.index();
        if self.entries.get(idx).is_none_or(Option::is_none) {
            self.insert_default::<T>(slot, idx);
        }
        match self.entries[idx].as_ref() {
            Some(entry) => entry_untracked::<T>(entry),
            None => unreachable!("slot populated immediately above"),
        }
    }

    /// Returns a shared reference to `slot` without recording a [`Tracked`] read (matches
    /// [`Tracked::untracked`]).
    ///
    /// Panics if `slot` has not been registered.
    #[inline]
    #[track_caller]
    pub fn untracked<T: 'static>(&self, slot: &'static Slot<T>) -> &T {
        let idx = slot.index();
        match self.entries.get(idx).and_then(Option::as_ref) {
            Some(entry) => entry_untracked::<T>(entry),
            None => missing_slot::<T>(idx),
        }
    }

    /// Non-panicking [`Self::untracked`]: returns `None` without recording any read when absent.
    #[inline]
    pub fn try_untracked<T: 'static>(&self, slot: &'static Slot<T>) -> Option<&T> {
        let idx = slot.index();
        self.entries.get(idx).and_then(Option::as_ref).map(entry_untracked::<T>)
    }

    /// Swaps the underlying [`Tracked`] cell of `slot` with `other` without bumping either cell's
    /// reactive version (used by per-server checkout swaps).
    #[inline]
    #[track_caller]
    pub fn swap_tracked<T: 'static>(&mut self, slot: &'static Slot<T>, other: &mut Tracked<T>) {
        let idx = slot.index();
        if let Some(entry) = self.entries.get_mut(idx).and_then(Option::as_mut) {
            match entry {
                SlotEntry::Tracked(raw) => {
                    std::mem::swap(downcast_tracked_mut::<T>(raw.as_mut()), other);
                }
                SlotEntry::Split { .. } => tracked_cell_unavailable::<T>(),
            }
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
        match self.entries.get(idx).and_then(Option::as_ref) {
            Some(SlotEntry::Tracked(raw)) => Tracked::touch(downcast_tracked::<T>(raw.as_ref())),
            Some(SlotEntry::Split { track, .. }) => Tracked::touch(track),
            None => missing_slot::<T>(idx),
        }
    }

    /// Returns the write count of `slot`'s [`Tracked`] cell (matches [`Tracked::version`]).
    ///
    /// Panics if `slot` has not been registered.
    #[inline]
    #[track_caller]
    pub fn version<T: 'static>(&self, slot: &'static Slot<T>) -> u64 {
        let idx = slot.index();
        match self.entries.get(idx).and_then(Option::as_ref) {
            Some(SlotEntry::Tracked(raw)) => Tracked::version(downcast_tracked::<T>(raw.as_ref())),
            Some(SlotEntry::Split { track, .. }) => Tracked::version(track),
            None => missing_slot::<T>(idx),
        }
    }

    /// Returns the cell id of `slot`'s [`Tracked`] cell (matches [`Tracked::id`]).
    ///
    /// Panics if `slot` has not been registered.
    #[inline]
    #[track_caller]
    pub fn cell_id<T: 'static>(&self, slot: &'static Slot<T>) -> u64 {
        let idx = slot.index();
        match self.entries.get(idx).and_then(Option::as_ref) {
            Some(SlotEntry::Tracked(raw)) => Tracked::id(downcast_tracked::<T>(raw.as_ref())),
            Some(SlotEntry::Split { track, .. }) => Tracked::id(track),
            None => missing_slot::<T>(idx),
        }
    }

    /// Returns the underlying [`Tracked`] cell for `slot`.
    ///
    /// Panics if `slot` has not been registered or uses [`Slot::new_untracked_mut`].
    #[inline]
    #[track_caller]
    pub fn tracked<T: 'static>(&self, slot: &'static Slot<T>) -> &Tracked<T> {
        let idx = slot.index();
        match self.entries.get(idx).and_then(Option::as_ref) {
            Some(SlotEntry::Tracked(raw)) => downcast_tracked::<T>(raw.as_ref()),
            Some(SlotEntry::Split { .. }) => tracked_cell_unavailable::<T>(),
            None => missing_slot::<T>(idx),
        }
    }

    /// Returns the underlying [`Tracked`] cell for `slot`, if present and backed by `Tracked<T>`.
    #[inline]
    pub fn try_tracked<T: 'static>(&self, slot: &'static Slot<T>) -> Option<&Tracked<T>> {
        let idx = slot.index();
        match self.entries.get(idx).and_then(Option::as_ref) {
            Some(SlotEntry::Tracked(raw)) => Some(downcast_tracked::<T>(raw.as_ref())),
            Some(SlotEntry::Split { .. }) | None => None,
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
        assert!(ia != ib, "StateSlots::get_two_mut called with identical slot index {ia}");
        if ia < ib {
            borrow_ordered::<A, B>(&mut self.entries, ia, ib)
        } else {
            let (rb, ra) = borrow_ordered::<B, A>(&mut self.entries, ib, ia);
            (ra, rb)
        }
    }

    /// Removes and drops the value in `slot` (bumping its [`Tracked`] cell on drop and notifying
    /// presence subscribers). Returns `true` if a value was present.
    pub fn remove<T: 'static>(&mut self, slot: &'static Slot<T>) -> bool {
        let idx = slot.index();
        if let Some(entry) = self.entries.get_mut(idx)
            && entry.take().is_some()
        {
            self.count -= 1;
            Tracked::touch(&self.presence);
            return true;
        }
        false
    }

    /// Returns `true` if `slot` is currently populated, subscribing to slot presence.
    #[inline]
    pub fn contains<T: 'static>(&self, slot: &'static Slot<T>) -> bool {
        let _ = &*self.presence;
        self.entries.get(slot.index()).is_some_and(Option::is_some)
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
