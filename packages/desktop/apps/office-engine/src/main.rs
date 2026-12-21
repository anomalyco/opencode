//! `opencode-office-engine`: standalone lazy-downloaded sidecar process for Word, Excel and
//! PowerPoint previews. Speaks the versioned binary-framed `office-protocol` over stdin/stdout so
//! the installed engine survives across OpenCode desktop updates.

mod d3d_lane;
mod raster;
mod worker;

use std::collections::HashMap;
use std::io::{self, BufReader, BufWriter};
use std::path::PathBuf;
use std::sync::mpsc;

use office_preview::Document;
use office_preview::fonts::FontPacks;
use office_protocol::{PROTOCOL_VERSION, Request, Response, read_frame, write_frame};

use d3d_lane::{SlotCredits, SlotReleaseMsg};
use raster::RasterJob;
use worker::{DocHandle, DocJob};

const ENGINE_VERSION: &str = match option_env!("OPENCODE_OFFICE_ENGINE_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--version") => {
            println!("opencode-office-engine {ENGINE_VERSION} (protocol v{PROTOCOL_VERSION})");
            return;
        }
        Some("--self-check") => {
            self_check(args.next());
            return;
        }
        Some("--stdio") | None => {}
        Some(other) => {
            eprintln!("opencode-office-engine: unknown argument {other}");
            std::process::exit(2);
        }
    }

    if let Err(err) = run_stdio() {
        eprintln!("opencode-office-engine: {err}");
        std::process::exit(1);
    }
}

fn self_check(path: Option<String>) {
    println!("opencode-office-engine {ENGINE_VERSION} protocol={PROTOCOL_VERSION} ok");
    let Some(path) = path else { return };
    let Some(kind) = office_preview::Kind::of(&path) else {
        eprintln!("opencode-office-engine: unsupported file extension: {path}");
        std::process::exit(2);
    };
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("opencode-office-engine: could not read {path}: {e}");
            std::process::exit(2);
        }
    };
    match Document::open(kind, &bytes, &FontPacks::new(None), None) {
        Ok(doc) => {
            let sheets = match &doc {
                Document::Excel(x) => x.sheets.len(),
                _ => 0,
            };
            println!("opened {path}: {} pages, {sheets} sheets", doc.pages().len());
        }
        Err(e) => {
            eprintln!("opencode-office-engine: could not open {path}: {e:#}");
            std::process::exit(1);
        }
    }
}

