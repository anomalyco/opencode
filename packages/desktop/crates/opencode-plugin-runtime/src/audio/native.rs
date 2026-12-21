//! Native OS subprocess helpers for plugin TTS (`say`, PowerShell `System.Speech`,
//! `spd-say`/`espeak-ng`) and Linux audio clip playback (`pw-play`, `paplay`, `ffplay`, `aplay`).

#[cfg(target_os = "windows")]
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_psychoscript::{Completer, Data};

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use super::AudioSource;

/// Maximum OS voice name length.
const MAX_VOICE_LEN: usize = 128;
/// Maximum OS TTS voices returned by `Audio:VoicesAsync`.
const MAX_VOICES: usize = 512;

/// One installed OS TTS voice returned by `Audio:VoicesAsync`.
#[derive(Clone, Debug)]
pub(super) struct VoiceInfo {
    pub id: String,
    pub name: String,
    pub locale: String,
}

/// Lists installed OS text-to-speech voices on the current platform.
#[cfg(target_os = "macos")]
pub(super) fn list_os_voices() -> Vec<VoiceInfo> {
    let Ok(out) = std::process::Command::new("say").args(["-v", "?"]).output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut voices = Vec::new();
    for line in text.lines() {
        if voices.len() >= MAX_VOICES {
            break;
        }
        let head = line.split('#').next().unwrap_or("").trim();
        if head.is_empty() {
            continue;
        }
        let Some(split_at) = head.rfind(char::is_whitespace) else { continue };
        let name = head[..split_at].trim();
        let locale = head[split_at..].trim();
        if name.is_empty() || locale.is_empty() {
            continue;
        }
        voices.push(VoiceInfo {
            id: name.to_owned(),
            name: name.to_owned(),
            locale: locale.to_owned(),
        });
    }
    voices
}

/// Windows PowerShell under `%SystemRoot%`, resolved once for every voice list and TTS call.
#[cfg(target_os = "windows")]
fn powershell_exe() -> &'static Path {
    static EXE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    EXE.get_or_init(|| {
        std::env::var_os("SystemRoot")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
    })
}

/// Lists installed OS text-to-speech voices on Windows via `System.Speech`.
#[cfg(target_os = "windows")]
pub(super) fn list_os_voices() -> Vec<VoiceInfo> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new(powershell_exe());
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-WindowStyle",
        "Hidden",
        "-Command",
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8;          Add-Type -AssemblyName System.Speech;          $s = New-Object System.Speech.Synthesis.SpeechSynthesizer;          $s.GetInstalledVoices() | Where-Object { $_.Enabled } | ForEach-Object {            $v = $_.VoiceInfo;            Write-Output ($v.Name + [char]9 + $v.Name + [char]9 + $v.Culture.Name)          }",
    ]);
    let Ok(out) = cmd.output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut voices = Vec::new();
    for line in text.lines() {
        if voices.len() >= MAX_VOICES {
            break;
        }
        let mut cols = line.split('\t');
        let Some(id) = cols.next().map(str::trim).filter(|s| !s.is_empty()) else { continue };
        let name = cols.next().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(id);
        let locale = cols.next().map(str::trim).unwrap_or("");
        voices.push(VoiceInfo { id: id.to_owned(), name: name.to_owned(), locale: locale.to_owned() });
    }
    voices
}

/// Lists installed OS text-to-speech voices on Linux, matching `run_os_tts` priority
/// (`spd-say -L` first, then `espeak-ng --voices`, then `espeak --voices`).
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(super) fn list_os_voices() -> Vec<VoiceInfo> {
    if let Ok(out) = std::process::Command::new("spd-say").arg("-L").output()
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        let mut voices = Vec::new();
        for line in text.lines().skip(1) {
            if voices.len() >= MAX_VOICES {
                break;
            }
            // `spd-say -L` prints fixed columns: NAME, LANGUAGE, VARIANT (names may contain spaces).
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let cols: Vec<&str> = trimmed.split_whitespace().collect();
            if cols.len() >= 3 {
                let locale = cols[cols.len() - 2];
                let name = cols[..cols.len() - 2].join(" ");
                voices.push(VoiceInfo { id: name.clone(), name, locale: locale.to_owned() });
            } else if cols.len() == 2 {
                voices.push(VoiceInfo {
                    id: cols[0].to_owned(),
                    name: cols[0].to_owned(),
                    locale: cols[1].to_owned(),
                });
            }
        }
        if !voices.is_empty() {
            return voices;
        }
    }
    for bin in ["espeak-ng", "espeak"] {
        if let Ok(out) = std::process::Command::new(bin).arg("--voices").output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut voices = Vec::new();
            for line in text.lines().skip(1) {
                if voices.len() >= MAX_VOICES {
                    break;
                }
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() >= 4 {
                    let locale = cols[1];
                    // Columns: Pty Language Age/Gender VoiceName... File
                    let name_end = if cols.len() >= 5 { cols.len() - 1 } else { cols.len() };
                    let name = cols[3..name_end].join(" ");
                    let id = if cols.len() >= 5 { cols[cols.len() - 1].to_owned() } else { name.clone() };
                    voices.push(VoiceInfo { id, name, locale: locale.to_owned() });
                }
            }
            if !voices.is_empty() {
                return voices;
            }
        }
    }
    Vec::new()
}

