//! On-change diagnostic logging for Linux dmabuf frames under `OPENCODE_BROWSER_ENGINE_TRACE`.

use std::fmt::Write as _;
use std::sync::OnceLock;

use cef::AcceleratedPaintInfo;
use cef::sys::cef_color_type_t;

use super::{ABGR8888, ARGB8888, AcquireNote, MOD_INVALID, MOD_LINEAR};
use crate::frame_crop::PaintFrame;

/// Whether `OPENCODE_BROWSER_ENGINE_TRACE` is set to a non-empty value other than `"0"`.
fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("OPENCODE_BROWSER_ENGINE_TRACE")
            .is_some_and(|v| !v.is_empty() && v != "0")
    })
}

pub(super) fn color_label(raw: cef_color_type_t) -> &'static str {
    match raw {
        cef_color_type_t::CEF_COLOR_TYPE_BGRA_8888 => "BGRA8",
        cef_color_type_t::CEF_COLOR_TYPE_RGBA_8888 => "RGBA8",
        _ => "UNKNOWN",
    }
}

pub(super) fn format_label(fourcc: u32) -> &'static str {
    match fourcc {
        ARGB8888 => "AR24",
        ABGR8888 => "AB24",
        _ => "????",
    }
}

fn modifier_tag(modifier: u64) -> &'static str {
    match modifier {
        MOD_LINEAR => "[linear]",
        MOD_INVALID => "[invalid]",
        _ => "",
    }
}

pub(super) fn log_gpu(
    node: &str,
    reads_bgra: bool,
    probe_size: u32,
    probe_layout: (u32, u32, u64),
    argb: Option<&[(u64, bool)]>,
    abgr: Option<&[(u64, bool)]>,
) {
    if !enabled() {
        return;
    }
    let (stride, offset, modifier) = probe_layout;
    eprintln!(
        "browser-dmabuf: node={node} reads_bgra={reads_bgra} probe={probe_size}x{probe_size} stride={stride} off={offset} mod={modifier:#018x}{}",
        modifier_tag(modifier),
    );
    log_modifiers("AR24", argb);
    log_modifiers("AB24", abgr);
}

fn log_modifiers(label: &str, mods: Option<&[(u64, bool)]>) {
    let Some(list) = mods else {
        eprintln!("browser-dmabuf: egl_modifiers {label}=unavailable");
        return;
    };
    let mut out = String::new();
    for (i, &(m, ext)) in list.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let _ = write!(out, "{m:#018x}{}(ext={})", modifier_tag(m), u8::from(ext));
    }
    eprintln!("browser-dmabuf: egl_modifiers {label} ({}): [{out}]", list.len());
}

pub(super) fn log_pool(pool: u64, slots: usize, size: (u32, u32), layout: (u32, u32, u64)) {
    if !enabled() {
        return;
    }
    let (stride, offset, modifier) = layout;
    let frame_bytes = u64::from(size.0) * u64::from(size.1) * 4;
    let fps = crate::input_fps::default_fps();
    eprintln!(
        "browser-dmabuf: pool={pool} slots={slots} size={}x{} frame_bytes={frame_bytes} fps={fps} stride={stride} off={offset} mod={modifier:#018x}{}",
        size.0,
        size.1,
        modifier_tag(modifier),
    );
}

pub(super) fn log_cpu_pool(pool: u64, slots: usize, mode: &str, size: (u32, u32), layout: (u32, u32, u64)) {
    if !enabled() {
        return;
    }
    let (stride, offset, modifier) = layout;
    let frame_bytes = u64::from(size.0) * u64::from(size.1) * 4;
    let fps = crate::input_fps::default_fps();
    eprintln!(
        "browser-dmabuf: cpu_pool={pool} slots={slots} mode={mode} size={}x{} frame_bytes={frame_bytes} fps={fps} stride={stride} off={offset} mod={modifier:#018x}{}",
        size.0,
        size.1,
        modifier_tag(modifier),
    );
}

