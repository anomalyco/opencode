//! One dedicated worker thread per open Office document (8 MiB stack for Word's recursive
//! table parser and per-thread measurement font state). Keeps a small cache of translated Vello
//! scenes per page so zooming re-rasterizes immediately without re-translating display lists,
//! trimming the cache after `IDLE_TRIM_AFTER` so idle documents release retained image blobs.

use std::collections::{HashMap, VecDeque};
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};

use office_preview::fonts::FontPacks;
use office_preview::xlsx::Xlsx;
use office_preview::{Document, Kind as PreviewKind};
use office_protocol::{CellText, GridMeta, HyperlinkRegion, Kind, Opened, PageInfo, Purpose, Range, Response, SheetLayout};
use vello::Scene;

use crate::raster::{IDLE_TRIM_AFTER, RasterJob};

const SCENE_CACHE_CAP: usize = 8;

pub enum DocJob {
    Reopen { cjk_dir: Option<PathBuf>, now_serial: Option<f64> },
    RenderPage { page: usize, pixel_width: u32, pixel_height: u32, ticket: u64 },
    Layout { sheet: usize },
    RenderFrame { sheet: usize, viewport: [f64; 4], ratio: f64, pixel_width: u32, pixel_height: u32, ticket: u64 },
    Cells { sheet: usize, range: Range, ticket: u64, purpose: Purpose },
    Position { sheet: usize, cell: [u32; 2], ticket: u64 },
}

pub struct DocHandle {
    jobs: Sender<DocJob>,
    latest_frame: Arc<AtomicU64>,
}

impl DocHandle {
    pub fn send(&self, job: DocJob) -> bool {
        self.jobs.send(job).is_ok()
    }

    pub fn record_frame_ticket(&self, ticket: u64) {
        self.latest_frame.fetch_max(ticket, Ordering::Release);
    }
}

pub fn spawn(
    doc_id: u64,
    kind: Kind,
    bytes: Vec<u8>,
    cjk_dir: Option<PathBuf>,
    now_serial: Option<f64>,
    raster: Sender<RasterJob>,
    out: Sender<(Response, Vec<u8>)>,
) -> Option<DocHandle> {
    let (tx, rx) = mpsc::channel();
    let latest_frame = Arc::new(AtomicU64::new(0));
    let worker_latest = Arc::clone(&latest_frame);
    std::thread::Builder::new()
        .name(format!("office-doc-{doc_id}"))
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let err_out = out.clone();
            if let Err(payload) = std::panic::catch_unwind(AssertUnwindSafe(move || {
                run(doc_id, kind, bytes, cjk_dir, now_serial, &rx, &worker_latest, &raster, &out);
            })) {
                let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                    format!("document worker panicked: {s}")
                } else if let Some(s) = payload.downcast_ref::<String>() {
                    format!("document worker panicked: {s}")
                } else {
                    "document worker panicked".to_owned()
                };
                err_out.send((Response::Failed { doc_id, error: msg }, Vec::new())).ok();
            }
        })
        .ok()?;
    Some(DocHandle { jobs: tx, latest_frame })
}

struct CachedPage {
    page: usize,
    scene: Arc<Scene>,
    width: f64,
    height: f64,
}

