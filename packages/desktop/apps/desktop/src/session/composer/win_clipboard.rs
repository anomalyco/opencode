//! Windows `CF_DIBV5` / `CF_DIB` clipboard image fallback (`#2502`).
//!
//! `arboard` 3.7 decodes Windows `CF_DIBV5` through `image::codecs::bmp::BmpDecoder::new_without_file_header`.
//! Since `image` 0.25.8 (`image-rs/image` commit `140c36c2`), that decoder unconditionally skips 12 extra
//! post-header bitmask bytes for `BITMAPV4HEADER` / `BITMAPV5HEADER` with `BI_BITFIELDS`. Packed
//! `CF_DIBV5` payloads without duplicate trailing masks (`124 + stride * height` bytes — including
//! Chromium/Edge "Copy image" after `arboard`'s header tweak, Electron, Paint.NET, `arboard` itself,
//! Rune's `pack_dibv5`, and screenshot tools that omit registered `"PNG"`) hit `UnexpectedEof` 12 bytes
//! early, so `Rune` drops the clipboard image.
//!
//! This module reads `CF_DIBV5` (falling back to `CF_DIB`) off the UI thread, resolves the true pixel
//! offset (handling both packed headers and Windows GDI's 12-byte duplicate masks plus leading ICC
//! profiles), decodes 32/24/16-bpp RGB/bitfield DIBs into straight-alpha RGBA8, and encodes PNG via
//! [`rune::ClipboardImage::from_rgba`].

#![allow(unsafe_code)]

use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use opencode_kernel::Slot;
use rune::Tx;
use session_view::composer::attachments::{self, FallbackText};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
    OpenClipboard,
};
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

use crate::App;

const CF_DIB: u32 = 8;
const CF_DIBV5: u32 = 17;

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;

const PROFILE_LINKED: u32 = 0x4C49_4E4B; // 'LINK'
const PROFILE_EMBEDDED: u32 = 0x4D42_4544; // 'MBED'

/// Matches Rune's 64 MP clipboard image limit (e.g. an 8K screenshot).
const MAX_PIXELS: u64 = 64 * 1024 * 1024;
/// 64 MP at 4 bytes/pixel plus room for header, palette, and ICC profile.
const MAX_DIB_BYTES: usize = 256 * 1024 * 1024 + 4 * 1024 * 1024;

/// In-flight background DIB clipboard read awaiting UI-thread delivery.
struct PendingPaste {
    rx: Receiver<Option<Vec<u8>>>,
    draft: Option<String>,
    require_focused: bool,
    fallback: Option<FallbackText>,
}

/// Kernel slot holding in-flight Windows DIB clipboard fallback channels (`0` new `App` fields).
#[derive(Default)]
pub(crate) struct PendingClipboard {
    in_flight: Vec<PendingPaste>,
}

pub(crate) static PENDING: Slot<PendingClipboard> = Slot::new();

fn has_format(fmt: u32) -> bool {
    // SAFETY: `IsClipboardFormatAvailable` takes only an integer format ID and needs no open clipboard.
    unsafe { IsClipboardFormatAvailable(fmt) != 0 }
}

/// Fast kernel-flag check (does not open the clipboard) for whether `CF_DIBV5` or `CF_DIB`
/// (including OS-synthesized `CF_BITMAP`) is currently available on the Windows clipboard.
pub(crate) fn has_dib() -> bool {
    has_format(CF_DIBV5) || has_format(CF_DIB)
}

/// Reads and PNG-encodes the Windows clipboard's `CF_DIBV5` / `CF_DIB` image on a worker thread,
/// attaching it on a later tick (or pasting `fallback` text if decoding fails).
pub(crate) fn spawn(
    s: &mut App,
    draft: Option<String>,
    require_focused: bool,
    fallback: Option<FallbackText>,
    tx: &mut Tx,
) {
    let waker = rune::Tracked::untracked(&s.composer_ext.attach.store).waker.clone();
    let (send, recv) = mpsc::channel();
    let spawned = rune::task::spawn("clipboard-dib-paste", move || {
        let png = read_clipboard_dib_png();
        send.send(png).ok();
        if let Some(wake) = waker {
            wake();
        }
    });
    if spawned.is_ok() {
        s.kernel.slots.get_mut(&PENDING).in_flight.push(PendingPaste {
            rx: recv,
            draft,
            require_focused,
            fallback,
        });
    } else if let Some(fb) = fallback {
        fb.apply(s, tx);
    }
}

