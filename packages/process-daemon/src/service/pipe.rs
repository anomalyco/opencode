//! Non-PTY ("pipe") processes: a command with no terminal, stdin closed and
//! stdout and stderr sharing one pipe so their bytes keep their order.
//!
//! The platform waiters clean up a failed command's tree and release the
//! child at exit. The actor keeps its record available for late waiters.
//!
//! - The reader writes every byte to the output file before handing it to the
//!   actor, up to [`MAX_OUTPUT_FILE_BYTES`]. The actor's replay buffer keeps
//!   only the last [`TAIL_BYTES`], so the end of the output stays readable
//!   after the file stops.
//! - A descendant can keep the pipe open after the child exits (`cmd &`, build
//!   servers). The reader stops [`DRAIN_AFTER_EXIT`] after the exit instead of
//!   waiting for an EOF that may never come.
//! - The file is closed before `ReaderEof` or `ReaderFailed`, so whoever
//!   observes the exit can read everything the file will ever get.
//! - A process the daemon terminated is reported as the signal the daemon sent
//!   (`SIGTERM`, `SIGINT`, `SIGKILL`) with no exit code, not as the platform's
//!   hard-kill status, so clients format it like a Unix signal death.

use std::fs::File;
use std::io::{self, Write};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result};
use crossbeam_channel::{Sender, bounded};
use portable_pty::ChildKiller;

use crate::service::{
    ActorMaster, ActorMessage, ActorStart, CreatePipe, PipeInfo, ProcessInfo, ProcessMode,
    TerminalHandle, TerminalId, new_info, start_actor,
};

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub(in crate::service) use unix::Process;
#[cfg(windows)]
pub(in crate::service) use windows::Process;

/// How long output is still read after the child exits.
const DRAIN_AFTER_EXIT: Duration = Duration::from_secs(1);

/// The most one command's output file keeps. Nothing removes the file until it
/// is a week old, so a runaway command would otherwise fill the disk. Past it
/// the command keeps running and subscribers still get every byte.
const MAX_OUTPUT_FILE_BYTES: u64 = 128 * 1024 * 1024;

/// How much of the output's end the actor keeps for `replay`: as much as the
/// default tool output preview shows (`ToolOutput.MAX_BYTES` in core), so a
/// preview of output past the file's limit still ends with its real last lines.
const TAIL_BYTES: usize = 50 * 1024;

/// The output file and the actor queue, in the order every byte goes through
/// them: the file first, so it always holds at least what subscribers have
/// seen, even when the actor is backpressured.
struct OutputSink {
    file: Option<File>,
    written: u64,
    limit: u64,
    actor: Sender<ActorMessage>,
}

impl OutputSink {
    fn new(file: File, actor: Sender<ActorMessage>) -> Self {
        Self {
            file: Some(file),
            written: 0,
            limit: MAX_OUTPUT_FILE_BYTES,
            actor,
        }
    }

    /// Returns false once the actor is gone.
    fn write(&mut self, bytes: &[u8]) -> bool {
        let mut newlines = 0;
        let mut counted = 0;
        if let Some(file) = &mut self.file {
            let room = usize::try_from(self.limit - self.written).unwrap_or(usize::MAX);
            let kept = &bytes[..bytes.len().min(room)];
            let failure = match write_counting(file, kept, &mut newlines) {
                Err(error) => Some(format!("failed to write output file: {error}")),
                Ok(()) => {
                    self.written += kept.len() as u64;
                    counted = kept.len();
                    (counted < bytes.len())
                        .then(|| format!("output reached the {} byte limit", self.limit))
                }
            };
            // Ordered before this chunk's output, so the error is visible no
            // later than the bytes the file lacks.
            if let Some(message) = failure {
                self.file = None;
                if self
                    .actor
                    .send(ActorMessage::OutputFileFailed(message))
                    .is_err()
                {
                    return false;
                }
            }
        }
        // Only a file that reached its limit stays complete up to it, so the
        // line count keeps following the output, as the actor's offsets do.
        if self.written == self.limit {
            newlines += bytes[counted..]
                .iter()
                .filter(|&&byte| byte == b'\n')
                .count() as u64;
        }
        self.actor
            .send(ActorMessage::Output {
                bytes: bytes.to_vec(),
                newlines,
            })
            .is_ok()
    }