/// Snapshot of a frame's buffer layout and crop metadata so `OPENCODE_BROWSER_ENGINE_TRACE=1`
/// logs the first frame and every subsequent layout or modifier change without 60 fps spam.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct FrameSignature {
    format: u32,
    modifier: u64,
    plane_count: i32,
    planes: [(u32, u64, u64); 4],
    coded: (i32, i32),
    visible: (i32, i32, i32, i32),
    content: (i32, i32, i32, i32),
    has_source_size: u8,
    source: (i32, i32),
    kind: PaintFrame,
}

impl FrameSignature {
    fn from_info(info: &AcceleratedPaintInfo, kind: PaintFrame) -> Self {
        let count = info.plane_count.clamp(0, 4) as usize;
        let mut planes = [(0u32, 0u64, 0u64); 4];
        for (dst, src) in planes.iter_mut().zip(info.planes.iter()).take(count) {
            *dst = (src.stride, src.offset, src.size);
        }
        let ex = &info.extra;
        Self {
            format: cef_color_type_t::from(info.format) as u32,
            modifier: info.modifier,
            plane_count: info.plane_count,
            planes,
            coded: (ex.coded_size.width, ex.coded_size.height),
            visible: (ex.visible_rect.x, ex.visible_rect.y, ex.visible_rect.width, ex.visible_rect.height),
            content: (ex.content_rect.x, ex.content_rect.y, ex.content_rect.width, ex.content_rect.height),
            has_source_size: ex.has_source_size,
            source: (ex.source_size.width, ex.source_size.height),
            kind,
        }
    }
}

/// Logs `info` under `OPENCODE_BROWSER_ENGINE_TRACE` when its layout signature changes.
/// Returns `true` when this frame was logged so the caller can also log its fence wait.
pub(super) fn log_frame_if_changed(
    last: &mut Option<FrameSignature>,
    info: &AcceleratedPaintInfo,
    frame_id: u64,
    kind: PaintFrame,
) -> bool {
    if !enabled() {
        return false;
    }
    let sig = FrameSignature::from_info(info, kind);
    if *last == Some(sig) {
        return false;
    }
    *last = Some(sig);
    let raw_fmt = cef_color_type_t::from(info.format);
    let count = info.plane_count.clamp(0, 4) as usize;
    let mut planes = String::new();
    for (i, p) in info.planes.iter().take(count).enumerate() {
        if i > 0 {
            planes.push(' ');
        }
        let _ = write!(planes, "{i}:stride={},off={},size={}", p.stride, p.offset, p.size);
    }
    let ex = &info.extra;
    eprintln!(
        "browser-dmabuf: frame id={frame_id} kind={kind:?} fmt={}({}) mod={:#018x}{} planes={} [{planes}] coded={}x{} visible=({},{},{}x{}) content=({},{},{}x{}) has_src={} src={}x{}",
        color_label(raw_fmt),
        raw_fmt as u32,
        info.modifier,
        modifier_tag(info.modifier),
        info.plane_count,
        ex.coded_size.width,
        ex.coded_size.height,
        ex.visible_rect.x,
        ex.visible_rect.y,
        ex.visible_rect.width,
        ex.visible_rect.height,
        ex.content_rect.x,
        ex.content_rect.y,
        ex.content_rect.width,
        ex.content_rect.height,
        ex.has_source_size,
        ex.source_size.width,
        ex.source_size.height,
    );
    true
}

pub(super) fn log_acquire(frame_id: u64, note: AcquireNote, force: bool) {
    if !enabled() {
        return;
    }
    match note {
        AcquireNote::ExportSync { eintr, waited_ms } if force || eintr > 0 => {
            eprintln!("browser-dmabuf: frame id={frame_id} sync=export waited_ms={waited_ms} eintr={eintr}");
        }
        AcquireNote::DirectPoll { eintr, waited_ms } if force || eintr > 0 => {
            eprintln!("browser-dmabuf: frame id={frame_id} sync=direct_poll waited_ms={waited_ms} eintr={eintr}");
        }
        _ => {}
    }
}
