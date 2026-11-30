//! Native OS subprocess helpers for plugin TTS (`say`, PowerShell `System.Speech`,
//! `spd-say`/`espeak-ng`) and Linux audio clip playback (`pw-play`, `paplay`, `ffplay`, `aplay`).

#[cfg(target_os = "windows")]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_luau::{Completer, Data};

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use super::AudioSource;

/// Maximum OS voice name length.
const MAX_VOICE_LEN: usize = 128;

/// Shared cancellation handle for a supervised native subprocess (TTS or Linux audio player).
/// Keeps `Child` inside the mutex for its entire lifetime so `cancel()` kills and reaps it
/// immediately and resolves any pending `Completer` with `false`.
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
        if let Some(c) = self.done.lock().unwrap_or_else(|e| e.into_inner()).take() {
            c.complete(Data::Bool(ok));
        }
    }

    fn attach(&self, child: std::process::Child) -> bool {
        let mut guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if self.cancelled.load(Ordering::Acquire) {
            let mut child = child;
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
        *guard = Some(child);
        true
    }

    /// Waits for the attached child without removing it from the mutex, so `cancel()` can kill
    /// and reap it immediately at any point.
    fn wait(&self) -> bool {
        loop {
            if self.is_cancelled() {
                if let Some(mut child) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                return false;
            }
            let status = {
                let mut guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
                let Some(child) = guard.as_mut() else {
                    return false;
                };
                match child.try_wait() {
                    Ok(Some(st)) => {
                        *guard = None;
                        Some(st.success())
                    }
                    Ok(None) => None,
                    Err(_) => {
                        *guard = None;
                        Some(false)
                    }
                }
            };
            if let Some(ok) = status {
                return ok && !self.is_cancelled();
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(mut child) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = child.kill();
            let _ = child.wait();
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
    if !cancel.attach(child) {
        return false;
    }
    if let Some(mut stdin) = stdin {
        let _ = stdin.write_all(input.as_bytes());
    }
    cancel.wait()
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
    let sys_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let exe = sys_root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut cmd = std::process::Command::new(exe);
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
            if !cancel.attach(child) {
                return false;
            }
            if cancel.wait() {
                return true;
            }
            if cancel.is_cancelled() {
                return false;
            }
        }
    }
    false
}
