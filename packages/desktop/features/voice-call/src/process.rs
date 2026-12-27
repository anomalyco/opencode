//! The voice program (`opencode-voice --stdio`): one process per call.
//!
//! It listens, speaks and talks to the OpenCode server by itself, so the call goes on whatever the
//! window shows. Dropping [`Process`] hangs up.

use std::collections::VecDeque;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::Duration;

use rune::Waker;
use rune::machine::Attempt;

use crate::protocol::{In, Out, Start};

/// How long the program gets to say goodbye before it is stopped. It gives a slow server up to 8
/// seconds.
const GRACE_STEPS: u32 = 200;
/// How long a new call waits for another that is still on.
const TURN_STEPS: u32 = 40;
const STEP: Duration = Duration::from_millis(50);
/// Its last words, for the log, when it stops by itself.
const LAST_LINES: usize = 8;
/// What may wait for the window. The program sends about ten messages a second, and levels and
/// growing captions replace each other.
const MAIL: usize = 256;

/// Steps of the microphone level that the card can show.
pub const LEVEL_STEPS: f32 = 4.0;

#[derive(Debug)]
pub enum News {
    Said(Out),
    Gone(Box<str>),
}

/// What the program said since the window last looked.
#[derive(Clone, Default)]
pub struct Inbox(Arc<Mutex<Vec<(Attempt, News)>>>);

impl Inbox {
    pub fn is_empty(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    pub fn take(&self) -> Vec<(Attempt, News)> {
        let mut mail = self.0.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *mail)
    }

    pub fn put(&self, attempt: Attempt, news: News) {
        let mut mail = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let News::Said(out) = &news {
            let same = mail.iter().rposition(|(a, old)| {
                *a == attempt
                    && match (old, out) {
                        (News::Said(Out::Level { .. }), Out::Level { .. }) => true,
                        (News::Said(Out::Caption { id: a, .. }), Out::Caption { id: b, .. }) => a == b,
                        _ => false,
                    }
            });
            if let Some(i) = same {
                mail[i].1 = news;
                return;
            }
        }
        if mail.len() == MAIL {
            mail.remove(0);
        }
        mail.push((attempt, news));
    }
}

/// A running voice program.
pub struct Process {
    commands: Sender<In>,
}

impl Process {
    /// Starts the program away from the window's thread. A failure arrives as [`News::Gone`].
    pub fn launch(attempt: Attempt, inbox: Inbox, wake: Option<Waker>) -> Self {
        let (commands, todo) = channel();
        let tell = move |news| {
            inbox.put(attempt, news);
            if let Some(wake) = &wake {
                wake();
            }
        };
        let spawned = std::thread::Builder::new().name("voice-call".into()).spawn({
            let tell = tell.clone();
            move || run(&todo, &tell)
        });
        if let Err(err) = spawned {
            tell(News::Gone(err.to_string().into()));
        }
        Self { commands }
    }

    pub fn send(&self, command: In) {
        // A program that is gone has already said so in the inbox.
        drop(self.commands.send(command));
    }
}

/// The voice program: beside the app, or where `OPENCODE_VOICE_BIN` points. Looked up once.
pub fn program() -> Option<&'static Path> {
    static PROGRAM: OnceLock<Option<PathBuf>> = OnceLock::new();
    PROGRAM
        .get_or_init(|| {
            let set = std::env::var_os("OPENCODE_VOICE_BIN").map(PathBuf::from).filter(|p| p.is_file());
            set.or_else(|| {
                let name = if cfg!(windows) { "opencode-voice.exe" } else { "opencode-voice" };
                Some(std::env::current_exe().ok()?.parent()?.join(name)).filter(|p| p.is_file())
            })
        })
        .as_deref()
}

/// The program that has the turn was told to end.
static LEAVING: AtomicBool = AtomicBool::new(false);

/// Every window has its own call, but there is one microphone and one set of models, so one voice
/// program runs at a time.
fn turn() -> Option<MutexGuard<'static, ()>> {
    static ONE: Mutex<()> = Mutex::new(());
    let mut steps = 0;
    let turn = loop {
        match ONE.try_lock() {
            Ok(turn) => break turn,
            Err(TryLockError::Poisoned(turn)) => break turn.into_inner(),
            // One that is saying goodbye is waited for: `stop` limits how long that takes.
            Err(TryLockError::WouldBlock) if LEAVING.load(Ordering::Relaxed) => {}
            Err(TryLockError::WouldBlock) if steps == TURN_STEPS => return None,
            Err(TryLockError::WouldBlock) => steps += 1,
        }
        std::thread::sleep(STEP);
    };
    LEAVING.store(false, Ordering::Relaxed);
    Some(turn)
}