#[cfg(unix)]
type WaitTarget = u32;
#[cfg(target_os = "windows")]
type WaitTarget = std::os::windows::io::RawHandle;
#[cfg(not(any(unix, target_os = "windows")))]
type WaitTarget = ();

enum WaitOutcome {
    Exited,
    Failed,
}

/// Blocks until child `pid` exits without reaping it (`WNOWAIT`), keeping its PID reserved by the
/// kernel until `ProcCancel::wait` removes `Child` from `self.child` and reaps it (matching
/// `browser_pane::transport::os_proc::wait_unreaped`, assuming standard `SIGCHLD != SIG_IGN`).
#[cfg(unix)]
#[allow(unsafe_code)]
fn wait_unreaped(pid: WaitTarget) -> WaitOutcome {
    loop {
        // SAFETY: `siginfo_t` is a C POD struct filled by `waitid`; `pid` belongs to our live,
        // unreaped `Child` held in `ProcCancel::child` (only `ProcCancel::wait` removes and reaps
        // it), and `P_PID` with `WEXITED | WNOWAIT` observes exit without reaping.
        let rc = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(
                libc::P_PID,
                libc::id_t::from(pid),
                &raw mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            return WaitOutcome::Exited;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if err.raw_os_error() == Some(libc::ECHILD) {
            return WaitOutcome::Exited;
        }
        return WaitOutcome::Failed;
    }
}

/// Blocks until the attached child's process handle signals exit without closing it, keeping the
/// handle valid until `ProcCancel::wait` removes and drops `Child`.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn wait_unreaped(handle: WaitTarget) -> WaitOutcome {
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    // SAFETY: `handle` belongs to the live `Child` kept inside `ProcCancel::child` for the entire
    // duration of this call; `cancel()` never removes or drops `Child`, so the handle stays open
    // until `WaitForSingleObject` returns.
    if unsafe { WaitForSingleObject(handle, INFINITE) } == WAIT_OBJECT_0 {
        WaitOutcome::Exited
    } else {
        WaitOutcome::Failed
    }
}

#[cfg(not(any(unix, target_os = "windows")))]
fn wait_unreaped(_: WaitTarget) -> WaitOutcome {
    WaitOutcome::Failed
}

/// Shared cancellation handle for a supervised native subprocess (TTS or Linux audio player).
/// Keeps `Child` inside the mutex until `wait()` removes, reaps, and drops it; `cancel()` only
/// signals `Child::kill()` under the mutex and resolves any pending `Completer` with `false`, so
/// the OS keeps the child PID (Unix) or process handle (Windows) reserved across `wait_unreaped`.
#[derive(Clone)]
pub(super) struct ProcCancel {
    cancelled: Arc<AtomicBool>,
    child: Arc<Mutex<Option<std::process::Child>>>,
    done: Arc<Mutex<Option<Completer>>>,
}

