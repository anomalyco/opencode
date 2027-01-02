#[cfg(target_os = "linux")]
use std::collections::HashSet;
use std::collections::{HashMap, VecDeque};
use std::env;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc as std_mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use crossbeam_channel::{Receiver, Sender, bounded};
#[cfg(unix)]
use crossbeam_utils::sync::WaitGroup;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};

use crate::ghostty::{Format, Terminal, TerminalOptions};
use crate::protocol::{AttachmentRole, MAX_FRAME_BYTES};

mod pipe;
#[cfg(windows)]
mod windows;

const DEFAULT_COLS: u16 = 100;
const DEFAULT_ROWS: u16 = 30;
const REPLAY_CAPACITY: usize = 2 * 1024 * 1024;
const ACTOR_QUEUE_CAPACITY: usize = 128;
const WRITER_QUEUE_CAPACITY: usize = 128;
const SUBSCRIBER_QUEUE_CAPACITY: usize = 1024;
const OUTPUT_BATCH_BYTES: usize = 8 * 1024;
const OUTPUT_BATCH_DELAY: Duration = Duration::from_millis(1);
const MAX_INPUT_BYTES: usize = 1024 * 1024;
const MAX_ROWS_BYTES: usize = 1024 * 1024;
/// Room in a frame for the JSON around a checkpoint: field names, sizes, and cursor.
const FRAME_ENVELOPE_BYTES: usize = 1024;

pub type TerminalId = u64;

/// How a process is attached. `Pty` runs under a pseudo-terminal parsed by
/// libghostty; `Pipe` runs with stdin closed and stdout and stderr merged into
/// one pipe written to an output file.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessMode {
    Pty,
    Pipe,
}

impl ProcessMode {
    pub fn is_pty(&self) -> bool {
        *self == Self::Pty
    }
}

/// Opaque JSON object a client stores with a pipe process.
pub type PipeMetadata = serde_json::Map<String, serde_json::Value>;
/// Largest accepted pipe metadata, measured as serialized JSON.
pub const MAX_METADATA_BYTES: usize = 1024 * 1024;

/// Signals a client may send to a pipe process.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ProcessSignal {
    #[serde(rename = "SIGTERM")]
    Term,
    #[serde(rename = "SIGINT")]
    Int,
    #[serde(rename = "SIGKILL")]
    Kill,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum TerminalLifecycle {
    Running,
    Exited {
        exit_code: Option<u32>,
        /// Signal name such as `SIGTERM` when a pipe process was killed by one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<String>,
    },
    Failed {
        message: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub id: TerminalId,
    pub mode: ProcessMode,
    pub pid: Option<u32>,
    pub command: Vec<String>,
    pub cwd: PathBuf,
    pub group_id: String,
    pub lifecycle: TerminalLifecycle,
    pub output_head: u64,
    pub output_tail: u64,
    /// Milliseconds since the Unix epoch.
    pub started_at: u64,
    /// Milliseconds since the Unix epoch, set once the exit is final (the
    /// same moment `Exited` is sent), never before `started_at`.
    pub exited_at: Option<u64>,
    /// Set exactly when `mode` is `pty`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pty: Option<PtyInfo>,
    /// Set exactly when `mode` is `pipe`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipe: Option<PipeInfo>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PtyInfo {
    /// Effective title: the user title, else the latest non-empty OSC title,
    /// else the title given at creation.
    pub title: String,
    pub user_title: Option<String>,
    pub foreground_process: Option<String>,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PipeInfo {
    pub output_path: PathBuf,
    /// Newline bytes written to the output file so far. Updated together with
    /// `output_tail`.
    pub output_lines: u64,
    /// Set when writing the output file failed; the file then lacks
    /// everything from that point on. Omitted when there is no error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_error: Option<String>,
    pub metadata: PipeMetadata,
}

/// The final state of a process, sent once to every waiter and subscriber.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProcessExit {
    pub exit_code: Option<u32>,
    pub signal: Option<String>,
    pub final_offset: u64,
    /// Pipe only.
    pub output_lines: Option<u64>,
    pub output_error: Option<String>,
    pub exited_at: u64,
}

#[derive(Clone, Debug)]
pub struct TerminalSnapshot {
    pub info: ProcessInfo,
    pub text: String,
    pub checkpoint: Vec<u8>,
    pub cursor_x: u16,
    pub cursor_y: u16,
}

#[derive(Clone, Debug)]
pub struct TerminalRows {
    pub process: ProcessInfo,
    pub lines: Vec<String>,
    pub cursor_x: u16,
    pub cursor_y: u16,
}

#[derive(Clone, Debug)]
pub struct RawReplay {
    pub requested_offset: u64,
    pub available_offset: u64,
    pub end_offset: u64,
    pub truncated: bool,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug)]
pub enum StreamEvent {
    Output {
        start: u64,
        end: u64,
        bytes: Vec<u8>,
    },
    Resized {
        cols: u16,
        rows: u16,
        generation: u64,
        checkpoint: Vec<u8>,
    },
    Exited(ProcessExit),
    ControllerChanged {
        attachment_id: Option<String>,
        generation: u64,
    },
    TitleChanged {
        title: String,
    },
    ForegroundProcessChanged {
        process: Option<String>,
    },
}

pub struct TerminalAttachment {
    pub process: ProcessInfo,
    pub role: AttachmentRole,
    pub generation: u64,
    pub replay: RawReplay,
    pub events: Receiver<StreamEvent>,
    actor_tx: Sender<ActorMessage>,
    attachment_id: String,
    disconnect_tx: Option<Sender<()>>,
}

impl Drop for TerminalAttachment {
    fn drop(&mut self) {
        // Guard lifetime, not the lifetime of public event-receiver clones,
        // controls subscription cancellation. Wake a blocked controller send
        // before reliably queuing Detach on the possibly full actor channel.
        drop(self.disconnect_tx.take());
        let _ = self.actor_tx.send(ActorMessage::Detach {
            attachment_id: self.attachment_id.clone(),
        });
    }
}

/// A pending `wait` on a pipe process.
pub struct ProcessWait {
    /// Receives the exit once. Disconnects without a value if the process is
    /// terminated first.
    pub exit: Receiver<ProcessExit>,
    /// Disconnects when the process's actor stops (terminate or shutdown).
    pub actor_done: Receiver<()>,
}

impl ProcessWait {
    /// Blocks until the process exits; errors if it is terminated first.
    pub fn recv(&self) -> Result<ProcessExit> {
        crossbeam_channel::select_biased! {
            recv(self.exit) -> exit => exit.map_err(|_| anyhow!("terminated")),
            recv(self.actor_done) -> _ => self.exit.try_recv().map_err(|_| anyhow!("terminated")),
        }
    }
}

#[derive(Clone, Debug)]
pub struct CreatePty {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: HashMap<String, String>,
    pub group_id: String,
    pub title: String,
    pub cols: u16,
    pub rows: u16,
}

impl CreatePty {
    pub fn shell() -> Result<Self> {
        let program = default_shell();
        let title = PathBuf::from(&program)
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("shell")
            .to_string();
        Ok(Self {
            program,
            args: Vec::new(),
            cwd: env::current_dir()?,
            env: HashMap::new(),
            group_id: format!("local:{}", env::current_dir()?.display()),
            title,
            cols: DEFAULT_COLS,
            rows: DEFAULT_ROWS,
        })
    }
}

#[derive(Clone, Debug)]
pub struct CreatePipe {
    pub program: String,
    pub args: Vec<String>,
    /// Absolute.
    pub cwd: PathBuf,
    /// The child's whole environment; nothing is inherited from the daemon.
    pub env: HashMap<String, String>,
    pub group_id: String,
    /// Absolute. Truncated on open; receives every output byte.
    pub output_path: PathBuf,
    pub metadata: PipeMetadata,
}

pub struct TerminalService {
    terminals: Mutex<HashMap<TerminalId, Arc<TerminalHandle>>>,
    /// Failed-command escalation outlives record deletion. Shutdown waits for it.
    #[cfg(unix)]
    escalations: WaitGroup,
    created: AtomicU64,
    replay_capacity: usize,
}

impl Default for TerminalService {
    fn default() -> Self {
        Self::new(REPLAY_CAPACITY)
    }
}

impl TerminalService {
    pub fn new(replay_capacity: usize) -> Self {
        Self {
            terminals: Mutex::new(HashMap::new()),
            #[cfg(unix)]
            escalations: WaitGroup::new(),
            created: AtomicU64::new(0),
            replay_capacity,
        }
    }

    pub fn create_pty(&self, request: CreatePty) -> Result<ProcessInfo> {
        validate_size(request.cols, request.rows)?;
        validate_program(&request.program)?;
        let replay_capacity = self.replay_capacity;
        self.insert(|id, order| TerminalHandle::spawn_pty(id, order, request, replay_capacity))
    }

    /// Starts a pipe process.
    pub fn create_pipe(&self, request: CreatePipe) -> Result<ProcessInfo> {
        // Everything is checked before the output file is opened, so a
        // rejected request never creates or truncates it.
        validate_program(&request.program)?;
        if !request.cwd.is_absolute() {
            bail!("cwd must be absolute");
        }
        if !request.output_path.is_absolute() {
            bail!("output_path must be absolute");
        }
        validate_metadata(&request.metadata)?;
        self.release_finished();
        self.insert(|id, order| {
            TerminalHandle::spawn_pipe(
                id,
                order,
                request,
                #[cfg(unix)]
                self.escalations.clone(),
            )
        })
    }

    /// Exited processes stay registered so their output and exit can still be
    /// read, often by hundreds at once. Each starting process frees what the
    /// finished ones no longer use, so they hold no pipe and no exited thread.
    fn release_finished(&self) {
        let Ok(terminals) = self.terminals.lock() else {
            return;
        };
        let terminals: Vec<_> = terminals.values().cloned().collect();
        for terminal in terminals {
            terminal.release_finished();
        }
    }

    fn insert(
        &self,
        spawn: impl FnOnce(TerminalId, u64) -> Result<TerminalHandle>,
    ) -> Result<ProcessInfo> {
        let id = loop {
            // JSON clients can represent integers exactly only through 53 bits.
            let id = rand::random::<u64>() & ((1_u64 << 53) - 1);
            if id != 0
                && !self
                    .terminals
                    .lock()
                    .map_err(|_| anyhow!("terminal registry lock poisoned"))?
                    .contains_key(&id)
            {
                break id;
            }
        };
        let order = self.created.fetch_add(1, Ordering::Relaxed);
        let handle = spawn(id, order)?;
        let info = handle.info();
        self.terminals
            .lock()
            .map_err(|_| anyhow!("terminal registry lock poisoned"))?
            .insert(id, Arc::new(handle));
        Ok(info)
    }

    pub fn list(&self, mode: ProcessMode) -> Result<Vec<ProcessInfo>> {
        // Filter before refreshing, so a busy actor of the other mode never
        // delays this listing.
        let mut handles = self
            .terminals
            .lock()
            .map_err(|_| anyhow!("terminal registry lock poisoned"))?
            .values()
            .filter(|terminal| terminal.mode == mode)
            .cloned()
            .collect::<Vec<_>>();
        handles.sort_by_key(|terminal| terminal.order);
        Ok(handles
            .into_iter()
            .map(|terminal| terminal.refreshed_info())
            .collect())
    }

    /// One process of either mode.
    pub fn get(&self, id: TerminalId) -> Result<ProcessInfo> {
        Ok(self.handle(id)?.refreshed_info())
    }

    /// Registers a waiter for a pipe process's exit. If it has already exited,
    /// the exit is ready at once.
    pub fn wait(&self, id: TerminalId) -> Result<ProcessWait> {
        let process = self.pipe(id)?;
        let (reply, exit) = bounded(1);
        crossbeam_channel::select_biased! {
            send(process.actor_tx, ActorMessage::Wait { reply }) -> result => {
                result.map_err(|_| anyhow!("terminated"))?;
            }
            recv(process.actor_done) -> _ => bail!("terminated"),
        }
        Ok(ProcessWait {
            exit,
            actor_done: process.actor_done.clone(),
        })
    }

    /// Signals a pipe process and its process group. The process stays
    /// listed; signalling one that already exited is a no-op.
    pub fn signal(&self, id: TerminalId, signal: ProcessSignal) -> Result<()> {
        self.pipe(id)?
            .process
            .as_ref()
            .ok_or_else(|| anyhow!("process {id} cannot be signalled"))?
            .signal(signal)
    }

    /// Replaces a pipe process's metadata.
    pub fn set_metadata(&self, id: TerminalId, metadata: PipeMetadata) -> Result<()> {
        validate_metadata(&metadata)?;
        let process = self.pipe(id)?;
        let mut info = process
            .info
            .write()
            .map_err(|_| anyhow!("terminal info lock poisoned"))?;
        info.pipe
            .as_mut()
            .ok_or_else(|| anyhow!("process {id} is not a pipe process"))?
            .metadata = metadata;
        Ok(())
    }

    pub fn write(&self, id: TerminalId, bytes: Vec<u8>) -> Result<()> {
        self.write_for(id, None, bytes)
    }

    pub fn write_for(
        &self,
        id: TerminalId,
        attachment_id: Option<String>,
        bytes: Vec<u8>,
    ) -> Result<()> {
        if bytes.len() > MAX_INPUT_BYTES {
            bail!("input exceeds {MAX_INPUT_BYTES} byte limit");
        }
        self.pty(id)?.request(|reply| ActorMessage::Write {
            attachment_id,
            bytes,
            reply,
        })
    }

    pub fn resize(&self, id: TerminalId, cols: u16, rows: u16) -> Result<()> {
        self.resize_for(id, None, cols, rows)
    }

    pub fn resize_for(
        &self,
        id: TerminalId,
        attachment_id: Option<String>,
        cols: u16,
        rows: u16,
    ) -> Result<()> {
        let terminal = self.pty(id)?;
        validate_size(cols, rows)?;
        terminal.request(|reply| ActorMessage::Resize {
            attachment_id,
            cols,
            rows,
            reply,
        })
    }

