//! Every open Office file of the app, shared by its windows (single UI thread): each file's
//! explicit state machine (waiting for engine install, opening, open, failed), its rendered page
//! and sheet bitmaps, and the effect-slot marks the compositor uploads them by.

use std::cell::RefCell;
use std::sync::{Arc, Weak};

use office_protocol::{Kind, PageInfo, Request, SheetLayout};
use rustc_hash::FxHashMap;

use super::engine::{self, EngineStatus};
use super::sheet::select::{Cell, Selection};
use super::sheet::state::{Grid, Read, UiEffect};

mod bitmaps;
mod events;
mod gpu;
mod grid;
mod reopen;

pub use bitmaps::*;
pub use events::poll;
pub use gpu::*;
pub use grid::*;
pub use reopen::reopen_all;

/// Effect-slot marks of Office pages share this upper half; the lower half numbers the slot.
const MARK_TAG: u32 = 0x4F46 << 16;

/// Pages either side of the visible viewport that keep their RGBA bitmaps in host RAM.
const KEPT_AROUND: usize = 2;
/// Maximum rasterized page pixels and edge dimension, matching the sidecar's ceiling.
const MAX_PAGE_DIM: f64 = 4096.0;
const MAX_PAGE_PIXELS: f64 = MAX_PAGE_DIM * MAX_PAGE_DIM;

thread_local! {
    pub(super) static REGISTRY: RefCell<Registry> = RefCell::new(Registry::default());
    pub(super) static UI: RefCell<Vec<UiEffect>> = const { RefCell::new(Vec::new()) };
}

#[derive(Default)]
pub(super) struct Registry {
    pub(super) docs: FxHashMap<u64, Doc>,
    pub(super) marks: FxHashMap<u32, (u64, Target)>,
    by_target: FxHashMap<(u64, Target), u32>,
    next_doc: u64,
    next_mark: u32,
    idle_sweep: bitmaps::IdleSweep,
}

impl Registry {
    fn clear_marks(&mut self, id: u64) {
        self.marks.retain(|_, (doc, _)| *doc != id);
        self.by_target.retain(|(doc, _), _| *doc != id);
    }

    fn bump_waiting(&mut self) -> bool {
        let mut changed = false;
        for doc in self.docs.values_mut() {
            if matches!(doc.state, State::WaitingForEngine { .. }) {
                doc.version += 1;
                changed = true;
            }
        }
        changed
    }
}

type WeakWaker = Weak<dyn Fn() + Send + Sync>;

static WAKERS: std::sync::Mutex<Vec<WeakWaker>> = std::sync::Mutex::new(Vec::new());

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Target {
    Page(usize),
    Sheet,
}

static NEXT_BITMAP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// Lock-free mirror of `!REGISTRY.docs.is_empty()` so compositors only opt into CPU rendering
/// while at least one Office document is open.
static OPEN_DOCS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Returns `true` while at least one Office document is currently registered.
pub fn has_open() -> bool {
    OPEN_DOCS.load(std::sync::atomic::Ordering::Acquire)
}

