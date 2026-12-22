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

#[inline]
fn resolve_index(index: &AtomicUsize) -> usize {
    let idx = index.load(Ordering::Relaxed);
    if idx != UNASSIGNED {
        return idx;
    }
    assign_slot_index(index)
}

struct SlotMeta {
    index: AtomicUsize,
    name: fn() -> &'static str,
    /// When true, [`StateSlots`] stores `(Box<T>, Tracked<()>)` so callers can mutate `T` without
    /// bumping the reactive version via [`StateSlots::try_get_mut_untracked`] /
    /// [`StateSlots::get_or_default_mut_untracked`], while tracked writes still bump the cell.
    untracked_mut: bool,
}

impl SlotMeta {
    const fn new<T: 'static>(untracked_mut: bool) -> Self {
        Self { index: AtomicUsize::new(UNASSIGNED), name: type_name::<T>, untracked_mut }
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
    meta: SlotMeta,
    // `fn(T) -> T` is invariant in `T` and unconditionally `Send + Sync`, even when `T` is not
    // `Send` or `Sync` (for example UI states holding `Rc` or `RefCell`).
    _marker: PhantomData<fn(T) -> T>,
}

impl<T: 'static> Slot<T> {
    /// Creates a new slot handle. Store in a `static` item so `&'static Slot<T>` can be passed to
    /// [`StateSlots`] and [`crate::KernelBuilder`].
    pub const fn new() -> Self {
        Self { meta: SlotMeta::new::<T>(false), _marker: PhantomData }
    }

    /// Creates a slot handle whose backing entry separates its value from its [`Tracked`] cell so
    /// steady-state polls can borrow `&mut T` without bumping reactive epochs via
    /// [`StateSlots::try_get_mut_untracked`] / [`StateSlots::get_or_default_mut_untracked`], while
    /// tracked methods (`get_mut`, `try_get_mut`, `get_or_default`, `touch`) still invalidate
    /// subscribers normally.
    pub const fn new_untracked_mut() -> Self {
        Self { meta: SlotMeta::new::<T>(true), _marker: PhantomData }
    }

    /// Returns this handle's dense slot index, assigning one once on first use.
    #[inline]
    pub fn index(&self) -> usize {
        resolve_index(&self.meta.index)
    }
}

impl<T: 'static> Default for Slot<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[inline(never)]
fn fmt_slot(meta: &SlotMeta, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    let idx = meta.index.load(Ordering::Relaxed);
    f.debug_struct("Slot")
        .field("type", &(meta.name)())
        .field("index", &(idx != UNASSIGNED).then_some(idx))
        .finish()
}

impl<T: 'static> fmt::Debug for Slot<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_slot(&self.meta, f)
    }
}

trait TrackedCell: Any {
    fn token(&self) -> TrackedToken;
    fn touch(&self);
    fn version(&self) -> u64;
    fn value_ref(&self) -> &dyn Any;
    fn value_mut(&mut self) -> &mut dyn Any;
}

impl<T: 'static> TrackedCell for Tracked<T> {
    fn token(&self) -> TrackedToken {
        Tracked::token(self)
    }

    fn touch(&self) {
        Tracked::touch(self);
    }

    fn version(&self) -> u64 {
        Tracked::version(self)
    }

    fn value_ref(&self) -> &dyn Any {
        Tracked::untracked(self)
    }

    fn value_mut(&mut self) -> &mut dyn Any {
        // `DerefMut` bumps the cell version and yields `&mut T` (not `&mut Tracked<T>`).
        &mut **self
    }
}

#[inline]
fn cell_as_any(cell: &dyn TrackedCell) -> &dyn Any {
    cell
}

#[inline]
fn cell_as_any_mut(cell: &mut dyn TrackedCell) -> &mut dyn Any {
    cell
}

enum SlotEntry {
    Tracked(Box<dyn TrackedCell>),
    Split { value: Box<dyn Any>, track: Tracked<()> },
}

impl SlotEntry {
    fn value_ref_tracked(&self) -> &dyn Any {
        match self {
            Self::Tracked(cell) => {
                record_read(cell.token());
                cell.value_ref()
            }
            Self::Split { value, track } => {
                record_read(Tracked::token(track));
                value.as_ref()
            }
        }
    }

    fn value_ref_untracked(&self) -> &dyn Any {
        match self {
            Self::Tracked(cell) => cell.value_ref(),
            Self::Split { value, .. } => value.as_ref(),
        }
    }

