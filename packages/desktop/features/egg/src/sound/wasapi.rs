//! The egg's sound on Windows: a WASAPI shared-mode stream on the default output, event-driven,
//! with the graph (`synth.rs`) rendering into it on the stream's own thread. The first sound
//! starts the thread; once the last one's room tail has died away it stops the stream and ends,
//! and everything it held goes.
#![allow(unsafe_code)]

use std::mem::MaybeUninit;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use super::synth::Engine;
use super::{RATE, Sound};

/// The device's buffer: short, as Chromium's output is, so a sound lands with its hit.
const BUFFER: Duration = Duration::from_millis(20);
/// `WAVE_FORMAT_IEEE_FLOAT` (`mmreg.h`).
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
/// Interleaved stereo channel count rendered by `Engine`.
const CHANNELS: usize = 2;
/// Size of one `f32` PCM sample in bytes.
const SAMPLE_BYTES: usize = std::mem::size_of::<f32>();
/// Bits per `f32` PCM sample.
const BITS_PER_SAMPLE: u16 = (SAMPLE_BYTES * 8) as u16;
/// Size of one interleaved stereo `f32` frame in bytes.
const FRAME_BYTES: usize = CHANNELS * SAMPLE_BYTES;

static STREAM: Mutex<Option<Sender<Sound>>> = Mutex::new(None);

pub fn play(sound: Sound) {
    let mut stream = STREAM.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(tx) = stream.as_ref()
        && tx.send(sound).is_ok()
    {
        return;
    }
    let (tx, rx) = channel();
    tx.send(sound).ok();
    let started = std::thread::Builder::new().name("egg-sound".into()).spawn(move || run(rx));
    *stream = started.ok().map(|_| tx);
}

fn run(rx: Receiver<Sound>) {
    // SAFETY: COM for this thread, matched below.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    stream(&rx).ok();
    // The next sound starts a new stream.
    *STREAM.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if com {
        // SAFETY: matches the initialisation above.
        unsafe { CoUninitialize() };
    }
}

/// Owns a Win32 playback event handle and closes it on drop.
struct EventHandle(HANDLE);

impl EventHandle {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: creating an unnamed auto-reset event with default security borrows no pointers.
        let handle = unsafe { CreateEventW(None, false, false, None) }?;
        Ok(Self(handle))
    }
}

impl Drop for EventHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` came from `CreateEventW`, is valid, and is uniquely owned here.
            unsafe { CloseHandle(self.0) }.ok();
        }
    }
}

/// Confirms `format` describes packed interleaved stereo 32-bit IEEE float PCM.
fn is_stereo_f32(format: &WAVEFORMATEX) -> bool {
    // Copy fields out of the `#[repr(C, packed(1))]` struct by value to avoid unaligned references.
    let tag = format.wFormatTag;
    let channels = format.nChannels;
    let sample_rate = format.nSamplesPerSec;
    let avg_bytes_per_sec = format.nAvgBytesPerSec;
    let block_align = format.nBlockAlign;
    let bits = format.wBitsPerSample;
    let cb_size = format.cbSize;
    tag == WAVE_FORMAT_IEEE_FLOAT
        && usize::from(channels) == CHANNELS
        && sample_rate > 0
        && bits == BITS_PER_SAMPLE
        && usize::from(block_align) == FRAME_BYTES
        && sample_rate.checked_mul(u32::from(block_align)) == Some(avg_bytes_per_sec)
        && cb_size == 0
}

/// Returns `(samples, bytes)` for `frames` interleaved stereo `f32` frames when neither product
/// overflows `usize` and `bytes <= isize::MAX as usize`.
fn checked_stereo_f32_len(frames: u32) -> Option<(usize, usize)> {
    let frames = usize::try_from(frames).ok()?;
    let samples = frames.checked_mul(CHANNELS)?;
    let bytes = samples.checked_mul(SAMPLE_BYTES)?;
    (bytes <= isize::MAX as usize).then_some((samples, bytes))
}

