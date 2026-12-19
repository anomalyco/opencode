use std::io::{Read, Seek, SeekFrom, Write};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use super::{
    DetachedSpawnGuard, Encoding, End, Event, Job, Killer, Life, LifeEvent, MAX_OUTPUT_BYTES,
    RESOLVER, platform, truncate_bounded,
};

/// On the supervisor queue: starts `job`'s process and the threads that read and wait for it.
pub(super) fn start(mut job: Job) {
    let mut detached_guard = std::mem::replace(&mut job.detached_guard, DetachedSpawnGuard::arm(false));
    let spec = &job.spec;
    if job.ctl.life.lock().is_ok_and(|l| matches!(*l, Life::Cancelled(_))) {
        detached_guard.finish();
        job.ctl.step(LifeEvent::Exited);
        return job.send(Event::Exit { code: None, error: String::new() });
    }
    let resolved = RESOLVER.get().and_then(|resolve| resolve(&spec.program));
    // Re-check cancellation in case the resolver waited (e.g. login-shell probe or CLI staging).
    if job.ctl.life.lock().is_ok_and(|l| matches!(*l, Life::Cancelled(_))) {
        detached_guard.finish();
        job.ctl.step(LifeEvent::Exited);
        return job.send(Event::Exit { code: None, error: String::new() });
    }
    let (program, prefix_args, base_env) = match resolved {
        Some(r) => (r.program, r.prefix_args, r.base_env),
        None => (spec.program.clone(), Vec::new(), None),
    };
    let mut cmd = Command::new(&program);
    let need_stdin = spec.keep_stdin || !spec.stdin.is_empty();
    let stdio_out = if spec.capture_output { Stdio::piped } else { Stdio::null };
    cmd.args(&prefix_args)
        .args(&spec.args)
        .stdin(if need_stdin || !spec.detached { Stdio::piped() } else { Stdio::null() })
        .stdout(stdio_out())
        .stderr(stdio_out());
    let log = (spec.capture_output && spec.stderr_file).then(StderrFile::create).flatten();
    if let Some(file) = log.as_ref().and_then(|l| l.handle()) {
        cmd.stderr(file);
    }
    // The `NO_PROXY` this process would have had, so the proxy's own bypass list joins it instead
    // of replacing it: the plugin's, else the base environment's, else this process's own, which an
    // unreplaced environment is inherited from.
    let bypassed = spec
        .env
        .iter()
        .chain(base_env.iter().flatten())
        .find(|(key, _)| key.eq_ignore_ascii_case("NO_PROXY"))
        .map(|(_, value)| value.clone())
        .or_else(|| match base_env {
            Some(_) => None,
            None => std::env::var("NO_PROXY").ok(),
        })
        .unwrap_or_default();
    if let Some(base_env) = base_env {
        cmd.env_clear();
        for (k, v) in base_env {
            cmd.env(k, v);
        }
    }
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    // Every program the app starts reaches the internet through the proxy Settings › Network names,
    // so a plugin's own `curl` or `gh` cannot go around it (`crates/net-trust/src/proxy.rs`). Last,
    // because the switch is the person's answer to where requests go and the plugin's is not.
    for (key, value) in net_trust::proxy::environment(&bypassed) {
        cmd.env(key, value);
    }
    if !spec.cwd.is_empty() {
        cmd.current_dir(&spec.cwd);
    }
    platform::configure(&mut cmd, spec.detached);
    let mut child: Child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            detached_guard.finish();
            job.ctl.step(LifeEvent::Exited);
            return job.send(Event::Exit { code: None, error: format!("{program}: {e}") });
        }
    };
    if !spec.detached {
        platform::adopt(&child);
    }
    let keep_stdin = job.spec.keep_stdin;
    let stdin = child.stdin.take();
    let initial_stdin = std::mem::take(&mut job.spec.stdin);
    detached_guard.finish();
    job.ctl.step(LifeEvent::Started(Killer::of(&child)));
    let job = Arc::new(job);
    // Serialize initial and subsequent stdin writes through one ordered queue off the serial
    // supervisor queue so payloads larger than the OS pipe buffer (4 KiB on Windows) cannot stall
    // later spawns or block `Kill()`, and publish `ctl.stdin` before spawning output readers so
    // `Control::write` responses never race or reorder ahead of initial stdin.
    if let Some(mut pipe) = stdin
        && (keep_stdin || !initial_stdin.is_empty())
        && job.ctl.is_active()
    {
        let (tx, rx) = channel::<Vec<u8>>();
        if !initial_stdin.is_empty() {
            let _sent = tx.send(initial_stdin);
        }
        let published = if keep_stdin {
            let (ok, prev) = job
                .ctl
                .stdin
                .lock()
                .ok()
                .map(|mut slot| {
                    if job.ctl.is_active() {
                        (true, (*slot).replace(tx))
                    } else {
                        (false, None)
                    }
                })
                .unwrap_or((false, None));
            drop(prev);
            ok
        } else {
            drop(tx);
            true
        };
        if published {
            let ctl = keep_stdin.then(|| Arc::downgrade(&job.ctl));
            let prog = job.spec.program.clone();
            if let Err(err) = std::thread::Builder::new()
                .name("plugin-process-stdin".into())
                .spawn(move || {
                    for chunk in rx {
                        if !chunk.is_empty()
                            && let Err(e) = pipe.write_all(&chunk).and_then(|()| pipe.flush())
                        {
                            crate::tasks::log(format!("plugin process stdin ({prog}): {e}"));
                            break;
                        }
                    }
                    if let Some(ctl) = ctl.and_then(|w| w.upgrade()) {
                        let prev = ctl.stdin.lock().ok().and_then(|mut slot| slot.take());
                        drop(prev);
                    }
                })
            {
                if keep_stdin {
                    let prev = job.ctl.stdin.lock().ok().and_then(|mut slot| slot.take());
                    drop(prev);
                }
                crate::tasks::log(format!("plugin process stdin spawn ({}): {err}", job.spec.program));
            }
        }
    }
    let (read_done, readers_done) = channel::<()>();
    let readers = [
        (1u8, child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>)),
        (2, child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>)),
    ]
    .into_iter()
    .filter_map(|(stream, pipe)| {
        let (pipe, job, done) = (pipe?, job.clone(), read_done.clone());
        std::thread::Builder::new()
            .name("plugin-process-read".into())
            .spawn(move || {
                read(pipe, stream, &job);
                done.send(()).ok();
            })
            .ok()
    })
    .count();
    drop(read_done);
    if let Some(after) = job.spec.timeout
        && job.ctl.is_active()
    {
        let ctl = job.ctl.clone();
        std::thread::Builder::new()
            .name("plugin-process-timeout".into())
            .spawn(move || ctl.wait_timeout(after))
            .ok();
    }
    let waiter = job.clone();
    let spawned = std::thread::Builder::new().name("plugin-process-wait".into()).spawn(move || {
        let status = child.wait();
        // Under the life lock: a kill from now on finds it exited, so it never reaches a handle
        // the system may have handed to another process once `child` drops.
        waiter.ctl.step(LifeEvent::Exited);
        drop(child);
        // Its output ends with it, unless a process it started holds its pipes open (`wsl.exe`
        // hands them to its service): then the exit doesn't wait on them.
        for _ in 0..readers {
            if readers_done.recv_timeout(Duration::from_millis(500)).is_err() {
                break;
            }
        }
        let closed_stdin = waiter.ctl.stdin.lock().ok().and_then(|mut stdin| stdin.take());
        drop(closed_stdin);
        if let Some(l) = log {
            if waiter.spec.encoding == Some(Encoding::Bytes) {
                let bytes = l.take_bytes();
                if !bytes.is_empty() {
                    waiter.send(Event::OutputBytes { stream: 2, bytes });
                }
            } else {
                let text = l.take(waiter.spec.encoding);
                if !text.is_empty() {
                    waiter.send(Event::Output { stream: 2, text });
                }
            }
        }
        let msg = match status {
            Ok(s) => Event::Exit { code: s.code().map(i64::from), error: String::new() },
            Err(e) => Event::Exit { code: None, error: e.to_string() },
        };
        waiter.send(msg);
    });
    if spawned.is_err() {
        job.ctl.step(LifeEvent::Stop(End::Killed));
        let closed_stdin = job.ctl.stdin.lock().ok().and_then(|mut stdin| stdin.take());
        drop(closed_stdin);
    }
}

