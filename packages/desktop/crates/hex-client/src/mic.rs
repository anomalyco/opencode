//! The default microphone through WASAPI, as the 16 kHz mono f32 samples Hex's streams take,
//! for Windows, where Hex can't record for the app.
//!
//! Windows' audio engine converts the endpoint's format to 16 kHz mono float
//! (`AUTOCONVERTPCM`). A driver that refuses that (some refuse anything but their own mix
//! format) records in its mix format, averaged to mono and resampled here. Windows' privacy
//! settings refuse the app with `E_ACCESSDENIED`; a computer with no microphone has no default
//! capture endpoint.
#![allow(unsafe_code)]

use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED, HANDLE, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE, eCapture, eConsole,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{GUID, HSTRING, PCWSTR};

use crate::STREAM_RATE;
use crate::session::{MIC_BLOCKED, NO_MICROPHONE, Problem};

/// `HRESULT_FROM_WIN32(ERROR_NOT_FOUND)`: no default capture endpoint.
const NOT_FOUND: u32 = 0x8007_0490;
const OPEN_WAIT: Duration = Duration::from_secs(5);
const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// `KSDATAFORMAT_SUBTYPE_PCM` (`00000001-0000-0010-8000-00aa00389b71`).
const KSDATAFORMAT_SUBTYPE_PCM: GUID = GUID::from_u128(0x0000_0001_0000_0010_8000_00aa_0038_9b71);
/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT` (`00000003-0000-0010-8000-00aa00389b71`).
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x0000_0003_0000_0010_8000_00aa_0038_9b71);
/// Minimum `WAVEFORMATEX::cbSize` required to read the trailing fields of `WAVEFORMATEXTENSIBLE` (22 bytes).
const EXTENSIBLE_CB_SIZE: usize = std::mem::size_of::<WAVEFORMATEXTENSIBLE>() - std::mem::size_of::<WAVEFORMATEX>();

/// A recording of the default microphone; dropping it stops the microphone.
pub struct Mic {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    heard: Arc<Mutex<Heard>>,
}

#[derive(Default)]
struct Heard {
    samples: Vec<f32>,
    failed: Option<String>,
}

impl Mic {
    /// Opens the default microphone and starts recording, or says why it can't.
    pub fn open() -> Result<Mic, Problem> {
        let stop = Arc::new(AtomicBool::new(false));
        let heard = Arc::new(Mutex::new(Heard::default()));
        let (ready, opened) = mpsc::sync_channel(1);
        let (s, h) = (stop.clone(), heard.clone());
        let worker = std::thread::Builder::new()
            .name("hex-mic".into())
            .spawn(move || record(&s, &h, &ready))
            .map_err(|e| Problem::of(format!("Couldn't start the microphone: {e}")))?;
        let mic = Mic { stop, worker: Some(worker), heard };
        match opened.recv_timeout(OPEN_WAIT) {
            Ok(Ok(())) => Ok(mic),
            Ok(Err(p)) => Err(p),
            Err(_) => Err(Problem::of("The microphone didn't open")),
        }
    }

    /// What it recorded since the last take.
    pub fn take(&self) -> Vec<f32> {
        std::mem::take(&mut self.heard.lock().unwrap_or_else(PoisonError::into_inner).samples)
    }

    /// Why the recording stopped on its own (unplugged, say).
    pub fn failure(&self) -> Option<String> {
        self.heard.lock().unwrap_or_else(PoisonError::into_inner).failed.clone()
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(w) = self.worker.take() {
            w.join().ok();
        }
    }
}

/// Per-thread COM apartment guard balancing `S_OK` / `S_FALSE` `CoInitializeEx` with `CoUninitialize`.
struct ComGuard {
    uninit: bool,
    /// Keeps the guard `!Send` and `!Sync` so `CoUninitialize` always runs on the initializing thread.
    _not_send: PhantomData<*const ()>,
}

impl ComGuard {
    fn init() -> Result<Self, Problem> {
        // SAFETY: Initializes COM on the capture thread; `Drop` calls `CoUninitialize` only for
        // `S_OK` or `S_FALSE`, never for `RPC_E_CHANGED_MODE` or any failure `HRESULT`.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self { uninit: true, _not_send: PhantomData })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self { uninit: false, _not_send: PhantomData })
        } else {
            Err(failed(windows::core::Error::from_hresult(hr)))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            // SAFETY: Matches the `S_OK` or `S_FALSE` `CoInitializeEx` call on this thread;
            // callers declare `ComGuard` before all COM interface locals so every COM pointer
            // drops before `CoUninitialize`.
            unsafe { CoUninitialize() };
        }
    }
}

/// Owns a `WAVEFORMATEX` allocation returned by `IAudioClient::GetMixFormat`.
struct TaskMem(*mut WAVEFORMATEX);

impl Drop for TaskMem {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from `GetMixFormat` (`CoTaskMemAlloc`) and is uniquely owned here;
        // `CoTaskMemFree` safely ignores null pointers.
        unsafe { CoTaskMemFree(Some(self.0.cast_const().cast())) };
    }
}

/// Ensures an acquired `IAudioCaptureClient` buffer is released on early return or unwind.
struct BufferGuard<'a> {
    capture: &'a IAudioCaptureClient,
    frames: u32,
    released: bool,
}

impl<'a> BufferGuard<'a> {
    fn new(capture: &'a IAudioCaptureClient, frames: u32) -> Self {
        Self { capture, frames, released: false }
    }

    fn release(mut self) -> windows::core::Result<()> {
        self.released = true;
        // SAFETY: Pairs with the active `GetBuffer` call on `self.capture` using its exact frame
        // count; `self.released = true` prevents a duplicate release in `Drop`.
        unsafe { self.capture.ReleaseBuffer(self.frames) }
    }
}

impl Drop for BufferGuard<'_> {
    fn drop(&mut self) {
        if !self.released {
            // SAFETY: Pairs with the still-locked `GetBuffer` call during early return or unwind.
            unsafe { self.capture.ReleaseBuffer(self.frames) }.ok();
        }
    }
}

/// The capture thread: opens, says so, then records until `stop`.
fn record(stop: &AtomicBool, heard: &Mutex<Heard>, ready: &SyncSender<Result<(), Problem>>) {
    // Declared first so every COM interface in `open()` and `opened` drops before `CoUninitialize`.
    let _com = match ComGuard::init() {
        Ok(guard) => guard,
        Err(p) => {
            ready.send(Err(p)).ok();
            return;
        }
    };
    let opened = match open() {
        Ok(o) => o,
        Err(p) => {
            ready.send(Err(p)).ok();
            return;
        }
    };
    ready.send(Ok(())).ok();
    let mut convert = Resample::new(opened.format.rate);
    if let Err(why) = capture(&opened, stop, heard, &mut convert) {
        heard.lock().unwrap_or_else(PoisonError::into_inner).failed = Some(why);
    }
    // SAFETY: `opened.client` is a live, started `IAudioClient` on this thread's COM apartment.
    unsafe { opened.client.Stop() }.ok();
}

struct Opened {
    // Field drop order: child capture service, then audio client, then the event handle it signals.
    capture: IAudioCaptureClient,
    client: IAudioClient,
    format: Format,
    event: Event,
}

struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` was created by `CreateEventW`, is valid, and is uniquely owned here.
            unsafe { CloseHandle(self.0) }.ok();
        }
    }
}