    /// Closes the file before anyone can observe the exit.
    fn eof(mut self) {
        self.file = None;
        let _ = self.actor.send(ActorMessage::ReaderEof);
    }

    /// Closes the file before anyone can observe the failure.
    fn failed(mut self, message: String) {
        self.file = None;
        let _ = self.actor.send(ActorMessage::ReaderFailed(message));
    }
}

/// How a pipe child ended.
enum Exit {
    Code(u32),
    /// The Unix terminating signal, or the signal sent by the daemon on Windows.
    Signal(String),
}

/// The one place a pipe exit becomes an actor message, so both platforms
/// report exits and signals the same way.
fn exit_message(result: io::Result<Exit>) -> ActorMessage {
    match result {
        Ok(Exit::Code(code)) => ActorMessage::ChildExited(Ok(Some(code))),
        Ok(Exit::Signal(name)) => ActorMessage::ChildKilled(name),
        Err(error) => ActorMessage::ChildExited(Err(error.to_string())),
    }
}

/// Info for a pipe process: exactly one `pipe` group, never a `pty`.
fn new_pipe_info(id: TerminalId, pid: u32, request: CreatePipe) -> ProcessInfo {
    let CreatePipe {
        program,
        args,
        cwd,
        env: _,
        group_id,
        output_path,
        metadata,
    } = request;
    ProcessInfo {
        pipe: Some(PipeInfo {
            output_path,
            output_lines: 0,
            output_error: None,
            metadata,
        }),
        ..new_info(
            id,
            ProcessMode::Pipe,
            Some(pid),
            &program,
            &args,
            &cwd,
            &group_id,
        )
    }
}

/// Registers a spawned pipe process with its actor, then runs the platform's
/// reader and waiter. If startup fails before the waiter starts, reap here.
fn start_pipe(
    id: TerminalId,
    order: u64,
    request: CreatePipe,
    process: Arc<Process>,
    cancel: Box<dyn Send>,
    reader: impl FnOnce(Sender<ActorMessage>) + Send + 'static,
    waiter: impl FnOnce(Sender<ActorMessage>) + Send + 'static,
) -> Result<TerminalHandle> {
    let info = Arc::new(RwLock::new(new_pipe_info(id, process.pid(), request)));
    // Nothing is ever written to a pipe process; a disconnected queue
    // turns any stray write into an error.
    let (writes, _) = bounded(1);
    let actor = match start_actor(
        id,
        ProcessMode::Pipe,
        ActorMaster::pipe(),
        writes,
        &info,
        TAIL_BYTES,
        (0, 0),
    ) {
        Ok(actor) => actor,
        Err(error) => {
            process.kill();
            process.reap();
            return Err(error);
        }
    };
    let ActorStart {
        actor_tx,
        actor_done,
        shutdown_tx,
        shutdown: _,
        thread,
    } = actor;
    let mut joins = vec![thread];
    let reader_actor_tx = actor_tx.clone();
    let reader = thread::Builder::new()
        .name(format!("opencode-pty-reader-{id}"))
        .spawn(move || reader(reader_actor_tx))
        .context("failed to spawn terminal reader");
    let reader = match reader {
        Ok(reader) => reader,
        Err(error) => {
            stop(shutdown_tx, cancel, &process, joins);
            return Err(error);
        }
    };
    joins.push(reader);
    let wait_actor_tx = actor_tx.clone();
    let waiter = thread::Builder::new()
        .name(format!("opencode-pty-wait-{id}"))
        .spawn(move || waiter(wait_actor_tx))
        .context("failed to spawn terminal child waiter");
    let waiter = match waiter {
        Ok(waiter) => waiter,
        Err(error) => {
            stop(shutdown_tx, cancel, &process, joins);
            return Err(error);
        }
    };
    joins.push(waiter);
    Ok(TerminalHandle {
        order,
        mode: ProcessMode::Pipe,
        actor_tx,
        actor_done,
        shutdown_tx: Mutex::new(Some(shutdown_tx)),
        killer: Mutex::new(Box::new(ProcessKiller(Arc::clone(&process)))),
        cancel: Mutex::new(Some(cancel)),
        process: Some(process),
        info,
        joins: Mutex::new(Some(joins)),
    })
}

