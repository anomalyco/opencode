//! Bounded UI-thread plan, block-index, measured-height, and scroll-recall cache for Files
//! Markdown (`C7-10` Phase 1), caching both virtualized and eager/fallback plans by
//! `(keys_rev, doc_rev, raw_len)` with active LRU byte/count budgets, `MdView` drop/reload
//! eviction, `App::on_rest` hook trimming, and export-time `memory.breakdown` byte accounting.

mod store;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::num::NonZeroU64;
use std::ops::Range;
use std::rc::{Rc, Weak};

use rune::{El, ScrollAnchor, Tracked, Tx};
use rustc_hash::FxHashMap;

use super::index::fences::FenceSyntaxCache;
use super::index::{HeadingEntry, VirtualDoc};
use super::tables::TablePlanCache;
use super::{ReadFrame, ReadWidth};
use crate::frontmatter::Property;

pub(crate) use store::{has_pending_fence_syntax, install_prebuilt_plan, step_pending_fence_syntax};
pub(in crate::markdown) use store::enforce_budget_after_growth;
pub(super) use store::{evict_slot_id, peek_math, prepare_doc, tls_estimated_bytes};
pub use store::{evict_doc, evict_session, has_trimmable_cache, rest_trim_cache};

/// Resolves the cached [`PreparedDoc`] for rendered Find or heading navigation.
pub(super) use self::prepare_doc as resolve_plan_for_nav;

/// Maximum per-document `(y, h)` row-rect cells retained for first-visible anchor capture.
const MAX_ROW_MARKS: usize = 64;
/// Maximum per-scroller viewport/content geometry snapshots remembered across same-file reloads
/// so a fresh `DocRecall` keeps non-zero `(vy, vh)`, settled `vw`, and `(cy, ch)` if Rune
/// suppresses unchanged `El::on_layout_any` / `El::on_drawn_layout_tx` callbacks.
const MAX_LAST_LAYOUT: usize = 32;

#[derive(Clone, Copy, Default)]
struct LastLayout {
    view_yh: (f32, f32),
    settled_vw: f32,
    content: (f32, f32),
    touched: u64,
}

#[derive(Default)]
struct LastLayoutCache {
    map: HashMap<String, LastLayout>,
    tick: u64,
}

impl LastLayoutCache {
    fn record_view_yh(&mut self, skey: &str, view_yh: (f32, f32)) {
        self.tick = self.tick.wrapping_add(1);
        let touched = self.tick;
        if let Some(entry) = self.map.get_mut(skey) {
            entry.view_yh = view_yh;
            entry.touched = touched;
            return;
        }
        self.evict_if_full();
        self.map.insert(
            skey.to_owned(),
            LastLayout { view_yh, settled_vw: 0.0, content: (0.0, 0.0), touched },
        );
    }

    fn record_settled_vw(&mut self, skey: &str, settled_vw: f32) {
        self.tick = self.tick.wrapping_add(1);
        let touched = self.tick;
        if let Some(entry) = self.map.get_mut(skey) {
            entry.settled_vw = settled_vw;
            entry.touched = touched;
            return;
        }
        self.evict_if_full();
        self.map.insert(
            skey.to_owned(),
            LastLayout { view_yh: (0.0, 0.0), settled_vw, content: (0.0, 0.0), touched },
        );
    }

    fn record_content(&mut self, skey: &str, content: (f32, f32)) {
        self.tick = self.tick.wrapping_add(1);
        let touched = self.tick;
        if let Some(entry) = self.map.get_mut(skey) {
            entry.content = content;
            entry.touched = touched;
            return;
        }
        self.evict_if_full();
        self.map.insert(
            skey.to_owned(),
            LastLayout { view_yh: (0.0, 0.0), settled_vw: 0.0, content, touched },
        );
    }

    fn evict_if_full(&mut self) {
        if self.map.len() >= MAX_LAST_LAYOUT
            && let Some(victim) = self.map.iter().min_by_key(|(_, v)| v.touched).map(|(k, _)| k.clone())
        {
            self.map.remove(&victim);
        }
    }
}