    pub fn control(
        &self,
        id: TerminalId,
        attachment_id: String,
        cols: u16,
        rows: u16,
    ) -> Result<()> {
        let terminal = self.pty(id)?;
        validate_size(cols, rows)?;
        terminal.request(|reply| ActorMessage::Control {
            attachment_id,
            cols,
            rows,
            bytes: None,
            reply,
        })
    }

    pub fn input(
        &self,
        id: TerminalId,
        attachment_id: String,
        cols: u16,
        rows: u16,
        bytes: Vec<u8>,
    ) -> Result<()> {
        let terminal = self.pty(id)?;
        validate_size(cols, rows)?;
        if bytes.len() > MAX_INPUT_BYTES {
            bail!("input exceeds {MAX_INPUT_BYTES} byte limit");
        }
        terminal.request(|reply| ActorMessage::Control {
            attachment_id,
            cols,
            rows,
            bytes: Some(bytes),
            reply,
        })
    }

    pub fn snapshot(&self, id: TerminalId) -> Result<TerminalSnapshot> {
        self.pty(id)?
            .request(|reply| ActorMessage::Snapshot { reply })
    }

    pub fn read_rows(&self, id: TerminalId, rows: Option<u16>) -> Result<TerminalRows> {
        self.pty(id)?
            .request(|reply| ActorMessage::ReadRows { rows, reply })
    }

    /// Sets or clears (`None` or empty) the user title, which takes precedence
    /// over titles set by the terminal's programs.
    pub fn rename(&self, id: TerminalId, title: Option<String>) -> Result<()> {
        self.pty(id)?
            .request(|reply| ActorMessage::Rename { title, reply })
    }

    pub fn replay(&self, id: TerminalId, offset: u64) -> Result<RawReplay> {
        self.handle(id)?
            .request(|reply| ActorMessage::Replay { offset, reply })
    }

    pub fn attach(
        &self,
        id: TerminalId,
        offset: u64,
        attachment_id: String,
        role: AttachmentRole,
        takeover: bool,
    ) -> Result<TerminalAttachment> {
        let terminal = self.handle(id)?;
        let (reply_tx, reply_rx) = bounded(1);
        terminal
            .actor_tx
            .send(ActorMessage::Attach {
                offset,
                attachment_id: attachment_id.clone(),
                role,
                takeover,
                reply: reply_tx,
            })
            .map_err(|_| anyhow!("terminal actor stopped"))?;
        let attached = await_reply(&reply_rx, &terminal.actor_done)?;
        Ok(TerminalAttachment {
            process: terminal.info(),
            role,
            generation: attached.generation,
            replay: attached.replay,
            events: attached.events,
            actor_tx: terminal.actor_tx.clone(),
            attachment_id,
            disconnect_tx: Some(attached.disconnect_tx),
        })
    }

    pub fn terminate(&self, id: TerminalId) -> Result<()> {
        let terminal = self
            .terminals
            .lock()
            .map_err(|_| anyhow!("terminal registry lock poisoned"))?
            .remove(&id)
            .ok_or_else(|| anyhow!("process {id} not found"))?;
        terminal.shutdown()
    }

    /// Like `handle`, but for requests that need a terminal, which pipe processes lack.
    fn pty(&self, id: TerminalId) -> Result<Arc<TerminalHandle>> {
        let terminal = self.handle(id)?;
        if !terminal.mode.is_pty() {
            bail!("process {id} is a pipe process, which has no terminal");
        }
        Ok(terminal)
    }

    fn pipe(&self, id: TerminalId) -> Result<Arc<TerminalHandle>> {
        let process = self.handle(id)?;
        if process.mode != ProcessMode::Pipe {
            bail!("process {id} is a terminal, not a pipe process");
        }
        Ok(process)
    }

    fn handle(&self, id: TerminalId) -> Result<Arc<TerminalHandle>> {
        self.terminals
            .lock()
            .map_err(|_| anyhow!("terminal registry lock poisoned"))?
            .get(&id)
            .cloned()
            .ok_or_else(|| anyhow!("process {id} not found"))
    }

    pub(crate) fn shutdown(&self) {
        let terminals = self
            .terminals
            .lock()
            .map(|mut terminals| {
                terminals
                    .drain()
                    .map(|(_, terminal)| terminal)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        // Start every terminal's existing kill/join path before waiting for any
        // one terminal's potentially blocked PTY workers.
        thread::scope(|scope| {
            for terminal in terminals {
                scope.spawn(move || {
                    let _ = terminal.shutdown();
                });
            }
        });
    }
}

impl Drop for TerminalService {
    fn drop(&mut self) {
        self.shutdown();
        #[cfg(unix)]
        std::mem::take(&mut self.escalations).wait();
    }
}

struct TerminalHandle {
    /// Creation sequence number; orders `list` results.
    order: u64,
    mode: ProcessMode,
    actor_tx: Sender<ActorMessage>,
    /// Disconnects when the actor thread exits; never carries a message.
    actor_done: Receiver<()>,
    shutdown_tx: Mutex<Option<Sender<()>>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    /// Dropped at shutdown, before the joins, to cancel a pipe reader that a
    /// surviving descendant would otherwise keep blocked.
    cancel: Mutex<Option<Box<dyn Send>>>,
    /// Pipe only: the child, for `signal`.
    process: Option<Arc<pipe::Process>>,
    /// Unix PTY only: the unreaped child, for SIGKILL after an ignored SIGHUP.
    #[cfg(unix)]
    pty_child: Option<Arc<PtyChild>>,
    info: Arc<RwLock<ProcessInfo>>,
    joins: Mutex<Option<Vec<JoinHandle<()>>>>,
}

/// How long a PTY child may outlive the SIGHUP of `terminate` before SIGKILL.
#[cfg(unix)]
const PTY_KILL_GRACE: Duration = Duration::from_secs(3);

/// A Unix PTY child's PID while it is unreaped. The waiter clears it under the
/// lock as it reaps, so SIGKILL never reaches a recycled PID.
#[cfg(unix)]
struct PtyChild {
    pid: Mutex<Option<libc::pid_t>>,
    reaped: std::sync::Condvar,
}

#[cfg(unix)]
impl PtyChild {
    /// Reaps `child`: waits for it to exit without reaping it, then reaps it
    /// under the lock, so `escalate` sees either the zombie or no PID.
    fn reap(&self, child: &mut (dyn portable_pty::Child + Send + Sync)) -> io::Result<u32> {
        let pid = *self
            .pid
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let exited = pid.is_some_and(|pid| {
            loop {
                // SAFETY: waitid only writes to the zeroed siginfo it is given.
                let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
                let flags = libc::WEXITED | libc::WNOWAIT;
                if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) } == 0 {
                    break true;
                }
                if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    break false;
                }
            }
        });
        let mut guard = self
            .pid
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !exited {
            // Without the zombie to hold the PID, stop escalating before a wait
            // that could free it.
            guard.take();
            drop(guard);
            self.reaped.notify_all();
            return child.wait().map(|status| status.exit_code());
        }
        guard.take();
        let result = child.wait().map(|status| status.exit_code());
        drop(guard);
        self.reaped.notify_all();
        result
    }

    /// Kills the child and its process group if it is still running after `grace`.
    fn escalate(&self, grace: Duration) {
        let guard = self
            .pid
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (guard, _) = self
            .reaped
            .wait_timeout_while(guard, grace, |pid| pid.is_some())
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(pid) = *guard
            && pid > 0
            && !pipe::has_exited(pid as u32)
        {
            // SAFETY: portable-pty calls setsid in the child before exec, so the
            // unreaped child keeps both its PID and process group ID reserved
            // while the lock is held. Signal the child directly too, matching
            // pipe processes, in case it is no longer in that group.
            unsafe {
                libc::killpg(pid, libc::SIGKILL);
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
}

/// The actor thread and the channels other workers share with it.
struct ActorStart {
    actor_tx: Sender<ActorMessage>,
    actor_done: Receiver<()>,
    shutdown_tx: Sender<()>,
    shutdown: Receiver<()>,
    thread: JoinHandle<()>,
}

/// Starts the actor and waits for it to initialize. On error the actor has
/// stopped; the caller still owns, and must stop, the child.
fn start_actor(
    id: TerminalId,
    mode: ProcessMode,
    master: ActorMaster,
    writes: Sender<WriterMessage>,
    info: &Arc<RwLock<ProcessInfo>>,
    replay_capacity: usize,
    (cols, rows): (u16, u16),
) -> Result<ActorStart> {
    let (actor_tx, actor_rx) = bounded(ACTOR_QUEUE_CAPACITY);
    // Disconnecting this channel wakes every cancellable queue operation,
    // even when the actor cannot consume an ordinary shutdown message.
    let (shutdown_tx, shutdown) = bounded(0);
    let (init_tx, init_rx) = std_mpsc::sync_channel(1);
    let actor_info = Arc::clone(info);
    let actor_shutdown = shutdown.clone();
    let (actor_done_tx, actor_done) = bounded::<()>(0);
    let thread = thread::Builder::new()
        .name(format!("opencode-pty-actor-{id}"))
        .spawn(move || {
            let _actor_done = actor_done_tx;
            let result = run_actor(ActorConfig {
                mode,
                master,
                messages: actor_rx,
                writes,
                shutdown: actor_shutdown,
                info: actor_info,
                replay_capacity,
                cols,
                rows,
                init_tx,
            });
            if let Err(error) = result {
                eprintln!("terminal {id} actor failed: {error:#}");
            }
        })
        .context("failed to spawn terminal actor")?;
    let initialized = init_rx.recv();
    match initialized
        .map_err(|_| anyhow!("terminal actor stopped during initialization"))
        .and_then(|result| result.map_err(|error| anyhow!(error)))
    {
        Ok(()) => Ok(ActorStart {
            actor_tx,
            actor_done,
            shutdown_tx,
            shutdown,
            thread,
        }),
        Err(error) => {
            drop(shutdown_tx);
            let _ = thread.join();
            Err(error)
        }
    }
}

/// Variables that identify the terminal emulator the daemon was started from.
fn is_terminal_identity(key: &str) -> bool {
    // VS Code's git askpass variables (`VSCODE_GIT_*`) are kept: the inherited `GIT_ASKPASS`
    // needs them, so only its shell-integration markers are removed.
    const NAMES: [&str; 9] = [
        "TERM_PROGRAM",
        "TERM_PROGRAM_VERSION",
        "LC_TERMINAL",
        "LC_TERMINAL_VERSION",
        "WT_SESSION",
        "VTE_VERSION",
        "VSCODE_INJECTION",
        "VSCODE_SHELL_INTEGRATION",
        "VSCODE_NONCE",
    ];
    const PREFIXES: [&str; 6] = [
        "WARP_", "ITERM_", "KITTY_", "KONSOLE_", "WEZTERM_", "GHOSTTY_",
    ];
    NAMES.contains(&key) || PREFIXES.iter().any(|prefix| key.starts_with(prefix))
}

impl TerminalHandle {
    fn spawn_pty(
        id: TerminalId,
        order: u64,
        request: CreatePty,
        replay_capacity: usize,
    ) -> Result<Self> {
        let pty_system = native_pty_system();
        let size = PtySize {
            rows: request.rows,
            cols: request.cols,
            pixel_width: 0,
            pixel_height: 0,
        };
        // openpty marks the descriptors close-on-exec only after opening them.
        #[cfg(unix)]
        let pair = pipe::without_spawn(|| pty_system.openpty(size));
        #[cfg(not(unix))]
        let pair = pty_system.openpty(size);
        let pair = pair.context("failed to open PTY")?;

        let mut command = CommandBuilder::new(&request.program);
        command.args(request.args.iter());
        command.cwd(&request.cwd);
        // The daemon may have been started from another terminal; its identity must not leak
        // into this PTY, or shell prompts and TUIs emit that terminal's escape sequences.
        std::env::vars_os()
            .map(|(key, _)| key)
            .filter(|key| key.to_str().is_some_and(is_terminal_identity))
            .for_each(|key| command.env_remove(key));
        for (key, value) in &request.env {
            command.env(key, value);
        }
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");

        let child = pair
            .slave
            .spawn_command(command)
            .with_context(|| format!("failed to spawn {}", request.program))?;
        let pid = child.process_id();
        let killer = child.clone_killer();
        let mut reader = pair
            .master
            .try_clone_reader()
            .context("failed to clone PTY reader")?;
        let writer = pair
            .master
            .take_writer()
            .context("failed to take PTY writer")?;
        drop(pair.slave);

        let info = Arc::new(RwLock::new(ProcessInfo {
            pty: Some(PtyInfo {
                title: request.title.clone(),
                user_title: None,
                foreground_process: None,
                cols: request.cols,
                rows: request.rows,
            }),
            ..new_info(
                id,
                ProcessMode::Pty,
                pid,
                &request.program,
                &request.args,
                &request.cwd,
                &request.group_id,
            )
        }));

        let (writer_tx, writer_rx) = bounded(WRITER_QUEUE_CAPACITY);
        #[cfg(windows)]
        let (close_tx, close_rx) = bounded(1);
        let actor = start_actor(
            id,
            ProcessMode::Pty,
            ActorMaster {
                pty: Some(pair.master),
                #[cfg(windows)]
                close_tx: Some(close_tx),
            },
            writer_tx,
            &info,
            replay_capacity,
            (request.cols, request.rows),
        );
        let actor = match actor {
            Ok(actor) => actor,
            Err(error) => {
                let mut killer = killer;
                let _ = killer.kill();
                return Err(error);
            }
        };

        let writer_actor_tx = actor.actor_tx.clone();
        let writer_shutdown = actor.shutdown.clone();
        let writer_thread = thread::Builder::new()
            .name(format!("opencode-pty-writer-{id}"))
            .spawn(move || run_writer(writer, writer_rx, writer_actor_tx, writer_shutdown))
            .context("failed to spawn terminal writer")?;

        let reader_actor_tx = actor.actor_tx.clone();
        let reader_thread = thread::Builder::new()
            .name(format!("opencode-pty-reader-{id}"))
            .spawn(move || {
                let mut buffer = [0_u8; 8192];
                let mut forwarding = true;
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) => {
                            let _ = reader_actor_tx.send(ActorMessage::ReaderEof);
                            break;
                        }
                        Ok(length) => {
                            if forwarding {
                                forwarding = reader_actor_tx
                                    .send(ActorMessage::output(buffer[..length].to_vec()))
                                    .is_ok();
                                #[cfg(unix)]
                                if !forwarding {
                                    break;
                                }
                            }
                            // On Windows, ClosePseudoConsole can wait for its
                            // output pipe to drain. Once the actor stops, keep
                            // this sole reader draining without forwarding.
                        }
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        #[cfg(unix)]
                        Err(error) if error.raw_os_error() == Some(libc::EIO) => {
                            let _ = reader_actor_tx.send(ActorMessage::ReaderEof);
                            break;
                        }
                        Err(error) => {
                            let _ =
                                reader_actor_tx.send(ActorMessage::ReaderFailed(error.to_string()));
                            break;
                        }
                    }
                }
            })
            .context("failed to spawn terminal reader")?;

        #[cfg(unix)]
        let pty_child = Arc::new(PtyChild {
            pid: Mutex::new(
                pid.and_then(|pid| libc::pid_t::try_from(pid).ok())
                    .filter(|&pid| pid > 0),
            ),
            reaped: std::sync::Condvar::new(),
        });
        #[cfg(unix)]
        let wait_pty_child = Arc::clone(&pty_child);
        let wait_actor_tx = actor.actor_tx.clone();
        let wait_thread = thread::Builder::new()
            .name(format!("opencode-pty-wait-{id}"))
            .spawn(move || {
                #[cfg(windows)]
                windows::wait_and_close(child, wait_actor_tx, close_rx);
                #[cfg(unix)]
                {
                    let mut child = child;
                    let result = wait_pty_child.reap(child.as_mut()).map(Some);
                    let _ = wait_actor_tx.send(ActorMessage::ChildExited(
                        result.map_err(|error| error.to_string()),
                    ));
                }
            })
            .context("failed to spawn terminal child waiter")?;

        Ok(Self {
            order,
            mode: ProcessMode::Pty,
            actor_tx: actor.actor_tx,
            actor_done: actor.actor_done,
            shutdown_tx: Mutex::new(Some(actor.shutdown_tx)),
            killer: Mutex::new(killer),
            cancel: Mutex::new(None),
            process: None,
            #[cfg(unix)]
            pty_child: Some(pty_child),
            info,
            joins: Mutex::new(Some(vec![
                actor.thread,
                writer_thread,
                reader_thread,
                wait_thread,
            ])),
        })
    }

    fn info(&self) -> ProcessInfo {
        self.info
            .read()
            .map(|info| info.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }

    /// The info, with a PTY's foreground process refreshed first.
    fn refreshed_info(&self) -> ProcessInfo {
        // Windows has no foreground query; do not wait behind actor
        // backpressure just to read its already-cached metadata.
        // The refresh fails only once the actor has stopped, as when `terminate`
        // runs after `list` or `get` took this handle; the cached info is then final.
        #[cfg(not(windows))]
        if self.mode.is_pty() {
            let _ = self.request(|reply| ActorMessage::RefreshForegroundProcess { reply });
        }
        self.info()
    }

    fn request<T>(&self, make: impl FnOnce(Reply<Result<T>>) -> ActorMessage) -> Result<T> {
        let (reply_tx, reply_rx) = bounded(1);
        self.actor_tx
            .send(make(reply_tx))
            .map_err(|_| anyhow!("terminal actor stopped"))?;
        await_reply(&reply_rx, &self.actor_done)
    }

    /// Joins the worker threads that already ended, which never blocks, and
    /// drops the cancel pipe once only the actor is left, as nothing reads it
    /// any more. A thread left unjoined keeps its stack after it ends. A
    /// shutdown holds `joins` while it waits for its threads, so a busy
    /// process is skipped rather than waited for; the next spawn retries it.
    fn release_finished(&self) {
        let Ok(mut joins) = self.joins.try_lock() else {
            return;
        };
        let Some(handles) = joins.as_mut() else {
            return;
        };
        if !handles.iter().any(JoinHandle::is_finished) {
            return;
        }
        let (finished, running): (Vec<_>, Vec<_>) =
            handles.drain(..).partition(JoinHandle::is_finished);
        *handles = running;
        for handle in finished {
            let _ = handle.join();
        }
        if handles.len() <= 1 {
            self.cancel
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
        }
    }

    fn shutdown(&self) -> Result<()> {
        // Keep this guard through the joins: concurrent shutdown callers must
        // not return early or signal the child again after it has been reaped.
        let mut joins = self
            .joins
            .lock()
            .map_err(|_| anyhow!("terminal join lock poisoned"))?;
        let Some(handles) = joins.take() else {
            return Ok(());
        };
        self.shutdown_tx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Ok(mut killer) = self.killer.lock() {
            let _ = killer.kill();
        }
        // portable-pty's killer only sends SIGHUP, which a program may ignore.
        #[cfg(unix)]
        if let Some(child) = &self.pty_child {
            child.escalate(PTY_KILL_GRACE);
        }
        self.cancel
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        for join in handles {
            let _ = join.join();
        }
        Ok(())
    }
}

