//! Every open Office file of the app, shared by its windows (single UI thread): each file's
//! explicit state machine (waiting for engine install, opening, open, failed), its rendered page
//! and sheet bitmaps, and the effect-slot marks the compositor uploads them by.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use office_protocol::{GridMeta, HyperlinkRegion, Kind, PageInfo, Request, Response, SheetLayout};

use super::engine::{self, EngineEvent, EngineStatus};
use super::sheet::select::{Cell, Selection};
mod bitmaps;
mod gpu;
mod grid;

pub use bitmaps::*;
pub use gpu::*;
pub use grid::*;

use super::sheet::state::{Ask, Grid, Read, UiEffect};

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
    pub(super) docs: HashMap<u64, Doc>,
    pub(super) marks: HashMap<u32, (u64, Target)>,
    by_target: HashMap<(u64, Target), u32>,
    next_doc: u64,
    next_mark: u32,
    idle_sweep: bitmaps::IdleSweep,
}

static WAKERS: std::sync::Mutex<Vec<rune::Waker>> = std::sync::Mutex::new(Vec::new());

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Target {
    Page(usize),
    Sheet,
}

static NEXT_BITMAP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_bitmap_seq() -> u64 {
    NEXT_BITMAP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// One viewport of a sheet: its rendered bitmap, the grid its headers follow, and its links.
pub struct SheetFrame {
    pub bitmap: Bitmap,
    pub grid: GridMeta,
    pub links: Vec<HyperlinkRegion>,
    pub viewport: [f64; 4],
}

/// What the compositor draws for a mark: a page's bitmap or a sheet's frame.
pub enum PageDraw {
    Page(Arc<Bitmap>),
    Sheet(Arc<SheetFrame>),
}

impl PageDraw {
    pub fn bitmap(&self) -> &Bitmap {
        match self {
            PageDraw::Page(bmp) => bmp,
            PageDraw::Sheet(frame) => &frame.bitmap,
        }
    }

    pub fn version(&self) -> u64 {
        self.bitmap().seq
    }
}

pub(super) struct Doc {
    kind: Kind,
    /// Original OOXML bytes retained so the document can reopen on engine restart/retry.
    pub(super) bytes: Arc<Vec<u8>>,
    pub(super) state: State,
    pub(super) version: u64,
    zoom: f32,
    width: f32,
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
    pages: Vec<PageInfo>,
    pub(super) bitmaps: HashMap<usize, PageSlot>,
    pub(super) page_ticket: u64,
    /// Active page anchored strictly by the latest compositor paint frame; exempt from host-RAM
    /// bitmap eviction so the displayed page stays instant.
    anchor_page: Option<usize>,
    /// Inclusive `(first, last)` page range observed in the latest compositor paint frame.
    painted_range: Option<(usize, usize)>,
    /// Monotonic per-doc counter incremented whenever the compositor paints page marks.
    paint_epoch: u64,
    /// Last instant a mark for this doc was painted (initialized at open for idle eviction).
    last_painted: rune::time::Instant,
    /// Last reported vertical scroll `(offset_y, viewport_h)` so view rebuilds do not reset to page 0.
    page_scroll: Option<(f32, f32)>,
    /// Last device-pixel-per-CSS-px ratio observed by the compositor for page pre-rasterization.
    page_ratio: f64,
    pub(super) sheet: Sheet,
    pub(super) sheets: Vec<String>,
}

/// Per-page rasterization state: keeps the last bitmap visible while a higher-res zoom renders.
pub(super) struct PageSlot {
    pub(super) bitmap: Option<Arc<Bitmap>>,
    pub(super) asked_size: Option<[u32; 2]>,
    pub(super) ticket: u64,
    pub(super) paint_epoch: u64,
    pub(super) failed: bool,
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
    pub pages: Vec<PageInfo>,
    pub sheets: Vec<String>,
    pub active_sheet: usize,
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
/// placeholder document if the office engine must download first, so the view shows live download
/// progress and retry controls).
pub fn open(kind: Kind, bytes: Vec<u8>, size: usize, waker: Option<rune::Waker>, done: impl FnOnce(OpenAnswer) + 'static) {
    if bytes.len() > office_protocol::MAX_BIN_BYTES {
        done(OpenAnswer {
            size,
            document: None,
            error: Some("This Office file is too large to preview.".to_owned()),
        });
        return;
    }
    if let (Some(w), Ok(mut all)) = (waker, WAKERS.lock()) {
        all.push(w);
    }
    engine::ensure_started();
    let current_status = engine::status();
    let bytes = Arc::new(bytes);

    REGISTRY.with_borrow_mut(|r| {
        r.next_doc += 1;
        let id = r.next_doc;
        match current_status {
            EngineStatus::Ready => {
                send_open(id, kind, &bytes);
                r.docs.insert(
                    id,
                    Doc {
                        kind,
                        bytes,
                        state: State::Opening { waiters: vec![(Box::new(done), size)] },
                        version: 1,
                        zoom: 1.0,
                        width: 0.0,
                    },
                );
            }
            EngineStatus::Starting if engine::is_installed() => {
                // Already on disk: sidecar starts in milliseconds, so wait briefly for real metadata.
                r.docs.insert(
                    id,
                    Doc {
                        kind,
                        bytes,
                        state: State::WaitingForEngine { waiters: vec![(Box::new(done), size)] },
                        version: 1,
                        zoom: 1.0,
                        width: 0.0,
                    },
                );
            }
            _ => {
                // First-time download or prior fault: resolve immediately with a live placeholder
                // document so ui.officePages / ui.officeSheet displays download progress and Retry.
                r.docs.insert(
                    id,
                    Doc {
                        kind,
                        bytes,
                        state: State::WaitingForEngine { waiters: Vec::new() },
                        version: 1,
                        zoom: 1.0,
                        width: 0.0,
                    },
                );
                done(OpenAnswer {
                    size,
                    document: Some(OpenedDocument { id, kind, pages: 0, sheets: Vec::new() }),
                    error: None,
                });
            }
        }
    });
}

fn send_open(id: u64, kind: Kind, bytes: &Arc<Vec<u8>>) {
    let cjk_dir = super::cjk::pack_dir().map(|p| p.to_string_lossy().into_owned());
    let req = Request::Open { doc_id: id, kind, cjk_dir, now_serial: now_serial() };
    engine::send(req, Some(Arc::clone(bytes)));
}

/// Retries downloading or starting the office engine and re-queues all waiting documents.
pub fn retry_engine() {
    engine::retry();
    REGISTRY.with_borrow_mut(|r| {
        for doc in r.docs.values_mut() {
            if matches!(doc.state, State::WaitingForEngine { .. }) {
                doc.version += 1;
            }
        }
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
        r.marks.retain(|_, (doc, _)| *doc != id);
        r.by_target.retain(|(doc, _), _| *doc != id);
    });
}

/// Polls engine status changes and sidecar replies; returns true when any view should redraw.
pub fn poll() -> bool {
    let events = engine::drain_events();
    let mut changed = false;
    REGISTRY.with_borrow_mut(|r| {
        for event in events {
            changed |= match event {
                EngineEvent::Hello { gpu_lane, child_pid } => {
                    crate::gpu_lane::on_engine_hello(gpu_lane, child_pid) && gpu::invalidate_pending_in(r, false)
                }
                EngineEvent::StatusChanged(status) => on_engine_status(r, status),
                EngineEvent::Message(resp, payload) => on_message(r, *resp, payload),
            };
        }
        bitmaps::evict_idle_if_due(r);
    });
    changed
}

fn on_engine_status(r: &mut Registry, status: EngineStatus) -> bool {
    let mut changed = false;
    match status {
        EngineStatus::Ready => {
            for (id, doc) in r.docs.iter_mut() {
                if let State::WaitingForEngine { waiters } = &mut doc.state {
                    let waiters = std::mem::take(waiters);
                    send_open(*id, doc.kind, &doc.bytes);
                    doc.state = State::Opening { waiters };
                    doc.version += 1;
                    changed = true;
                }
            }
        }
        EngineStatus::Failed(fault) => {
            let _ = crate::gpu_lane::on_engine_stopped();
            let reason = fault.to_string();
            for (id, doc) in r.docs.iter_mut() {
                match &mut doc.state {
                    State::WaitingForEngine { waiters } | State::Opening { waiters } => {
                        for (done, size) in waiters.drain(..) {
                            done(OpenAnswer {
                                size,
                                document: Some(OpenedDocument { id: *id, kind: doc.kind, pages: 0, sheets: Vec::new() }),
                                error: None,
                            });
                        }
                        doc.state = State::WaitingForEngine { waiters: Vec::new() };
                        doc.version += 1;
                        changed = true;
                    }
                    State::Open(_) => {
                        eprintln!("office: sidecar stopped while viewing doc {id}: {reason}");
                        doc.state = State::WaitingForEngine { waiters: Vec::new() };
                        doc.version += 1;
                        changed = true;
                    }
                    State::RenderFailed(_) | State::Failed => {}
                }
            }
        }
        EngineStatus::Idle | EngineStatus::Downloading { .. } | EngineStatus::Verifying | EngineStatus::Starting => {
            for doc in r.docs.values_mut() {
                if matches!(doc.state, State::WaitingForEngine { .. }) {
                    doc.version += 1;
                    changed = true;
                }
            }
        }
    }
    changed
}

fn on_message(r: &mut Registry, resp: Response, payload: Vec<u8>) -> bool {
    let resp = match resp {
        Response::Hello { .. } => return false,
        Response::GpuLane { status } => {
            return crate::gpu_lane::on_engine_status(status) && gpu::invalidate_pending_in(r, true);
        }
        Response::GpuSlotRegistered { slot } => {
            return crate::gpu_lane::on_slot_registered(slot) && gpu::invalidate_pending_in(r, true);
        }
        Response::GpuSlotRetired { epoch, slot_id, generation } => {
            let _ = crate::gpu_lane::on_slot_retired(epoch, slot_id, generation);
            return false;
        }
        other => other,
    };
    let Some(doc_id) = gpu::response_doc_id(&resp) else { return false };
    let is_bitmap = matches!(resp, Response::Page { .. } | Response::PageGpu { .. } | Response::Frame { .. } | Response::FrameGpu { .. });
    let Some(doc) = r.docs.get_mut(&doc_id) else {
        gpu::discard_orphan_gpu(&resp);
        return false;
    };
    let changed = step_doc(doc_id, doc, resp, payload);
    if changed {
        doc.version += 1;
    }
    if changed && is_bitmap {
        bitmaps::enforce_global_budget(r, Some(doc_id));
    }
    changed
}

fn step_doc(id: u64, doc: &mut Doc, resp: Response, payload: Vec<u8>) -> bool {
    match (&mut doc.state, resp) {
        (State::Opening { waiters }, Response::Opened { opened, .. }) => {
            if opened.wants_cjk {
                super::cjk::want();
            }
            let record = OpenedDocument { id, kind: doc.kind, pages: opened.pages.len(), sheets: opened.sheets.clone() };
            for (done, size) in waiters.drain(..) {
                done(OpenAnswer { size, document: Some(record.clone()), error: None });
            }
            if doc.kind == Kind::Spreadsheet && !opened.sheets.is_empty() {
                engine::send(Request::Layout { doc_id: id, sheet: 0 }, None);
            }
            doc.state = State::Open(Box::new(Open {
                pages: opened.pages,
                bitmaps: HashMap::new(),
                page_ticket: 0,
                anchor_page: None,
                painted_range: None,
                paint_epoch: 0,
                last_painted: rune::time::Instant::now(),
                page_scroll: None,
                page_ratio: 1.0,
                sheet: Sheet::default(),
                sheets: opened.sheets,
            }));
            true
        }
        (State::Opening { waiters }, Response::Failed { error, .. }) => {
            eprintln!("office: {error}");
            if waiters.is_empty() {
                doc.state = State::RenderFailed(error);
            } else {
                for (done, size) in waiters.drain(..) {
                    done(OpenAnswer { size, document: None, error: Some(error.clone()) });
                }
                doc.state = State::Failed;
            }
            true
        }
        (State::Open(open), Response::Opened { opened, .. }) => {
            open.pages = opened.pages;
            open.sheets = opened.sheets;
            open.bitmaps.clear();
            open.anchor_page = None;
            open.painted_range = None;
            open.paint_epoch = 0;
            // Reject any in-flight frame rendered before this reopen (e.g. before CJK fonts arrived).
            open.sheet.shown_ticket = open.sheet.ticket;
            if doc.kind == Kind::Spreadsheet && !open.sheets.is_empty() {
                if open.sheet.index >= open.sheets.len() {
                    open.sheet.index = 0;
                    open.sheet.layout = None;
                }
                if open.sheet.layout.is_none() {
                    engine::send(Request::Layout { doc_id: id, sheet: open.sheet.index }, None);
                }
                if let Some(viewport) = open.sheet.asked {
                    open.sheet.ticket += 1;
                    let ratio = if open.sheet.ratio > 0.0 { open.sheet.ratio } else { 1.0 };
                    let pw = (viewport[2] * ratio).round().max(1.0) as u32;
                    let ph = (viewport[3] * ratio).round().max(1.0) as u32;
                    engine::send(
                        Request::RenderFrame {
                            doc_id: id,
                            sheet: open.sheet.index,
                            viewport,
                            ratio,
                            pixel_width: pw,
                            pixel_height: ph,
                            ticket: open.sheet.ticket,
                        },
                        None,
                    );
                } else {
                    open.sheet.frame = None;
                }
            } else {
                open.sheet.frame = None;
                open.sheet.asked = None;
            }
            true
        }
        (State::Open(_), Response::Failed { error, .. }) => {
            eprintln!("office: document worker failed: {error}");
            doc.state = State::RenderFailed(error);
            true
        }
        (State::Open(open), Response::Page { page, ticket, css_width, css_height, pixel_width, pixel_height, .. }) => {
            if let Some(slot) = open.bitmaps.get_mut(&page)
                && slot.ticket == ticket
            {
                slot.bitmap = Some(Arc::new(Bitmap { seq: next_bitmap_seq(), css_width, css_height, pixel_width, pixel_height, pixels: BitmapPixels::Rgba(payload) }));
                slot.failed = false;
                bitmaps::enforce_budget(open);
                return open.bitmaps.get(&page).is_some_and(|s| s.bitmap.is_some());
            }
            false
        }
        (State::Open(open), Response::PageGpu { page, ticket, css_width, css_height, frame, .. }) => {
            gpu::accept_page_gpu(id, open, page, ticket, css_width, css_height, frame, &payload)
        }
        (State::Open(open), Response::PageFailed { page, ticket, error, .. }) => {
            eprintln!("office: page {page} failed: {error}");
            if let Some(slot) = open.bitmaps.get_mut(&page)
                && slot.ticket == ticket
            {
                slot.failed = true;
                return true;
            }
            false
        }
        (State::Open(open), Response::Layout { sheet, layout, .. }) if sheet == open.sheet.index => {
            open.sheet.layout = layout.ok().map(Arc::new);
            let asks: Vec<Ask> = match (open.sheet.target.take(), &open.sheet.layout) {
                (Some(cell), Some(layout)) => open.sheet.grid.go_to(cell, layout),
                _ => open.sheet.grid.select(Selection::default()).into_iter().collect(),
            };
            send_asks(id, sheet, asks);
            true
        }
        (State::Open(open), Response::Cells { sheet, range, ticket, cells, .. }) if sheet == open.sheet.index => {
            open.sheet.grid.cells_read(ticket, range, cells);
            true
        }
        (State::Open(open), Response::Copied { sheet, ticket, copy, .. }) if sheet == open.sheet.index => {
            let effect = open.sheet.grid.copied(ticket, copy);
            let changed = effect.is_some();
            UI.with_borrow_mut(|ui| ui.extend(effect));
            changed
        }
        (State::Open(open), Response::Position { sheet, ticket, rect, .. }) if sheet == open.sheet.index => {
            let Some(layout) = &open.sheet.layout else { return false };
            let effect = open.sheet.grid.positioned(ticket, rect, layout, &super::sheet::scroll_key(id));
            let changed = effect.is_some();
            UI.with_borrow_mut(|ui| ui.extend(effect));
            changed
        }
        // Accept any monotonically newer frame for the active sheet so continuous scrolling paints
        // intermediate rendered frames progressively instead of staying frozen on the pre-scroll
        // bitmap until scroll momentum completely stops.
        (State::Open(open), Response::Frame { sheet, ticket, css_width, css_height, pixel_width, pixel_height, grid, links, viewport, .. })
            if sheet == open.sheet.index && ticket > open.sheet.shown_ticket && ticket <= open.sheet.ticket =>
        {
            open.sheet.shown_ticket = ticket;
            open.sheet.frame = Some(Arc::new(SheetFrame {
                bitmap: Bitmap { seq: next_bitmap_seq(), css_width, css_height, pixel_width, pixel_height, pixels: BitmapPixels::Rgba(payload) },
                grid,
                links,
                viewport,
            }));
            true
        }
        (State::Open(open), Response::FrameGpu { sheet, ticket, css_width, css_height, grid, links, viewport, frame, .. }) => {
            gpu::accept_sheet_gpu(id, open, sheet, ticket, css_width, css_height, grid, links, viewport, frame, &payload)
        }
        (State::Open(open), Response::FrameFailed { sheet, ticket, error, .. }) if sheet == open.sheet.index && ticket == open.sheet.ticket => {
            open.sheet.asked = None;
            eprintln!("office: sheet frame failed: {error}");
            false
        }
        (_, other) => {
            gpu::discard_orphan_gpu(&other);
            false
        }
    }
}

pub fn snapshot(id: u64) -> Option<Snapshot> {
    REGISTRY.with_borrow(|r| {
        let doc = r.docs.get(&id)?;
        match &doc.state {
            State::Open(open) => {
                let failed_pages = open.bitmaps.iter().filter(|(_, s)| s.failed).map(|(i, _)| *i).collect();
                Some(Snapshot {
                    pages: open.pages.clone(),
                    sheets: open.sheets.clone(),
                    active_sheet: open.sheet.index,
                    failed_pages,
                    render_error: None,
                    engine_status: None,
                    zoom: doc.zoom,
                    width: doc.width,
                    layout: open.sheet.layout.clone(),
                    frame: open.sheet.frame.clone(),
                    selection: open.sheet.grid.selection,
                    read: open.sheet.grid.read().cloned(),
                    view: open.sheet.grid.view,
                    reach: open.sheet.grid.reach,
                })
            }
            State::WaitingForEngine { .. } | State::Opening { .. } => Some(Snapshot {
                engine_status: Some(engine::status()),
                zoom: doc.zoom,
                width: doc.width,
                ..Snapshot::default()
            }),
            State::RenderFailed(reason) => Some(Snapshot {
                render_error: Some(reason.clone()),
                zoom: doc.zoom,
                width: doc.width,
                ..Snapshot::default()
            }),
            State::Failed => Some(Snapshot { zoom: doc.zoom, width: doc.width, ..Snapshot::default() }),
        }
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
            r.marks.retain(|_, (d, _)| *d != id);
            r.by_target.retain(|(d, _), _| *d != id);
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
        });
        slot.paint_epoch = paint_epoch;
        if slot.asked_size == Some(want) {
            return;
        }
        open.page_ticket += 1;
        slot.ticket = open.page_ticket;
        slot.asked_size = Some(want);
        slot.failed = false;
        engine::send(
            Request::RenderPage { doc_id: id, page, pixel_width: want[0], pixel_height: want[1], ticket: slot.ticket },
            None,
        );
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

pub fn reopen_all() {
    REGISTRY.with_borrow_mut(|r| {
        let cjk_dir = super::cjk::pack_dir().map(|p| p.to_string_lossy().into_owned());
        for (id, doc) in &r.docs {
            if matches!(doc.state, State::Open(_)) {
                engine::send(Request::Reopen { doc_id: *id, cjk_dir: cjk_dir.clone(), now_serial: now_serial() }, None);
            }
        }
    });
}

pub fn redraw() {
    if let Ok(all) = WAKERS.lock() {
        all.iter().for_each(|w| w());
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