thread_local! {
    static LAST_LAYOUT: RefCell<LastLayoutCache> = RefCell::new(LastLayoutCache::default());
}

/// Saved scroll reading place captured when a virtualized Markdown tab unmounts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum SavedScroll {
    /// Scrolled partway through leading padding or frontmatter above row `0`.
    OffsetY(f32),
    /// First visible virtual row and its drawn top relative to the viewport top (`row_y - view_y`).
    RowAnchor { row: u32, rel_top: f32 },
}

/// Explicit state machine governing cross-tab scroll anchor capture and remount restoration.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum AnchorState {
    /// Fresh document or standing at scroll top (`offset == 0`).
    #[default]
    Top,
    /// Currently mounted in the live tree (or an explicit heading/Find jump owns placement).
    Mounted,
    /// Unmounted while scrolled away from top; restore [`SavedScroll`] on next `El::on_mount`.
    Parked(SavedScroll),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum AnchorEvent {
    /// The scroll viewport mounted into the tree (`El::on_mount`).
    Mount,
    /// The virtual list unmounted (`MountGuard::drop`) with its last drawn reading place.
    Unmounted(Option<SavedScroll>),
    /// An explicit heading link or Find match seek took over scroll placement.
    ExplicitSeek,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum AnchorEffect {
    None,
    Restore(SavedScroll),
}

impl AnchorState {
    pub(super) fn step(&mut self, event: AnchorEvent) -> AnchorEffect {
        let (next, effect) = match (*self, event) {
            (Self::Parked(saved), AnchorEvent::Mount) => {
                (Self::Mounted, AnchorEffect::Restore(saved))
            }
            (_, AnchorEvent::Mount | AnchorEvent::ExplicitSeek) => {
                (Self::Mounted, AnchorEffect::None)
            }
            (_, AnchorEvent::Unmounted(Some(saved))) => (Self::Parked(saved), AnchorEffect::None),
            (_, AnchorEvent::Unmounted(None)) => (Self::Top, AnchorEffect::None),
        };
        *self = next;
        effect
    }
}

struct RowMark {
    yh: Rc<Cell<(f32, f32)>>,
    touched: u64,
}

/// Untracked layout geometry and anchor state for one virtualized Markdown document.
/// Updated from `El::on_layout_any` callbacks so horizontal panel slides never take per-frame
/// `Live<[f32; 4]>` mutex writes.
pub(super) struct DocRecall {
    /// Laid-out viewport `(y, h)` recorded by `El::on_layout_any` for scroll-anchor capture.
    view_yh: Cell<(f32, f32)>,
    /// Settled viewport width recorded only from `El::on_drawn_layout_tx` (never transient
    /// mid-spring `on_layout_any` widths), feeding `effective_read_width`.
    settled_vw: Cell<f32>,
    /// Last reading-column width passed into `build_body` (compared against settled drawn layout).
    built_read_w: Cell<f32>,
    /// Tracked invalidation token bumped only when settled reading-column width changes past
    /// `0.5` pt outside springs and live divider drags, so enclosing `region_with`
    /// (`side-body-{sid}`) rebuilds for settled width changes while staying warm mid-flight.
    read_w_rev: Tracked<()>,
    /// Laid-out content `(y, h)` recorded on layout.
    content_yh: Cell<(f32, f32)>,
    rows: RefCell<FxHashMap<u32, RowMark>>,
    visible: Cell<(u32, u32)>,
    tick: Cell<u64>,
    anchor: Cell<AnchorState>,
    mount: RefCell<Weak<MountGuard>>,
}

impl Default for DocRecall {
    fn default() -> Self {
        Self {
            view_yh: Cell::new((0.0, 0.0)),
            settled_vw: Cell::new(0.0),
            built_read_w: Cell::new(0.0),
            read_w_rev: Tracked::new(()),
            content_yh: Cell::new((0.0, 0.0)),
            rows: RefCell::default(),
            visible: Cell::new((0, 0)),
            tick: Cell::new(0),
            anchor: Cell::new(AnchorState::Top),
            mount: RefCell::new(Weak::new()),
        }
    }
}

impl DocRecall {
    pub(super) fn is_mounted(&self) -> bool {
        self.mount.borrow().strong_count() > 0
    }

    pub(super) fn acquire_mount(self: &Rc<Self>) -> Rc<MountGuard> {
        let existing = self.mount.borrow().upgrade();
        if let Some(existing) = existing {
            return existing;
        }
        let guard = Rc::new(MountGuard {
            recall: Rc::clone(self),
        });
        *self.mount.borrow_mut() = Rc::downgrade(&guard);
        guard
    }

    fn step_anchor(&self, event: AnchorEvent) -> AnchorEffect {
        let mut st = self.anchor.get();
        let eff = st.step(event);
        self.anchor.set(st);
        eff
    }

    fn on_mount(&self) -> AnchorEffect {
        self.step_anchor(AnchorEvent::Mount)
    }

    fn on_unmount(&self) {
        if self.anchor.get() != AnchorState::Mounted {
            return;
        }
        let saved = self.capture_saved_scroll();
        self.step_anchor(AnchorEvent::Unmounted(saved));
    }

    fn parked_scroll(&self) -> Option<SavedScroll> {
        match self.anchor.get() {
            AnchorState::Parked(saved) => Some(saved),
            AnchorState::Top | AnchorState::Mounted => None,
        }
    }

    fn seed_parked(&self, saved: SavedScroll) {
        if self.anchor.get() == AnchorState::Top {
            self.anchor.set(AnchorState::Parked(saved));
        }
    }

    pub(super) fn note_explicit_seek(&self) {
        self.step_anchor(AnchorEvent::ExplicitSeek);
    }

    fn seed_from_last_layout(&self, skey: &str) {
        let cur_yh = self.view_yh.get();
        let cur_vw = self.settled_vw.get();
        let cur_content = self.content_yh.get();
        if cur_yh.1 > 0.0 && cur_vw > 0.0 && cur_content.1 > 0.0 {
            return;
        }
        let saved = LAST_LAYOUT
            .try_with(|cell| cell.try_borrow().ok().and_then(|c| c.map.get(skey).copied()))
            .ok()
            .flatten();
        if let Some(last) = saved {
            if cur_yh.1 <= 0.0 && last.view_yh.1 > 0.0 {
                self.view_yh.set(last.view_yh);
            }
            if cur_vw <= 0.0 && last.settled_vw > 0.0 {
                self.settled_vw.set(last.settled_vw);
            }
            if cur_content.1 <= 0.0 && last.content.1 > 0.0 {
                self.content_yh.set(last.content);
            }
        }
    }

    /// Records the viewport's laid-out `(y, h)` untracked for scroll recall (always `live_only`;
    /// never writes transient mid-spring widths into `settled_vw` or bumps `read_w_rev`).
    fn note_view_yh(&self, skey: &str, rect: [f32; 4]) {
        if !(rect[3] > 0.0 && rect[1].is_finite() && rect[3].is_finite()) {
            return;
        }
        let next = (rect[1], rect[3]);
        self.view_yh.set(next);
        let _ = LAST_LAYOUT.try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                cache.record_view_yh(skey, next);
            }
        });
    }

    /// Records non-spring drawn viewport width from `El::on_drawn_layout_tx` and returns `true`
    /// when the resulting reading-column width differs from `built_read_w` past `0.5` pt.
    fn note_drawn_view_width(&self, skey: &str, rect: [f32; 4], frame: ReadFrame) -> bool {
        if !(rect[2] > 0.0
            && rect[3] > 0.0
            && rect[1].is_finite()
            && rect[2].is_finite()
            && rect[3].is_finite())
        {
            return false;
        }
        self.note_view_yh(skey, rect);
        self.settled_vw.set(rect[2]);
        let _ = LAST_LAYOUT.try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                cache.record_settled_vw(skey, rect[2]);
            }
        });
        self.needs_read_width_refresh(frame)
    }

    fn needs_read_width_refresh(&self, frame: ReadFrame) -> bool {
        let vw = self.settled_vw.get();
        if !(vw > 0.0 && vw.is_finite()) {
            return false;
        }
        let built_w = self.built_read_w.get();
        let prev_w = if built_w > 0.0 { built_w } else { compute_read_width(0.0, frame) };
        (compute_read_width(vw, frame) - prev_w).abs() > 0.5
    }

    /// Bumps `read_w_rev` once drawn width has settled outside live `resizing_w` drags and still
    /// differs from `built_read_w`.
    fn commit_settled_read_width(&self, frame: ReadFrame) -> bool {
        if !self.needs_read_width_refresh(frame) {
            return false;
        }
        Tracked::touch(&self.read_w_rev);
        true
    }

    fn note_content_layout(&self, skey: &str, rect: [f32; 4]) {
        if !(rect[3] > 0.0 && rect[1].is_finite() && rect[3].is_finite()) {
            return;
        }
        let next = (rect[1], rect[3]);
        self.content_yh.set(next);
        let _ = LAST_LAYOUT.try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                cache.record_content(skey, next);
            }
        });
    }

    /// Returns the settled viewport width and subscribes any enclosing `region_with` to
    /// `read_w_rev` so settled reading-width changes invalidate the cached region.
    fn tracked_settled_width(&self) -> f32 {
        Tracked::token(&self.read_w_rev).record();
        self.settled_vw.get()
    }

    fn next_tick(&self) -> u64 {
        let next = self.tick.get().wrapping_add(1);
        self.tick.set(next);
        next
    }

    pub(super) fn row_yh(&self, row_idx: u32) -> Rc<Cell<(f32, f32)>> {
        let next_tick = self.next_tick();
        let mut rows = self.rows.borrow_mut();
        if let Some(m) = rows.get_mut(&row_idx) {
            m.touched = next_tick;
            return Rc::clone(&m.yh);
        }
        if rows.len() >= MAX_ROW_MARKS {
            let (vis_a, vis_b) = self.visible.get();
            if let Some(victim) = rows
                .iter()
                .filter(|&(&r, _)| r < vis_a || r >= vis_b)
                .min_by_key(|(_, m)| m.touched)
                .map(|(&r, _)| r)
            {
                rows.remove(&victim);
            }
        }
        let yh = Rc::new(Cell::new((0.0, 0.0)));
        let mark = RowMark {
            yh: Rc::clone(&yh),
            touched: next_tick,
        };
        rows.insert(row_idx, mark);
        yh
    }

    pub(super) fn note_visible(&self, range: Range<usize>) {
        let start = u32::try_from(range.start).unwrap_or(u32::MAX);
        let end = u32::try_from(range.end).unwrap_or(u32::MAX);
        self.visible.set((start, end));
        let next_tick = self.next_tick();
        let mut rows = self.rows.borrow_mut();
        for r in start..end {
            if let Some(m) = rows.get_mut(&r) {
                m.touched = next_tick;
            }
        }
        if rows.len() > MAX_ROW_MARKS {
            let mut ticks: Vec<u64> = rows.values().map(|m| m.touched).collect();
            let pivot = ticks.len().saturating_sub(MAX_ROW_MARKS / 2);
            let cutoff = *ticks.select_nth_unstable(pivot).1;
            rows.retain(|&r, m| (r >= start && r < end) || m.touched >= cutoff);
        }
    }

    fn capture_saved_scroll(&self) -> Option<SavedScroll> {
        let (vy, vh) = self.view_yh.get();
        let (cy, ch) = self.content_yh.get();
        if vh <= 0.0 || ch <= 0.0 {
            return None;
        }
        let scrolled_y = vy - cy;
        if !scrolled_y.is_finite() || scrolled_y <= 0.5 {
            return None;
        }
        let (vis_a, vis_b) = self.visible.get();
        let rows = self.rows.borrow();
        if vis_a == 0
            && let Some(m0) = rows.get(&0)
        {
            let (y0, h0) = m0.yh.get();
            if h0 > 0.0 && y0 >= vy {
                return Some(SavedScroll::OffsetY(scrolled_y));
            }
        }
        let anchor = (vis_a..vis_b).find_map(|row| {
            let (ry, rh) = rows.get(&row)?.yh.get();
            (rh > 0.0 && ry + rh > vy + 0.5).then_some(SavedScroll::RowAnchor {
                row,
                rel_top: ry - vy,
            })
        });
        Some(anchor.unwrap_or(SavedScroll::OffsetY(scrolled_y)))
    }

    fn has_off_viewport_rows(&self) -> bool {
        let (vis_a, vis_b) = self.visible.get();
        self.rows
            .try_borrow()
            .is_ok_and(|rows| rows.keys().any(|&r| r < vis_a || r >= vis_b))
    }

    fn trim_on_rest(&self) {
        let (vis_a, vis_b) = self.visible.get();
        let mut rows = self.rows.borrow_mut();
        rows.retain(|&r, _| r >= vis_a && r < vis_b);
        rows.shrink_to_fit();
    }

    fn estimated_bytes(&self) -> usize {
        let (len, cap) = self
            .rows
            .try_borrow()
            .map_or((0, 0), |r| (r.len(), r.capacity()));
        size_of::<Self>()
            .saturating_add(cap.saturating_mul(size_of::<(u32, RowMark)>() + 1))
            .saturating_add(len.saturating_mul(size_of::<Cell<(f32, f32)>>()))
    }
}