fn run_stdio() -> Result<(), String> {
    let (out_tx, out_rx) = mpsc::channel::<(Response, Vec<u8>)>();

    // Dedicated stdout writer thread. Handles oversized Copied replies cleanly and terminates the
    // process on broken stdout so the host never hangs waiting for a dead writer.
    std::thread::Builder::new()
        .name("office-stdout".into())
        .spawn(move || {
            let stdout = io::stdout().lock();
            let mut out = BufWriter::new(stdout);
            while let Ok((resp, payload)) = out_rx.recv() {
                match write_frame(&mut out, &resp, &payload) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                        let fallback = match resp {
                            Response::Copied { doc_id, sheet, ticket, .. } => Some(Response::Copied {
                                doc_id,
                                sheet,
                                ticket,
                                copy: Err("Selection is too large to copy".to_owned()),
                            }),
                            Response::Opened { doc_id, .. } => Some(Response::Failed {
                                doc_id,
                                error: "Document metadata is too large to open".to_owned(),
                            }),
                            _ => None,
                        };
                        if let Some(fallback) = fallback {
                            if write_frame(&mut out, &fallback, &[]).is_err() {
                                std::process::exit(1);
                            }
                        } else {
                            eprintln!("opencode-office-engine: dropped oversized response: {e}");
                        }
                    }
                    Err(_) => std::process::exit(1),
                }
            }
        })
        .map_err(|e| format!("could not spawn stdout writer: {e}"))?;

    let credits = SlotCredits::new();
    let raster = raster::start(out_tx.clone(), credits.clone())
        .ok_or_else(|| "could not start rasterizer thread".to_owned())?;

    out_tx
        .send((
            Response::Hello {
                protocol: PROTOCOL_VERSION,
                engine_version: ENGINE_VERSION.to_owned(),
                gpu_lane: d3d_lane::advertised_capabilities(),
            },
            Vec::new(),
        ))
        .map_err(|_| "stdout writer closed before hello".to_owned())?;

    let stdin = io::stdin().lock();
    let mut reader = BufReader::new(stdin);
    let mut docs: HashMap<u64, DocHandle> = HashMap::new();

    loop {
        let frame: Option<(Request, Vec<u8>)> = match read_frame(&mut reader) {
            Ok(frame) => frame,
            Err(e) => {
                eprintln!("opencode-office-engine: stdin read error: {e}");
                break;
            }
        };
        let Some((req, payload)) = frame else {
            break;
        };
        match req {
            Request::Open { doc_id, kind, cjk_dir, now_serial } => {
                docs.remove(&doc_id);
                let cjk = cjk_dir.map(PathBuf::from);
                match worker::spawn(doc_id, kind, payload, cjk, now_serial, raster.clone(), out_tx.clone()) {
                    Some(handle) => {
                        // Pre-initialize the Vello/wgpu rasterizer in parallel with document parsing
                        // and formula recalculation so the first rendered frame skips cold init stall.
                        raster.send(RasterJob::Warmup).ok();
                        docs.insert(doc_id, handle);
                    }
                    None => {
                        out_tx.send((Response::Failed { doc_id, error: "could not start document worker".to_owned() }, Vec::new())).ok();
                    }
                }
            }
            Request::Reopen { doc_id, cjk_dir, now_serial } => {
                if let Some(doc) = docs.get(&doc_id) {
                    let _ = doc.send(DocJob::Reopen { cjk_dir: cjk_dir.map(PathBuf::from), now_serial });
                }
            }
            Request::Close { doc_id } => {
                docs.remove(&doc_id);
                if docs.is_empty() {
                    raster.send(RasterJob::TrimIdlePool { drop_scratch: true }).ok();
                }
            }
            Request::RenderPage { doc_id, page, pixel_width, pixel_height, ticket } => {
                if let Some(doc) = docs.get(&doc_id) {
                    let _ = doc.send(DocJob::RenderPage { page, pixel_width, pixel_height, ticket });
                }
            }
            Request::Layout { doc_id, sheet } => {
                if let Some(doc) = docs.get(&doc_id) {
                    let _ = doc.send(DocJob::Layout { sheet });
                }
            }
            Request::RenderFrame { doc_id, sheet, viewport, ratio, pixel_width, pixel_height, ticket } => {
                if let Some(doc) = docs.get(&doc_id) {
                    doc.record_frame_ticket(ticket);
                    let _ = doc.send(DocJob::RenderFrame { sheet, viewport, ratio, pixel_width, pixel_height, ticket });
                }
            }
            Request::Cells { doc_id, sheet, range, ticket, purpose } => {
                if let Some(doc) = docs.get(&doc_id) {
                    let _ = doc.send(DocJob::Cells { sheet, range, ticket, purpose });
                }
            }
            Request::Position { doc_id, sheet, cell, ticket } => {
                if let Some(doc) = docs.get(&doc_id) {
                    let _ = doc.send(DocJob::Position { sheet, cell, ticket });
                }
            }
            Request::ConfigureGpuLane { offer } => {
                raster.send(RasterJob::ConfigureGpuLane(offer)).ok();
            }
            Request::DisableGpuLane { epoch, reason } => {
                credits.disable_epoch(epoch);
                raster.send(RasterJob::DisableGpuLane { epoch, reason }).ok();
            }
            Request::ReleaseGpuSlot { epoch, slot_id, generation, release } => {
                credits.push_release(SlotReleaseMsg { epoch, slot_id, generation, release });
            }
            Request::TrimGpuPool => {
                raster.send(RasterJob::TrimIdlePool { drop_scratch: docs.is_empty() }).ok();
            }
            Request::Shutdown => break,
        }
    }

    // Exit immediately once stdin closes or Shutdown arrives so in-flight GPU/parser threads
    // never keep an orphan process alive.
    std::process::exit(0);
}