    fn value_mut_touch(&mut self) -> &mut dyn Any {
        match self {
            Self::Tracked(cell) => cell.value_mut(),
            Self::Split { value, track } => {
                Tracked::touch(track);
                value.as_mut()
            }
        }
    }
}

#[cold]
#[inline(never)]
fn missing_slot(name: &'static str, idx: usize) -> ! {
    panic!(
        "StateSlots: slot `{name}` (index {idx}) is not registered; register it in Feature::register via builder.register_slot(&SLOT)"
    )
}

#[cold]
#[inline(never)]
fn split_slot_required(name: &'static str) -> ! {
    panic!(
        "StateSlots: untracked mutable access on slot `{name}` requires Slot::new_untracked_mut()"
    )
}

#[cold]
#[inline(never)]
fn tracked_cell_unavailable(name: &'static str) -> ! {
    panic!(
        "StateSlots: slot `{name}` uses Slot::new_untracked_mut() and cannot borrow &Tracked<T>"
    )
}

#[cold]
#[inline(never)]
fn duplicate_slot(idx: usize) -> ! {
    panic!("StateSlots::get_two_mut called with identical slot index {idx}")
}

#[cold]
#[inline(never)]
fn invalid_slot() -> ! {
    unreachable!("StateSlots: slot entry type mismatch")
}

#[inline(never)]
fn record_read(token: TrackedToken) {
    token.record();
}

#[inline(never)]
fn downcast_ref<T: 'static>(raw: &dyn Any) -> &T {
    match raw.downcast_ref::<T>() {
        Some(value) => value,
        None => invalid_slot(),
    }
}

#[inline(never)]
fn downcast_mut<T: 'static>(raw: &mut dyn Any) -> &mut T {
    match raw.downcast_mut::<T>() {
        Some(value) => value,
        None => invalid_slot(),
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

#[cold]
fn default_tracked<T: Default + 'static>() -> SlotEntry {
    SlotEntry::Tracked(Box::new(Tracked::new(T::default())))
}