/// Token held by the mounted `virtual_rows` closure; captures the last drawn reading anchor when
/// the virtual list genuinely unmounts from Rune's tree.
pub(super) struct MountGuard {
    recall: Rc<DocRecall>,
}

impl Drop for MountGuard {
    fn drop(&mut self) {
        self.recall.on_unmount();
    }
}

/// Last measured height per row. Width changes keep offscreen rows as provisional
/// estimates; mounted rows replace their own estimate on layout. Only changes to the
/// rendering environment (DPI, fonts, readability) invalidate the whole table.
pub(super) struct HeightTable {
    env_stamp: u64,
    heights: Box<[f32]>,
}

impl HeightTable {
    fn new(row_count: usize) -> Self {
        Self {
            env_stamp: 0,
            heights: vec![0.0; row_count].into_boxed_slice(),
        }
    }

    pub(super) fn record(&mut self, env_stamp: u64, width: f32, row_idx: usize, height: f32) {
        if !(width > 0.0 && width.is_finite() && height > 0.0 && height.is_finite()) {
            return;
        }
        if self.env_stamp != env_stamp {
            self.heights.fill(0.0);
            self.env_stamp = env_stamp;
        }
        if let Some(slot) = self.heights.get_mut(row_idx)
            && (*slot - height).abs() > 0.01
        {
            *slot = height;
        }
    }

