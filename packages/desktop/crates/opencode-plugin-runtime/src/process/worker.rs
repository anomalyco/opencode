use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use super::{DetachedSpawnGuard, Encoding, End, Event, Job, Killer, Life, LifeEvent, RESOLVER, platform};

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
    if let Some(base_env) = base_env {
        cmd.env_clear();
        for (k, v) in base_env {
            cmd.env(k, v);
        }
    }
    for (k, v) in &spec.env {
        cmd.env(k, v);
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
    let mut stdin = child.stdin.take();
    if let Some(s) = stdin.as_mut()
        && !spec.stdin.is_empty()
    {
        s.write_all(&spec.stdin).and_then(|()| s.flush()).ok();
    }
    if spec.keep_stdin {
        let prev = job.ctl.stdin.lock().ok().and_then(|mut slot| std::mem::replace(&mut *slot, stdin));
        drop(prev);
    } else {
        drop(stdin);
    }
    detached_guard.finish();
    job.ctl.step(LifeEvent::Started(Killer::of(&child)));
    let job = Arc::new(job);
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
    if let Some(after) = job.spec.timeout {
        let ctl = job.ctl.clone();
        std::thread::Builder::new()
            .name("plugin-process-timeout".into())
            .spawn(move || {
                std::thread::sleep(after);
                ctl.step(LifeEvent::Stop(End::TimedOut));
            })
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
        if let Some(text) = log.map(|l| l.take(waiter.spec.encoding)).filter(|t| !t.is_empty()) {
            waiter.send(Event::Output { stream: 2, text });
        }
        let msg = match status {
            Ok(s) => Event::Exit { code: s.code().map(i64::from), error: String::new() },
            Err(e) => Event::Exit { code: None, error: e.to_string() },
        };
        waiter.send(msg);
    });
    if spawned.is_err() {
        job.ctl.step(LifeEvent::Stop(End::Killed));
    }
}

/// Where a process with `stderr_file` writes its stderr: a file of its own in the temp folder,
/// read back and removed as it exits.
struct StderrFile(std::path::PathBuf, Option<std::fs::File>);

impl StderrFile {
    fn create() -> Option<StderrFile> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("opencode-stderr-{}-{n}.log", std::process::id()));
        let file = std::fs::File::create(&path).ok()?;
        Some(StderrFile(path, Some(file)))
    }

    fn handle(&self) -> Option<Stdio> {
        self.1.as_ref()?.try_clone().ok().map(Stdio::from)
    }

    fn take(self, encoding: Option<Encoding>) -> String {
        let bytes = std::fs::read(&self.0).unwrap_or_default();
        let mut decoder = Decoder::new(encoding);
        decoder.decode(&bytes) + &decoder.flush()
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
}

impl Decoder {
    /// A decoder for `encoding`, or one that tells from the first chunk.
    fn new(encoding: Option<Encoding>) -> Decoder {
        Decoder { utf16: encoding.map(|e| e == Encoding::Utf16Le), carry: Vec::new() }
    }

    fn decode(&mut self, chunk: &[u8]) -> String {
        let utf16 = *self.utf16.get_or_insert_with(|| utf16_like(chunk));
        let mut bytes = std::mem::take(&mut self.carry);
        bytes.extend_from_slice(chunk);
        if utf16 {
            let even = bytes.len() & !1;
            self.carry = bytes.split_off(even);
            let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            let text = String::from_utf16_lossy(&units);
            return text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text);
        }
        let valid = match std::str::from_utf8(&bytes) {
            Ok(_) => bytes.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => bytes.len(),
        };
        self.carry = bytes.split_off(valid);
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn flush(&mut self) -> String {
        let rest = std::mem::take(&mut self.carry);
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