/// Writes `samples` interleaved stereo `f32` samples (`samples / CHANNELS` frames) into `data`
/// without assuming initialization or `f32` alignment.
///
/// # Safety
/// - `data` must be non-null, non-wrapping over `samples * SAMPLE_BYTES` bytes, and exclusively
///   writable for that entire range for the duration of this call.
/// - `samples` must be a multiple of `CHANNELS` with `samples * SAMPLE_BYTES <= isize::MAX as usize`.
/// - The backing WASAPI stream must be initialized for packed interleaved stereo 32-bit IEEE float.
unsafe fn write_stereo_f32(
    data: *mut u8,
    samples: usize,
    engine: &mut Engine,
    quantum: &mut ([f32; 128], [f32; 128]),
    used: &mut usize,
) {
    debug_assert!(samples.is_multiple_of(CHANNELS));
    let mut next_frame = || -> (f32, f32) {
        if *used >= quantum.0.len() {
            let (left_buf, right_buf) = &mut *quantum;
            engine.quantum(left_buf, right_buf);
            *used = 0;
        }
        let frame = (quantum.0[*used], quantum.1[*used]);
        *used += 1;
        frame
    };

    let aligned = data.cast::<MaybeUninit<f32>>();
    if aligned.is_aligned() {
        // SAFETY: `aligned` is non-null, 4-byte aligned, non-wrapping, and exclusively writable for
        // `samples` `MaybeUninit<f32>` elements (`samples * SAMPLE_BYTES <= isize::MAX`). Using
        // `MaybeUninit<f32>` avoids forming `&mut [f32]` over uninitialized `GetBuffer` memory.
        let out = unsafe { std::slice::from_raw_parts_mut(aligned, samples) };
        for frame in out.as_chunks_mut::<CHANNELS>().0 {
            let (left, right) = next_frame();
            frame[0].write(left);
            frame[1].write(right);
        }
    } else {
        let frames = samples / CHANNELS;
        for i in 0..frames {
            let (left, right) = next_frame();
            // SAFETY: `i < frames` and `frames * FRAME_BYTES <= isize::MAX`, so the stereo frame
            // bytes `[i * FRAME_BYTES .. (i + 1) * FRAME_BYTES)` lie inside the exclusive
            // `GetBuffer` allocation without wrapping; `write_unaligned` handles arbitrary
            // alignment and does not read uninitialized memory.
            unsafe {
                let frame_ptr = data.add(i * FRAME_BYTES);
                std::ptr::write_unaligned(frame_ptr.cast::<f32>(), left);
                std::ptr::write_unaligned(frame_ptr.add(SAMPLE_BYTES).cast::<f32>(), right);
            }
        }
    }
}

fn stream(rx: &Receiver<Sound>) -> windows::core::Result<()> {
    // Declared outside the block so `render` and `client` drop before `CloseHandle`.
    let mut event = None;
    // The graph's own rate; the shared engine converts to the device's.
    let rate = RATE as u32;
    let Some(avg_bytes_per_sec) = rate.checked_mul(FRAME_BYTES as u32) else {
        return Ok(());
    };
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: avg_bytes_per_sec,
        nBlockAlign: FRAME_BYTES as u16,
        wBitsPerSample: BITS_PER_SAMPLE,
        cbSize: 0,
    };
    if !is_stereo_f32(&format) {
        return Ok(());
    }
    // SAFETY: COM calls on this thread's objects; `format` is validated above as packed
    // interleaved stereo 32-bit IEEE float.
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER.as_nanos() as i64 / 100, 0, &format, None)?;
        let handle = event.insert(EventHandle::new()?).0;
        client.SetEventHandle(handle)?;
        let render: IAudioRenderClient = client.GetService()?;
        let frames = client.GetBufferSize()?;
        // The room and the noise from the numbers the first sound drew for them.
        let Ok(first) = rx.try_recv() else { return Ok(()) };
        let mut engine = Engine::new(RATE, &mut { first.tables });
        // The rendered quantum not yet written: 128 stereo frames, and how far into it.
        let mut quantum = ([0.0f32; 128], [0.0f32; 128]);
        let mut used = 128;
        let mut started = false;
        engine.play(first.cue, &mut { first.random });
        loop {
            loop {
                match rx.try_recv() {
                    Ok(sound) => engine.play(sound.cue, &mut { sound.random }),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => break,
                }
            }
            if engine.silent() {
                break;
            }
            let padding = client.GetCurrentPadding().unwrap_or(frames);
            let free = frames.saturating_sub(padding);
            if free > 0 {
                let Some((samples, bytes)) = checked_stereo_f32_len(free) else {
                    break;
                };
                if let Ok(data) = render.GetBuffer(free) {
                    if data.is_null() || data.addr().checked_add(bytes).is_none() {
                        render.ReleaseBuffer(0, 0).ok();
                        break;
                    }
                    // SAFETY: `Initialize` succeeded with validated stereo `f32` `format`,
                    // `GetBuffer(free)` returned non-null, non-wrapping `data` exclusively
                    // writable for `free` frames (`samples` `f32`s, `bytes <= isize::MAX`) until
                    // `ReleaseBuffer` below.
                    write_stereo_f32(data, samples, &mut engine, &mut quantum, &mut used);
                    render.ReleaseBuffer(free, 0).ok();
                    if !started {
                        started = client.Start().is_ok();
                    }
                }
            }
            if WaitForSingleObject(handle, 50) != WAIT_OBJECT_0 && !started {
                break;
            }
        }
        client.Stop().ok();
    }
    Ok(())
}