    #[inline]
    pub(super) fn estimate(&self, env_stamp: u64, row_idx: usize, min_height: f32) -> f32 {
        if self.env_stamp == env_stamp
            && let Some(&h) = self.heights.get(row_idx)
            && h > 0.0
        {
            return h;
        }
        min_height
    }

    #[inline]
    fn estimated_bytes(&self) -> usize {
        size_of::<Self>().saturating_add(self.heights.len().saturating_mul(size_of::<f32>()))
    }
}

pub(super) type FoundCache = RefCell<Option<(u64, Rc<HashSet<String>>)>>;

/// Handle returned to `rendered(...)` for an eager (small or fallback) document.
#[derive(Clone)]
pub(super) struct EagerSlot {
    pub slot_id: NonZeroU64,
    /// Cached `md-body-{sid}-{path}` memo and math-collection key, built once on cache insert.
    pub memo_key: Rc<str>,
    pub properties: Option<Rc<[Property]>>,
    pub headings: Rc<[HeadingEntry]>,
    /// Its source writes an image, so its body builds again as pictures land.
    pub images: bool,
    /// Its source may contain math, so its body invalidates when async math renders finish.
    pub math: bool,
}

/// Handle returned to `rendered(...)` for an active virtualized Markdown document.
#[derive(Clone)]
pub(super) struct VirtualSlot {
    pub slot_id: NonZeroU64,
    pub properties: Option<Rc<[Property]>>,
    pub doc: Rc<VirtualDoc>,
    pub heights: Rc<RefCell<HeightTable>>,
    pub recall: Rc<DocRecall>,
    pub found: Rc<FoundCache>,
    pub tables: Rc<RefCell<TablePlanCache>>,
    pub fences: Rc<RefCell<FenceSyntaxCache>>,
}