/// Stops a partially started pipe process: kill the child before any join can
/// wait on it, and reap only after every thread is gone.
fn stop(
    shutdown_tx: Sender<()>,
    cancel: Box<dyn Send>,
    process: &Process,
    joins: Vec<JoinHandle<()>>,
) {
    drop(shutdown_tx);
    drop(cancel);
    process.kill();
    for join in joins {
        let _ = join.join();
    }
    process.reap();
}

/// `ChildKiller` for service shutdown, which uses the same kill path as
/// `terminate`.
#[derive(Debug)]
struct ProcessKiller(Arc<Process>);

impl ChildKiller for ProcessKiller {
    fn kill(&mut self) -> io::Result<()> {
        self.0.kill();
        Ok(())
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(Self(Arc::clone(&self.0)))
    }
}

/// Writes all of `bytes`, adding to `newlines` the `\n` bytes that reached
/// the file, including those of a partial write before an error.
fn write_counting(mut file: impl Write, bytes: &[u8], newlines: &mut u64) -> io::Result<()> {
    let mut rest = bytes;
    while !rest.is_empty() {
        match file.write(rest) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => {
                *newlines += rest[..written]
                    .iter()
                    .filter(|&&byte| byte == b'\n')
                    .count() as u64;
                rest = &rest[written..];
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Accepts `accept` bytes in small writes, then fails.
    struct FailingWriter {
        accept: usize,
        written: Vec<u8>,
    }

    impl Write for FailingWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let room = self.accept - self.written.len();
            if room == 0 {
                return Err(io::Error::new(io::ErrorKind::StorageFull, "no space"));
            }
            let length = bytes.len().min(room).min(3);
            self.written.extend_from_slice(&bytes[..length]);
            Ok(length)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn the_output_file_stops_at_its_limit_while_output_still_streams() {
        let path = std::env::temp_dir().join(format!(
            "opencode-pipe-limit-{}-{:x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let (actor, messages) = crossbeam_channel::unbounded();
        let mut sink = OutputSink {
            limit: 8,
            ..OutputSink::new(File::create(&path).unwrap(), actor)
        };
        assert!(sink.write(b"a\nb\n"));
        assert!(sink.write(b"c\nd"));
        assert!(sink.write(b"\ne\nf\n"));
        assert!(sink.write(b"g\n"));
        sink.eof();
        let saved = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(saved, b"a\nb\nc\nd\n");

        let received = messages
            .try_iter()
            .map(|message| match message {
                ActorMessage::Output { bytes, newlines } => {
                    format!("{:?} {newlines}", String::from_utf8(bytes).unwrap())
                }
                ActorMessage::OutputFileFailed(error) => error,
                ActorMessage::ReaderEof => "eof".into(),
                _ => "other".into(),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            received,
            [
                r#""a\nb\n" 2"#,
                r#""c\nd" 1"#,
                "output reached the 8 byte limit",
                r#""\ne\nf\n" 3"#,
                r#""g\n" 1"#,
                "eof",
            ]
        );
    }

    #[test]
    fn a_partial_write_counts_only_the_newlines_written() {
        let mut writer = FailingWriter {
            accept: 7,
            written: Vec::new(),
        };
        let mut newlines = 0;
        let error = write_counting(&mut writer, b"a\nb\nc\nd\ne\n", &mut newlines).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert_eq!(writer.written, b"a\nb\nc\nd");
        assert_eq!(newlines, 3);

        let mut writer = FailingWriter {
            accept: 100,
            written: Vec::new(),
        };
        let mut newlines = 1;
        write_counting(&mut writer, b"x\ny\n", &mut newlines).unwrap();
        assert_eq!(newlines, 3);
    }
}