fn spawn() -> Result<Child, Box<str>> {
    let bin = program().ok_or_else(|| Box::<str>::from(opencode_i18n::t!("rune.voiceCall.stopped")))?;
    let mut cmd = Command::new(bin);
    cmd.arg("--stdio").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // No console window.
        cmd.creation_flags(0x0800_0000);
    }
    cmd.spawn().map_err(|err| err.to_string().into())
}

/// Runs the program and writes to it until the call is dropped or the program stops.
fn run(todo: &Receiver<In>, tell: &(impl Fn(News) + Clone + Send + 'static)) {
    let Some(_turn) = turn() else {
        return tell(News::Gone(opencode_i18n::t!("rune.voiceCall.busy").into()));
    };
    let mut child = match spawn() {
        Ok(child) => child,
        Err(message) => return tell(News::Gone(message)),
    };
    let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        stop(child);
        return;
    };
    let last = Arc::new(Mutex::new(VecDeque::new()));
    let errors = std::thread::Builder::new().name("voice-call-log".into()).spawn({
        let last = last.clone();
        move || keep_last(stderr, &last)
    });
    let reader = std::thread::Builder::new().name("voice-call-read".into()).spawn({
        let tell = tell.clone();
        move || {
            read(stdout, &tell);
            if let Ok(errors) = errors {
                drop(errors.join());
            }
            let lines = std::mem::take(&mut *last.lock().unwrap_or_else(|e| e.into_inner()));
            for line in lines {
                opencode_kernel::diag_eprintln!("[voice-call] {line}");
            }
            tell(News::Gone(opencode_i18n::t!("rune.voiceCall.stopped").into()));
        }
    });
    let mut started = None;
    if reader.is_ok() {
        write(stdin, todo, &mut started);
    }
    LEAVING.store(true, Ordering::Relaxed);
    if !stop(child)
        && let Some(start) = started
    {
        forget(start);
    }
}

/// Tells the session that the call is over when the program could not.
fn forget(start: Start) {
    let Ok(mut child) = spawn() else { return };
    if let Some(mut stdin) = child.stdin.take() {
        drop(send(&mut stdin, &In::Forget(start)));
    }
    stop(child);
}

/// Ends when the call is dropped, and closing stdin hangs up. A program that stopped by itself
/// makes the state machine drop the call, so this ends then too.
fn write(mut stdin: ChildStdin, todo: &Receiver<In>, started: &mut Option<Start>) {
    while let Ok(command) = todo.recv() {
        if send(&mut stdin, &command).is_err() {
            return;
        }
        if let In::Start(start) = command {
            *started = Some(start);
        }
    }
    drop(send(&mut stdin, &In::Hangup));
}

fn send(stdin: &mut ChildStdin, command: &In) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(command)?;
    line.push(b'\n');
    stdin.write_all(&line)
}

fn read(stdout: ChildStdout, tell: &impl Fn(News)) {
    let mut shown = 0.0;
    for line in BufReader::new(stdout).lines() {
        let Ok(line) = line else { return };
        match serde_json::from_str::<Out>(&line) {
            // The card draws a few steps, so only a new step is worth a frame.
            Ok(Out::Level { value }) => {
                let value = (value.clamp(0.0, 1.0) * LEVEL_STEPS).ceil() / LEVEL_STEPS;
                if value != shown {
                    shown = value;
                    tell(News::Said(Out::Level { value }));
                }
            }
            Ok(out) => tell(News::Said(out)),
            Err(err) => opencode_kernel::diag_eprintln!("[voice-call] unreadable message: {err}"),
        }
    }
}

fn keep_last(stderr: ChildStderr, last: &Mutex<VecDeque<String>>) {
    let mut from = BufReader::new(stderr);
    let mut line = Vec::new();
    while from.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
        let text = String::from_utf8_lossy(&line).trim_end().to_owned();
        line.clear();
        let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
        if last.len() == LAST_LINES {
            last.pop_front();
        }
        last.push_back(text);
    }
}

/// Whether the program ended properly by itself.
fn stop(mut child: Child) -> bool {
    for _ in 0..GRACE_STEPS {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Err(_) => return false,
            Ok(None) => std::thread::sleep(STEP),
        }
    }
    drop(child.kill());
    drop(child.wait());
    false
}