#[allow(clippy::too_many_arguments)]
fn run(
    doc_id: u64,
    kind: Kind,
    mut bytes: Vec<u8>,
    cjk_dir: Option<PathBuf>,
    now_serial: Option<f64>,
    jobs: &Receiver<DocJob>,
    latest_frame: &AtomicU64,
    raster: &Sender<RasterJob>,
    out: &Sender<(Response, Vec<u8>)>,
) {
    bytes.shrink_to_fit();
    let pkind = to_preview_kind(kind);
    let Some(mut document) = open_doc(doc_id, pkind, &bytes, cjk_dir, now_serial, out) else {
        return;
    };
    let mut cache: VecDeque<CachedPage> = VecDeque::new();

    loop {
        let first = if cache.is_empty() {
            match jobs.recv() {
                Ok(job) => job,
                Err(_) => break,
            }
        } else {
            match jobs.recv_timeout(IDLE_TRIM_AFTER) {
                Ok(job) => job,
                Err(RecvTimeoutError::Timeout) => {
                    cache.clear();
                    cache.shrink_to_fit();
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        };
        let mut batch = vec![first];
        batch.extend(jobs.try_iter());
        let newest_frame = batch.iter().rev().find_map(|j| if let DocJob::RenderFrame { ticket, .. } = j { Some(*ticket) } else { None });
        let mut newest_pages: HashMap<usize, u64> = HashMap::new();
        for job in &batch {
            if let DocJob::RenderPage { page, ticket, .. } = *job {
                newest_pages.insert(page, ticket);
            }
        }
        for job in batch {
            match job {
                DocJob::Reopen { cjk_dir, now_serial } => {
                    cache.clear();
                    match open_doc(doc_id, pkind, &bytes, cjk_dir, now_serial, out) {
                        Some(reopened) => document = reopened,
                        None => return,
                    }
                }
                DocJob::RenderPage { page, ticket, .. } if newest_pages.get(&page).copied() != Some(ticket) => {}
                DocJob::RenderPage { page, pixel_width, pixel_height, ticket } => {
                    let cached = cache.iter().position(|c| c.page == page).and_then(|idx| {
                        let entry = cache.remove(idx)?;
                        let tuple = (entry.scene.clone(), entry.width, entry.height);
                        cache.push_back(entry);
                        Some(tuple)
                    });
                    let resolved = match cached {
                        Some(hit) => Ok(hit),
                        None => document.scene(page).map(|p| {
                            let arc = Arc::new(p.scene);
                            let w = finite_dim(p.width);
                            let h = finite_dim(p.height);
                            if cache.len() >= SCENE_CACHE_CAP {
                                cache.pop_front();
                            }
                            cache.push_back(CachedPage { page, scene: arc.clone(), width: w, height: h });
                            (arc, w, h)
                        }),
                    };
                    match resolved {
                        Ok((scene, css_width, css_height)) => {
                            if raster
                                .send(RasterJob::Page { doc_id, page, ticket, scene, css_width, css_height, pixel_width, pixel_height })
                                .is_err()
                            {
                                return;
                            }
                        }
                        Err(e) => {
                            if out.send((Response::PageFailed { doc_id, page, ticket, error: e.to_string() }, Vec::new())).is_err() {
                                return;
                            }
                        }
                    }
                }
                DocJob::Layout { sheet } => {
                    let layout = excel(&mut document).and_then(|x| x.layout(sheet).map(convert_layout).map_err(|e| e.to_string()));
                    if out.send((Response::Layout { doc_id, sheet, layout }, Vec::new())).is_err() {
                        return;
                    }
                }
                DocJob::RenderFrame { ticket, .. }
                    if Some(ticket) != newest_frame || ticket < latest_frame.load(Ordering::Acquire) => {}
                DocJob::RenderFrame { sheet, viewport, ratio, pixel_width, pixel_height, ticket } => {
                    let vp = viewport.map(finite_coord);
                    let r = if ratio.is_finite() && ratio > 0.0 { ratio } else { 1.0 };
                    match excel(&mut document).and_then(|x| x.frame(sheet, vp[0], vp[1], vp[2], vp[3], r).map_err(|e| e.to_string())) {
                        Ok(frame) => {
                            let job = RasterJob::Frame {
                                doc_id,
                                sheet,
                                ticket,
                                scene: Arc::new(frame.page.scene),
                                css_width: finite_dim(frame.page.width),
                                css_height: finite_dim(frame.page.height),
                                pixel_width,
                                pixel_height,
                                grid: convert_grid(frame.grid),
                                links: frame.links.into_iter().map(convert_link).collect(),
                                viewport: vp,
                            };
                            if raster.send(job).is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            if out.send((Response::FrameFailed { doc_id, sheet, ticket, error }, Vec::new())).is_err() {
                                return;
                            }
                        }
                    }
                }
                DocJob::Cells { sheet, range, ticket, purpose } => {
                    let cells = excel(&mut document).and_then(|x| x.cells(sheet, range).map_err(|e| e.to_string()));
                    let response = match purpose {
                        Purpose::Read => Response::Cells {
                            doc_id,
                            sheet,
                            range,
                            ticket,
                            cells: cells.map(|rows| rows.into_iter().map(|r| r.into_iter().map(|c| CellText { text: c.text, literal: c.literal }).collect()).collect()),
                        },
                        Purpose::Copy => Response::Copied {
                            doc_id,
                            sheet,
                            ticket,
                            copy: cells.map(|c| (office_preview::xlsx::copy::tsv(&c), office_preview::xlsx::copy::html(&c))),
                        },
                    };
                    if out.send((response, Vec::new())).is_err() {
                        return;
                    }
                }
                DocJob::Position { sheet, cell, ticket } => {
                    let rect = excel(&mut document)
                        .and_then(|x| x.position(sheet, cell[0], cell[1]).map(|r| r.map(finite_coord)).map_err(|e| e.to_string()));
                    if out.send((Response::Position { doc_id, sheet, ticket, rect }, Vec::new())).is_err() {
                        return;
                    }
                }
            }
        }
    }
}

fn finite_dim(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 { v } else { 1.0 }
}

fn finite_coord(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

fn finite_f32(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn open_doc(
    doc_id: u64,
    kind: PreviewKind,
    bytes: &[u8],
    cjk_dir: Option<PathBuf>,
    now_serial: Option<f64>,
    out: &Sender<(Response, Vec<u8>)>,
) -> Option<Document> {
    let serial = now_serial.filter(|v| v.is_finite());
    match Document::open(kind, bytes, &FontPacks::new(cjk_dir.as_deref()), serial) {
        Ok(document) => {
            let sheets = match &document {
                Document::Excel(x) => x.sheets.clone(),
                _ => Vec::new(),
            };
            let pages = document
                .pages()
                .into_iter()
                .map(|p| PageInfo { width: finite_dim(p.width), height: finite_dim(p.height), hidden: p.hidden, notes: p.notes })
                .collect();
            let opened = Opened { pages, sheets, wants_cjk: document.wants_cjk() };
            out.send((Response::Opened { doc_id, opened }, Vec::new())).ok()?;
            Some(document)
        }
        Err(e) => {
            out.send((Response::Failed { doc_id, error: format!("{e:#}") }, Vec::new())).ok();
            None
        }
    }
}

fn excel(document: &mut Document) -> Result<&mut Xlsx, String> {
    match document {
        Document::Excel(x) => Ok(x.as_mut()),
        _ => Err("not a workbook".into()),
    }
}

fn to_preview_kind(kind: Kind) -> PreviewKind {
    match kind {
        Kind::Document => PreviewKind::Document,
        Kind::Spreadsheet => PreviewKind::Spreadsheet,
        Kind::Presentation => PreviewKind::Presentation,
    }
}

fn convert_layout(l: office_preview::xlsx::SheetLayout) -> SheetLayout {
    SheetLayout {
        width: finite_coord(l.width).max(0.0),
        height: finite_coord(l.height).max(0.0),
        frozen_rows: l.frozen_rows,
        frozen_cols: l.frozen_cols,
        scroll_x: finite_coord(l.scroll_x),
        scroll_y: finite_coord(l.scroll_y),
        used: l.used,
        merges: l.merges,
        hidden_rows: l.hidden_rows,
        hidden_cols: l.hidden_cols,
    }
}

fn convert_grid(g: office_preview::xlsx::GridMeta) -> GridMeta {
    GridMeta {
        start_row: g.start_row,
        start_col: g.start_col,
        row_offsets: g.row_offsets.into_iter().map(finite_f32).collect(),
        col_offsets: g.col_offsets.into_iter().map(finite_f32).collect(),
        row_indices: g.row_indices,
        col_indices: g.col_indices,
    }
}

fn convert_link(l: office_preview::xlsx::HyperlinkRegion) -> HyperlinkRegion {
    HyperlinkRegion {
        top: l.top,
        left: l.left,
        bottom: l.bottom,
        right: l.right,
        external_target: l.external_target,
        location: l.location,
        tooltip: l.tooltip,
    }
}