#[cold]
fn default_split<T: Default + 'static>() -> SlotEntry {
    new_split_entry(Box::new(T::default()))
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
    #[inline]
    pub fn insert<T: 'static>(&mut self, slot: &'static Slot<T>, value: T) {
        if let Some(existing) = self.entry_mut_touch(&slot.meta) {
            *downcast_mut::<T>(existing) = value;
            return;
        }
        let entry = if slot.meta.untracked_mut {
            new_split_entry(Box::new(value))
        } else {
            SlotEntry::Tracked(Box::new(Tracked::new(value)))
        };
        self.finish_vacant_insert(&slot.meta, entry);
    }

    /// Returns a shared reference to the value in `slot`, recording a [`Tracked`] read in any
    /// active `rune::region` or `rune::tracked_reads`.
    ///
    /// Panics if `slot` has not been registered in this `StateSlots`.
    pub fn get<T: 'static>(&self, slot: &'static Slot<T>) -> &T {
        downcast_ref(self.require_ref(&slot.meta))
    }

    /// Returns a mutable reference to the value in `slot`, bumping its [`Tracked`] cell version.
    ///
    /// Panics if `slot` has not been registered in this `StateSlots`.
    pub fn get_mut<T: 'static>(&mut self, slot: &'static Slot<T>) -> &mut T {
        downcast_mut(self.require_mut(&slot.meta))
    }

    /// Returns a shared reference to `slot` if present (recording a [`Tracked`] read), or `None`
    /// if absent (subscribing to slot presence so a later insert still invalidates the region).
    pub fn try_get<T: 'static>(&self, slot: &'static Slot<T>) -> Option<&T> {
        Some(downcast_ref(self.try_entry_ref(&slot.meta)?))
    }

    /// Returns a mutable reference to `slot` if present, bumping its [`Tracked`] cell version.
    pub fn try_get_mut<T: 'static>(&mut self, slot: &'static Slot<T>) -> Option<&mut T> {
        Some(downcast_mut(self.entry_mut_touch(&slot.meta)?))
    }

    /// Returns a mutable reference to `slot` if present without bumping its [`Tracked`] cell
    /// version or the global mutation epoch.
    ///
    /// Panics if `slot` was not constructed with [`Slot::new_untracked_mut`].
    pub fn try_get_mut_untracked<T: 'static>(&mut self, slot: &'static Slot<T>) -> Option<&mut T> {
        Some(downcast_mut(self.entry_mut_untracked(&slot.meta)?))
    }

    /// Returns a mutable reference to `slot`, inserting `T::default()` if absent, and bumps its
    /// [`Tracked`] cell version.
    #[inline]
    pub fn get_or_default<T: Default + 'static>(&mut self, slot: &'static Slot<T>) -> &mut T {
        let make: fn() -> SlotEntry =
            if slot.meta.untracked_mut { default_split::<T> } else { default_tracked::<T> };
        downcast_mut(self.entry_or_insert_mut_touch(&slot.meta, make))
    }

    /// Returns an untracked mutable reference to `slot`, inserting `T::default()` if absent
    /// without bumping `slot`'s [`Tracked`] version when already populated.
    ///
    /// Panics if `slot` was not constructed with [`Slot::new_untracked_mut`].
    pub fn get_or_default_mut_untracked<T: Default + 'static>(
        &mut self,
        slot: &'static Slot<T>,
    ) -> &mut T {
        downcast_mut(self.entry_or_insert_mut_untracked(&slot.meta, default_split::<T>))
    }

    /// Returns an untracked shared reference to `slot`, inserting `T::default()` if absent
    /// without bumping `slot`'s [`Tracked`] version when already populated.
    #[inline]
    pub fn get_or_default_untracked<T: Default + 'static>(&mut self, slot: &'static Slot<T>) -> &T {
        let make: fn() -> SlotEntry =
            if slot.meta.untracked_mut { default_split::<T> } else { default_tracked::<T> };
        downcast_ref(self.entry_or_insert_ref_untracked(&slot.meta, make))
    }

    /// Returns a shared reference to `slot` without recording a [`Tracked`] read (matches
    /// [`Tracked::untracked`]).
    ///
    /// Panics if `slot` has not been registered.
    pub fn untracked<T: 'static>(&self, slot: &'static Slot<T>) -> &T {
        downcast_ref(self.require_ref_untracked(&slot.meta))
    }

    /// Non-panicking [`Self::untracked`]: returns `None` without recording any read when absent.
    pub fn try_untracked<T: 'static>(&self, slot: &'static Slot<T>) -> Option<&T> {
        Some(downcast_ref(self.entry_ref_untracked(&slot.meta)?))
    }

    /// Swaps the underlying [`Tracked`] cell of `slot` with `other` without bumping either cell's
    /// reactive version (used by per-server checkout swaps).
    pub fn swap_tracked<T: 'static>(&mut self, slot: &'static Slot<T>, other: &mut Tracked<T>) {
        let Some(raw) = self.entry_tracked_mut(&slot.meta) else {
            return;
        };
        std::mem::swap(downcast_mut::<Tracked<T>>(raw), other);
    }

    /// Marks `slot` changed without borrowing it mutably (for interior mutability; matches
    /// [`Tracked::touch`]).
    ///
    /// Panics if `slot` has not been registered.
    #[inline]
    pub fn touch<T: 'static>(&self, slot: &'static Slot<T>) {
        self.touch_meta(&slot.meta);
    }

    /// Returns the write count of `slot`'s [`Tracked`] cell (matches [`Tracked::version`]).
    ///
    /// Panics if `slot` has not been registered.
    #[inline]
    pub fn version<T: 'static>(&self, slot: &'static Slot<T>) -> u64 {
        self.version_meta(&slot.meta)
    }

    /// Returns the cell id of `slot`'s [`Tracked`] cell (matches [`Tracked::id`]).
    ///
    /// Panics if `slot` has not been registered.
    #[inline]
    pub fn cell_id<T: 'static>(&self, slot: &'static Slot<T>) -> u64 {
        self.cell_id_meta(&slot.meta)
    }

    /// Returns the underlying [`Tracked`] cell for `slot`.
    ///
    /// Panics if `slot` has not been registered or uses [`Slot::new_untracked_mut`].
    pub fn tracked<T: 'static>(&self, slot: &'static Slot<T>) -> &Tracked<T> {
        downcast_ref(self.require_tracked(&slot.meta))
    }

    /// Returns the underlying [`Tracked`] cell for `slot`, if present and backed by `Tracked<T>`.
    pub fn try_tracked<T: 'static>(&self, slot: &'static Slot<T>) -> Option<&Tracked<T>> {
        Some(downcast_ref(self.entry_tracked(&slot.meta)?))
    }

    /// Borrows two distinct registered slots mutably at the same time, bumping both cells'
    /// [`Tracked`] versions.
    ///
    /// Panics if `a` and `b` refer to the same slot index or either slot is not registered.
    pub fn get_two_mut<A: 'static, B: 'static>(
        &mut self,
        a: &'static Slot<A>,
        b: &'static Slot<B>,
    ) -> (&mut A, &mut B) {
        let (ra, rb) = self.require_two_mut(&a.meta, &b.meta);
        (downcast_mut(ra), downcast_mut(rb))
    }

    /// Removes and drops the value in `slot` (bumping its [`Tracked`] cell on drop and notifying
    /// presence subscribers). Returns `true` if a value was present.
    #[inline]
    pub fn remove<T: 'static>(&mut self, slot: &'static Slot<T>) -> bool {
        self.remove_meta(&slot.meta)
    }

    /// Returns `true` if `slot` is currently populated, subscribing to slot presence.
    #[inline]
    pub fn contains<T: 'static>(&self, slot: &'static Slot<T>) -> bool {
        self.contains_meta(&slot.meta)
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
    fn require_entry(&self, meta: &SlotMeta) -> &SlotEntry {
        let idx = resolve_index(&meta.index);
        match self.entries.get(idx).and_then(Option::as_ref) {
            Some(entry) => entry,
            None => missing_slot((meta.name)(), idx),
        }
    }

    #[inline(never)]
    fn require_ref(&self, meta: &SlotMeta) -> &dyn Any {
        self.require_entry(meta).value_ref_tracked()
    }

    #[inline(never)]
    fn require_ref_untracked(&self, meta: &SlotMeta) -> &dyn Any {
        self.require_entry(meta).value_ref_untracked()
    }

    #[inline(never)]
    fn try_entry_ref(&self, meta: &SlotMeta) -> Option<&dyn Any> {
        match self.entries.get(resolve_index(&meta.index)).and_then(Option::as_ref) {
            Some(entry) => Some(entry.value_ref_tracked()),
            None => {
                record_read(Tracked::token(&self.presence));
                None
            }
        }
    }

    #[inline(never)]
    fn entry_ref_untracked(&self, meta: &SlotMeta) -> Option<&dyn Any> {
        Some(self.entries.get(resolve_index(&meta.index))?.as_ref()?.value_ref_untracked())
    }

    #[inline(never)]
    fn require_mut(&mut self, meta: &SlotMeta) -> &mut dyn Any {
        let idx = resolve_index(&meta.index);
        match self.entries.get_mut(idx).and_then(Option::as_mut) {
            Some(entry) => entry.value_mut_touch(),
            None => missing_slot((meta.name)(), idx),
        }
    }

    #[inline(never)]
    fn entry_mut_touch(&mut self, meta: &SlotMeta) -> Option<&mut dyn Any> {
        Some(self.entries.get_mut(resolve_index(&meta.index))?.as_mut()?.value_mut_touch())
    }

    #[inline(never)]
    fn entry_mut_untracked(&mut self, meta: &SlotMeta) -> Option<&mut dyn Any> {
        if !meta.untracked_mut {
            split_slot_required((meta.name)());
        }
        match self.entries.get_mut(resolve_index(&meta.index))?.as_mut()? {
            SlotEntry::Split { value, .. } => Some(value.as_mut()),
            SlotEntry::Tracked(_) => split_slot_required((meta.name)()),
        }
    }

    #[inline(never)]
    fn entry_tracked(&self, meta: &SlotMeta) -> Option<&dyn Any> {
        match self.entries.get(resolve_index(&meta.index))?.as_ref()? {
            SlotEntry::Tracked(cell) => Some(cell_as_any(cell.as_ref())),
            SlotEntry::Split { .. } => None,
        }
    }

    #[inline(never)]
    fn require_tracked(&self, meta: &SlotMeta) -> &dyn Any {
        match self.require_entry(meta) {
            SlotEntry::Tracked(cell) => cell_as_any(cell.as_ref()),
            SlotEntry::Split { .. } => tracked_cell_unavailable((meta.name)()),
        }
    }

    #[inline(never)]
    fn entry_tracked_mut(&mut self, meta: &SlotMeta) -> Option<&mut dyn Any> {
        match self.entries.get_mut(resolve_index(&meta.index))?.as_mut()? {
            SlotEntry::Tracked(cell) => Some(cell_as_any_mut(cell.as_mut())),
            SlotEntry::Split { .. } => tracked_cell_unavailable((meta.name)()),
        }
    }

    #[inline(never)]
    fn finish_vacant_insert(&mut self, meta: &SlotMeta, entry: SlotEntry) {
        let cell = slot_for_insert(&mut self.entries, resolve_index(&meta.index));
        if cell.is_none() {
            *cell = Some(entry);
            self.count += 1;
            Tracked::touch(&self.presence);
        }
    }

    #[inline(never)]
    fn entry_or_insert_mut(
        &mut self,
        meta: &SlotMeta,
        make: fn() -> SlotEntry,
    ) -> &mut SlotEntry {
        let idx = resolve_index(&meta.index);
        let count = &mut self.count;
        let presence = &self.presence;
        slot_for_insert(&mut self.entries, idx).get_or_insert_with(|| {
            let entry = make();
            *count += 1;
            Tracked::touch(presence);
            entry
        })
    }

    #[inline(never)]
    fn entry_or_insert_mut_touch(
        &mut self,
        meta: &SlotMeta,
        make: fn() -> SlotEntry,
    ) -> &mut dyn Any {
        self.entry_or_insert_mut(meta, make).value_mut_touch()
    }

    #[inline(never)]
    fn entry_or_insert_mut_untracked(
        &mut self,
        meta: &SlotMeta,
        make: fn() -> SlotEntry,
    ) -> &mut dyn Any {
        if !meta.untracked_mut {
            split_slot_required((meta.name)());
        }
        match self.entry_or_insert_mut(meta, make) {
            SlotEntry::Split { value, .. } => value.as_mut(),
            SlotEntry::Tracked(_) => split_slot_required((meta.name)()),
        }
    }

    #[inline(never)]
    fn entry_or_insert_ref_untracked(
        &mut self,
        meta: &SlotMeta,
        make: fn() -> SlotEntry,
    ) -> &dyn Any {
        self.entry_or_insert_mut(meta, make).value_ref_untracked()
    }

    #[inline(never)]
    fn touch_meta(&self, meta: &SlotMeta) {
        match self.require_entry(meta) {
            SlotEntry::Tracked(cell) => cell.touch(),
            SlotEntry::Split { track, .. } => Tracked::touch(track),
        }
    }

    #[inline(never)]
    fn version_meta(&self, meta: &SlotMeta) -> u64 {
        match self.require_entry(meta) {
            SlotEntry::Tracked(cell) => cell.version(),
            SlotEntry::Split { track, .. } => Tracked::version(track),
        }
    }

    #[inline(never)]
    fn cell_id_meta(&self, meta: &SlotMeta) -> u64 {
        match self.require_entry(meta) {
            SlotEntry::Tracked(cell) => cell.token().id(),
            SlotEntry::Split { track, .. } => Tracked::id(track),
        }
    }

    #[inline(never)]
    fn require_two_mut(&mut self, a: &SlotMeta, b: &SlotMeta) -> (&mut dyn Any, &mut dyn Any) {
        let ia = resolve_index(&a.index);
        let ib = resolve_index(&b.index);
        if ia == ib {
            duplicate_slot(ia);
        }
        let (ilo, ihi, lo_meta, hi_meta) = if ia < ib { (ia, ib, a, b) } else { (ib, ia, b, a) };
        if ihi >= self.entries.len() {
            missing_slot((hi_meta.name)(), ihi);
        }
        let (left, right) = self.entries.split_at_mut(ihi);
        let lo_slot = match left.get_mut(ilo) {
            Some(slot) => slot,
            None => missing_slot((lo_meta.name)(), ilo),
        };
        let hi_slot = &mut right[0];
        let lo = match lo_slot.as_mut() {
            Some(entry) => entry.value_mut_touch(),
            None => missing_slot((lo_meta.name)(), ilo),
        };
        let hi = match hi_slot.as_mut() {
            Some(entry) => entry.value_mut_touch(),
            None => missing_slot((hi_meta.name)(), ihi),
        };
        if ia < ib { (lo, hi) } else { (hi, lo) }
    }

    #[inline(never)]
    fn remove_meta(&mut self, meta: &SlotMeta) -> bool {
        if let Some(entry) = self.entries.get_mut(resolve_index(&meta.index))
            && entry.take().is_some()
        {
            self.count -= 1;
            Tracked::touch(&self.presence);
            return true;
        }
        false
    }

    #[inline(never)]
    fn contains_meta(&self, meta: &SlotMeta) -> bool {
        record_read(Tracked::token(&self.presence));
        self.entries.get(resolve_index(&meta.index)).is_some_and(Option::is_some)
    }
}

impl<T: 'static> Index<&'static Slot<T>> for StateSlots {
    type Output = T;

    #[inline]
    fn index(&self, slot: &'static Slot<T>) -> &T {
        self.get(slot)
    }
}

impl fmt::Debug for StateSlots {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateSlots").field("len", &self.count).finish()
    }
}