/// Whether Windows' privacy settings deny desktop apps the microphone: the device-wide switch,
/// the user's, or the user's for desktop apps. Windows then records silence rather than refusing.
fn denied() -> bool {
    const STORE: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";
    let read = |root: HKEY, key: &str| -> Option<String> {
        let (key, value) = (HSTRING::from(key), HSTRING::from("Value"));
        let mut buf = [0u16; 16];
        let mut len = std::mem::size_of_val(&buf) as u32;
        // SAFETY: `key` and `value` are NUL-terminated UTF-16 `HSTRING`s, `buf` is writable for
        // `len` bytes, and `RegGetValueW` updates `len` to at most the input buffer size on success.
        let got = unsafe { RegGetValueW(root, PCWSTR(key.as_ptr()), PCWSTR(value.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) };
        got.is_ok().then(|| String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]))
    };
    [(HKEY_LOCAL_MACHINE, STORE.to_owned()), (HKEY_CURRENT_USER, STORE.to_owned()), (HKEY_CURRENT_USER, format!(r"{STORE}\NonPackaged"))]
        .iter()
        .any(|(root, key)| read(*root, key).as_deref() == Some("Deny"))
}

/// The default capture endpoint, started: 16 kHz mono float if the engine converts, else its
/// mix format.
fn open() -> Result<Opened, Problem> {
    if denied() {
        return Err(Problem::of(MIC_BLOCKED));
    }
    // SAFETY: Caller (`record`) initialized COM on this thread before calling `open`.
    let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(failed)?;
    // SAFETY: `enumerator` is a live `IMMDeviceEnumerator` on this thread's COM apartment.
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }.map_err(failed)?;
    let want = Format { tag: WAVE_FORMAT_IEEE_FLOAT, channels: 1, rate: STREAM_RATE, bits: 32, block: 4 };
    let converted = want.wave();
    let auto = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    // SAFETY: `device` is a live `IMMDevice` on this thread's COM apartment.
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(failed)?;
    // SAFETY: `client` is an uninitialized `IAudioClient` and `converted` is a valid `WAVEFORMATEX`.
    let first_init = unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, auto, 0, 0, &converted, None) };
    let res = match first_init {
        Ok(()) => (client, want),
        Err(e) if e.code() == E_ACCESSDENIED => return Err(failed(e)),
        // This driver takes only its mix format, on a fresh client.
        Err(_) => {
            drop(client);
            // SAFETY: `device` is a live `IMMDevice` on this thread's COM apartment.
            let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(failed)?;
            // SAFETY: `client` is a live `IAudioClient`; the allocation is freed by `TaskMem`.
            let mix_ptr = unsafe { client.GetMixFormat() }.map_err(failed)?;
            let mix = TaskMem(mix_ptr);
            // SAFETY: `GetMixFormat` returns null or a `WAVEFORMATEX` followed by `cbSize`
            // initialized bytes, alive until `mix` drops at the end of this arm.
            let format = unsafe { Format::read(mix.0) }
                .ok_or_else(|| Problem::of("The microphone's format isn't one Hex can take"))?;
            // SAFETY: `client` is uninitialized; `Format::read` proved `mix.0` is non-null and
            // valid, and `mix` stays alive across `Initialize`.
            unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, 0, 0, mix.0, None) }
                .map_err(failed)?;
            (client, format)
        }
    };
    // Create `event` before unpacking `client` so `capture` and `client` drop before `CloseHandle` on error.
    // SAFETY: Creating an unnamed auto-reset event with default security borrows no pointers.
    let raw_event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map_err(failed)?;
    let event = Event(raw_event);
    let (client, format) = res;
    // SAFETY: `client` is initialized with `EVENTCALLBACK`; `event` outlives `client` both on error and in `Opened`.
    unsafe { client.SetEventHandle(event.0) }.map_err(failed)?;
    // SAFETY: `client` is an initialized `IAudioClient` on this thread's COM apartment.
    let capture: IAudioCaptureClient = unsafe { client.GetService() }.map_err(failed)?;
    // SAFETY: `client` is initialized with an event handle and ready to capture.
    unsafe { client.Start() }.map_err(failed)?;
    Ok(Opened { capture, client, format, event })
}