/// Drains finished background Windows DIB reads into the composer.
pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let mut settled: Vec<(usize, Option<Vec<u8>>)> = Vec::new();
    for (idx, item) in s.kernel.slots.untracked(&PENDING).in_flight.iter().enumerate() {
        match item.rx.try_recv() {
            Ok(png) => settled.push((idx, png)),
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => settled.push((idx, None)),
        }
    }
    if settled.is_empty() {
        return false;
    }
    let mut ready = Vec::with_capacity(settled.len());
    let in_flight = &mut s.kernel.slots.get_mut(&PENDING).in_flight;
    for (idx, png) in settled.into_iter().rev() {
        let item = in_flight.remove(idx);
        ready.push((item.draft, item.require_focused, png, item.fallback));
    }
    if in_flight.is_empty() {
        *in_flight = Vec::new();
    }
    ready.reverse();
    let mut changed = false;
    for (draft, require_focused, png, fallback) in ready {
        if !crate::type_to_compose::can_paste_in(s, &draft, require_focused) {
            continue;
        }
        if session_view::composer::ComposerHost::composer_shell_mode(s) {
            if let Some(fb) = fallback {
                fb.apply(s, tx);
                changed = true;
            }
            continue;
        }
        if let Some(png) = png {
            match attachments::try_attach_pasted_image(s, "image/png", "png", png) {
                attachments::PasteOutcome::Attached => {
                    tx.animated();
                    tx.follow_edge();
                    changed = true;
                }
                attachments::PasteOutcome::Rejected => {
                    tx.instant();
                    changed = true;
                }
                attachments::PasteOutcome::Unhandled => {
                    if let Some(fb) = fallback {
                        fb.apply(s, tx);
                        changed = true;
                    }
                }
            }
        } else if let Some(fb) = fallback {
            fb.apply(s, tx);
            changed = true;
        }
    }
    changed
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open() -> Option<Self> {
        for _ in 0..5 {
            // SAFETY: null HWND opens the clipboard for the current task.
            if unsafe { OpenClipboard(core::ptr::null_mut()) } != 0 {
                return Some(Self);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: `ClipboardGuard` only exists when `open` succeeded on this thread.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn read_format_bytes(fmt: u32, expected_seq: Option<u32>) -> Option<(Vec<u8>, u32)> {
    // SAFETY: caller holds `ClipboardGuard` open on this thread; `GetClipboardSequenceNumber`
    // reads the window-station counter, and `handle` is locked with `GlobalLock` and unlocked
    // before returning.
    unsafe {
        let seq = GetClipboardSequenceNumber();
        if expected_seq.is_some_and(|want| seq != 0 && seq != want) {
            return None;
        }
        if IsClipboardFormatAvailable(fmt) == 0 {
            return None;
        }
        let handle = GetClipboardData(fmt);
        if handle.is_null() {
            return None;
        }
        let size = GlobalSize(handle);
        if size == 0 || size > MAX_DIB_BYTES {
            return None;
        }
        let ptr = GlobalLock(handle).cast::<u8>().cast_const();
        if ptr.is_null() {
            return None;
        }
        let bytes = core::slice::from_raw_parts(ptr, size).to_vec();
        let _ = GlobalUnlock(handle);
        Some((bytes, seq))
    }
}

/// Reads and decodes one clipboard DIB format, returning `(decoded, observed_seq)` where
/// `observed_seq` is `Some(seq)` when raw bytes were read under a non-zero clipboard sequence.
fn try_read_and_decode(fmt: u32, expected_seq: Option<u32>) -> (Option<(u32, u32, Vec<u8>)>, Option<u32>) {
    if !has_format(fmt) {
        return (None, None);
    }
    let Some((raw, seq)) = ({
        let Some(_guard) = ClipboardGuard::open() else { return (None, None) };
        read_format_bytes(fmt, expected_seq)
    }) else {
        return (None, None);
    };
    // `raw` drops when this helper returns, before any `CF_DIB` fallback read or PNG encode.
    (decode_dib(&raw), (seq != 0).then_some(seq))
}

fn read_clipboard_dib_png() -> Option<Vec<u8>> {
    // Read and decode `CF_DIBV5` first, drop it immediately, and only touch `CF_DIB` when
    // `CF_DIBV5` is absent or fails to decode (and the clipboard sequence number has not changed
    // in between) so both DIB buffers are never resident at once.
    let (decoded, seq) = try_read_and_decode(CF_DIBV5, None);
    let (w, h, rgba) = decoded.or_else(|| try_read_and_decode(CF_DIB, seq).0)?;
    let image = rune::ClipboardImage::from_rgba(w, h, &rgba)?;
    drop(rgba);
    Some(image.png().to_vec())
}

fn u16_le(data: &[u8], at: usize) -> Option<u16> {
    let b: [u8; 2] = data.get(at..at + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(b))
}

fn u32_le(data: &[u8], at: usize) -> Option<u32> {
    let b: [u8; 4] = data.get(at..at + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(b))
}

fn i32_le(data: &[u8], at: usize) -> Option<i32> {
    let b: [u8; 4] = data.get(at..at + 4)?.try_into().ok()?;
    Some(i32::from_le_bytes(b))
}

fn extract_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max = mask >> shift;
    let val = (pixel & mask) >> shift;
    if max == 0xFF {
        val as u8
    } else {
        ((u64::from(val) * 255 + u64::from(max) / 2) / u64::from(max)) as u8
    }
}

/// Decodes an uncompressed `BITMAPINFOHEADER` / V2 / V3 / V4 / V5 DIB (32, 24, or 16 bpp) into
/// top-down straight-alpha RGBA8 pixels.
fn decode_dib(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let header_size = usize::try_from(u32_le(data, 0)?).ok()?;
    if !matches!(header_size, 40 | 52 | 56 | 108 | 124) || header_size > data.len() {
        return None;
    }
    let raw_w = i32_le(data, 4)?;
    let raw_h = i32_le(data, 8)?;
    if raw_w <= 0 || raw_h == 0 {
        return None;
    }
    let width = raw_w as u32;
    let height = raw_h.unsigned_abs();
    let top_down = raw_h < 0;
    if u64::from(width).checked_mul(u64::from(height))? > MAX_PIXELS {
        return None;
    }
    if u16_le(data, 12)? != 1 {
        return None;
    }
    let bpp = u16_le(data, 14)?;
    let compression = u32_le(data, 16)?;
    let clr_used = usize::try_from(u32_le(data, 32)?).ok()?;

    let (mut r_mask, mut g_mask, mut b_mask, a_mask, extra_info_masks) = if header_size >= 52 {
        let a = if header_size >= 56 { u32_le(data, 52)? } else { 0 };
        (u32_le(data, 40)?, u32_le(data, 44)?, u32_le(data, 48)?, a, 0usize)
    } else {
        match compression {
            BI_BITFIELDS => (u32_le(data, 40)?, u32_le(data, 44)?, u32_le(data, 48)?, 0, 12usize),
            BI_ALPHABITFIELDS => (
                u32_le(data, 40)?,
                u32_le(data, 44)?,
                u32_le(data, 48)?,
                u32_le(data, 52)?,
                16usize,
            ),
            _ => (0, 0, 0, 0, 0),
        }
    };

    let row_bits = u64::from(width).checked_mul(u64::from(bpp))?;
    let row_stride = usize::try_from(row_bits.div_ceil(32).checked_mul(4)?).ok()?;
    let h_usize = usize::try_from(height).ok()?;
    let w_usize = usize::try_from(width).ok()?;
    let pixel_bytes = row_stride.checked_mul(h_usize)?;
    let palette_bytes = clr_used.checked_mul(4)?;

    let mut offset = header_size.checked_add(extra_info_masks)?.checked_add(palette_bytes)?;

    // V5 headers may place an embedded or linked ICC profile before or after the pixel array.
    if header_size == 124 {
        let cs_type = u32_le(data, 56)?;
        if cs_type == PROFILE_EMBEDDED || cs_type == PROFILE_LINKED {
            let profile_data = usize::try_from(u32_le(data, 112)?).ok()?;
            let profile_size = usize::try_from(u32_le(data, 116)?).ok()?;
            if profile_size > 0
                && profile_data == offset
                && offset
                    .checked_add(profile_size)
                    .and_then(|o| o.checked_add(pixel_bytes))
                    .is_some_and(|end| end <= data.len())
            {
                offset = offset.checked_add(profile_size)?;
            }
        }
    }

    // Some GDI-synthesized V4/V5 `BI_BITFIELDS` DIBs duplicate the 3 RGB DWORD masks right after
    // the header; packed Chrome/Electron/Paint.NET/arboard/Rune buffers omit them. Skip the extra
    // 12 bytes only when room exists AND they match the header's own masks.
    if matches!(header_size, 108 | 124)
        && compression == BI_BITFIELDS
        && offset
            .checked_add(12)
            .and_then(|o| o.checked_add(pixel_bytes))
            .is_some_and(|end| end <= data.len())
        && u32_le(data, offset) == Some(r_mask)
        && u32_le(data, offset + 4) == Some(g_mask)
        && u32_le(data, offset + 8) == Some(b_mask)
    {
        offset += 12;
    }

    let pixels = data.get(offset..offset.checked_add(pixel_bytes)?)?;
    let out_len = w_usize.checked_mul(h_usize)?.checked_mul(4)?;
    let mut rgba = vec![0u8; out_len];
    let dst_row_bytes = w_usize.checked_mul(4)?;
    let mut track_alpha = false;
    let mut any_nonzero_alpha = false;

    match (bpp, compression) {
        (32, BI_RGB) => {
            let use_alpha = header_size >= 56 && a_mask == 0xFF00_0000;
            track_alpha = use_alpha;
            for y in 0..h_usize {
                let src_y = if top_down { y } else { h_usize - 1 - y };
                let src = &pixels[src_y * row_stride..][..dst_row_bytes];
                let dst = &mut rgba[y * dst_row_bytes..][..dst_row_bytes];
                for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = if use_alpha {
                        any_nonzero_alpha |= s[3] != 0;
                        s[3]
                    } else {
                        255
                    };
                }
            }
        }
        (32, BI_BITFIELDS | BI_ALPHABITFIELDS) => {
            if r_mask == 0 && g_mask == 0 && b_mask == 0 {
                r_mask = 0x00FF_0000;
                g_mask = 0x0000_FF00;
                b_mask = 0x0000_00FF;
            }
            let use_alpha = a_mask != 0;
            track_alpha = use_alpha;
            let standard_bgra = r_mask == 0x00FF_0000
                && g_mask == 0x0000_FF00
                && b_mask == 0x0000_00FF
                && (a_mask == 0 || a_mask == 0xFF00_0000);
            for y in 0..h_usize {
                let src_y = if top_down { y } else { h_usize - 1 - y };
                let src = &pixels[src_y * row_stride..][..dst_row_bytes];
                let dst = &mut rgba[y * dst_row_bytes..][..dst_row_bytes];
                if standard_bgra {
                    for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                        d[0] = s[2];
                        d[1] = s[1];
                        d[2] = s[0];
                        d[3] = if use_alpha {
                            any_nonzero_alpha |= s[3] != 0;
                            s[3]
                        } else {
                            255
                        };
                    }
                } else {
                    for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                        let px = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
                        d[0] = extract_channel(px, r_mask);
                        d[1] = extract_channel(px, g_mask);
                        d[2] = extract_channel(px, b_mask);
                        d[3] = if use_alpha {
                            let a = extract_channel(px, a_mask);
                            any_nonzero_alpha |= a != 0;
                            a
                        } else {
                            255
                        };
                    }
                }
            }
        }
        (24, BI_RGB) => {
            let src_len = w_usize.checked_mul(3)?;
            for y in 0..h_usize {
                let src_y = if top_down { y } else { h_usize - 1 - y };
                let src = &pixels[src_y * row_stride..][..src_len];
                let dst = &mut rgba[y * dst_row_bytes..][..dst_row_bytes];
                for (s, d) in src.chunks_exact(3).zip(dst.chunks_exact_mut(4)) {
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = 255;
                }
            }
        }
        (16, BI_RGB | BI_BITFIELDS | BI_ALPHABITFIELDS) => {
            if compression == BI_RGB || (r_mask == 0 && g_mask == 0 && b_mask == 0) {
                r_mask = 0x7C00;
                g_mask = 0x03E0;
                b_mask = 0x001F;
            }
            let use_alpha = compression != BI_RGB && a_mask != 0;
            track_alpha = use_alpha;
            let src_len = w_usize.checked_mul(2)?;
            for y in 0..h_usize {
                let src_y = if top_down { y } else { h_usize - 1 - y };
                let src = &pixels[src_y * row_stride..][..src_len];
                let dst = &mut rgba[y * dst_row_bytes..][..dst_row_bytes];
                for (s, d) in src.chunks_exact(2).zip(dst.chunks_exact_mut(4)) {
                    let px = u32::from(u16::from_le_bytes([s[0], s[1]]));
                    d[0] = extract_channel(px, r_mask);
                    d[1] = extract_channel(px, g_mask);
                    d[2] = extract_channel(px, b_mask);
                    d[3] = if use_alpha {
                        let a = extract_channel(px, a_mask);
                        any_nonzero_alpha |= a != 0;
                        a
                    } else {
                        255
                    };
                }
            }
        }
        _ => return None,
    }

    // Legacy GDI screenshots often zero every pixel's alpha byte even when `bV5AlphaMask` is set;
    // treat an all-zero alpha channel as opaque so screenshots never attach invisible.
    if track_alpha && !any_nonzero_alpha {
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }

    Some((width, height, rgba))
}