impl ProcCancel {
    pub(super) fn new(done: Completer) -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            child: Arc::new(Mutex::new(None)),
            done: Arc::new(Mutex::new(Some(done))),
        }
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(super) fn complete(&self, ok: bool) {
        let done = self.done.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(c) = done {
            c.complete(Data::Bool(ok));
        }
    }

    fn attach(&self, mut child: std::process::Child) -> Option<WaitTarget> {
        #[cfg(target_os = "windows")]
        use std::os::windows::io::AsRawHandle as _;

        let mut guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if self.cancelled.load(Ordering::Acquire) {
            drop(guard);
            child.kill().ok();
            child.wait().ok();
            return None;
        }
        #[cfg(unix)]
        let target = child.id();
        #[cfg(target_os = "windows")]
        let target = child.as_raw_handle();
        #[cfg(not(any(unix, target_os = "windows")))]
        let target = ();
        let prev = guard.replace(child);
        drop(guard);
        if let Some(mut prev) = prev {
            prev.kill().ok();
            prev.wait().ok();
        }
        Some(target)
    }

    fn take_and_reap(&self, kill: bool) -> bool {
        let taken = self.child.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(mut child) = taken else {
            return false;
        };
        if kill {
            child.kill().ok();
        }
        child.wait().is_ok_and(|st| st.success()) && !self.is_cancelled()
    }

    /// Blocks until the attached child exits while leaving it inside `self.child` so `cancel()` can
    /// signal it immediately without racing on PID or handle reuse.
    fn wait(&self, target: WaitTarget) -> bool {
        if self.is_cancelled() {
            self.take_and_reap(true);
            return false;
        }
        match wait_unreaped(target) {
            WaitOutcome::Exited => self.take_and_reap(false),
            WaitOutcome::Failed => self.poll_until_exited(),
        }
    }

    /// Fallback when `waitid` / `WaitForSingleObject` fails unexpectedly (for example `EPERM` or
    /// `ENOSYS` in a restricted sandbox): keeps `Child` inside the mutex so `cancel()` can still
    /// signal it, sleeping outside the lock between `try_wait` polls until it exits or errors.
    fn poll_until_exited(&self) -> bool {
        loop {
            if self.is_cancelled() {
                self.take_and_reap(true);
                return false;
            }
            let (status, exited, kill) = {
                let mut guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
                let Some(child) = guard.as_mut() else {
                    return false;
                };
                match child.try_wait() {
                    Ok(Some(st)) => (Some(st.success()), guard.take(), false),
                    Ok(None) => (None, None, false),
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    #[cfg(unix)]
                    Err(err) if err.raw_os_error() == Some(libc::ECHILD) => (Some(false), guard.take(), false),
                    Err(_) => (Some(false), guard.take(), true),
                }
            };
            match (exited, kill) {
                (Some(mut child), true) => {
                    child.kill().ok();
                    child.wait().ok();
                }
                (other, _) => drop(other),
            }
            if let Some(ok) = status {
                return ok && !self.is_cancelled();
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        {
            let mut guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
            // Signal while holding the mutex without taking `Child`: only `wait()` removes, reaps,
            // and drops it so the OS keeps the PID / process handle reserved across `wait_unreaped`.
            if let Some(child) = guard.as_mut() {
                child.kill().ok();
            }
        }
        self.complete(false);
    }
}

/// Validates an OS TTS voice identifier: non-empty, `<= 128` bytes, no leading `-`, path
/// separators, traversal, query chars, newlines, or control characters.
pub(super) fn validate_voice(voice: &str) -> Option<&str> {
    let v = voice.trim();
    if v.is_empty()
        || v.len() > MAX_VOICE_LEN
        || v.starts_with('-')
        || v.contains("..")
        || v.chars().any(|c| matches!(c, '/' | '\\' | '?' | '\r' | '\n') || c.is_control())
    {
        return None;
    }
    Some(v)
}

fn spawn_with_stdin(mut cmd: std::process::Command, input: &str, cancel: &ProcCancel) -> bool {
    use std::io::Write as _;
    use std::process::Stdio;
    if cancel.is_cancelled() {
        return false;
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(mut child) = cmd.spawn() else { return false };
    let stdin = child.stdin.take();
    // Attach child BEFORE writing stdin so cancellation kills the process and breaks the pipe
    // rather than deadlocking on large (>4 KiB) TTS text.
    let Some(target) = cancel.attach(child) else {
        return false;
    };
    if let Some(mut stdin) = stdin {
        stdin.write_all(input.as_bytes()).ok();
    }
    cancel.wait(target)
}

#[cfg(target_os = "macos")]
pub(super) fn run_os_tts(text: &str, voice: Option<&str>, rate: Option<f64>, cancel: &ProcCancel) -> bool {
    let mut cmd = std::process::Command::new("say");
    if let Some(v) = voice {
        cmd.arg("-v").arg(v);
    }
    if let Some(r) = rate.filter(|r| r.is_finite() && *r > 0.0) {
        let wpm = (r * 180.0).clamp(80.0, 450.0).round() as u32;
        cmd.arg("-r").arg(wpm.to_string());
    }
    cmd.arg("-f").arg("-");
    spawn_with_stdin(cmd, text, cancel)
}

#[cfg(target_os = "windows")]
pub(super) fn run_os_tts(text: &str, voice: Option<&str>, rate: Option<f64>, cancel: &ProcCancel) -> bool {
    let mut cmd = std::process::Command::new(powershell_exe());
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-WindowStyle",
        "Hidden",
        "-Command",
        "[Console]::InputEncoding = [System.Text.Encoding]::UTF8;          Add-Type -AssemblyName System.Speech;          $s = New-Object System.Speech.Synthesis.SpeechSynthesizer;          if ($env:OPENCODE_TTS_VOICE) { try { $s.SelectVoice($env:OPENCODE_TTS_VOICE) } catch {} };          if ($env:OPENCODE_TTS_RATE) { $s.Rate = [int]$env:OPENCODE_TTS_RATE };          $t = [Console]::In.ReadToEnd();          if ($t) { $s.Speak($t) }",
    ]);
    if let Some(v) = voice {
        cmd.env("OPENCODE_TTS_VOICE", v);
    } else {
        cmd.env_remove("OPENCODE_TTS_VOICE");
    }
    if let Some(r) = rate.filter(|r| r.is_finite() && *r > 0.0) {
        let win_rate = ((r - 1.0) * 10.0).clamp(-10.0, 10.0).round() as i32;
        cmd.env("OPENCODE_TTS_RATE", win_rate.to_string());
    } else {
        cmd.env_remove("OPENCODE_TTS_RATE");
    }
    spawn_with_stdin(cmd, text, cancel)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(super) fn run_os_tts(text: &str, voice: Option<&str>, rate: Option<f64>, cancel: &ProcCancel) -> bool {
    let mut spd = std::process::Command::new("spd-say");
    spd.arg("-w").arg("-e");
    if let Some(v) = voice {
        spd.arg("-y").arg(v);
    }
    if let Some(r) = rate.filter(|r| r.is_finite() && *r > 0.0) {
        let pct = ((r - 1.0) * 100.0).clamp(-100.0, 100.0).round() as i32;
        spd.arg("-r").arg(pct.to_string());
    }
    if spawn_with_stdin(spd, text, cancel) {
        return true;
    }
    if cancel.is_cancelled() {
        return false;
    }
    for bin in ["espeak-ng", "espeak"] {
        let mut cmd = std::process::Command::new(bin);
        if let Some(v) = voice {
            cmd.arg("-v").arg(v);
        }
        if let Some(r) = rate.filter(|r| r.is_finite() && *r > 0.0) {
            let wpm = (r * 175.0).clamp(80.0, 450.0).round() as u32;
            cmd.arg("-s").arg(wpm.to_string());
        }
        cmd.arg("--stdin");
        if spawn_with_stdin(cmd, text, cancel) {
            return true;
        }
        if cancel.is_cancelled() {
            return false;
        }
    }
    false
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(super) fn run_linux_audio(source: AudioSource, volume: f32, cancel: &ProcCancel) -> bool {
    use std::process::Stdio;
    let _temp;
    let target: String = match source {
        AudioSource::Url(u) => {
            _temp = None;
            u
        }
        AudioSource::File(p) => {
            _temp = None;
            p.to_string_lossy().into_owned()
        }
        AudioSource::TempFile(t) => {
            let Some(s) = t.path_str().map(str::to_owned) else { return false };
            _temp = Some(t);
            s
        }
        AudioSource::AuthServer { server, path, ext } => match server.download_audio_temp(&path, &ext) {
            Ok(t) => {
                let Some(s) = t.path_str().map(str::to_owned) else { return false };
                _temp = Some(t);
                s
            }
            Err(_) => return false,
        },
        AudioSource::Invalid(_) => return false,
    };
    let lower = target.get(..8).unwrap_or(&target).to_ascii_lowercase();
    let is_url = lower.starts_with("http://") || lower.starts_with("https://");
    let vol_pct = (volume.clamp(0.0, 1.0) * 100.0).round() as u32;
    let ffplay_url = vec![
        "-nodisp".into(),
        "-autoexit".into(),
        "-loglevel".into(),
        "quiet".into(),
        "-protocol_whitelist".into(),
        "http,https,tcp,tls,crypto".into(),
        "-volume".into(),
        vol_pct.to_string(),
        "-i".into(),
        target.clone(),
    ];
    let ffplay_file = vec![
        "-nodisp".into(),
        "-autoexit".into(),
        "-loglevel".into(),
        "quiet".into(),
        "-volume".into(),
        vol_pct.to_string(),
        "-i".into(),
        target.clone(),
    ];
    let candidates: Vec<(&str, Vec<String>)> = if is_url {
        vec![("ffplay", ffplay_url)]
    } else {
        vec![
            ("pw-play", vec!["--volume".into(), format!("{:.2}", volume.clamp(0.0, 1.0)), "--".into(), target.clone()]),
            ("paplay", vec!["--volume".into(), ((volume.clamp(0.0, 1.0) * 65536.0).round() as u32).to_string(), "--".into(), target.clone()]),
            ("ffplay", ffplay_file),
            ("aplay", vec!["-q".into(), "--".into(), target.clone()]),
        ]
    };
    for (bin, args) in candidates {
        if cancel.is_cancelled() {
            return false;
        }
        let mut cmd = std::process::Command::new(bin);
        cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if let Ok(child) = cmd.spawn() {
            let Some(target) = cancel.attach(child) else {
                return false;
            };
            if cancel.wait(target) {
                return true;
            }
            if cancel.is_cancelled() {
                return false;
            }
        }
    }
    false
}