/// The app's words for what Windows refused with.
fn failed(e: windows::core::Error) -> Problem {
    match e.code() {
        E_ACCESSDENIED => Problem::of(MIC_BLOCKED),
        c if c.0 as u32 == NOT_FOUND => Problem::of(NO_MICROPHONE),
        c => Problem::of(format!("The microphone didn't open ({:#010x})", c.0 as u32)),
    }
}

/// Moves packets into `heard` until `stop`, or a failure, which it returns.
fn capture(o: &Opened, stop: &AtomicBool, heard: &Mutex<Heard>, convert: &mut Resample) -> Result<(), String> {
    let lost = |e: windows::core::Error| format!("The microphone stopped ({:#010x})", e.code().0 as u32);
    while !stop.load(Ordering::Acquire) {
        // SAFETY: `o.event.0` is a live event handle owned by `o`.
        unsafe { WaitForSingleObject(o.event.0, 100) };
        loop {
            // SAFETY: `o.capture` is a live `IAudioCaptureClient` on this thread's COM apartment.
            let packet = unsafe { o.capture.GetNextPacketSize() }.map_err(lost)?;
            if packet == 0 {
                break;
            }
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
            // SAFETY: Output pointers are valid stack locals; the acquired buffer is released by `buf`.
            unsafe { o.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None) }.map_err(lost)?;
            let buf = BufferGuard::new(&o.capture, frames);
            let n = usize::try_from(frames).map_err(|_| "The microphone packet was too large".to_owned())?;
            let mono = if n == 0 {
                Vec::new()
            } else if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                vec![0.0; n]
            } else {
                let byte_len = n
                    .checked_mul(usize::from(o.format.block))
                    .filter(|&len| len <= isize::MAX as usize)
                    .ok_or_else(|| "The microphone packet was too large".to_owned())?;
                // SAFETY: `GetBuffer` returned non-null `data` pointing to `frames` initialized
                // frames of `o.format.block` bytes, locked until `buf.release()`, and `byte_len`
                // does not overflow `usize` or exceed `isize::MAX`.
                let bytes = unsafe { std::slice::from_raw_parts(data, byte_len) };
                o.format.mono(bytes)
            };
            buf.release().map_err(lost)?;
            let samples = convert.push(&mono);
            heard.lock().unwrap_or_else(PoisonError::into_inner).samples.extend(samples);
        }
    }
    Ok(())
}

/// A PCM or float format, from its `WAVEFORMATEX` (or `WAVEFORMATEXTENSIBLE`).
#[derive(Clone, Copy)]
struct Format {
    /// `WAVE_FORMAT_PCM` or `WAVE_FORMAT_IEEE_FLOAT`; an extensible format's subtype.
    tag: u16,
    channels: u16,
    rate: u32,
    bits: u16,
    block: u16,
}