impl VirtualSlot {
    pub(super) fn resolve_found(
        &self,
        paths: Option<&crate::code_paths::CodePaths>,
    ) -> Rc<HashSet<String>> {
        let Some(cp) = paths else {
            return Rc::new(HashSet::new());
        };
        let cached = self
            .found
            .borrow()
            .as_ref()
            .and_then(|(rev, set)| (*rev == cp.rev).then(|| Rc::clone(set)));
        if let Some(existing) = cached {
            return existing;
        }
        let built: Rc<HashSet<String>> = Rc::new(cp.found().map(str::to_owned).collect());
        *self.found.borrow_mut() = Some((cp.rev, Rc::clone(&built)));
        built
    }
}

pub(super) fn compute_read_width(vw: f32, frame: ReadFrame) -> f32 {
    if !(vw > 0.0 && vw.is_finite()) {
        return super::READ_W;
    }
    let avail = if frame.page {
        if vw <= 600.0 || frame.width == ReadWidth::Full {
            vw - 48.0
        } else {
            vw * 0.75 - opencode_ui::scroller::GUTTER * 0.25
        }
    } else {
        vw - 56.0
    };
    avail.clamp(160.0, frame.width.max().unwrap_or(f32::INFINITY)).round()
}

/// Resolves the actual reading-column width from the scroller's settled laid-out viewport width
/// (quantized to whole points so subpixel jitter never invalidates `TablePlan` caches),
/// falling back to `READ_W` before the first layout.
pub(super) fn effective_read_width(sid: &str, path: &str, slot: &VirtualSlot, frame: ReadFrame) -> f32 {
    let skey = super::scroll_key(sid, path);
    slot.recall.seed_from_last_layout(&skey);
    let read_w = compute_read_width(slot.recall.tracked_settled_width(), frame);
    slot.recall.built_read_w.set(read_w);
    read_w
}