/// Where a process with `stderr_file` writes its stderr: a file of its own in the temp folder,
/// read back and removed as it exits.
struct StderrFile(std::path::PathBuf, Option<std::fs::File>);

impl StderrFile {
    fn create() -> Option<StderrFile> {
        use std::collections::hash_map::RandomState;
        use std::hash::BuildHasher as _;
        const MAX_ATTEMPTS: usize = 16;
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let pid = std::process::id();
        let dir = std::env::temp_dir();
        for attempt in 0..MAX_ATTEMPTS {
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let salt = RandomState::new().hash_one((pid, n, attempt));
            let path = dir.join(format!("opencode-stderr-{pid}-{n}-{salt:016x}.log"));
            let mut opts = std::fs::OpenOptions::new();
            opts.read(true).write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                opts.mode(0o600);
            }
            match opts.open(&path) {
                Ok(file) => return Some(StderrFile(path, Some(file))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return None,
            }
        }
        None
    }

    fn handle(&self) -> Option<Stdio> {
        self.1.as_ref()?.try_clone().ok().map(Stdio::from)
    }

    fn take_bytes(mut self) -> Vec<u8> {
        let Some(mut file) = self.1.take() else {
            return Vec::new();
        };
        if file.seek(SeekFrom::Start(0)).is_err() {
            return Vec::new();
        }
        let mut bytes = Vec::new();
        if file.take(MAX_OUTPUT_BYTES as u64).read_to_end(&mut bytes).is_err() && bytes.is_empty() {
            return Vec::new();
        }
        bytes
    }