impl Format {
    /// Parses and validates a driver-supplied `WAVEFORMATEX` (or `WAVEFORMATEXTENSIBLE`).
    ///
    /// # Safety
    /// If `f` is non-null, it must point to a readable `WAVEFORMATEX` followed by at least
    /// `(*f).cbSize` initialized bytes.
    unsafe fn read(f: *const WAVEFORMATEX) -> Option<Format> {
        if f.is_null() {
            return None;
        }
        // SAFETY: `f` is non-null and the caller guarantees a readable `WAVEFORMATEX` at `f`.
        let w = unsafe { f.read_unaligned() };
        // Copy fields out of the `packed(1)` struct so no unaligned references are formed.
        let (format_tag, channels, rate, bits, block, cb_size) =
            (w.wFormatTag, w.nChannels, w.nSamplesPerSec, w.wBitsPerSample, w.nBlockAlign, w.cbSize);
        let tag = match format_tag {
            WAVE_FORMAT_PCM | WAVE_FORMAT_IEEE_FLOAT => format_tag,
            WAVE_FORMAT_EXTENSIBLE => {
                if usize::from(cb_size) < EXTENSIBLE_CB_SIZE {
                    return None;
                }
                // SAFETY: `cb_size >= EXTENSIBLE_CB_SIZE` and the caller guarantees `cb_size`
                // initialized trailing bytes, so `f` spans a full `WAVEFORMATEXTENSIBLE`.
                let ext = unsafe { f.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() };
                // Copy out of the `packed(1)` struct so no unaligned reference is formed.
                let sub = ext.SubFormat;
                if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
                    WAVE_FORMAT_IEEE_FLOAT
                } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
                    WAVE_FORMAT_PCM
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        let valid_bits = matches!((tag, bits), (WAVE_FORMAT_IEEE_FLOAT, 32) | (WAVE_FORMAT_PCM, 16 | 24 | 32));
        if !valid_bits || channels == 0 || rate == 0 {
            return None;
        }
        let min_block = usize::from(channels).checked_mul(usize::from(bits / 8))?;
        if usize::from(block) < min_block {
            return None;
        }
        Some(Format { tag, channels, rate, bits, block })
    }

    /// The plain `WAVEFORMATEX` for this format.
    fn wave(self) -> WAVEFORMATEX {
        WAVEFORMATEX {
            wFormatTag: self.tag,
            nChannels: self.channels,
            nSamplesPerSec: self.rate,
            nAvgBytesPerSec: self.rate * u32::from(self.block),
            nBlockAlign: self.block,
            wBitsPerSample: self.bits,
            cbSize: 0,
        }
    }

    /// Frames of this format, averaged to mono in [-1, 1].
    fn mono(&self, bytes: &[u8]) -> Vec<f32> {
        let width = usize::from(self.bits / 8);
        let sample = |b: &[u8]| -> f32 {
            match (self.tag, width) {
                (WAVE_FORMAT_IEEE_FLOAT, _) => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                (_, 2) => f32::from(i16::from_le_bytes([b[0], b[1]])) / 32_768.0,
                (_, 3) => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
                _ => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
            }
        };
        let channels = usize::from(self.channels);
        bytes
            .chunks_exact(usize::from(self.block))
            .map(|frame| (0..channels).map(|c| sample(&frame[c * width..])).sum::<f32>() / channels as f32)
            .collect()
    }
}

/// Linear resampling to `STREAM_RATE`, carried across packets.
struct Resample {
    /// Input samples per output sample.
    step: f64,
    /// Where the next output falls, counted from `last`.
    at: f64,
    last: f32,
}

impl Resample {
    fn new(rate: u32) -> Resample {
        Resample { step: f64::from(rate) / f64::from(STREAM_RATE), at: 0.0, last: 0.0 }
    }

    fn push(&mut self, input: &[f32]) -> Vec<f32> {
        if self.step == 1.0 {
            return input.to_vec();
        }
        let mut out = Vec::with_capacity(((input.len() as f64 / self.step) as usize).saturating_add(1));
        // Position 0 is `last`, position i + 1 is `input[i]`.
        let last = self.last;
        let at = |i: usize| if i == 0 { last } else { input[i - 1] };
        while self.at < input.len() as f64 {
            let i = self.at.floor() as usize;
            let frac = (self.at - i as f64) as f32;
            out.push(at(i) + (at(i + 1) - at(i)) * frac);
            self.at += self.step;
        }
        self.at -= input.len() as f64;
        if let Some(&l) = input.last() {
            self.last = l;
        }
        out
    }
}