struct RecallFinish {
    skey_view: String,
    skey_drawn: String,
    recall_view: Rc<DocRecall>,
    recall_drawn: Rc<DocRecall>,
}

#[inline(never)]
fn apply_mount_recall(recall: &DocRecall, skey: &str, vdoc: &VirtualDoc, tx: &mut Tx) {
    match recall.on_mount() {
        AnchorEffect::None => tx.live_only(),
        AnchorEffect::Restore(SavedScroll::OffsetY(y)) => {
            tx.scroll_to_y(skey.to_owned(), y);
            tx.live_only();
        }
        AnchorEffect::Restore(SavedScroll::RowAnchor { row, rel_top }) => {
            if (row as usize) < vdoc.rows.len() {
                let anchor = ScrollAnchor::from_viewport_offset(
                    vdoc.row_key(row as usize),
                    f64::from(rel_top),
                );
                tx.scroll_to_anchor(anchor);
            }
            tx.live_only();
        }
    }
}

mod recall_ops {
    use std::marker::PhantomData;
    use std::rc::Rc;

    use rune::{El, Tx};

    use super::{DocRecall, ReadFrame, VirtualDoc, apply_mount_recall};

    pub(super) struct Wire<H>(PhantomData<fn(&mut H)>);

    pub(super) const fn wire<H: 'static>() -> Wire<H> {
        Wire(PhantomData)
    }

    pub(super) trait RecallOps: 'static {
        fn wire_mount(&self, viewport: El, recall: Rc<DocRecall>, skey: String, vdoc: Rc<VirtualDoc>) -> El;
        fn wire_drawn(&self, scroller: El, recall: Rc<DocRecall>, skey: String, frame: ReadFrame) -> El;
    }

    const _: Option<&dyn RecallOps> = None;

    impl<H: 'static> RecallOps for Wire<H> {
        fn wire_mount(&self, viewport: El, recall: Rc<DocRecall>, skey: String, vdoc: Rc<VirtualDoc>) -> El {
            let recall_unmount = Rc::clone(&recall);
            viewport
                .on_mount(move |_: &mut H, tx: &mut Tx| apply_mount_recall(&recall, &skey, &vdoc, tx))
                .on_unmount(move |_: &mut H, tx: &mut Tx| {
                    recall_unmount.on_unmount();
                    tx.live_only();
                })
        }

        fn wire_drawn(&self, scroller: El, recall: Rc<DocRecall>, skey: String, frame: ReadFrame) -> El {
            scroller.on_drawn_layout_tx::<H>(move |_: &mut H, rect, tx: &mut Tx| {
                tx.live_only();
                if !recall.note_drawn_view_width(&skey, rect, frame) {
                    return;
                }
                let recall_pick = Rc::clone(&recall);
                tx.read_layout::<H>("side-panel-resizing", move |_, resizing, tx| {
                    if resizing.is_some() || !recall_pick.commit_settled_read_width(frame) {
                        tx.live_only();
                    }
                });
            })
        }
    }
}