    fn take(self, encoding: Option<Encoding>) -> String {
        let bytes = self.take_bytes();
        if bytes.is_empty() {
            return String::new();
        }
        let mut decoder = Decoder::new(encoding);
        let mut text = decoder.decode(&bytes);
        text.push_str(&decoder.flush());
        truncate_bounded(&mut text, MAX_OUTPUT_BYTES);
        text
    }
}

impl Drop for StderrFile {
    fn drop(&mut self) {
        // Windows removes no file a handle still holds open.
        drop(self.1.take());
        std::fs::remove_file(&self.0).ok();
    }
}

/// Reads one pipe to its end, sending decoded chunks.
fn read(mut pipe: Box<dyn Read + Send>, stream: u8, job: &Job) {
    let mut buf = vec![0u8; 8192];
    if job.spec.encoding == Some(Encoding::Bytes) {
        loop {
            match pipe.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => job.send(Event::OutputBytes { stream, bytes: buf[..n].to_vec() }),
            }
        }
        return;
    }
    let mut decoder = Decoder::new(job.spec.encoding);
    loop {
        match pipe.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let text = decoder.decode(&buf[..n]);
                if !text.is_empty() {
                    job.send(Event::Output { stream, text });
                }
            }
        }
    }
    let rest = decoder.flush();
    if !rest.is_empty() {
        job.send(Event::Output { stream, text: rest });
    }
}

/// Desktop's output decoder (`runtime.ts`): a stream whose first chunk reads as UTF-16LE (a BOM,
/// or zero high bytes, as `wsl.exe` writes) stays UTF-16LE; anything else is UTF-8. Bytes split
/// across chunks carry over.
struct Decoder {
    utf16: Option<bool>,
    carry: Vec<u8>,
    saw_output: bool,
}

impl Decoder {
    /// A decoder for `encoding`, or one that tells from the first chunk.
    fn new(encoding: Option<Encoding>) -> Decoder {
        Decoder {
            utf16: encoding.map(|e| e == Encoding::Utf16Le),
            carry: Vec::new(),
            saw_output: false,
        }
    }