fn next_bitmap_seq() -> u64 {
    NEXT_BITMAP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub(super) struct Doc {
    kind: Kind,
    /// Original OOXML bytes retained so the document can reopen on engine restart/retry.
    pub(super) bytes: Arc<[u8]>,
    pub(super) state: State,
    pub(super) version: u64,
    /// Whether the sidecar reported CJK script requirements for this document.
    pub(super) wants_cjk: bool,
    /// Whether the current sidecar open request included the installed CJK font pack.
    pub(super) opened_with_cjk: bool,
    /// Whether this document must be re-sent to a freshly restarted sidecar once `Ready`.
    pub(super) needs_engine_reopen: bool,
    zoom: f32,
    width: f32,
}

impl Doc {
    fn new(kind: Kind, bytes: Arc<[u8]>, state: State, opened_with_cjk: bool) -> Self {
        Self { kind, bytes, state, version: 1, wants_cjk: false, opened_with_cjk, needs_engine_reopen: false, zoom: 1.0, width: 0.0 }
    }
}

/// Summary of an opened Office document returned to the caller of open.
#[derive(Clone, Debug)]
pub struct OpenedDocument {
    pub id: u64,
    pub kind: Kind,
    pub pages: usize,
    pub sheets: Vec<String>,
}

/// Outcome delivered to the callback passed to open.
#[derive(Clone, Debug)]
pub struct OpenAnswer {
    pub size: usize,
    pub document: Option<OpenedDocument>,
    pub error: Option<String>,
}

impl OpenAnswer {
    fn placeholder(id: u64, kind: Kind, size: usize) -> Self {
        Self { size, document: Some(OpenedDocument { id, kind, pages: 0, sheets: Vec::new() }), error: None }
    }
}

type OpenCallback = Box<dyn FnOnce(OpenAnswer)>;

/// Explicit lifecycle state machine for one Office file.
pub(super) enum State {
    /// Waiting for opencode-office-engine to download/verify/start (or waiting for Retry after failure).
    WaitingForEngine { waiters: Vec<(OpenCallback, usize)> },
    /// Sent Request::Open to the running sidecar; waiting for Response::Opened or Response::Failed.
    Opening { waiters: Vec<(OpenCallback, usize)> },
    Open(Box<Open>),
    RenderFailed(String),
    Failed,
}

pub(super) struct Open {
    pub(super) pages: Arc<[PageInfo]>,
    pub(super) bitmaps: FxHashMap<usize, PageSlot>,
    pub(super) page_ticket: u64,
    /// Active page anchored strictly by the latest compositor paint frame; exempt from host-RAM eviction.
    pub(super) anchor_page: Option<usize>,
    /// Inclusive `(first, last)` page range observed in the latest compositor paint frame.
    pub(super) painted_range: Option<(usize, usize)>,
    /// Monotonic per-doc counter incremented whenever the compositor paints page marks.
    pub(super) paint_epoch: u64,
    /// Last instant a mark for this doc was painted (initialized at open for idle eviction).
    last_painted: rune::time::Instant,
    /// Last reported vertical scroll `(offset_y, viewport_h)` so view rebuilds do not reset to page 0.
    page_scroll: Option<(f32, f32)>,
    /// Last device-pixel-per-CSS-px ratio observed by the compositor for page pre-rasterization.
    page_ratio: f64,
    pub(super) sheet: Sheet,
    pub(super) sheets: Arc<[String]>,
}

impl Open {
    fn new(pages: Vec<PageInfo>, sheets: Vec<String>) -> Self {
        Self {
            pages: Arc::from(pages),
            bitmaps: FxHashMap::default(),
            page_ticket: 0,
            anchor_page: None,
            painted_range: None,
            paint_epoch: 0,
            last_painted: rune::time::Instant::now(),
            page_scroll: None,
            page_ratio: 1.0,
            sheet: Sheet::default(),
            sheets: Arc::from(sheets),
        }
    }

}

/// Per-page rasterization state: keeps the last bitmap visible while a higher-res zoom renders.
pub(super) struct PageSlot {
    pub(super) bitmap: Option<Arc<Bitmap>>,
    pub(super) asked_size: Option<[u32; 2]>,
    pub(super) ticket: u64,
    pub(super) paint_epoch: u64,
    pub(super) failed: bool,
    /// Sequence number of the last GPU-backed bitmap for which a CPU RGBA8 replacement was sent.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    pub(super) cpu_retry_seq: u64,
}

#[derive(Default)]
pub(super) struct Sheet {
    pub(super) index: usize,
    pub(super) layout: Option<Arc<SheetLayout>>,
    pub(super) frame: Option<Arc<SheetFrame>>,
    pub(super) asked: Option<[f64; 4]>,
    pub(super) last_scroll: [f64; 2],
    pub(super) ratio: f64,
    pub(super) ticket: u64,
    /// Highest frame ticket shown (or invalidated by sheet switch / reopen) for monotonic updates.
    pub(super) shown_ticket: u64,
    pub(super) grid: Grid,
    pub(super) target: Option<Cell>,
}

/// What a view of a file draws.
#[derive(Clone, Default)]
pub struct Snapshot {
    pub pages: Arc<[PageInfo]>,
    pub sheets: Arc<[String]>,
    pub active_sheet: usize,
    /// Zero-based indices of pages that failed to rasterize, sorted ascending without duplicates.
    pub failed_pages: Vec<usize>,
    pub render_error: Option<String>,
    /// Present while this document is waiting on the lazy office-engine download/start/retry.
    pub engine_status: Option<EngineStatus>,
    pub zoom: f32,
    pub width: f32,
    pub layout: Option<Arc<SheetLayout>>,
    pub frame: Option<Arc<SheetFrame>>,
    pub selection: Selection,
    pub read: Option<std::rc::Rc<Read>>,
    pub view: super::sheet::state::View,
    pub reach: [f32; 2],
}

/// The local time as a 1900-system serial (days since 1899-12-30) for Excel NOW()/TODAY().
pub fn now_serial() -> Option<f64> {
    let ms = crate::wall_ms();
    let local = ms + i64::from(rune::LocalTime::at(ms).offset) * 1000;
    Some(local as f64 / 86_400_000.0 + 25_569.0)
}

/// Starts opening bytes (size bytes long) and invokes done once opened (or immediately with a
/// placeholder document if the office engine must download first). Returns the allocated document
/// id when inserted into the registry, or `None` if rejected up front.
pub fn open(kind: Kind, bytes: Vec<u8>, size: usize, waker: Option<rune::Waker>, done: impl FnOnce(OpenAnswer) + 'static) -> Option<u64> {
    if bytes.len() > office_protocol::MAX_BIN_BYTES {
        done(OpenAnswer { size, document: None, error: Some("This Office file is too large to preview.".to_owned()) });
        return None;
    }
    if let Some(w) = waker {
        let weak = Arc::downgrade(&w);
        let mut all = WAKERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        all.retain(|existing| existing.strong_count() > 0);
        if !all.iter().any(|existing| existing.ptr_eq(&weak)) {
            all.push(weak);
        }
    }
    engine::ensure_started();
    let current_status = engine::status();
    let bytes: Arc<[u8]> = Arc::from(bytes);

    let id = REGISTRY.with_borrow_mut(|r| {
        r.next_doc += 1;
        let id = r.next_doc;
        match current_status {
            EngineStatus::Ready => {
                let has_cjk = send_open(id, kind, &bytes);
                r.docs.insert(id, Doc::new(kind, bytes, State::Opening { waiters: vec![(Box::new(done), size)] }, has_cjk));
            }
            EngineStatus::Starting if engine::is_installed() => {
                r.docs.insert(id, Doc::new(kind, bytes, State::WaitingForEngine { waiters: vec![(Box::new(done), size)] }, false));
            }
            _ => {
                r.docs.insert(id, Doc::new(kind, bytes, State::WaitingForEngine { waiters: Vec::new() }, false));
                done(OpenAnswer::placeholder(id, kind, size));
            }
        }
        OPEN_DOCS.store(true, std::sync::atomic::Ordering::Release);
        id
    });
    Some(id)
}

fn send_open(id: u64, kind: Kind, bytes: &Arc<[u8]>) -> bool {
    let cjk_dir = super::cjk::pack_dir().map(|p| p.to_string_lossy().into_owned());
    let has_cjk = cjk_dir.is_some();
    engine::send(Request::Open { doc_id: id, kind, cjk_dir, now_serial: now_serial() }, Some(Arc::clone(bytes)));
    has_cjk
}

/// Retries downloading or starting the office engine and re-queues all waiting documents.
pub fn retry_engine() {
    engine::retry();
    REGISTRY.with_borrow_mut(|r| {
        r.bump_waiting();
    });
    redraw();
}

/// Closes file id: drops its sidecar document worker and clears its marks.
pub fn close(id: u64) {
    engine::send(Request::Close { doc_id: id }, None);
    REGISTRY.with_borrow_mut(|r| {
        #[cfg(target_os = "macos")]
        if let Some(doc) = r.docs.remove(&id)
            && matches!(doc.state, State::Open(_))
        {
            bitmaps::note_mac_gpu_evicted();
        }
        #[cfg(not(target_os = "macos"))]
        r.docs.remove(&id);
        r.clear_marks(id);
        OPEN_DOCS.store(!r.docs.is_empty(), std::sync::atomic::Ordering::Release);
    });
}

pub fn snapshot(id: u64) -> Option<Snapshot> {
    REGISTRY.with_borrow(|r| {
        let doc = r.docs.get(&id)?;
        let (zoom, width) = (doc.zoom, doc.width);
        let snap = match &doc.state {
            State::Open(open) => {
                let mut failed_pages: Vec<usize> = open.bitmaps.iter().filter(|(_, s)| s.failed).map(|(i, _)| *i).collect();
                failed_pages.sort_unstable();
                Snapshot {
                    pages: Arc::clone(&open.pages),
                    sheets: Arc::clone(&open.sheets),
                    active_sheet: open.sheet.index,
                    failed_pages,
                    render_error: None,
                    engine_status: None,
                    zoom,
                    width,
                    layout: open.sheet.layout.clone(),
                    frame: open.sheet.frame.clone(),
                    selection: open.sheet.grid.selection,
                    read: open.sheet.grid.read().cloned(),
                    view: open.sheet.grid.view,
                    reach: open.sheet.grid.reach,
                }
            }
            State::WaitingForEngine { .. } | State::Opening { .. } => {
                Snapshot { zoom, width, engine_status: Some(engine::status()), ..Snapshot::default() }
            }
            State::RenderFailed(reason) => {
                Snapshot { zoom, width, render_error: Some(reason.clone()), ..Snapshot::default() }
            }
            State::Failed => Snapshot { zoom, width, ..Snapshot::default() },
        };
        Some(snap)
    })
}

pub fn fail_marks(marks: &[u32], reason: &str) {
    let mut woke = false;
    REGISTRY.with_borrow_mut(|r| {
        let mut ids: Vec<u64> = marks.iter().filter_map(|m| r.marks.get(m).map(|(id, _)| *id)).collect();
        ids.sort_unstable();
        ids.dedup();
        for id in ids {
            if let Some(doc) = r.docs.get_mut(&id)
                && !matches!(doc.state, State::RenderFailed(_))
            {
                doc.state = State::RenderFailed(reason.to_owned());
                doc.version += 1;
                woke = true;
            }
            r.clear_marks(id);
        }
    });
    if woke {
        redraw();
    }
}

pub fn version(id: u64) -> u64 {
    REGISTRY.with_borrow(|r| r.docs.get(&id).map_or(0, |d| d.version))
}

pub fn page_mark(id: u64, page: usize) -> u32 {
    mark_for(id, Target::Page(page))
}

pub fn sheet_mark(id: u64) -> u32 {
    mark_for(id, Target::Sheet)
}

fn mark_for(id: u64, target: Target) -> u32 {
    REGISTRY.with_borrow_mut(|r| {
        if let Some(mark) = r.by_target.get(&(id, target)) {
            return *mark;
        }
        r.next_mark = (r.next_mark + 1) & 0xFFFF;
        let mark = MARK_TAG | r.next_mark;
        if let Some(old) = r.marks.insert(mark, (id, target)) {
            r.by_target.remove(&old);
        }
        r.by_target.insert((id, target), mark);
        mark
    })
}

pub fn is_mark(mark: u32) -> bool {
    mark & 0xFFFF_0000 == MARK_TAG
}

/// What the compositor uploads for mark, once rendered.
pub fn bitmap(mark: u32) -> Option<PageDraw> {
    REGISTRY.with_borrow(|r| {
        let (id, target) = r.marks.get(&mark)?;
        let State::Open(open) = &r.docs.get(id)?.state else { return None };
        match target {
            Target::Page(page) => open.bitmaps.get(page)?.bitmap.clone().map(PageDraw::Page),
            Target::Sheet => open.sheet.frame.clone().map(PageDraw::Sheet),
        }
    })
}

/// Records the last vertical scroll position `(offset_y, viewport_h)` of a paginated document.
pub fn set_page_scroll(id: u64, offset_y: f32, viewport_h: f32) {
    REGISTRY.with_borrow_mut(|r| {
        if let Some(doc) = r.docs.get_mut(&id)
            && let State::Open(open) = &mut doc.state
        {
            open.page_scroll = Some((offset_y, viewport_h));
        }
    });
}

/// Records the last vertical scroll position `(offset_y, viewport_h)` of a paginated document and
/// refreshes its near-viewport page window without cloning a `Snapshot`.
pub(crate) fn scroll_pages(id: u64, offset_y: f32, viewport_h: f32) {
    let range = REGISTRY.with_borrow_mut(|r| {
        let doc = r.docs.get_mut(&id)?;
        let State::Open(open) = &mut doc.state else { return None };
        open.page_scroll = Some((offset_y, viewport_h));
        super::pages::visible_window(&open.pages, doc.width, doc.zoom, offset_y, viewport_h)
    });
    if let Some((from, to)) = range {
        bitmaps::show_pages(id, from, to);
    }
}

/// Returns the last recorded vertical scroll position `(offset_y, viewport_h)`, if any.
pub fn page_scroll(id: u64) -> Option<(f32, f32)> {
    REGISTRY.with_borrow(|r| match &r.docs.get(&id)?.state {
        State::Open(open) => open.page_scroll,
        _ => None,
    })
}

/// Called by the compositor when a page slot is on screen at device-pixel size want: triggers a
/// crisp re-rasterization if the page hasn't yet been rendered at that size.
pub fn need_size(mark: u32, want: [u32; 2]) {
    REGISTRY.with_borrow_mut(|r| {
        let Some((id, Target::Page(page))) = r.marks.get(&mark).copied() else { return };
        let Some(doc) = r.docs.get_mut(&id) else { return };
        let State::Open(open) = &mut doc.state else { return };
        if doc.width > 0.0
            && want[0] < MAX_PAGE_DIM as u32
            && want[1] < MAX_PAGE_DIM as u32
            && f64::from(want[0]) * f64::from(want[1]) < MAX_PAGE_PIXELS * 0.99
            && let Some(info) = open.pages.get(page)
        {
            let css_w = info.width * f64::from(super::pages::fit(doc.width, doc.zoom, info.width).max(0.1));
            if css_w >= 1.0 {
                let ratio = (f64::from(want[0]) / css_w).clamp(0.5, 4.0);
                if ratio.is_finite() {
                    open.page_ratio = ratio;
                }
            }
        }
        open.anchor_page.get_or_insert(page);
        let paint_epoch = open.paint_epoch;
        let slot = open.bitmaps.entry(page).or_insert_with(|| PageSlot {
            bitmap: None,
            asked_size: None,
            ticket: 0,
            paint_epoch,
            failed: false,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            cpu_retry_seq: 0,
        });
        slot.paint_epoch = paint_epoch;
        if slot.asked_size == Some(want) {
            return;
        }
        open.request_page(id, page, want);
    });
}

pub fn zoom(id: u64, f: impl FnOnce(f32) -> f32) -> bool {
    REGISTRY.with_borrow_mut(|r| {
        let Some(doc) = r.docs.get_mut(&id) else { return false };
        let next = f(doc.zoom);
        let changed = next != doc.zoom;
        doc.zoom = next;
        doc.version += u64::from(changed);
        changed
    })
}

pub fn redraw() {
    let live: Vec<rune::Waker> = {
        let mut all = WAKERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut live = Vec::with_capacity(all.len());
        all.retain(|weak| match weak.upgrade() {
            Some(w) => {
                live.push(w);
                true
            }
            None => false,
        });
        live
    };
    for w in live {
        w();
    }
}

pub fn measure(id: u64, width: f32) -> bool {
    REGISTRY.with_borrow_mut(|r| {
        let Some(doc) = r.docs.get_mut(&id) else { return false };
        let changed = (doc.width - width).abs() >= 0.5;
        if changed {
            doc.width = width;
            doc.version += 1;
        }
        changed
    })
}