#[inline(never)]
fn prepare_scroll_recall(
    ops: &dyn recall_ops::RecallOps,
    sid: &str,
    path: &str,
    slot: &VirtualSlot,
    viewport: El,
    content: El,
) -> (El, El, RecallFinish) {
    let skey = super::scroll_key(sid, path);
    slot.recall.seed_from_last_layout(&skey);
    let (skey_content, skey_view, skey_drawn) = (skey.clone(), skey.clone(), skey.clone());
    let (recall_mount, recall_content, recall_view, recall_drawn) = (
        Rc::clone(&slot.recall),
        Rc::clone(&slot.recall),
        Rc::clone(&slot.recall),
        Rc::clone(&slot.recall),
    );
    let content = content.on_layout_any(move |rect, tx| {
        recall_content.note_content_layout(&skey_content, rect);
        tx.live_only();
    });
    let viewport = ops.wire_mount(viewport, recall_mount, skey, Rc::clone(&slot.doc));
    (viewport, content, RecallFinish { skey_view, skey_drawn, recall_view, recall_drawn })
}

#[inline(never)]
fn finish_scroll_recall(
    ops: &dyn recall_ops::RecallOps,
    scroller: El,
    parts: RecallFinish,
    frame: ReadFrame,
) -> El {
    // Attach viewport layout tracking on the outer scroll area returned by `scroller::build` so
    // `opencode_ui::scroller`'s own overflow-measurement `on_layout_tx` on `viewport` stays intact.
    // `on_layout_any` updates only untracked `(vy, vh)` with `live_only` (never transient widths),
    // while `on_drawn_layout_tx` (suppressed by Rune while any ancestor `P_LIVE_W` spring animates)
    // owns `settled_vw` and bumps `read_w_rev` only outside live `"side-panel-resizing"` drags.
    let scroller = scroller.on_layout_any(move |rect, tx| {
        parts.recall_view.note_view_yh(&parts.skey_view, rect);
        tx.live_only();
    });
    ops.wire_drawn(scroller, parts.recall_drawn, parts.skey_drawn, frame)
}

/// Attaches untracked `El::on_layout_any` scroll-anchor tracking and one-shot `El::on_mount`
/// reading-place restoration around a `scroller(key).build` call for a virtualized Markdown
/// scroller without registering per-frame `Live<[f32; 4]>` `drawn_rect_into` mutex writes.
#[inline]
pub(super) fn attach_scroll_recall<H: 'static>(
    sid: &str,
    path: &str,
    slot: &VirtualSlot,
    frame: ReadFrame,
    viewport: El,
    content: El,
    build_scroller: impl FnOnce(El, El) -> El,
) -> El {
    let ops = recall_ops::wire::<H>();
    let (viewport, content, finish) = prepare_scroll_recall(&ops, sid, path, slot, viewport, content);
    finish_scroll_recall(&ops, build_scroller(viewport, content), finish, frame)
}

#[derive(Clone)]
pub(super) enum PreparedDoc {
    Eager(EagerSlot),
    Virtual(VirtualSlot),
}

impl PreparedDoc {
    #[inline]
    pub(super) fn has_math(&self) -> bool {
        match self {
            Self::Eager(e) => e.math,
            Self::Virtual(v) => v.doc.math,
        }
    }
}