/// Info for a new process, without its `pty` or `pipe` group.
fn new_info(
    id: TerminalId,
    mode: ProcessMode,
    pid: Option<u32>,
    program: &str,
    args: &[String],
    cwd: &std::path::Path,
    group_id: &str,
) -> ProcessInfo {
    ProcessInfo {
        id,
        mode,
        pid,
        command: std::iter::once(program.to_string())
            .chain(args.iter().cloned())
            .collect(),
        cwd: cwd.to_path_buf(),
        group_id: group_id.to_string(),
        lifecycle: TerminalLifecycle::Running,
        output_head: 0,
        output_tail: 0,
        started_at: unix_ms(),
        exited_at: None,
        pty: None,
        pipe: None,
    }
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

type Reply<T> = Sender<T>;

/// A request accepted into the actor queue may never be handled: shutdown
/// overtakes queued work, and a stopped actor's buffered messages (with their
/// reply senders) stay alive while other handles hold queue senders. Waiting on
/// the actor's lifetime as well as the reply keeps callers from blocking forever.
fn await_reply<T>(reply: &Receiver<Result<T>>, actor_done: &Receiver<()>) -> Result<T> {
    crossbeam_channel::select_biased! {
        recv(reply) -> result => result.map_err(|_| anyhow!("terminal actor dropped response"))?,
        recv(actor_done) -> _ => reply
            .try_recv()
            .map_err(|_| anyhow!("terminal actor stopped"))?,
    }
}

enum ActorMessage {
    /// `newlines` counts the `\n` bytes of `bytes` that reached the output
    /// file; always 0 for PTYs.
    Output {
        bytes: Vec<u8>,
        newlines: u64,
    },
    ReaderEof,
    ReaderFailed(String),
    WriterFailed(String),
    ChildExited(Result<Option<u32>, String>),
    /// A pipe process ended by a signal; the value is the signal's name.
    ChildKilled(String),
    /// Writing the `output_path` file failed; it stops at this point.
    OutputFileFailed(String),
    #[cfg(not(windows))]
    RefreshForegroundProcess {
        reply: Reply<Result<()>>,
    },
    Write {
        attachment_id: Option<String>,
        bytes: Vec<u8>,
        reply: Reply<Result<()>>,
    },
    Resize {
        attachment_id: Option<String>,
        cols: u16,
        rows: u16,
        reply: Reply<Result<()>>,
    },
    Control {
        attachment_id: String,
        cols: u16,
        rows: u16,
        bytes: Option<Vec<u8>>,
        reply: Reply<Result<()>>,
    },
    Snapshot {
        reply: Reply<Result<TerminalSnapshot>>,
    },
    ReadRows {
        rows: Option<u16>,
        reply: Reply<Result<TerminalRows>>,
    },
    Rename {
        title: Option<String>,
        reply: Reply<Result<()>>,
    },
    Replay {
        offset: u64,
        reply: Reply<Result<RawReplay>>,
    },
    Attach {
        offset: u64,
        attachment_id: String,
        role: AttachmentRole,
        takeover: bool,
        reply: Reply<Result<Attached>>,
    },
    Detach {
        attachment_id: String,
    },
    /// Replies once with the final exit, at once if it is already known.
    Wait {
        reply: Sender<ProcessExit>,
    },
}

impl ActorMessage {
    fn output(bytes: Vec<u8>) -> Self {
        Self::Output { bytes, newlines: 0 }
    }
}

struct Attached {
    generation: u64,
    replay: RawReplay,
    events: Receiver<StreamEvent>,
    disconnect_tx: Sender<()>,
}

struct Subscriber {
    events: Sender<StreamEvent>,
    disconnected: Receiver<()>,
    role: AttachmentRole,
    last_control: u64,
}

impl Subscriber {
    fn is_disconnected(&self) -> bool {
        matches!(
            self.disconnected.try_recv(),
            Err(crossbeam_channel::TryRecvError::Disconnected)
        )
    }
}

enum WriterMessage {
    Bytes(Vec<u8>),
}

struct ActorMaster {
    pty: Option<Box<dyn MasterPty + Send>>,
    #[cfg(windows)]
    close_tx: Option<Sender<Box<dyn MasterPty + Send>>>,
}

impl ActorMaster {
    /// A master for a process with no terminal.
    fn pipe() -> Self {
        Self {
            pty: None,
            #[cfg(windows)]
            close_tx: None,
        }
    }

    fn get(&self) -> Result<&(dyn MasterPty + Send)> {
        self.pty
            .as_deref()
            .ok_or_else(|| anyhow!("terminal child has exited"))
    }

    #[cfg(windows)]
    fn close(&mut self) -> Result<()> {
        let Some(master) = self.pty.take() else {
            return Ok(());
        };
        let Some(close_tx) = &self.close_tx else {
            // Only PTYs have a close worker; a pipe process has no master.
            return Ok(());
        };
        // A capacity-one channel receives this unique master exactly once;
        // handoff cannot wait on ClosePseudoConsole or PTY output drainage.
        if let Err(error) = close_tx.send(master) {
            // Keep ownership on failure. The actor stops receiving before
            // dropping this fallback master, so its reader can still drain.
            self.pty = Some(error.0);
            bail!("terminal close worker stopped");
        }
        Ok(())
    }
}

impl Drop for ActorMaster {
    fn drop(&mut self) {
        #[cfg(windows)]
        let _ = self.close();
    }
}

struct ActorConfig {
    mode: ProcessMode,
    master: ActorMaster,
    messages: Receiver<ActorMessage>,
    writes: Sender<WriterMessage>,
    shutdown: Receiver<()>,
    info: Arc<RwLock<ProcessInfo>>,
    replay_capacity: usize,
    cols: u16,
    rows: u16,
    init_tx: std_mpsc::SyncSender<std::result::Result<(), String>>,
}

fn run_actor(config: ActorConfig) -> Result<()> {
    let ActorConfig {
        mode,
        master,
        messages,
        writes,
        shutdown,
        info,
        replay_capacity,
        cols,
        rows,
        init_tx,
    } = config;
    #[cfg(windows)]
    let mut master = master;
    // Pipe processes have no terminal: no emulator, replies, title or size.
    let mut terminal = match mode {
        ProcessMode::Pty => Some(Terminal::new(TerminalOptions {
            cols,
            rows,
            max_scrollback: replay_capacity,
        })?),
        ProcessMode::Pipe => None,
    };

    let create_title = info
        .read()
        .map_err(|_| anyhow!("terminal info lock poisoned"))?
        .pty
        .as_ref()
        .map(|pty| pty.title.clone())
        .unwrap_or_default();
    let mut osc_title = None::<String>;
    let mut replay = ReplayBuffer::new(replay_capacity);
    let mut subscribers = HashMap::<String, Subscriber>::new();
    let mut controller = None::<String>;
    let mut controller_generation = 0_u64;
    let mut child_exit = None::<std::result::Result<(Option<u32>, Option<String>), String>>;
    let mut reader_eof = false;
    let mut final_exit = None::<ProcessExit>;
    let mut waiters = Vec::<Sender<ProcessExit>>::new();
    let mut output_lines = 0_u64;
    let mut pending_message = None;
    let _ = init_tx.send(Ok(()));

    let result = loop {
        match receive_actor_message(&messages, &mut pending_message, &shutdown) {
            #[cfg(not(windows))]
            Ok(ActorMessage::RefreshForegroundProcess { reply }) => {
                if let Ok(master) = master.get() {
                    publish_foreground_process(
                        &shutdown,
                        master,
                        &info,
                        &mut subscribers,
                        &mut controller,
                        &mut controller_generation,
                    );
                }
                let _ = reply.send(Ok(()));
            }
            Ok(ActorMessage::Output { bytes, newlines }) => {
                let (start, end) = replay.append(&bytes);
                output_lines += newlines;
                if let Some(terminal) = terminal.as_mut() {
                    terminal.vt_write(&bytes);
                    // Once the Windows master is handed off for closing, the writer
                    // may already have stopped; replies to the closing console are
                    // discarded so final output still reaches the real EOF.
                    #[cfg(windows)]
                    let closing = master.get().is_err();
                    #[cfg(not(windows))]
                    let closing = false;
                    if closing {
                        terminal.take_writes();
                    } else if let Err(error) = forward_replies(terminal, &writes, &shutdown) {
                        break Err(error);
                    }
                }
                update_offsets(&info, &replay, output_lines);
                broadcast(
                    &shutdown,
                    &mut subscribers,
                    &mut controller,
                    &mut controller_generation,
                    StreamEvent::Output { start, end, bytes },
                );
                if let Some(title) = terminal.as_mut().and_then(Terminal::take_title) {
                    osc_title = Some(title).filter(|title| !title.is_empty());
                    if let Ok(Some(title)) =
                        refresh_title(&info, None, osc_title.as_deref(), &create_title)
                    {
                        broadcast(
                            &shutdown,
                            &mut subscribers,
                            &mut controller,
                            &mut controller_generation,
                            StreamEvent::TitleChanged { title },
                        );
                    }
                }
            }
            Ok(ActorMessage::Write {
                attachment_id,
                bytes,
                reply,
            }) => {
                let result =
                    authorize_controller(&controller, attachment_id.as_deref()).and_then(|_| {
                        #[cfg(windows)]
                        master.get()?;
                        queue_write(&writes, &shutdown, bytes)
                    });
                let _ = reply.send(result);
            }
            Ok(ActorMessage::Resize {
                attachment_id,
                cols,
                rows,
                reply,
            }) => {
                let result = (|| {
                    authorize_controller(&controller, attachment_id.as_deref())?;
                    let terminal = emulator(&mut terminal)?;
                    master.get()?.resize(PtySize {
                        rows,
                        cols,
                        pixel_width: 0,
                        pixel_height: 0,
                    })?;
                    let resized = terminal.resize(cols, rows);
                    forward_replies(terminal, &writes, &shutdown)?;
                    resized?;
                    if let Ok(mut value) = info.write()
                        && let Some(pty) = value.pty.as_mut()
                    {
                        pty.cols = cols;
                        pty.rows = rows;
                    }
                    let generation = controller_generation;
                    let checkpoint = make_checkpoint(terminal)?;
                    broadcast(
                        &shutdown,
                        &mut subscribers,
                        &mut controller,
                        &mut controller_generation,
                        StreamEvent::Resized {
                            cols,
                            rows,
                            generation,
                            checkpoint,
                        },
                    );
                    Ok(())
                })();
                let _ = reply.send(result);
            }
            Ok(ActorMessage::Control {
                attachment_id,
                cols,
                rows,
                bytes,
                reply,
            }) => {
                let result = (|| {
                    if !subscribers.contains_key(&attachment_id) {
                        bail!("attachment {attachment_id} is not subscribed");
                    }
                    if controller.as_ref() != Some(&attachment_id) {
                        if let Some(current) = controller.as_ref()
                            && let Some(subscriber) = subscribers.get_mut(current)
                        {
                            subscriber.role = AttachmentRole::Observer;
                        }
                        controller_generation = controller_generation.saturating_add(1);
                        controller = Some(attachment_id.clone());
                        if let Some(subscriber) = subscribers.get_mut(&attachment_id) {
                            subscriber.role = AttachmentRole::Controller;
                            subscriber.last_control = controller_generation;
                        }
                        let generation = controller_generation;
                        broadcast(
                            &shutdown,
                            &mut subscribers,
                            &mut controller,
                            &mut controller_generation,
                            StreamEvent::ControllerChanged {
                                attachment_id: Some(attachment_id.clone()),
                                generation,
                            },
                        );
                    }
                    let changed = info
                        .read()
                        .map(|value| {
                            value
                                .pty
                                .as_ref()
                                .is_none_or(|pty| pty.cols != cols || pty.rows != rows)
                        })
                        .unwrap_or(true);
                    if changed {
                        let terminal = emulator(&mut terminal)?;
                        master.get()?.resize(PtySize {
                            rows,
                            cols,
                            pixel_width: 0,
                            pixel_height: 0,
                        })?;
                        let resized = terminal.resize(cols, rows);
                        forward_replies(terminal, &writes, &shutdown)?;
                        resized?;
                        if let Ok(mut value) = info.write()
                            && let Some(pty) = value.pty.as_mut()
                        {
                            pty.cols = cols;
                            pty.rows = rows;
                        }
                        let generation = controller_generation;
                        let checkpoint = make_checkpoint(terminal)?;
                        broadcast(
                            &shutdown,
                            &mut subscribers,
                            &mut controller,
                            &mut controller_generation,
                            StreamEvent::Resized {
                                cols,
                                rows,
                                generation,
                                checkpoint,
                            },
                        );
                    }
                    if let Some(bytes) = bytes {
                        #[cfg(windows)]
                        master.get()?;
                        queue_write(&writes, &shutdown, bytes)?;
                    }
                    Ok(())
                })();
                let _ = reply.send(result);
            }
            Ok(ActorMessage::Snapshot { reply }) => {
                let _ = reply.send(
                    emulator(&mut terminal).and_then(|terminal| make_snapshot(terminal, &info)),
                );
            }
            Ok(ActorMessage::ReadRows { rows, reply }) => {
                let result = (|| {
                    let terminal = emulator(&mut terminal)?;
                    Ok(TerminalRows {
                        lines: format_rows(terminal, rows)?,
                        process: info
                            .read()
                            .map_err(|_| anyhow!("terminal info lock poisoned"))?
                            .clone(),
                        cursor_x: terminal.cursor_x()?,
                        cursor_y: terminal.cursor_y()?,
                    })
                })();
                let _ = reply.send(result);
            }
            Ok(ActorMessage::Rename { title, reply }) => {
                let result = refresh_title(
                    &info,
                    Some(title.filter(|title| !title.is_empty())),
                    osc_title.as_deref(),
                    &create_title,
                );
                if let Ok(Some(title)) = &result {
                    broadcast(
                        &shutdown,
                        &mut subscribers,
                        &mut controller,
                        &mut controller_generation,
                        StreamEvent::TitleChanged {
                            title: title.clone(),
                        },
                    );
                }
                let _ = reply.send(result.map(|_| ()));
            }
            Ok(ActorMessage::Replay { offset, reply }) => {
                let _ = reply.send(replay.read_from(offset));
            }
            Ok(ActorMessage::Attach {
                offset,
                attachment_id,
                role,
                takeover,
                reply,
            }) => {
                let result = (|| {
                    if role == AttachmentRole::Controller {
                        if let Some(current) = controller.as_ref() {
                            if current != &attachment_id && !takeover {
                                bail!("terminal already has controller {current}");
                            }
                            if current != &attachment_id
                                && let Some(subscriber) = subscribers.get_mut(current)
                            {
                                subscriber.role = AttachmentRole::Observer;
                            }
                        }
                        if controller.as_ref() != Some(&attachment_id) {
                            controller_generation = controller_generation.saturating_add(1);
                            controller = Some(attachment_id.clone());
                        }
                    }
                    let replay = replay.read_from(offset)?;
                    let (events_tx, events) = bounded(SUBSCRIBER_QUEUE_CAPACITY);
                    let (disconnect_tx, disconnected) = bounded(0);
                    subscribers.insert(
                        attachment_id.clone(),
                        Subscriber {
                            events: events_tx.clone(),
                            disconnected,
                            role,
                            last_control: if role == AttachmentRole::Controller {
                                controller_generation
                            } else {
                                0
                            },
                        },
                    );
                    if role == AttachmentRole::Controller {
                        let controller_id = controller.clone();
                        let generation = controller_generation;
                        broadcast(
                            &shutdown,
                            &mut subscribers,
                            &mut controller,
                            &mut controller_generation,
                            StreamEvent::ControllerChanged {
                                attachment_id: controller_id,
                                generation,
                            },
                        );
                    }
                    if let Some(exit) = &final_exit {
                        // This fresh receiver is still actor-owned and has at
                        // most its initial ControllerChanged event queued.
                        let _ = events_tx.send(StreamEvent::Exited(exit.clone()));
                    }
                    Ok(Attached {
                        generation: controller_generation,
                        replay,
                        events,
                        disconnect_tx,
                    })
                })();
                let _ = reply.send(result);
            }
            Ok(ActorMessage::Detach { attachment_id }) => {
                // A stale guard may share a string ID with a newer attachment.
                // Its queued message must not remove the newer, still-live guard.
                let removed = if subscribers
                    .get(&attachment_id)
                    .is_some_and(Subscriber::is_disconnected)
                {
                    subscribers.remove(&attachment_id)
                } else {
                    None
                };
                if removed.is_some() && controller.as_ref() == Some(&attachment_id) {
                    controller_generation = controller_generation.saturating_add(1);
                    controller = promote_latest(&mut subscribers, controller_generation);
                    let generation = controller_generation;
                    let attachment_id = controller.clone();
                    broadcast(
                        &shutdown,
                        &mut subscribers,
                        &mut controller,
                        &mut controller_generation,
                        StreamEvent::ControllerChanged {
                            attachment_id,
                            generation,
                        },
                    );
                }
            }
            Ok(ActorMessage::Wait { reply }) => match &final_exit {
                Some(exit) => {
                    let _ = reply.try_send(exit.clone());
                }
                None => waiters.push(reply),
            },
            Ok(ActorMessage::OutputFileFailed(message)) => {
                if let Ok(mut value) = info.write()
                    && let Some(pipe) = value.pipe.as_mut()
                {
                    pipe.output_error = Some(message);
                }
            }
            Ok(ActorMessage::ChildKilled(signal)) => {
                child_exit = Some(Ok((None, Some(signal))));
            }
            Ok(ActorMessage::ChildExited(result)) => {
                child_exit = Some(result.map(|exit_code| (exit_code, None)));
                // ConPTY keeps its output pipe open until HPCON is closed.
                // The wait worker closes it while this actor and the reader
                // keep processing output, including the real final EOF.
                #[cfg(windows)]
                if let Err(error) = master.close() {
                    break Err(error);
                }
            }
            Ok(ActorMessage::ReaderFailed(message)) if mode == ProcessMode::Pipe => {
                // The pipe reader has stopped and closed the output file, so
                // nothing more can arrive: let the exit still be published,
                // and report the failure where the exit carries it.
                reader_eof = true;
                if let Ok(mut value) = info.write()
                    && let Some(pipe) = value.pipe.as_mut()
                {
                    pipe.output_error
                        .get_or_insert_with(|| format!("failed to read process output: {message}"));
                }
            }
            Ok(ActorMessage::ReaderFailed(message)) | Ok(ActorMessage::WriterFailed(message)) => {
                // Closing ConPTY can finish a pending write with BrokenPipe
                // after the final exit event. Never overwrite a published exit.
                if final_exit.is_none()
                    && let Ok(mut value) = info.write()
                {
                    value.lifecycle = TerminalLifecycle::Failed { message };
                }
            }
            Ok(ActorMessage::ReaderEof) => reader_eof = true,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                break Ok(());
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
        }
        if reader_eof
            && final_exit.is_none()
            && let Some(result) = child_exit.take()
        {
            let (exit_code, signal) = result.clone().unwrap_or_default();
            let mut exit = ProcessExit {
                exit_code,
                signal,
                final_offset: replay.tail,
                output_lines: (mode == ProcessMode::Pipe).then_some(output_lines),
                output_error: None,
                exited_at: unix_ms(),
            };
            if let Ok(mut value) = info.write() {
                value.lifecycle = match result {
                    Ok((exit_code, signal)) => TerminalLifecycle::Exited { exit_code, signal },
                    Err(message) => TerminalLifecycle::Failed { message },
                };
                exit.exited_at = exit.exited_at.max(value.started_at);
                value.exited_at = Some(exit.exited_at);
                exit.output_error = value
                    .pipe
                    .as_ref()
                    .and_then(|pipe| pipe.output_error.clone());
            }
            for waiter in waiters.drain(..) {
                let _ = waiter.try_send(exit.clone());
            }
            broadcast(
                &shutdown,
                &mut subscribers,
                &mut controller,
                &mut controller_generation,
                StreamEvent::Exited(exit.clone()),
            );
            final_exit = Some(exit);
        }
    };
    // Release senders blocked on the actor queue before closing ConPTY. Its
    // synchronous close may need the reader to continue draining final output.
    drop(messages);
    drop(terminal);
    drop(master);
    drop(writes);
    if matches!(
        shutdown.try_recv(),
        Err(crossbeam_channel::TryRecvError::Disconnected)
    ) {
        // Interrupted terminal-generated replies are expected during shutdown.
        Ok(())
    } else {
        result
    }
}

fn emulator(terminal: &mut Option<Terminal>) -> Result<&mut Terminal> {
    terminal
        .as_mut()
        .ok_or_else(|| anyhow!("pipe processes have no terminal"))
}

fn receive_actor_message(
    messages: &Receiver<ActorMessage>,
    pending: &mut Option<ActorMessage>,
    shutdown: &Receiver<()>,
) -> std::result::Result<ActorMessage, crossbeam_channel::RecvTimeoutError> {
    if matches!(
        shutdown.try_recv(),
        Err(crossbeam_channel::TryRecvError::Disconnected)
    ) {
        return Err(crossbeam_channel::RecvTimeoutError::Disconnected);
    }
    let message = match pending.take() {
        Some(message) => message,
        None => crossbeam_channel::select_biased! {
            recv(shutdown) -> _ => return Err(crossbeam_channel::RecvTimeoutError::Disconnected),
            recv(messages) -> message => message.map_err(|_| crossbeam_channel::RecvTimeoutError::Disconnected)?,
        },
    };
    let ActorMessage::Output {
        mut bytes,
        mut newlines,
    } = message
    else {
        return Ok(message);
    };
    let deadline = Instant::now() + OUTPUT_BATCH_DELAY;
    while bytes.len() < OUTPUT_BATCH_BYTES {
        match messages.recv_deadline(deadline) {
            Ok(ActorMessage::Output {
                bytes: next,
                newlines: next_newlines,
            }) => {
                bytes.extend(next);
                newlines += next_newlines;
            }
            Ok(message) => {
                *pending = Some(message);
                break;
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout)
            | Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(ActorMessage::Output { bytes, newlines })
}

#[cfg(not(windows))]
fn publish_foreground_process(
    shutdown: &Receiver<()>,
    master: &dyn MasterPty,
    info: &Arc<RwLock<ProcessInfo>>,
    subscribers: &mut HashMap<String, Subscriber>,
    controller: &mut Option<String>,
    controller_generation: &mut u64,
) {
    let process = foreground_process(master);
    let changed = if let Ok(mut value) = info.write()
        && let Some(value) = value.pty.as_mut()
    {
        if value.foreground_process == process {
            false
        } else {
            value.foreground_process = process.clone();
            true
        }
    } else {
        false
    };
    if changed {
        broadcast(
            shutdown,
            subscribers,
            controller,
            controller_generation,
            StreamEvent::ForegroundProcessChanged { process },
        );
    }
}

#[cfg(target_os = "linux")]
fn foreground_process(master: &dyn MasterPty) -> Option<String> {
    let foreground_group = master.process_group_leader()?;
    let tty = master.tty_name();
    let processes = std::fs::read_dir("/proc")
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
        .filter_map(read_process)
        .collect::<Vec<_>>();
    let parents = processes
        .iter()
        .map(|process| (process.pid, process.ppid))
        .collect::<HashMap<_, _>>();
    let mut group = processes
        .iter()
        .filter(|process| process.pgrp == foreground_group)
        .collect::<Vec<_>>();
    if let Some(tty) = tty {
        let attached = group
            .iter()
            .copied()
            .filter(|process| process_attached_to_tty(process.pid, &tty))
            .collect::<Vec<_>>();
        if !attached.is_empty() {
            group = attached;
        }
    }
    group
        .into_iter()
        .max_by_key(|process| (process_depth(process.pid, &parents), process.pid))
        .map(|process| process.name.clone())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn foreground_process(_master: &dyn MasterPty) -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
struct ProcStat {
    pid: i32,
    ppid: i32,
    pgrp: i32,
    name: String,
}

#[cfg(target_os = "linux")]
fn read_process(pid: i32) -> Option<ProcStat> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields = stat
        .get(stat.rfind(") ")? + 2..)?
        .split_whitespace()
        .collect::<Vec<_>>();
    Some(ProcStat {
        pid,
        ppid: fields.get(1)?.parse().ok()?,
        pgrp: fields.get(2)?.parse().ok()?,
        name: std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .ok()?
            .trim()
            .to_string(),
    })
}

#[cfg(target_os = "linux")]
fn process_attached_to_tty(pid: i32, tty: &std::path::Path) -> bool {
    [0, 1, 2]
        .into_iter()
        .any(|fd| std::fs::read_link(format!("/proc/{pid}/fd/{fd}")).is_ok_and(|path| path == tty))
}

#[cfg(target_os = "linux")]
fn process_depth(pid: i32, parents: &HashMap<i32, i32>) -> usize {
    let mut current = pid;
    let mut seen = HashSet::new();
    while current > 0 && seen.insert(current) {
        let Some(parent) = parents.get(&current) else {
            break;
        };
        current = *parent;
    }
    seen.len()
}

// Forward effects immediately after each native mutation, even if it reports an
// error. In particular, resize notifications must precede any accompanying input.
// Actual PTY I/O remains on the single writer thread, never inside a callback.
fn forward_replies(
    terminal: &mut Terminal,
    writes: &Sender<WriterMessage>,
    shutdown: &Receiver<()>,
) -> Result<()> {
    for response in terminal.take_writes() {
        queue_write(writes, shutdown, response)?;
    }
    Ok(())
}

fn queue_write(
    writes: &Sender<WriterMessage>,
    shutdown: &Receiver<()>,
    bytes: Vec<u8>,
) -> Result<()> {
    crossbeam_channel::select_biased! {
        recv(shutdown) -> _ => bail!("terminal is stopping"),
        send(writes, WriterMessage::Bytes(bytes)) -> result => result.map_err(|_| anyhow!("terminal writer stopped")),
    }
}

fn run_writer(
    mut writer: Box<dyn Write + Send>,
    writer_rx: Receiver<WriterMessage>,
    actor_tx: Sender<ActorMessage>,
    shutdown: Receiver<()>,
) {
    loop {
        let message = crossbeam_channel::select_biased! {
            recv(shutdown) -> _ => break,
            recv(writer_rx) -> message => match message {
                Ok(message) => message,
                Err(_) => break,
            },
        };
        let result = match message {
            WriterMessage::Bytes(bytes) => writer.write_all(&bytes).and_then(|_| writer.flush()),
        };
        if let Err(error) = result {
            let _ = actor_tx.send(ActorMessage::WriterFailed(error.to_string()));
            break;
        }
    }
}

/// Applies an optional user-title update and stores the effective title under
/// one write guard, returning the title only when it changed.
fn refresh_title(
    info: &Arc<RwLock<ProcessInfo>>,
    user_title: Option<Option<String>>,
    osc_title: Option<&str>,
    create_title: &str,
) -> Result<Option<String>> {
    let mut value = info
        .write()
        .map_err(|_| anyhow!("terminal info lock poisoned"))?;
    let Some(value) = value.pty.as_mut() else {
        return Ok(None);
    };
    if let Some(user_title) = user_title {
        value.user_title = user_title;
    }
    let title = value
        .user_title
        .as_deref()
        .or(osc_title)
        .unwrap_or(create_title)
        .to_string();
    if value.title == title {
        return Ok(None);
    }
    value.title = title.clone();
    Ok(Some(title))
}

fn make_snapshot(terminal: &Terminal, info: &Arc<RwLock<ProcessInfo>>) -> Result<TerminalSnapshot> {
    let info = info
        .read()
        .map_err(|_| anyhow!("terminal info lock poisoned"))?
        .clone();
    let limit =
        (MAX_FRAME_BYTES - FRAME_ENVELOPE_BYTES).saturating_sub(serde_json::to_vec(&info)?.len());
    let (text, checkpoint) =
        format_within(limit, terminal.total_rows()?, terminal.rows()?, |row| {
            Ok((
                format_terminal(terminal, Format::Plain, row)?,
                format_terminal(terminal, Format::Vt, row)?,
            ))
        })?;
    Ok(TerminalSnapshot {
        info,
        text,
        checkpoint: checkpoint.into_bytes(),
        cursor_x: terminal.cursor_x()?,
        cursor_y: terminal.cursor_y()?,
    })
}

fn make_checkpoint(terminal: &Terminal) -> Result<Vec<u8>> {
    let limit = MAX_FRAME_BYTES - FRAME_ENVELOPE_BYTES;
    let (_, checkpoint) = format_within(limit, terminal.total_rows()?, terminal.rows()?, |row| {
        Ok((String::new(), format_terminal(terminal, Format::Vt, row)?))
    })?;
    Ok(checkpoint.into_bytes())
}

/// Formats text and a checkpoint, leaving out the oldest history rows until both
/// fit in `limit` bytes of JSON. The visible screen is never cut, even if it is
/// larger than that on its own.
fn format_within(
    limit: usize,
    total_rows: usize,
    screen_rows: u16,
    format: impl Fn(usize) -> Result<(String, String)>,
) -> Result<(String, String)> {
    let screen = total_rows.saturating_sub(usize::from(screen_rows));
    let mut first_row = 0;
    loop {
        let (text, checkpoint) = format(first_row)?;
        let size = json_len(&text)? + base64_len(checkpoint.len())?;
        if size <= limit || first_row >= screen {
            return Ok((text, checkpoint));
        }
        // Both formats put each row on its own line, so the lines say how many rows to
        // drop. The spare room is for the modes Ghostty prints ahead of the first row.
        let mut excess = size - limit + FRAME_ENVELOPE_BYTES;
        let mut text = text.split_inclusive('\n');
        for line in checkpoint.split_inclusive('\n') {
            first_row += 1;
            let dropped = json_len(text.next().unwrap_or_default())? + line.len() * 4 / 3;
            if dropped >= excess {
                break;
            }
            excess -= dropped;
        }
        first_row = first_row.min(screen);
    }
}

/// Bytes a string takes inside JSON, without its quotes.
fn json_len(value: &str) -> Result<usize> {
    Ok(serde_json::to_vec(value)?.len() - 2)
}

fn base64_len(bytes: usize) -> Result<usize> {
    base64::encoded_len(bytes, true).context("checkpoint length overflow")
}

fn format_rows(terminal: &Terminal, rows: Option<u16>) -> Result<Vec<String>> {
    let rows = rows.unwrap_or(terminal.rows()?);
    if rows == 0 {
        bail!("row count must be positive");
    }
    let total = terminal.total_rows()?;
    let count = usize::from(rows).min(total);
    // Charge both JSON punctuation and owned String slots, including empty rows.
    let mut bytes = 2 + count * (size_of::<String>() + 1);
    if bytes > MAX_ROWS_BYTES {
        bail!("rows exceed {MAX_ROWS_BYTES} byte limit");
    }
    let mut lines = Vec::with_capacity(count);
    let mut buffer = vec![0; MAX_ROWS_BYTES - bytes];
    for y in total - count..total {
        let y = u32::try_from(y).context("terminal row index exceeds u32")?;
        // A single-row selection preserves blank rows without joining soft wraps.
        let len = terminal
            .format_row(y, &mut buffer[..MAX_ROWS_BYTES - bytes])
            .with_context(|| {
                format!("rows exceed {MAX_ROWS_BYTES} byte limit or formatting failed")
            })?;
        let line = std::str::from_utf8(&buffer[..len])?;
        bytes += serde_json::to_vec(line)?.len();
        if bytes > MAX_ROWS_BYTES {
            bail!("rows exceed {MAX_ROWS_BYTES} byte limit");
        }
        lines.push(line.to_owned());
    }
    Ok(lines)
}

fn format_terminal(terminal: &Terminal, format: Format, first_row: usize) -> Result<String> {
    let bytes = terminal.format(format, first_row)?;
    let output = String::from_utf8_lossy(bytes.as_ref()).into_owned();
    if format != Format::Vt {
        return Ok(output);
    }
    // Ghostty's formatter omits the cursor shape (DECSCUSR); add it when a program set one.
    // Ghostty keeps the shape per screen, so this is the active screen's shape only: a shape
    // set on the normal screen is not carried while the alternate screen is active.
    let shape = match terminal.cursor_shape()? {
        Some(shape) => format!("\x1b[{shape} q"),
        None => String::new(),
    };
    // Ghostty restores tab stops after screen state, moving the cursor in the process.
    Ok(format!(
        "{output}{shape}\x1b[{};{}H",
        terminal.cursor_y()? + 1,
        terminal.cursor_x()? + 1,
    ))
}

fn update_offsets(info: &Arc<RwLock<ProcessInfo>>, replay: &ReplayBuffer, output_lines: u64) {
    if let Ok(mut info) = info.write() {
        info.output_head = replay.head;
        info.output_tail = replay.tail;
        if let Some(pipe) = info.pipe.as_mut() {
            pipe.output_lines = output_lines;
        }
    }
}

struct ReplayBuffer {
    bytes: VecDeque<u8>,
    capacity: usize,
    head: u64,
    tail: u64,
}

impl ReplayBuffer {
    fn new(capacity: usize) -> Self {
        Self {
            bytes: VecDeque::with_capacity(capacity.min(64 * 1024)),
            capacity,
            head: 0,
            tail: 0,
        }
    }

    fn append(&mut self, bytes: &[u8]) -> (u64, u64) {
        let start = self.tail;
        self.tail = self.tail.saturating_add(bytes.len() as u64);
        if self.capacity == 0 {
            self.bytes.clear();
            self.head = self.tail;
            return (start, self.tail);
        }
        // Drop before extending so a full buffer never grows past capacity,
        // which would make the VecDeque reallocate to a larger size it keeps.
        let bytes = &bytes[bytes.len().saturating_sub(self.capacity)..];
        let excess = (self.bytes.len() + bytes.len()).saturating_sub(self.capacity);
        self.bytes.drain(..excess);
        self.bytes.extend(bytes);
        self.head = self.tail.saturating_sub(self.bytes.len() as u64);
        (start, self.tail)
    }

    fn read_from(&self, requested_offset: u64) -> Result<RawReplay> {
        if requested_offset > self.tail {
            bail!(
                "requested offset {requested_offset} is beyond tail {}",
                self.tail
            );
        }
        let available_offset = requested_offset.max(self.head);
        let skip = (available_offset - self.head) as usize;
        Ok(RawReplay {
            requested_offset,
            available_offset,
            end_offset: self.tail,
            truncated: requested_offset < self.head,
            bytes: self.bytes.iter().skip(skip).copied().collect(),
        })
    }
}

fn broadcast(
    shutdown: &Receiver<()>,
    subscribers: &mut HashMap<String, Subscriber>,
    controller: &mut Option<String>,
    controller_generation: &mut u64,
    event: StreamEvent,
) {
    let mut dropped = Vec::new();
    for (id, subscriber) in subscribers.iter() {
        if subscriber.is_disconnected() {
            dropped.push(id.clone());
            continue;
        }
        let failed = match subscriber.role {
            AttachmentRole::Controller => crossbeam_channel::select_biased! {
                // Quitting is not a subscriber disconnect: do not promote and
                // recursively notify controllers while tearing the actor down.
                recv(shutdown) -> _ => return,
                recv(subscriber.disconnected) -> _ => true,
                send(subscriber.events, event.clone()) -> result => result.is_err(),
            },
            AttachmentRole::Observer => subscriber.events.try_send(event.clone()).is_err(),
        };
        if failed {
            dropped.push(id.clone());
        }
    }
    if matches!(
        shutdown.try_recv(),
        Err(crossbeam_channel::TryRecvError::Disconnected)
    ) {
        return;
    }
    let mut controller_dropped = false;
    for id in dropped {
        subscribers.remove(&id);
        controller_dropped |= controller.as_ref() == Some(&id);
    }
    // Remove the whole failed set before selecting a replacement. In
    // particular, an already-full observer must not become a blocking sender.
    if controller_dropped {
        *controller_generation = controller_generation.saturating_add(1);
        *controller = promote_latest(subscribers, *controller_generation);
        let generation = *controller_generation;
        let attachment_id = controller.clone();
        broadcast(
            shutdown,
            subscribers,
            controller,
            controller_generation,
            StreamEvent::ControllerChanged {
                attachment_id,
                generation,
            },
        );
    }
}

fn promote_latest(
    subscribers: &mut HashMap<String, Subscriber>,
    generation: u64,
) -> Option<String> {
    subscribers.retain(|_, subscriber| !subscriber.is_disconnected());
    let attachment_id = subscribers
        .iter()
        .max_by_key(|(_, subscriber)| subscriber.last_control)
        .map(|(attachment_id, _)| attachment_id.clone())?;
    if let Some(subscriber) = subscribers.get_mut(&attachment_id) {
        subscriber.role = AttachmentRole::Controller;
        subscriber.last_control = generation;
    }
    Some(attachment_id)
}

fn authorize_controller(controller: &Option<String>, attachment_id: Option<&str>) -> Result<()> {
    let Some(attachment_id) = attachment_id else {
        if controller.is_none() {
            return Ok(());
        }
        bail!("terminal input requires the active controller attachment");
    };
    if controller.as_deref() != Some(attachment_id) {
        bail!("attachment {attachment_id} is not the terminal controller");
    }
    Ok(())
}

fn validate_program(program: &str) -> Result<()> {
    if program.trim().is_empty() {
        bail!("program cannot be empty");
    }
    Ok(())
}

fn validate_metadata(metadata: &PipeMetadata) -> Result<()> {
    if serde_json::to_vec(metadata)?.len() > MAX_METADATA_BYTES {
        bail!("metadata exceeds {MAX_METADATA_BYTES} byte limit");
    }
    Ok(())
}

fn validate_size(cols: u16, rows: u16) -> Result<()> {
    if cols == 0 || rows == 0 {
        bail!("terminal dimensions must be positive");
    }
    Ok(())
}

fn default_shell() -> String {
    env::var("SHELL").unwrap_or_else(|_| {
        if cfg!(windows) {
            "cmd.exe".to_string()
        } else {
            "/bin/sh".to_string()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestMaster;

    impl MasterPty for TestMaster {
        fn resize(&self, _: PtySize) -> Result<()> {
            Ok(())
        }
        fn get_size(&self) -> Result<PtySize> {
            Ok(PtySize::default())
        }
        fn try_clone_reader(&self) -> Result<Box<dyn Read + Send>> {
            unreachable!()
        }
        fn take_writer(&self) -> Result<Box<dyn Write + Send>> {
            unreachable!()
        }
        #[cfg(unix)]
        fn process_group_leader(&self) -> Option<libc::pid_t> {
            None
        }
        #[cfg(unix)]
        fn as_raw_fd(&self) -> Option<std::os::fd::RawFd> {
            None
        }
        #[cfg(unix)]
        fn tty_name(&self) -> Option<PathBuf> {
            None
        }
    }

    #[derive(Debug)]
    struct TestKiller;

    impl ChildKiller for TestKiller {
        fn kill(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(Self)
        }
    }

    fn test_info() -> ProcessInfo {
        ProcessInfo {
            pty: Some(PtyInfo {
                title: "test".into(),
                user_title: None,
                foreground_process: None,
                cols: 80,
                rows: 24,
            }),
            ..new_info(
                1,
                ProcessMode::Pty,
                None,
                "test",
                &[],
                std::path::Path::new(""),
                "test",
            )
        }
    }

    // Real actor/parser and bounded channels, without OS pipe capacity or a
    // large output flood. Native child/handle coverage lives in tests/runtime.rs.
    fn test_actor() -> (TerminalHandle, Receiver<WriterMessage>) {
        test_actor_in(ProcessMode::Pty)
    }

    /// A pipe-mode actor has no terminal and a `pipe` info group.
    fn test_actor_in(mode: ProcessMode) -> (TerminalHandle, Receiver<WriterMessage>) {
        let (actor_tx, messages) = bounded(ACTOR_QUEUE_CAPACITY);
        let (writes, writer_rx) = bounded(1);
        let (shutdown_tx, shutdown) = bounded(0);
        #[cfg(windows)]
        let (close_tx, close_rx) = bounded(1);
        #[cfg(windows)]
        let closer = thread::spawn(move || {
            if let Ok(master) = close_rx.recv() {
                drop(master);
            }
        });
        let (init_tx, init_rx) = std_mpsc::sync_channel(1);
        let info = match mode {
            ProcessMode::Pty => test_info(),
            ProcessMode::Pipe => ProcessInfo {
                mode,
                pty: None,
                pipe: Some(PipeInfo {
                    output_path: PathBuf::from("/out"),
                    output_lines: 0,
                    output_error: None,
                    metadata: PipeMetadata::new(),
                }),
                ..test_info()
            },
        };
        let info = Arc::new(RwLock::new(info));
        let actor_info = Arc::clone(&info);
        let (actor_done_tx, actor_done) = bounded::<()>(0);
        let actor = thread::spawn(move || {
            let _actor_done = actor_done_tx;
            run_actor(ActorConfig {
                mode,
                master: ActorMaster {
                    pty: mode
                        .is_pty()
                        .then(|| Box::new(TestMaster) as Box<dyn MasterPty + Send>),
                    #[cfg(windows)]
                    close_tx: mode.is_pty().then_some(close_tx),
                },
                messages,
                writes,
                shutdown,
                info: actor_info,
                replay_capacity: 4096,
                cols: 80,
                rows: 24,
                init_tx,
            })
            .unwrap()
        });
        init_rx.recv().unwrap().unwrap();
        (
            TerminalHandle {
                order: 0,
                mode,
                actor_tx,
                actor_done,
                shutdown_tx: Mutex::new(Some(shutdown_tx)),
                killer: Mutex::new(Box::new(TestKiller)),
                cancel: Mutex::new(None),
                process: None,
                #[cfg(unix)]
                pty_child: None,
                info,
                joins: Mutex::new(Some(vec![
                    actor,
                    #[cfg(windows)]
                    closer,
                ])),
            },
            writer_rx,
        )
    }

    #[test]
    fn list_reads_cached_metadata_of_a_stopped_actor() {
        let (actor, _writer) = test_actor();
        actor.shutdown().unwrap();
        let service = TerminalService::default();
        service.terminals.lock().unwrap().insert(1, Arc::new(actor));

        // A concurrent `terminate` stops the actor of a handle `list` already
        // cloned; that must not fail the whole listing.
        let terminals = service.list(ProcessMode::Pty).unwrap();
        assert_eq!(terminals.len(), 1);
        assert_eq!(terminals[0].id, 1);
        let pty = terminals[0].pty.as_ref().unwrap();
        assert_eq!(pty.title, "test");
        assert!(pty.foreground_process.is_none());
    }

    #[test]
    fn child_exit_and_reader_eof_are_distinct_actor_signals() {
        for eof_first in [false, true] {
            let (actor, _writer) = test_actor();
            actor
                .actor_tx
                .send(if eof_first {
                    ActorMessage::ReaderEof
                } else {
                    ActorMessage::ChildExited(Ok(Some(23)))
                })
                .unwrap();
            let snapshot = actor
                .request(|reply| ActorMessage::Snapshot { reply })
                .unwrap();
            assert_eq!(snapshot.info.lifecycle, TerminalLifecycle::Running);
            if !eof_first {
                actor
                    .actor_tx
                    .send(ActorMessage::output(b"final".to_vec()))
                    .unwrap();
            }
            actor
                .actor_tx
                .send(if eof_first {
                    ActorMessage::ChildExited(Ok(Some(23)))
                } else {
                    ActorMessage::ReaderEof
                })
                .unwrap();
            let snapshot = actor
                .request(|reply| ActorMessage::Snapshot { reply })
                .unwrap();
            assert_eq!(
                snapshot.info.lifecycle,
                TerminalLifecycle::Exited {
                    exit_code: Some(23),
                    signal: None,
                }
            );
            if !eof_first {
                assert_eq!(snapshot.text, "final");
            }
            actor
                .actor_tx
                .send(ActorMessage::WriterFailed("late broken pipe".into()))
                .unwrap();
            let after_write_error = actor
                .request(|reply| ActorMessage::Snapshot { reply })
                .unwrap();
            assert_eq!(after_write_error.info.lifecycle, snapshot.info.lifecycle);
            actor.shutdown().unwrap();
            actor.shutdown().unwrap();
        }
    }

    #[test]
    fn a_failed_pipe_reader_still_publishes_the_exit_with_the_error() {
        for failed_first in [true, false] {
            let (actor, _writer) = test_actor_in(ProcessMode::Pipe);
            let wait = {
                let (reply, exit) = bounded(1);
                actor.actor_tx.send(ActorMessage::Wait { reply }).unwrap();
                exit
            };
            actor
                .actor_tx
                .send(ActorMessage::Output {
                    bytes: b"a\n".to_vec(),
                    newlines: 1,
                })
                .unwrap();
            let exited = || ActorMessage::ChildExited(Ok(Some(1)));
            if failed_first {
                actor
                    .actor_tx
                    .send(ActorMessage::ReaderFailed("boom".into()))
                    .unwrap();
                // A round trip, so the failure has been handled.
                actor
                    .request(|reply| ActorMessage::Replay { offset: 0, reply })
                    .unwrap();
                // Not exited yet: no `Failed` lifecycle in the meantime.
                let info = actor.info();
                assert_eq!(info.lifecycle, TerminalLifecycle::Running);
                assert_eq!(info.exited_at, None);
                assert!(wait.try_recv().is_err());
                actor.actor_tx.send(exited()).unwrap();
            } else {
                actor.actor_tx.send(exited()).unwrap();
                actor
                    .request(|reply| ActorMessage::Replay { offset: 0, reply })
                    .unwrap();
                assert!(wait.try_recv().is_err());
                actor
                    .actor_tx
                    .send(ActorMessage::ReaderFailed("boom".into()))
                    .unwrap();
            }
            let exit = wait.recv_timeout(Duration::from_secs(5)).unwrap();
            let error = "failed to read process output: boom".to_string();
            assert_eq!(exit.output_error.as_ref(), Some(&error));
            assert_eq!((exit.exit_code, exit.output_lines), (Some(1), Some(1)));
            let info = actor.info();
            assert_eq!(
                info.lifecycle,
                TerminalLifecycle::Exited {
                    exit_code: Some(1),
                    signal: None
                }
            );
            assert_eq!(info.exited_at, Some(exit.exited_at));
            assert_eq!(info.pipe.unwrap().output_error, Some(error));
            actor.shutdown().unwrap();
        }
    }

    #[test]
    fn a_failed_pipe_reader_keeps_an_earlier_output_file_error() {
        let (actor, _writer) = test_actor_in(ProcessMode::Pipe);
        let (reply, wait) = bounded(1);
        for message in [
            ActorMessage::Wait { reply },
            ActorMessage::ChildExited(Ok(Some(0))),
            ActorMessage::OutputFileFailed("disk full".into()),
            ActorMessage::ReaderFailed("boom".into()),
        ] {
            actor.actor_tx.send(message).unwrap();
        }
        let exit = wait.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(exit.output_error.as_deref(), Some("disk full"));
        actor.shutdown().unwrap();
    }

    #[test]
    fn late_attachments_receive_final_exit_after_replay_and_control() {
        let (actor, _writer) = test_actor();
        for message in [
            ActorMessage::output(b"final".to_vec()),
            ActorMessage::ChildExited(Ok(Some(23))),
            ActorMessage::ReaderEof,
        ] {
            actor.actor_tx.send(message).unwrap();
        }
        let mut received = Vec::new();
        for role in [AttachmentRole::Observer, AttachmentRole::Controller] {
            let attached = actor
                .request(|reply| ActorMessage::Attach {
                    offset: 2,
                    attachment_id: "late".into(),
                    role,
                    takeover: false,
                    reply,
                })
                .unwrap();
            received.push((
                role,
                attached.replay.clone(),
                attached.events.try_iter().collect::<Vec<_>>(),
            ));
            drop(attached);
            actor
                .actor_tx
                .send(ActorMessage::Detach {
                    attachment_id: "late".into(),
                })
                .unwrap();
        }
        actor.shutdown().unwrap();
        for (role, replay, mut events) in received {
            assert_eq!(replay.bytes, b"nal");
            assert_eq!((replay.available_offset, replay.end_offset), (2, 5));
            if role == AttachmentRole::Controller {
                assert!(matches!(
                    events.remove(0),
                    StreamEvent::ControllerChanged { .. }
                ));
            }
            assert!(matches!(
                events.as_slice(),
                [StreamEvent::Exited(ProcessExit {
                    exit_code: Some(23),
                    signal: None,
                    final_offset: 5,
                    output_lines: None,
                    output_error: None,
                    ..
                })]
            ));
        }
    }

    #[test]
    #[cfg(windows)]
    fn failed_close_handoff_retains_master_ownership() {
        let (close_tx, close_rx) = bounded(1);
        drop(close_rx);
        let mut master = ActorMaster {
            pty: Some(Box::new(TestMaster)),
            close_tx: Some(close_tx),
        };
        assert!(master.close().is_err());
        assert!(master.get().is_ok());
    }

    #[test]
    fn attachment_drop_unblocks_controller_send_with_a_receiver_clone() {
        let (actor_tx, messages) = bounded(1);
        actor_tx.send(ActorMessage::ReaderEof).unwrap();
        let (events_tx, events) = bounded(1);
        events_tx
            .send(StreamEvent::TitleChanged {
                title: "queued".into(),
            })
            .unwrap();
        let retained_events = events.clone();
        let (disconnect_tx, disconnected) = bounded(0);
        let attachment = TerminalAttachment {
            process: test_info(),
            role: AttachmentRole::Controller,
            generation: 1,
            replay: ReplayBuffer::new(0).read_from(0).unwrap(),
            events,
            actor_tx,
            attachment_id: "controller".into(),
            disconnect_tx: Some(disconnect_tx),
        };
        let (shutdown_tx, shutdown) = bounded(0);
        let (done, finished) = std_mpsc::channel();
        let actor = thread::spawn(move || {
            let mut subscribers = HashMap::from([(
                "controller".into(),
                Subscriber {
                    events: events_tx,
                    disconnected,
                    role: AttachmentRole::Controller,
                    last_control: 1,
                },
            )]);
            let mut controller = Some("controller".into());
            let mut generation = 1;
            broadcast(
                &shutdown,
                &mut subscribers,
                &mut controller,
                &mut generation,
                StreamEvent::TitleChanged {
                    title: "blocked".into(),
                },
            );
            let removed = subscribers.is_empty() && controller.is_none();
            let _ = messages.recv(); // Release the actor queue's occupied slot.
            let detached = matches!(messages.recv_timeout(Duration::from_secs(1)),
                Ok(ActorMessage::Detach { attachment_id }) if attachment_id == "controller");
            let _ = done.send(removed && detached);
        });
        let dropper = thread::spawn(move || drop(attachment));
        let progress = finished.recv_timeout(Duration::from_secs(1));
        // A red regression can always unwind without leaking worker threads.
        drop(shutdown_tx);
        actor.join().unwrap();
        dropper.join().unwrap();
        assert_eq!(progress, Ok(true));
        assert_eq!(retained_events.len(), 1);
    }

    #[test]
    fn stale_detach_does_not_remove_a_live_replacement() {
        let (actor, _writer) = test_actor();
        let attach = || {
            actor
                .request(|reply| ActorMessage::Attach {
                    offset: 0,
                    attachment_id: "shared".into(),
                    role: AttachmentRole::Controller,
                    takeover: false,
                    reply,
                })
                .unwrap()
        };
        let old = attach();
        let current = attach();
        drop(old);
        actor
            .actor_tx
            .send(ActorMessage::Detach {
                attachment_id: "shared".into(),
            })
            .unwrap();
        let replacement = actor.request(|reply| ActorMessage::Control {
            attachment_id: "shared".into(),
            cols: 80,
            rows: 24,
            bytes: None,
            reply,
        });
        drop(current);
        actor
            .actor_tx
            .send(ActorMessage::Detach {
                attachment_id: "shared".into(),
            })
            .unwrap();
        let detached = actor.request(|reply| ActorMessage::Control {
            attachment_id: "shared".into(),
            cols: 80,
            rows: 24,
            bytes: None,
            reply,
        });
        actor.shutdown().unwrap();
        assert!(replacement.is_ok());
        assert!(detached.is_err());
    }

    #[test]
    fn user_title_overrides_osc_titles_until_cleared() {
        let (actor, _writer) = test_actor();
        let observer = actor
            .request(|reply| ActorMessage::Attach {
                offset: 0,
                attachment_id: "observer".into(),
                role: AttachmentRole::Observer,
                takeover: false,
                reply,
            })
            .unwrap();
        let rename = |title: Option<&str>| {
            actor
                .request(|reply| ActorMessage::Rename {
                    title: title.map(String::from),
                    reply,
                })
                .unwrap()
        };
        let osc = |title: &str| {
            actor
                .actor_tx
                .send(ActorMessage::output(
                    format!("\x1b]2;{title}\x07").into_bytes(),
                ))
                .unwrap()
        };
        let info = || {
            actor
                .request(|reply| ActorMessage::Snapshot { reply })
                .unwrap()
                .info
                .pty
                .unwrap()
        };

        osc("shell");
        rename(Some("mine"));
        osc("prompt");
        let renamed = info();
        assert_eq!(renamed.title, "mine");
        assert_eq!(renamed.user_title.as_deref(), Some("mine"));
        rename(Some("mine"));
        rename(None);
        let cleared = info();
        assert_eq!(cleared.title, "prompt");
        assert_eq!(cleared.user_title, None);
        rename(Some(""));
        assert_eq!(info().user_title, None);
        osc("");
        assert_eq!(info().title, "test");
        actor.shutdown().unwrap();

        let titles = observer
            .events
            .try_iter()
            .filter_map(|event| match event {
                StreamEvent::TitleChanged { title } => Some(title),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(titles, ["shell", "mine", "prompt", "test"]);
    }

    #[test]
    fn broadcast_removes_failed_observers_before_promoting() {
        let mut subscribers = HashMap::new();
        let mut receivers = HashMap::new();
        let mut disconnects = Vec::new();
        for id in ["a", "b"] {
            let (events, receiver) = bounded(1);
            events
                .send(StreamEvent::TitleChanged {
                    title: "queued".into(),
                })
                .unwrap();
            let (disconnect, disconnected) = bounded(0);
            disconnects.push(disconnect);
            receivers.insert(id.to_string(), receiver);
            subscribers.insert(
                id.to_string(),
                Subscriber {
                    events,
                    disconnected,
                    role: AttachmentRole::Observer,
                    last_control: 1,
                },
            );
        }
        // Force the failed controller to precede the full observer in iteration
        // order, regardless of HashMap's randomized seed.
        let first = subscribers.keys().next().unwrap().clone();
        subscribers.get_mut(&first).unwrap().role = AttachmentRole::Controller;
        drop(receivers.remove(&first));
        let (shutdown_tx, shutdown) = bounded(0);
        let (done, finished) = std_mpsc::channel();
        let worker = thread::spawn(move || {
            let mut controller = Some(first);
            let mut generation = 1;
            broadcast(
                &shutdown,
                &mut subscribers,
                &mut controller,
                &mut generation,
                StreamEvent::TitleChanged {
                    title: "next".into(),
                },
            );
            let _ = done.send(subscribers.is_empty() && controller.is_none() && generation == 2);
        });
        let progress = finished.recv_timeout(Duration::from_secs(1));
        drop(shutdown_tx);
        worker.join().unwrap();
        assert_eq!(progress, Ok(true));
    }

    #[test]
    fn shutdown_interrupts_controller_backpressure() {
        let (actor, _writer) = test_actor();
        let attached = actor
            .request(|reply| ActorMessage::Attach {
                offset: 0,
                attachment_id: "controller".into(),
                role: AttachmentRole::Controller,
                takeover: false,
                reply,
            })
            .unwrap();
        // Attach already queued ControllerChanged. Force one output per batch
        // with a following actor request, filling the queue with only 1 KiB.
        for _ in 1..SUBSCRIBER_QUEUE_CAPACITY {
            actor
                .actor_tx
                .send(ActorMessage::output(b"x".to_vec()))
                .unwrap();
            actor
                .request(|reply| ActorMessage::Replay { offset: 0, reply })
                .unwrap();
        }
        assert!(attached.events.is_full());
        actor
            .actor_tx
            .send(ActorMessage::output(b"!".to_vec()))
            .unwrap();
        let (done, finished) = std_mpsc::channel();
        let shutdown = thread::spawn(move || {
            actor.shutdown().unwrap();
            done.send(()).unwrap();
        });
        let stopped = finished.recv_timeout(Duration::from_secs(1)).is_ok();
        // Release the test consumer even on failure so a red regression never
        // leaves a thread stuck or depends on the runtime-test watchdog.
        drop(attached);
        shutdown.join().unwrap();
        assert!(
            stopped,
            "shutdown waited for a controller to consume output"
        );
    }

    #[test]
    fn shutdown_interrupts_actor_to_writer_backpressure() {
        let (actor, writer) = test_actor();
        actor
            .request(|reply| ActorMessage::Write {
                attachment_id: None,
                bytes: b"first".to_vec(),
                reply,
            })
            .unwrap();
        assert!(writer.is_full());
        let (reply, _reply_rx) = bounded(1);
        actor
            .actor_tx
            .send(ActorMessage::Write {
                attachment_id: None,
                bytes: b"blocked".to_vec(),
                reply,
            })
            .unwrap();
        // Shutdown overtakes this queued request; its caller must still return.
        let actor = Arc::new(actor);
        let (queued_tx, queued) = std_mpsc::channel();
        let requester = thread::spawn({
            let actor = Arc::clone(&actor);
            move || {
                let _ = queued_tx.send(actor.request(|reply| ActorMessage::Snapshot { reply }));
            }
        });
        let (done, finished) = std_mpsc::channel();
        let shutdown = thread::spawn({
            let actor = Arc::clone(&actor);
            move || {
                actor.shutdown().unwrap();
                done.send(()).unwrap();
            }
        });
        let stopped = finished.recv_timeout(Duration::from_secs(1)).is_ok();
        let queued = queued.recv_timeout(Duration::from_secs(1));
        drop(writer);
        shutdown.join().unwrap();
        assert!(stopped, "shutdown waited for the full input queue");
        assert!(
            queued.is_ok_and(|result| result.is_err()),
            "a request queued before shutdown never returned"
        );
        requester.join().unwrap();
    }

    fn rows_terminal(cols: u16, rows: u16, input: &str) -> Terminal {
        let mut terminal = Terminal::new(TerminalOptions {
            cols,
            rows,
            max_scrollback: 2 * 1024 * 1024,
        })
        .unwrap();
        terminal.vt_write(input.as_bytes());
        terminal
    }

    #[test]
    fn forwarding_replies_drains_once_and_reports_writer_failure() {
        let mut terminal = rows_terminal(10, 3, "\x1b[5n\x1b[6n");
        let (writes, reader) = bounded(4);
        let (_shutdown_tx, shutdown) = bounded(0);
        forward_replies(&mut terminal, &writes, &shutdown).unwrap();
        for expected in [b"\x1b[0n".as_slice(), b"\x1b[1;1R".as_slice()] {
            let WriterMessage::Bytes(bytes) = reader.try_recv().unwrap();
            assert_eq!(bytes, expected);
        }
        assert!(reader.try_recv().is_err());
        assert!(terminal.take_writes().is_empty());

        terminal.vt_write(b"\x1b[5n");
        drop(reader);
        assert_eq!(
            forward_replies(&mut terminal, &writes, &shutdown)
                .unwrap_err()
                .to_string(),
            "terminal writer stopped",
        );
        assert!(terminal.take_writes().is_empty());
    }

    #[test]
    fn rows_include_live_height_and_preserve_blank_rows() {
        let terminal = rows_terminal(10, 5, "");
        assert_eq!(format_rows(&terminal, None).unwrap(), ["", "", "", "", ""]);
        let terminal = rows_terminal(10, 5, "\x1b[31mone  \x1b[0m\r\n\r\n  three\r\n");
        assert_eq!(
            format_rows(&terminal, None).unwrap(),
            ["one", "", "  three", "", ""]
        );
        assert_eq!(format_rows(&terminal, Some(2)).unwrap(), ["", ""]);
        assert_eq!(
            format_rows(&terminal, Some(u16::MAX)).unwrap(),
            ["one", "", "  three", "", ""]
        );
    }

    #[test]
    fn rows_include_history_only_when_requested() {
        let terminal = rows_terminal(10, 3, "one\r\ntwo\r\nthree\r\nfour\r\nfive");
        assert_eq!(
            format_rows(&terminal, None).unwrap(),
            ["three", "four", "five"]
        );
        assert_eq!(format_rows(&terminal, Some(2)).unwrap(), ["four", "five"]);
        assert_eq!(
            format_rows(&terminal, Some(4)).unwrap(),
            ["two", "three", "four", "five"]
        );
        assert_eq!(
            format_rows(&terminal, Some(u16::MAX)).unwrap(),
            ["one", "two", "three", "four", "five"]
        );
    }

    #[test]
    fn rows_keep_physical_wraps_and_unicode_graphemes() {
        let terminal = rows_terminal(4, 3, "abcdefghij");
        assert_eq!(
            format_rows(&terminal, None).unwrap(),
            ["abcd", "efgh", "ij"]
        );
        assert_eq!(format_rows(&terminal, Some(2)).unwrap(), ["efgh", "ij"]);
        let terminal = rows_terminal(4, 3, "a\u{301}\u{754c}bc");
        assert_eq!(
            format_rows(&terminal, None).unwrap(),
            ["a\u{301}\u{754c}b", "c", ""]
        );
    }

    #[test]
    fn multi_codepoint_emoji_take_two_cells_like_the_desktop_terminal() {
        for emoji in [
            "\u{26a0}\u{fe0f}",
            "\u{1f469}\u{200d}\u{1f4bb}",
            "\u{1f44d}\u{1f3fd}",
            "\u{1f1f7}\u{1f1f4}",
            "\u{1f680}",
        ] {
            let terminal = rows_terminal(20, 3, &format!("{emoji}ok"));
            assert_eq!(terminal.cursor_x().unwrap(), 4, "{emoji:?}");
            let checkpoint = format_terminal(&terminal, Format::Vt).unwrap();
            assert!(checkpoint.ends_with("\x1b[1;5H"), "{checkpoint:?}");
        }
    }

    #[test]
    fn rows_isolate_alternate_screen_and_restore_primary_history() {
        let mut terminal = rows_terminal(10, 3, "one\r\ntwo\r\nthree\r\nfour\r\nfive");
        let primary = format_rows(&terminal, Some(u16::MAX)).unwrap();
        terminal.vt_write(b"\x1b[?1049hA\r\nB\r\nC\r\nD\r\nE");
        assert_eq!(
            format_rows(&terminal, Some(u16::MAX)).unwrap(),
            ["C", "D", "E"]
        );
        assert_eq!(format_rows(&terminal, None).unwrap(), ["C", "D", "E"]);
        terminal.vt_write(b"\x1b[?1049l");
        assert_eq!(format_rows(&terminal, Some(u16::MAX)).unwrap(), primary);
    }

    #[test]
    fn rows_follow_resize_and_reflow() {
        let mut terminal = rows_terminal(4, 3, "abcdefghij");
        terminal.resize(6, 4).unwrap();
        assert_eq!(
            format_rows(&terminal, None).unwrap(),
            ["abcdef", "ghij", "", ""]
        );
        terminal.resize(4, 2).unwrap();
        assert_eq!(format_rows(&terminal, None).unwrap(), ["efgh", "ij"]);
        assert_eq!(
            format_rows(&terminal, Some(3)).unwrap(),
            ["abcd", "efgh", "ij"]
        );
    }

    #[test]
    fn checkpoint_keeps_the_cursor_shape_a_program_set() {
        let terminal = rows_terminal(10, 3, "hi");
        assert!(
            !format_terminal(&terminal, Format::Vt, 0)
                .unwrap()
                .contains(" q")
        );
        for shape in 1..=6 {
            let mut terminal = rows_terminal(10, 3, &format!("\x1b[{shape} qhi"));
            let checkpoint = format_terminal(&terminal, Format::Vt, 0).unwrap();
            assert!(
                checkpoint.contains(&format!("\x1b[{shape} q")),
                "{checkpoint:?}"
            );
            let mut restored = rows_terminal(10, 3, "");
            restored.vt_write(checkpoint.as_bytes());
            assert_eq!(
                format_terminal(&restored, Format::Vt, 0).unwrap(),
                checkpoint
            );
            terminal.vt_write(b"\x1b[0 q");
            assert!(
                !format_terminal(&terminal, Format::Vt, 0)
                    .unwrap()
                    .contains(" q")
            );
        }
    }

    #[test]
    fn rows_do_not_change_viewport_selection_cursor_or_checkpoint() {
        let mut terminal = rows_terminal(10, 3, "one\r\ntwo\r\nthree\r\nfour\r\nfive");
        terminal.scroll_to_top();
        terminal.set_selection((0, 0), (2, 0)).unwrap();
        let viewport = terminal.viewport_row().unwrap();
        let checkpoint = format_terminal(&terminal, Format::Vt, 0).unwrap();
        let cursor = (terminal.cursor_x().unwrap(), terminal.cursor_y().unwrap());
        assert_eq!(
            format_rows(&terminal, None).unwrap(),
            ["three", "four", "five"]
        );
        assert_eq!(
            format_terminal(&terminal, Format::Vt, 0).unwrap(),
            checkpoint
        );
        assert_eq!(
            (terminal.cursor_x().unwrap(), terminal.cursor_y().unwrap()),
            cursor
        );
        assert_eq!(terminal.viewport_row().unwrap(), viewport);
        let mut buffer = [0; 32];
        let len = terminal.selection_text(&mut buffer).unwrap().unwrap();
        assert_eq!(&buffer[..len], b"one");
    }

    #[test]
    fn rows_reject_zero_and_bound_escaped_payload_by_bytes() {
        let terminal = rows_terminal(10, 3, "");
        assert!(
            format_rows(&terminal, Some(0))
                .unwrap_err()
                .to_string()
                .contains("positive")
        );
        for (character, rows) in [("x", 1100), ("\"", 600)] {
            let terminal = rows_terminal(1000, rows, &character.repeat(1000 * usize::from(rows)));
            assert!(
                format_rows(&terminal, None)
                    .unwrap_err()
                    .to_string()
                    .contains("byte limit")
            );
            assert_eq!(
                format_rows(&terminal, Some(1)).unwrap(),
                [character.repeat(1000)]
            );
        }
        let terminal = rows_terminal(1, u16::MAX, "");
        assert!(
            format_rows(&terminal, None)
                .unwrap_err()
                .to_string()
                .contains("byte limit")
        );
        assert_eq!(format_rows(&terminal, Some(1)).unwrap(), [""]);
    }

    #[test]
    fn checkpoint_restores_cursor_and_tabstops() {
        for (cols, rows) in [(80, 24), (30, 100), (100, 30)] {
            for input in [
                "",
                "hello\r\nworld\x1b[2;3H",
                "\x1b[3g\x1b[5G\x1bH\x1b[15G\x1bH\x1b[3;4H",
                "\x1b[3;20r\x1b[5;7H",
            ] {
                let mut source = Terminal::new(TerminalOptions {
                    cols: 80,
                    rows: 24,
                    max_scrollback: 0,
                })
                .unwrap();
                source.vt_write(input.as_bytes());
                source.resize(cols, rows).unwrap();
                let checkpoint = format_terminal(&source, Format::Vt, 0).unwrap();
                let mut restored = Terminal::new(TerminalOptions {
                    cols,
                    rows,
                    max_scrollback: 0,
                })
                .unwrap();
                restored.vt_write(checkpoint.as_bytes());

                assert_eq!(restored.cursor_x().unwrap(), source.cursor_x().unwrap());
                assert_eq!(restored.cursor_y().unwrap(), source.cursor_y().unwrap());
                assert_eq!(
                    format_terminal(&restored, Format::Plain, 0).unwrap(),
                    format_terminal(&source, Format::Plain, 0).unwrap(),
                );

                source.vt_write(b"\tcontinued");
                restored.vt_write(b"\tcontinued");
                assert_eq!(
                    format_terminal(&restored, Format::Plain, 0).unwrap(),
                    format_terminal(&source, Format::Plain, 0).unwrap(),
                );
            }
        }
    }

    #[test]
    fn checkpoint_does_not_leave_zsh_partial_line_marker() {
        let options = TerminalOptions {
            cols: 80,
            rows: 24,
            max_scrollback: 0,
        };
        let source = Terminal::new(options).unwrap();
        let checkpoint = format_terminal(&source, Format::Vt, 0).unwrap();
        let mut restored = Terminal::new(TerminalOptions {
            cols: 80,
            rows: 24,
            max_scrollback: 0,
        })
        .unwrap();
        restored.vt_write(checkpoint.as_bytes());
        restored.vt_write(
            format!(
                "\x1b[1m\x1b[7m%\x1b[0m{}\r \r\r\x1b[Jprompt% ",
                " ".repeat(79)
            )
            .as_bytes(),
        );

        assert_eq!(
            format_terminal(&restored, Format::Plain, 0).unwrap(),
            "prompt%"
        );
        assert_eq!(restored.cursor_y().unwrap(), 0);
    }

    /// Lines of 200 two-color half blocks, with a blank row after every tenth line.
    fn dense_picture(rows: usize) -> String {
        let mut input = String::new();
        for y in 0..rows {
            input.push_str(&format!("{y:05}"));
            for x in 5..200 {
                let c = (x * 7 + y * 13) % 256;
                let d = 255 - c;
                input.push_str(&format!("\x1b[38;2;{c};{d};200;48;2;{d};100;{c}m\u{2580}"));
            }
            input.push_str("\x1b[0m\r\n");
            if y % 10 == 9 {
                input.push_str("\r\n");
            }
        }
        input
    }

    #[test]
    fn dense_checkpoint_drops_only_the_oldest_rows() {
        let mut source = rows_terminal(200, 50, &dense_picture(1500));
        source.vt_write(b"the end\x1b[?2004h\x1b[3g\x1b[1;9H\x1bH");
        source.vt_write(b"\x1b[4;20r\x1b[7;11H\x1b[31m");
        let full = format_terminal(&source, Format::Vt, 0).unwrap();
        assert!(base64_len(full.len()).unwrap() > MAX_FRAME_BYTES);

        let checkpoint = make_checkpoint(&source).unwrap();
        let encoded = base64_len(checkpoint.len()).unwrap();
        assert!(encoded <= MAX_FRAME_BYTES - FRAME_ENVELOPE_BYTES);
        // No more than a few rows of room are left unused.
        assert!(encoded > MAX_FRAME_BYTES - 64 * 1024, "{encoded}");

        let mut restored = rows_terminal(200, 50, std::str::from_utf8(&checkpoint).unwrap());
        assert!(checkpoint.windows(8).any(|bytes| bytes == b"\x1b[?2004h"));
        assert_eq!(restored.cursor_x().unwrap(), source.cursor_x().unwrap());
        assert_eq!(restored.cursor_y().unwrap(), source.cursor_y().unwrap());
        assert_eq!(
            format_rows(&restored, None).unwrap(),
            format_rows(&source, None).unwrap(),
        );
        let all = format_terminal(&source, Format::Plain, 0).unwrap();
        let kept = format_terminal(&restored, Format::Plain, 0).unwrap();
        assert!(all.ends_with(&kept));

        for terminal in [&mut source, &mut restored] {
            terminal.vt_write(b"\tcontinued\x1b[20;1H\r\nscrolled");
        }
        assert_eq!(
            format_rows(&restored, None).unwrap(),
            format_rows(&source, None).unwrap(),
        );
    }

    #[test]
    fn small_history_is_not_cut() {
        let terminal = rows_terminal(20, 3, &"line\r\n".repeat(200));
        let full = format_terminal(&terminal, Format::Vt, 0).unwrap();
        assert_eq!(make_checkpoint(&terminal).unwrap(), full.into_bytes());
    }

    #[test]
    fn format_within_counts_json_and_keeps_the_screen() {
        // Each row costs 4 bytes of text (an escaped quote and an escaped newline)
        // and 4 bytes of base64 for the 3-byte checkpoint line.
        let rows = |first: usize| Ok(("\"\n".repeat(1000 - first), "a\r\n".repeat(1000 - first)));
        let limit = 5000;
        let (text, checkpoint) = format_within(limit, 1000, 10, rows).unwrap();
        let kept = text.lines().count();
        assert_eq!(checkpoint.lines().count(), kept);
        assert!(kept * 8 <= limit);
        assert!((kept + 2) * 8 + FRAME_ENVELOPE_BYTES > limit, "{kept}");

        let (text, _) = format_within(1, 1000, 10, rows).unwrap();
        assert_eq!(text.lines().count(), 10);
        let (text, _) = format_within(8000, 1000, 10, rows).unwrap();
        assert_eq!(text.lines().count(), 1000);
    }

    #[test]
    fn replay_reports_truncation_and_offsets() {
        let mut replay = ReplayBuffer::new(5);
        replay.append(b"abc");
        replay.append(b"defg");
        assert_eq!(replay.head, 2);
        assert_eq!(replay.tail, 7);

        let value = replay.read_from(0).unwrap();
        assert!(value.truncated);
        assert_eq!(value.available_offset, 2);
        assert_eq!(value.bytes, b"cdefg");

        let value = replay.read_from(5).unwrap();
        assert!(!value.truncated);
        assert_eq!(value.bytes, b"fg");
    }

    #[test]
    fn full_replay_does_not_grow_its_allocation() {
        let mut replay = ReplayBuffer::new(100);
        replay.append(&[b'a'; 100]);
        let allocated = replay.bytes.capacity();
        for _ in 0..10 {
            replay.append(&[b'b'; 30]);
        }
        replay.append(&[b'c'; 250]);
        assert_eq!(replay.bytes.capacity(), allocated);
        assert_eq!(replay.bytes.len(), 100);
        assert_eq!(replay.head, 550);
        assert_eq!(replay.tail, 650);
        assert!(replay.bytes.iter().all(|byte| *byte == b'c'));
    }

    #[test]
    fn controller_backpressures_instead_of_disconnecting() {
        let (_shutdown_tx, shutdown) = bounded(0);
        let (_disconnect_tx, disconnected) = bounded(0);
        let (events_tx, events) = bounded(1);
        events_tx
            .send(StreamEvent::Output {
                start: 0,
                end: 1,
                bytes: b"a".to_vec(),
            })
            .unwrap();
        let mut subscribers = HashMap::from([(
            "controller".to_string(),
            Subscriber {
                events: events_tx,
                disconnected,
                role: AttachmentRole::Controller,
                last_control: 1,
            },
        )]);
        let broadcast = std::thread::spawn(move || {
            let mut controller = Some("controller".to_string());
            let mut generation = 1;
            broadcast(
                &shutdown,
                &mut subscribers,
                &mut controller,
                &mut generation,
                StreamEvent::Output {
                    start: 1,
                    end: 2,
                    bytes: b"b".to_vec(),
                },
            );
            subscribers.contains_key("controller")
        });

        assert!(matches!(
            events.recv().unwrap(),
            StreamEvent::Output { start: 0, .. }
        ));
        assert!(matches!(
            events.recv().unwrap(),
            StreamEvent::Output { start: 1, .. }
        ));
        assert!(broadcast.join().unwrap());
    }

    #[test]
    fn slow_observer_is_disconnected() {
        let (_shutdown_tx, shutdown) = bounded(0);
        let (_disconnect_tx, disconnected) = bounded(0);
        let (events_tx, _events) = bounded(1);
        events_tx
            .send(StreamEvent::Output {
                start: 0,
                end: 1,
                bytes: b"a".to_vec(),
            })
            .unwrap();
        let mut subscribers = HashMap::from([(
            "observer".to_string(),
            Subscriber {
                events: events_tx,
                disconnected,
                role: AttachmentRole::Observer,
                last_control: 0,
            },
        )]);

        broadcast(
            &shutdown,
            &mut subscribers,
            &mut None,
            &mut 0,
            StreamEvent::Output {
                start: 1,
                end: 2,
                bytes: b"b".to_vec(),
            },
        );

        assert!(!subscribers.contains_key("observer"));
    }

    #[test]
    fn output_is_batched_without_reordering_other_messages() {
        let (_shutdown_tx, shutdown) = bounded(0);
        let (messages_tx, messages) = bounded(4);
        messages_tx
            .send(ActorMessage::Output {
                bytes: b"a\nc".to_vec(),
                newlines: 1,
            })
            .unwrap();
        messages_tx
            .send(ActorMessage::Output {
                bytes: b"\n\nf".to_vec(),
                newlines: 2,
            })
            .unwrap();
        messages_tx.send(ActorMessage::ReaderEof).unwrap();
        let mut pending = None;

        assert!(matches!(
            receive_actor_message(&messages, &mut pending, &shutdown).unwrap(),
            ActorMessage::Output { bytes, newlines: 3 } if bytes == b"a\nc\n\nf"
        ));
        assert!(matches!(
            receive_actor_message(&messages, &mut pending, &shutdown).unwrap(),
            ActorMessage::ReaderEof
        ));
    }
}