    fn decode(&mut self, chunk: &[u8]) -> String {
        let mut bytes = std::mem::take(&mut self.carry);
        bytes.extend_from_slice(chunk);
        if bytes.is_empty() {
            return String::new();
        }
        let utf16 = match self.utf16 {
            Some(flag) => flag,
            None => {
                // Hold back an undecided 1-byte `0xFF` UTF-16LE BOM prefix (or a 2..=3 byte
                // `[non-NUL, 0x00, ..]` BOM-less UTF-16LE prefix) until enough bytes arrive,
                // without delaying normal short UTF-8 prompts.
                let undecided_utf16 = (bytes.len() == 1 && bytes[0] == 0xff)
                    || ((2..4).contains(&bytes.len())
                        && !bytes.starts_with(&[0xff, 0xfe])
                        && bytes[0] != 0
                        && bytes[1] == 0);
                if undecided_utf16 {
                    self.carry = bytes;
                    return String::new();
                }
                let flag = utf16_like(&bytes);
                self.utf16 = Some(flag);
                flag
            }
        };
        if utf16 {
            let mut cut = bytes.len() & !1;
            // Hold back a trailing UTF-16 high surrogate so a surrogate pair split across a
            // chunk boundary decodes cleanly once the low surrogate arrives in the next chunk.
            if cut >= 2 {
                let last = u16::from_le_bytes([bytes[cut - 2], bytes[cut - 1]]);
                if (0xD800..=0xDBFF).contains(&last) {
                    cut -= 2;
                }
            }
            self.carry = bytes.split_off(cut);
            let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            let text = String::from_utf16_lossy(&units);
            if !self.saw_output && !text.is_empty() {
                self.saw_output = true;
                return text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text);
            }
            return text;
        }
        // Fast path when the entire chunk is valid UTF-8 (zero copy).
        let bytes = match String::from_utf8(bytes) {
            Ok(s) => return s,
            Err(e) => e.into_bytes(),
        };
        // Walk past earlier invalid UTF-8 bytes so a valid incomplete multi-byte sequence at the
        // end of the chunk is still carried over intact to the next chunk.
        let mut out = String::with_capacity(bytes.len());
        let mut pos = 0;
        while pos < bytes.len() {
            match std::str::from_utf8(&bytes[pos..]) {
                Ok(valid) => {
                    out.push_str(valid);
                    pos = bytes.len();
                }
                Err(err) => {
                    let valid_len = err.valid_up_to();
                    if valid_len > 0 {
                        if let Ok(valid) = std::str::from_utf8(&bytes[pos..pos + valid_len]) {
                            out.push_str(valid);
                        }
                        pos += valid_len;
                    }
                    match err.error_len() {
                        Some(bad_len) => {
                            out.push(char::REPLACEMENT_CHARACTER);
                            pos += bad_len;
                        }
                        None => {
                            self.carry = bytes[pos..].to_vec();
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    fn flush(&mut self) -> String {
        let rest = std::mem::take(&mut self.carry);
        if rest.is_empty() {
            return String::new();
        }
        if self.utf16 == Some(true) {
            let even = rest.len() & !1;
            let mut out: String = char::decode_utf16(
                rest[..even].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)),
            )
            .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect();
            if rest.len() & 1 != 0 {
                out.push(char::REPLACEMENT_CHARACTER);
            }
            if !self.saw_output && !out.is_empty() {
                self.saw_output = true;
                return out.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(out);
            }
            return out;
        }
        String::from_utf8_lossy(&rest).into_owned()
    }
}

fn utf16_like(chunk: &[u8]) -> bool {
    if chunk.starts_with(&[0xff, 0xfe]) {
        return true;
    }
    let pairs = chunk.len() / 2;
    if pairs < 2 {
        return false;
    }
    let odd = (0..pairs).filter(|i| chunk[i * 2 + 1] == 0).count();
    let even = (0..pairs).filter(|i| chunk[i * 2] == 0).count();
    odd >= pairs.div_ceil(3) && even * 2 <= odd
}
