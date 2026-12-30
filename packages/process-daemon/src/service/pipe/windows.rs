//! Pipe processes on Windows.
//!
//! The child gets no console when the window policy hides it (the
//! `CREATE_NO_WINDOW`/`SW_HIDE` pair), stdin on `NUL`, and stdout and stderr on
//! one inheritable byte-mode named pipe that the daemon reads with overlapped
//! I/O. The child is created suspended and joins a
//! kill-on-close job before it runs, so
//! `TerminateJobObject` reaches every descendant and a daemon crash takes the
//! tree with it. No console signals are used: every `signal` is a hard kill of
//! the tree, and the exit reports the signal the daemon sent.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Seek as _};
use std::marker::PhantomData;
use std::mem::{size_of, size_of_val};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE,
    ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_NOT_CONNECTED,
    GENERIC_READ, GENERIC_WRITE, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Globalization::{
    CSTR_EQUAL, CSTR_GREATER_THAN, CSTR_LESS_THAN, CompareStringOrdinal,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_FIRST_PIPE_INSTANCE,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_OVERLAPPED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, PIPE_ACCESS_INBOUND, ReadFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Pipes::{
    CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_CONSOLE, CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, ResetEvent, ResumeThread,
    STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, SetEvent,
    TerminateProcess, UpdateProcThreadAttribute, WaitForMultipleObjects, WaitForSingleObject,
};

use super::{DRAIN_AFTER_EXIT, Exit, OutputSink, exit_message, start_pipe};
use crate::service::{CreatePipe, ProcessSignal, TerminalHandle, TerminalId};
use crate::transport::retained::Retained;
use crate::transport::windows::{event, owned_handle, security::PrivateSecurity, wide};

/// Cancel is first so a pipe that is always readable cannot starve it.
const CANCEL_READY: u32 = WAIT_OBJECT_0;
/// The read event, and the exit event after it.
const READ_READY: u32 = WAIT_OBJECT_0 + 1;
const PROCESS_READY: u32 = WAIT_OBJECT_0 + 2;

/// The pipe server's in-buffer: bytes the child can write before it blocks.
const BUFFER_BYTES: u32 = 64 * 1024;
/// The reader's fixed transfer size, as on Unix.
const READ_BYTES: usize = 8 * 1024;

impl TerminalHandle {
    pub(in crate::service) fn spawn_pipe(
        id: TerminalId,
        order: u64,
        request: CreatePipe,
    ) -> Result<Self> {
        let OutputPipe { server, client } = output_pipe()?;
        // Before spawning, so a bad path fails the request with nothing to
        // clean up; the reader is the file's only writer.
        let sink = open_output(&request.output_path)?;
        let job = Job::new(id);
        let cancel = SignalOnDrop::new()?;
        let exited = SignalOnDrop::new()?;
        let process = Arc::new(spawn(id, &request, job, client)?);
        let reader_cancel = Arc::clone(&cancel.0);
        let reader_exited = Arc::clone(&exited.0);
        start_pipe(
            id,
            order,
            request,
            Arc::clone(&process),
            Box::new(cancel),
            move |actor| {
                read_output(
                    server,
                    OutputSink::new(sink, actor),
                    reader_cancel,
                    reader_exited,
                )
            },
            move |actor| {
                let _ = actor.send(exit_message(wait_exit(&process)));
                drop(exited);
            },
        )
    }
}

/// A pipe child on Windows: the process object, the job that owns its tree
/// (unless one could not be used), and the signal the daemon sent, if any.
#[derive(Debug)]
pub(in crate::service) struct Process {
    pid: u32,
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    /// Taken by the waiter at exit, or by `reap` if startup failed.
    handles: Option<Handles>,
    /// The signal recorded by `kill`/`signal` before terminating the tree.
    killed: Option<&'static str>,
}

#[derive(Debug)]
struct Handles {
    process: Arc<OwnedHandle>,
    job: Option<Job>,
}

impl Process {
    pub(super) fn pid(&self) -> u32 {
        self.pid
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Borrows the process object for the wait without holding the state lock.
    fn process_handle(&self) -> Option<Arc<OwnedHandle>> {
        self.lock()
            .handles
            .as_ref()
            .map(|handles| Arc::clone(&handles.process))
    }

    /// Kills the process tree. Never terminates after `reap`.
    pub(super) fn kill(&self) {
        let mut state = self.lock();
        let Some(handles) = record_kill(&mut state, "SIGKILL") else {
            return;
        };
        let _ = terminate(handles);
    }

    /// Hard-kills the process tree and records the signal the client will see.
    pub(in crate::service) fn signal(&self, signal: ProcessSignal) -> Result<()> {
        let name = match signal {
            ProcessSignal::Term => "SIGTERM",
            ProcessSignal::Int => "SIGINT",
            ProcessSignal::Kill => "SIGKILL",
        };
        let mut state = self.lock();
        let Some(handles) = record_kill(&mut state, name) else {
            return Ok(());
        };
        terminate(handles).context("failed to signal process")
    }

    /// Releases a partially started command whose waiter never started.
    pub(super) fn reap(&self) {
        self.lock().handles.take();
    }
}

/// A process that exited on its own keeps its exit code and its waiter's
/// cleanup policy, even if a signal races the waiter.
fn record_kill<'a>(state: &'a mut State, name: &'static str) -> Option<&'a Handles> {
    let handles = state.handles.as_ref()?;
    // SAFETY: the state lock keeps the process handle open.
    if is_signalled(&handles.process) {
        return None;
    }
    // Termination is asynchronous: report the first signal.
    state.killed.get_or_insert(name);
    Some(handles)
}

/// Terminates the whole tree.
fn terminate(handles: &Handles) -> io::Result<()> {
    // SAFETY: the handles stay open while they are borrowed here.
    let terminated = unsafe {
        match &handles.job {
            Some(job) => TerminateJobObject(job.handle(), 1),
            None => TerminateProcess(handles.process.as_raw_handle(), 1),
        }
    };
    if terminated != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // A process that has already exited refuses termination; signalling an
    // empty Unix process group is not an error either.
    if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) {
        return Ok(());
    }
    Err(error)
}

/// Returns the process and job handles for a spawned tree, with the window policy applied.
fn spawn(
    id: TerminalId,
    request: &CreatePipe,
    job: Option<Job>,
    client: OwnedHandle,
) -> Result<Process> {
    let hide = child_should_hide(&request.program, &window_policy());
    spawn_at(id, request, job, client, hide)
}

/// `spawn` with the hide decision given, so a test can pin the OS effect of each policy
/// outcome without going through the process-wide policy static.
fn spawn_at(
    id: TerminalId,
    request: &CreatePipe,
    job: Option<Job>,
    client: OwnedHandle,
    hide: bool,
) -> Result<Process> {
    let created = create_process(request, &client, hide)
        .with_context(|| format!("failed to spawn {}", request.program))?;
    // The daemon's copy of the child's write end: holding it open would keep
    // the pipe from ever breaking.
    drop(client);
    // The child is still suspended, so it joins the job before it can start
    // anything. PROC_THREAD_ATTRIBUTE_JOB_LIST would be atomic, but Windows
    // then refuses to add a Store app (Store PowerShell 7) to its package's
    // container job while another process of that package is running.
    let job = job.and_then(|job| match job.assign(created.process()) {
        Ok(()) => Some(job),
        Err(error) => {
            // An outer job with UI restrictions refuses new members. Run the
            // command anyway; only the main process can be killed then.
            eprintln!(
                "pipe process {id}: cannot join the job object, killing only the main process: {error}"
            );
            None
        }
    });
    let (pid, process) = created
        .resume()
        .with_context(|| format!("failed to start {}", request.program))?;
    Ok(Process {
        pid,
        state: Mutex::new(State {
            handles: Some(Handles {
                process: Arc::new(process),
                job,
            }),
            killed: None,
        }),
    })
}

/// A created, still suspended process. Dropping it before [`Self::resume`]
/// terminates it, so an early error or unwind doesn't leave the suspended
/// child running.
struct Spawned {
    pid: u32,
    /// Taken by `resume`; `Drop` terminates the child while it is still here.
    process: Option<OwnedHandle>,
    thread: OwnedHandle,
}

impl Spawned {
    fn process(&self) -> &OwnedHandle {
        self.process
            .as_ref()
            .expect("process handle is live until resume")
    }

    fn resume(mut self) -> io::Result<(u32, OwnedHandle)> {
        // SAFETY: the thread handle is live and uniquely owned.
        if unsafe { ResumeThread(self.thread.as_raw_handle()) } == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        Ok((
            self.pid,
            self.process
                .take()
                .expect("process handle is live until resume"),
        ))
    }
}

impl Drop for Spawned {
    fn drop(&mut self) {
        if let Some(process) = &self.process {
            // SAFETY: the process handle is live; the child never ran.
            unsafe {
                TerminateProcess(process.as_raw_handle(), 1);
            }
        }
    }
}

/// The pair that has proven necessary in the field (measured on real machines, twice): `CREATE_NO_WINDOW`
/// (passed to `CreateProcessW` below) stops the direct child from allocating a console, and
/// `STARTF_USESHOWWINDOW`/`SW_HIDE` covers the paths where conhost is handed a show request
/// anyway - without the explicit hide state it uses `SW_SHOWDEFAULT` and a console paints on
/// the user's desktop. Both belong together on the hidden side; either alone has been observed
/// to leak.
///
/// The pair applies exactly when [`child_should_hide`] says so, and nowhere else: with the
/// policy asking for a shown child (`all`, the Settings switch off) the spawn carries neither
/// flag, which is the pre-Layer-1 behavior the switch must be able to restore for debugging -
/// including the console flash. Filtering is by what the child actually is, not by whether a
/// console would be useful: `wShowWindow` is honored by GUI processes too, and hiding someone's
/// notepad from a background shell command is a bug, not a feature.
const SW_HIDE: u16 = 0;
/// The default show state, requested explicitly for policy-shown children (see
/// [`child_startup`]). Defined locally like `SW_HIDE` to keep the show-state constants in
/// one place; Windows' value is fixed at 1 (SW_SHOWNORMAL - the definite "show it",
/// because SW_SHOWDEFAULT lets the console host fall back on the parent context, which
/// is hidden whenever the whole chain descends from the windowless daemon).
const SW_SHOWNORMAL: u16 = 1;

/// PE subsystems (optional header offset 68), the same values as IMAGE_SUBSYSTEM_*:
/// 2 = WINDOWS_GUI (has its own windows), 3 = WINDOWS_CUI (wants a console).
const SUBSYSTEM_WINDOWS_GUI: u16 = 2;
const SUBSYSTEM_WINDOWS_CUI: u16 = 3;

/// Show-state policy from `OPENCODE_PTY_SHOW_WINDOWS`, a deployment setting read once:
/// unset (or anything unrecognized) = `Auto` (the honest default: hide consoles, spare
/// GUI programs), `1`/`true`/`yes`/`all` = `ShowAll` (debug escape hatch: never force a
/// hidden show state, even on consoles), `0`/`false`/`no`/`none` = `HideAll` (strict:
/// hide GUI children too). Any other value is a filter list: comma-separated
/// entries, `+program` forces the child shown and `-program` forces it hidden (matched
/// case-insensitively, with or without the extension); everything unlisted falls back to
/// the PE-subsystem decision, so the list amends the filter instead of replacing it.
#[derive(Clone, PartialEq, Eq, Debug)]
enum WindowPolicy {
    Auto,
    ShowAll,
    HideAll,
    Filter(Vec<FilterRule>),
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct FilterRule {
    /// Normalized lowercase program name without extension ("notepad", "cmd").
    program: String,
    show: bool,
}

fn window_policy() -> WindowPolicy {
    static POLICY: std::sync::OnceLock<WindowPolicy> = std::sync::OnceLock::new();
    POLICY
        .get_or_init(|| window_policy_from(std::env::var("OPENCODE_PTY_SHOW_WINDOWS").ok()))
        .clone()
}

/// Pure so the accepted spellings are a unit test.
fn window_policy_from(raw: Option<String>) -> WindowPolicy {
    let value = raw.map(|value| value.trim().to_owned()).unwrap_or_default();
    match value.to_ascii_lowercase().as_str() {
        "" | "auto" => WindowPolicy::Auto,
        "1" | "true" | "yes" | "all" => WindowPolicy::ShowAll,
        "0" | "false" | "no" | "none" => WindowPolicy::HideAll,
        _ => {
            let rules: Vec<FilterRule> = value
                .split(',')
                .filter_map(|entry| {
                    let entry = entry.trim();
                    let (show, name) = match entry.strip_prefix('+') {
                        Some(name) => (true, name),
                        None => match entry.strip_prefix('-') {
                            Some(name) => (false, name),
                            None => return None,
                        },
                    };
                    let name = name.trim().to_ascii_lowercase();
                    if name.is_empty() {
                        return None;
                    }
                    Some(FilterRule {
                        program: Path::new(&name)
                            .file_stem()
                            .and_then(|stem| stem.to_str())
                            .unwrap_or(&name)
                            .to_ascii_lowercase(),
                        show,
                    })
                })
                .collect();
            if rules.is_empty() {
                WindowPolicy::Auto
            } else {
                WindowPolicy::Filter(rules)
            }
        }
    }
}

/// Resolve the program the way `CreateProcessW` roughly would: as given, then PATH with
/// PATHEXT. A PATH hit can be an app-execution-alias stub with no readable PE header
/// (WindowsApps), so every candidate is kept and the caller takes the first header that
/// is actually readable; nothing resolved means "hide" below.
fn program_candidates(program: &str) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let direct = Path::new(program);
    if direct.is_file() {
        candidates.push(direct.to_path_buf());
    }
    if let Some(path) = std::env::var_os("PATH") {
        // The name as given first: CreateProcessW resolves "notepad.exe" directly.
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join(program);
            if candidate.is_file() {
                candidates.push(candidate);
            }
        }
        // Then PATHEXT variants, but only for a bare name (Windows appends ".exe";
        // an explicit extension is never re-extended).
        if Path::new(program)
            .extension()
            .is_none_or(|ext| ext.is_empty())
        {
            let extensions: Vec<String> = std::env::var_os("PATHEXT")
                .map(|value| {
                    std::env::split_paths(&value)
                        .filter_map(|ext| ext.to_str().map(|ext| ext.to_ascii_lowercase()))
                        .collect()
                })
                .unwrap_or_else(|| vec![".exe".into(), ".com".into()]);
            for dir in std::env::split_paths(&path) {
                for extension in &extensions {
                    let candidate = dir.join(format!("{program}{extension}"));
                    if candidate.is_file() {
                        candidates.push(candidate);
                    }
                }
            }
        }
    }
    candidates
}

/// The first PE subsystem any candidate exposes; `None` when no candidate has a header.
fn program_subsystem(program: &str) -> Option<u16> {
    program_candidates(program)
        .into_iter()
        .find_map(|candidate| pe_subsystem(&candidate))
}

/// Whether this child gets `STARTF_USESHOWWINDOW`/`SW_HIDE`. Explicit `+program`/`-program`
/// filter rules win first; then, under `Auto`/`Filter`, the decision is made by the
/// target's PE subsystem: only console programs are forced hidden, so a shell command that
/// starts notepad still shows it. Anything whose header cannot be read is treated as a
/// console: the pipe contract is background execution, and a stray hidden GUI window is a
/// smaller failure than a painted flash over the user's work.
fn child_should_hide(program: &str, policy: &WindowPolicy) -> bool {
    match policy {
        WindowPolicy::ShowAll => false,
        WindowPolicy::HideAll => true,
        WindowPolicy::Auto => match program_subsystem(program) {
            Some(SUBSYSTEM_WINDOWS_GUI) => false,
            // Explicit console subsystems and unknown/unreadable headers both stay
            // hidden (see the comment above).
            Some(SUBSYSTEM_WINDOWS_CUI) | Some(_) | None => true,
        },
        WindowPolicy::Filter(rules) => {
            let stem = Path::new(program)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(|stem| stem.to_ascii_lowercase())
                .unwrap_or_default();
            if let Some(rule) = rules.iter().find(|rule| rule.program == stem) {
                return !rule.show;
            }
            match program_subsystem(program) {
                Some(SUBSYSTEM_WINDOWS_GUI) => false,
                Some(_) | None => true,
            }
        }
    }
}

/// Read the PE subsystem without pulling in a PE crate: MZ, e_lfanew at 0x3C, PE\0\0,
/// optional header at +24, magic 0x10b/0x20b, subsystem as u16 at optional+68 (both
/// PE32 and PE32+). Any malformed or missing structure is `None`, never a panic: this
/// feeds a policy decision, and the spawn must not fail because a header is unusual.
fn pe_subsystem(path: &Path) -> Option<u16> {
    let mut file = File::open(path).ok()?;
    let mut dos = [0u8; 0x40];
    file.read_exact(&mut dos).ok()?;
    if dos[0..2] != *b"MZ" {
        return None;
    }
    let lfanew = u32::from_le_bytes(dos[0x3C..0x40].try_into().ok()?) as u64;
    file.seek(io::SeekFrom::Start(lfanew)).ok()?;
    let mut signature = [0u8; 4];
    file.read_exact(&mut signature).ok()?;
    if signature != *b"PE\0\0" {
        return None;
    }
    file.seek(io::SeekFrom::Current(20)).ok()?; // skip the COFF file header
    let mut header = [0u8; 70];
    file.read_exact(&mut header).ok()?;
    if header[0..2] != *b"\x0b\x01" && header[0..2] != *b"\x0b\x02" {
        return None; // not PE32 or PE32+
    }
    Some(u16::from_le_bytes(header[68..70].try_into().ok()?))
}

/// Fill a fresh [`STARTUPINFOEXW`] for a hidden child: the documented pair's show-state half
/// (`STARTF_USESHOWWINDOW`/`SW_HIDE`) beside the std handles, for the extended creation path
/// that also carries the restricted handle list. Pure so the flag delivery is a unit test
/// rather than something that must be watched for on someone's screen.
fn child_startup_hidden(stdin: HANDLE, stdout: HANDLE, stderr: HANDLE) -> STARTUPINFOEXW {
    STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW {
            cb: size_of::<STARTUPINFOEXW>() as u32,
            dwFlags: STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW,
            wShowWindow: SW_HIDE,
            hStdInput: stdin,
            hStdOutput: stdout,
            hStdError: stderr,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Fill a fresh [`STARTUPINFOW`] for a shown child. The shown side deliberately avoids the
/// extended startup info: `EXTENDED_STARTUPINFO_PRESENT` suppresses the console window even
/// with an explicit `STARTF_USESHOWWINDOW`/`SW_SHOWNORMAL` (measured: identical spawns differ
/// only by that flag, and only the plain one paints), and a window we want painted outweighs
/// the restricted handle list - the inheritable set here is the output pipe and NUL, which a
/// child we are showing windows to may see anyway. Asking for `SW_SHOWNORMAL` explicitly
/// rather than omitting the flag matters too: the console host otherwise inherits the creating
/// context's show state, and when the chain descends from the windowless daemon that state is
/// hidden - the flash the Settings switch off promises only appears when asked for by name.
fn child_startup_shown(stdin: HANDLE, stdout: HANDLE, stderr: HANDLE) -> STARTUPINFOW {
    STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW,
        wShowWindow: SW_SHOWNORMAL,
        hStdInput: stdin,
        hStdOutput: stdout,
        hStdError: stderr,
        ..Default::default()
    }
}

fn create_process(
    request: &CreatePipe,
    client: &OwnedHandle,
    hide_children: bool,
) -> io::Result<Spawned> {
    let stdin = null_handle()?;
    // A child that closes one of stdout or stderr must still write to the
    // other, so stderr gets its own handle to the same pipe.
    let stderr = duplicate(client)?;
    let handles = [
        stdin.as_raw_handle(),
        client.as_raw_handle(),
        stderr.as_raw_handle(),
    ];
    let mut command = command_line(&request.program, &request.args)?;
    let environment = environment_block(&request.env)?;
    let directory = wide(request.cwd.as_os_str())?;
    // Hidden children take the extended path: the restricted handle list beside
    // the no-window pair. Shown children take a plain STARTUPINFOW, because
    // EXTENDED_STARTUPINFO_PRESENT is what eats the console window (see
    // child_startup_shown); the attribute list lives beside the call so it
    // outlives exactly that call, and `handles` stays in scope for the same reason.
    if hide_children {
        let attributes = Attributes::new(&handles)?;
        let mut startup = child_startup_hidden(
            stdin.as_raw_handle(),
            client.as_raw_handle(),
            stderr.as_raw_handle(),
        );
        startup.lpAttributeList = attributes.list();
        create_with(
            &startup as *const STARTUPINFOEXW as *mut c_void,
            CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT,
            &mut command,
            &environment,
            &directory,
        )
    } else {
        let startup = child_startup_shown(
            stdin.as_raw_handle(),
            client.as_raw_handle(),
            stderr.as_raw_handle(),
        );
        // CREATE_NEW_CONSOLE, not merely the absence of CREATE_NO_WINDOW: console children
        // would otherwise *inherit* the daemon's own console - headless in production - and
        // a "shown" child sharing a hidden console shows nothing (measured: attach succeeds
        // on the inherited headless console, GetConsoleWindow stays null forever). Asking
        // for a new console makes the shown promise independent of what the daemon happens
        // to be attached to.
        create_with(
            &startup as *const STARTUPINFOW as *mut c_void,
            CREATE_NEW_CONSOLE,
            &mut command,
            &environment,
            &directory,
        )
    }
}

/// One `CreateProcessW` with the shared buffers, the caller's startup info (whose exact
/// type Windows reads from its `cb`) and the policy's creation flags.
fn create_with(
    startup: *mut c_void,
    flags: u32,
    command: &mut Vec<u16>,
    environment: &[u16],
    directory: &[u16],
) -> io::Result<Spawned> {
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: every buffer and handle (including the startup info the pointer
    // targets and any attribute list it references) stays live through the call;
    // the child shares the output pipe through the handle list or, shown, through
    // the inherited set. It stays suspended until the caller has put it in its job.
    let created = unsafe {
        CreateProcessW(
            null(),
            command.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | flags,
            environment.as_ptr().cast(),
            directory.as_ptr(),
            startup.cast(),
            &mut info,
        )
    };
    if created == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateProcessW returned new, uniquely owned handles.
    Ok(unsafe {
        Spawned {
            pid: info.dwProcessId,
            process: Some(OwnedHandle::from_raw_handle(info.hProcess)),
            thread: OwnedHandle::from_raw_handle(info.hThread),
        }
    })
}

/// Waits for the child to exit, then reports the exit code, or the signal the
/// daemon sent when it terminated the tree.
fn wait_exit(process: &Process) -> io::Result<Exit> {
    let Some(handle) = process.process_handle() else {
        return Err(io::Error::other("process has been reaped"));
    };
    // SAFETY: the process object stays open for the whole wait.
    if unsafe { WaitForSingleObject(handle.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error());
    }
    let mut state = process.lock();
    let handles = state.handles.take();
    let mut code = 0;
    // SAFETY: a signalled process object has a final exit code.
    if unsafe { GetExitCodeProcess(handle.as_raw_handle(), &mut code) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if let Some(job) = handles.and_then(|handles| handles.job)
        && let Err(error) = job.finish(code != 0 && state.killed.is_none())
    {
        eprintln!("pipe process {}: job cleanup failed: {error}", process.pid);
    }
    Ok(match state.killed.take() {
        Some(name) => Exit::Signal(name.to_string()),
        None => Exit::Code(code),
    })
}

/// Wakes the reader on shutdown or once the waiter has published the exit.
struct SignalOnDrop(Arc<OwnedHandle>);

impl SignalOnDrop {
    fn new() -> io::Result<Self> {
        event().map(|event| Self(Arc::new(event)))
    }
}

impl Drop for SignalOnDrop {
    fn drop(&mut self) {
        // SAFETY: the shared event stays open through the call.
        unsafe {
            SetEvent(self.0.as_raw_handle());
        }
    }
}

/// One overlapped read: stable allocations for the `OVERLAPPED` and the buffer
/// the kernel writes into, and an RAII drop that cancels and reaps a pending
/// operation before either allocation is released.
struct Read {
    // Fields drop in declaration order, so the allocations the kernel points
    // at go first and the handles they refer to stay open until last.
    overlapped: Retained<OVERLAPPED>,
    buffer: Retained<[u8; READ_BYTES]>,
    event: OwnedHandle,
    pipe: OwnedHandle,
    pending: bool,
}

impl Read {
    fn new(pipe: OwnedHandle) -> io::Result<Self> {
        let event = event()?;
        Ok(Self {
            overlapped: Retained::new(OVERLAPPED {
                hEvent: event.as_raw_handle(),
                ..Default::default()
            }),
            buffer: Retained::new([0; READ_BYTES]),
            event,
            pipe,
            pending: false,
        })
    }

    fn is_pending(&self) -> bool {
        self.pending
    }

    /// Submits one read. `Some` means it completed before returning.
    fn submit(&mut self) -> io::Result<Option<usize>> {
        debug_assert!(!self.pending);
        // SAFETY: the OVERLAPPED and buffer are stable Retained allocations and
        // stay live until the completion is reaped; only this struct uses them.
        unsafe {
            ResetEvent(self.event.as_raw_handle());
            if ReadFile(
                self.pipe.as_raw_handle(),
                self.buffer.as_ptr().cast::<u8>(),
                READ_BYTES as u32,
                null_mut(),
                self.overlapped.as_ptr(),
            ) != 0
            {
                self.pending = true;
                return self.complete().map(Some);
            }
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
            return Err(error);
        }
        self.pending = true;
        Ok(None)
    }

    /// Reaps the completion. Waiting guarantees the kernel is done with the
    /// buffers whether the read succeeded or failed.
    fn complete(&mut self) -> io::Result<usize> {
        let mut count = 0;
        // SAFETY: this operation was submitted and its buffers are live.
        let completed = unsafe {
            GetOverlappedResult(
                self.pipe.as_raw_handle(),
                self.overlapped.as_ptr(),
                &mut count,
                1,
            )
        };
        self.pending = false;
        if completed == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(count as usize)
    }

    /// The bytes of a completed read.
    fn bytes(&self, length: usize) -> &[u8] {
        debug_assert!(!self.pending);
        // SAFETY: no read is pending, so the kernel has stopped using the
        // allocation and this is its unique owner.
        unsafe { std::slice::from_raw_parts(self.buffer.as_ptr().cast::<u8>(), length) }
    }

    fn event(&self) -> HANDLE {
        self.event.as_raw_handle()
    }
}

impl Drop for Read {
    fn drop(&mut self) {
        if !self.pending {
            return;
        }
        let mut count = 0;
        // SAFETY: cancel THIS operation, then reap its completion before the
        // OVERLAPPED, buffer or event can be released. CancelIoEx alone does
        // not guarantee the kernel has stopped using them.
        unsafe {
            CancelIoEx(self.pipe.as_raw_handle(), self.overlapped.as_ptr());
            GetOverlappedResult(
                self.pipe.as_raw_handle(),
                self.overlapped.as_ptr(),
                &mut count,
                1,
            );
        }
        self.pending = false;
    }
}

/// Reads output until every writer is gone, until [`DRAIN_AFTER_EXIT`] after
/// the process exits, or until the cancel event fires. Dropping `Read` cancels
/// and reaps a pending read and closes the pipe.
fn read_output(
    pipe: OwnedHandle,
    sink: OutputSink,
    cancel: Arc<OwnedHandle>,
    exit_event: Arc<OwnedHandle>,
) {
    let mut sink = sink;
    let mut read = match Read::new(pipe) {
        Ok(read) => read,
        Err(error) => {
            sink.failed(error.to_string());
            return;
        }
    };
    // The process may have exited before the reader started.
    let mut exited = is_signalled(&exit_event);
    let mut deadline = exited.then(|| Instant::now() + DRAIN_AFTER_EXIT);
    loop {
        // Cancellation and the exit win over output, so a descendant that
        // writes without pause cannot keep the reader from noticing them.
        if is_signalled(&cancel) {
            // Like Unix, shutdown is not an EOF the actor needs to observe.
            return;
        }
        if !exited && is_signalled(&exit_event) {
            exited = true;
            deadline = Some(Instant::now() + DRAIN_AFTER_EXIT);
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            // Close the pipe before reporting EOF.
            drop(read);
            sink.eof();
            return;
        }
        let completed = if read.is_pending() {
            let timeout = match deadline {
                None => INFINITE,
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    // Round up: a sub-millisecond remainder must not be a busy 0.
                    left.as_nanos().div_ceil(1_000_000).min(u32::MAX as u128) as u32
                }
            };
            // Cancel is first: WaitForMultipleObjects reports the lowest
            // signalled index, so an always-readable pipe cannot starve it.
            let handles = [
                cancel.as_raw_handle(),
                read.event(),
                exit_event.as_raw_handle(),
            ];
            // Once the exit is seen, stop waiting on its signalled handle.
            let count = if exited { 2 } else { 3 };
            // SAFETY: every handle stays live through the wait.
            match unsafe { WaitForMultipleObjects(count, handles.as_ptr(), 0, timeout) } {
                CANCEL_READY => return,
                READ_READY => Some(read.complete()),
                PROCESS_READY => {
                    exited = true;
                    deadline = Some(Instant::now() + DRAIN_AFTER_EXIT);
                    None
                }
                WAIT_TIMEOUT => {
                    // The drain deadline passed with a descendant still holding the pipe open.
                    drop(read);
                    sink.eof();
                    return;
                }
                _ => {
                    let error = io::Error::last_os_error();
                    drop(read);
                    sink.failed(error.to_string());
                    return;
                }
            }
        } else {
            match read.submit() {
                Ok(Some(length)) => Some(Ok(length)),
                Ok(None) => None,
                Err(error) => Some(Err(error)),
            }
        };
        let Some(result) = completed else {
            continue;
        };
        match result {
            Ok(0) => {
                drop(read);
                sink.eof();
                return;
            }
            Ok(length) => {
                // The next iteration checks cancel, the exit and the deadline
                // again before reading more.
                if !sink.write(read.bytes(length)) {
                    return;
                }
            }
            Err(error) => {
                drop(read);
                if is_end_of_output(&error) {
                    sink.eof();
                } else {
                    sink.failed(error.to_string());
                }
                return;
            }
        }
    }
}

/// Whether `handle` is signalled.
fn is_signalled(handle: &OwnedHandle) -> bool {
    // SAFETY: the handle stays open through the zero-timeout wait.
    unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) == WAIT_OBJECT_0 }
}

fn is_end_of_output(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(code)
            if code == ERROR_BROKEN_PIPE as i32
                || code == ERROR_PIPE_NOT_CONNECTED as i32
                || code == ERROR_NO_DATA as i32
                // Our own CancelIoEx, or the handle closing under us.
                || code == ERROR_OPERATION_ABORTED as i32
    )
}

/// The daemon's read end and the child's inheritable write end.
struct OutputPipe {
    server: OwnedHandle,
    client: OwnedHandle,
}

fn output_pipe() -> Result<OutputPipe> {
    let security = PrivateSecurity::new()?;
    let name: Vec<u16> = format!(r"\\.\pipe\opencode-pty-{:032x}", rand::random::<u128>())
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: the name is NUL-terminated and the descriptor and attributes
    // outlive the call. One private, inbound, byte-mode instance with a 64 KiB
    // in-buffer, so the child can write ahead while the reader is busy.
    let server = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_INBOUND | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            BUFFER_BYTES,
            0,
            &security.attributes(),
        )
    };
    let server = owned_handle(server).context("failed to create output pipe")?;
    // The client connects by opening the single instance; no ConnectNamedPipe
    // is needed, as with Rust's anonymous pipes. Read attributes are included
    // so clients that fstat their stdout (Git Bash, Python, Go) can query it.
    // SAFETY: the same NUL-terminated name; only the returned handle is
    // inheritable, and it is the only handle of this open.
    let client = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE | FILE_READ_ATTRIBUTES,
            0,
            &inheritable(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    let client = owned_handle(client).context("failed to connect output pipe")?;
    Ok(OutputPipe { server, client })
}

/// A kill-on-close job: terminating it kills every descendant, and a crashed
/// daemon closes it and kills them too.
#[derive(Debug)]
struct Job(OwnedHandle);

impl Job {
    fn new(id: TerminalId) -> Option<Self> {
        // SAFETY: an unnamed job with default attributes, adopted on success.
        let job = match owned_handle(unsafe { CreateJobObjectW(null(), null()) }) {
            Ok(job) => Self(job),
            Err(error) => {
                warn_no_job(id, &error);
                return None;
            }
        };
        if let Err(error) = job.set_limits(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE) {
            warn_no_job(id, &error);
            return None;
        }
        Some(job)
    }

    fn set_limits(&self, flags: u32) -> io::Result<()> {
        let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                LimitFlags: flags,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: the job stays open through the call and the limits match
        // the extended-information class.
        if unsafe {
            SetInformationJobObject(
                self.handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn handle(&self) -> HANDLE {
        self.0.as_raw_handle()
    }

    fn assign(&self, process: &OwnedHandle) -> io::Result<()> {
        // SAFETY: the job and process handles stay open through the call.
        if unsafe { AssignProcessToJobObject(self.handle(), process.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn finish(self, failed: bool) -> io::Result<()> {
        // No console and no SIGTERM grace. If termination fails, closing the
        // still-armed job is the fallback. For a successful command disarm
        // kill-on-close before releasing the handle.
        if failed && unsafe { TerminateJobObject(self.handle(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        self.set_limits(0)
    }
}

fn warn_no_job(id: TerminalId, error: &io::Error) {
    eprintln!("pipe process {id}: running without a job object: {error}");
}

/// Opens the output file first, so a bad path fails the request with nothing
/// to clean up. Truncates through the handle without following a reparse point
/// planted at the final component.
fn open_output(path: &Path) -> Result<File> {
    let message = format!("failed to open output file {}", path.display());
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .with_context(|| message.clone())?;
    if file
        .metadata()
        .with_context(|| message.clone())?
        .file_attributes()
        & FILE_ATTRIBUTE_REPARSE_POINT
        != 0
    {
        bail!("{message}: output path is a reparse point");
    }
    file.set_len(0).with_context(|| message)?;
    Ok(file)
}

fn inheritable() -> SECURITY_ATTRIBUTES {
    SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: null_mut(),
        bInheritHandle: 1,
    }
}

fn null_handle() -> io::Result<OwnedHandle> {
    let name: Vec<u16> = "NUL\0".encode_utf16().collect();
    // SAFETY: the name is NUL-terminated; the handle is inheritable only for
    // the spawn that lists it.
    owned_handle(unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &inheritable(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    })
}

/// Duplicates a handle for the child, inheritable and with the same access.
fn duplicate(handle: &OwnedHandle) -> io::Result<OwnedHandle> {
    let mut duplicate = null_mut();
    // SAFETY: both process handles are pseudo-handles for this process and the
    // source handle is live; the new handle is adopted below.
    if unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            handle.as_raw_handle(),
            GetCurrentProcess(),
            &mut duplicate,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    owned_handle(duplicate)
}

/// The command line `CreateProcessW` parses and the child recovers with
/// `CommandLineToArgvW`/MSVCRT rules: the same algorithm as Rust std.
fn command_line(program: &str, args: &[String]) -> io::Result<Vec<u16>> {
    // A NUL would truncate the line, and the program is always quoted, so a
    // quote in it cannot be represented.
    if program.contains(['\0', '"']) || args.iter().any(|arg| arg.contains('\0')) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "command cannot be passed to a child process",
        ));
    }
    let mut line = Vec::new();
    // Always quoted: CreateProcessW finds the executable in the first token,
    // and quoting removes any ambiguity for the child.
    line.push('"' as u16);
    line.extend(program.encode_utf16());
    line.push('"' as u16);
    for arg in args {
        line.push(' ' as u16);
        append_arg(&mut line, arg);
    }
    // CreateProcessW needs a terminated string; without this it reads past the
    // buffer and runs the last argument plus whatever follows it.
    line.push(0);
    Ok(line)
}

/// Quotes one argument only when it needs it, doubling backslashes before a
/// quote and at the end of a quoted argument.
fn append_arg(line: &mut Vec<u16>, arg: &str) {
    let quote = arg.is_empty() || arg.contains([' ', '\t']);
    if quote {
        line.push('"' as u16);
    }
    let mut backslashes = 0;
    for unit in arg.encode_utf16() {
        if unit == '\\' as u16 {
            backslashes += 1;
        } else {
            if unit == '"' as u16 {
                // Add n+1 backslashes to total 2n+1 before the internal quote.
                line.extend((0..=backslashes).map(|_| '\\' as u16));
            }
            backslashes = 0;
        }
        line.push(unit);
    }
    if quote {
        // Add n backslashes to total 2n before the closing quote.
        line.extend((0..backslashes).map(|_| '\\' as u16));
        line.push('"' as u16);
    }
}

/// Exactly the given environment, with nothing inherited from the daemon:
/// entries deduplicated and sorted the way Windows compares variable names,
/// terminated by a NUL, and a final NUL for the block.
fn environment_block(env: &HashMap<String, String>) -> io::Result<Vec<u16>> {
    let mut entries = Vec::with_capacity(env.len());
    for (key, value) in env {
        // Windows allows a leading `=` for per-drive current directories
        // (`=C:`), but no other `=` in the name, and a lone `=` is invalid.
        if key.is_empty()
            || key == "="
            || key.contains('\0')
            || value.contains('\0')
            || key.strip_prefix('=').unwrap_or(key).contains('=')
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "environment variable cannot be passed to a child process",
            ));
        }
        entries.push((
            key.encode_utf16().collect::<Vec<_>>(),
            value.encode_utf16().collect::<Vec<_>>(),
        ));
    }
    // Case-insensitive order, with the ordinal-largest variant first so that
    // deduplication keeps it: the same request always produces the same block.
    entries.sort_by(|a, b| compare_keys(&a.0, &b.0).then_with(|| b.cmp(a)));
    entries.dedup_by(|a, b| compare_keys(&a.0, &b.0) == Ordering::Equal);
    let mut block = Vec::new();
    // An empty environment is an empty entry before the terminating NUL.
    if entries.is_empty() {
        block.push(0);
    }
    for (key, value) in entries {
        block.extend(key);
        block.push('=' as u16);
        block.extend(value);
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

/// Compares variable names the way Windows does: case-insensitively, then
/// ordinally (`CompareStringOrdinal(..., TRUE)`, as Rust std's `EnvKey`).
fn compare_keys(a: &[u16], b: &[u16]) -> Ordering {
    // SAFETY: both slices are valid UTF-16 of the given length.
    let result =
        unsafe { CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1) };
    match result {
        CSTR_LESS_THAN => Ordering::Less,
        CSTR_GREATER_THAN => Ordering::Greater,
        CSTR_EQUAL => Ordering::Equal,
        // Not expected for valid UTF-16; keep a total order regardless.
        _ => a.cmp(b),
    }
}

/// An initialized process-attribute list and the buffer it points into, freed
/// in the right order. The lifetime ties it to the handle array its value
/// points into.
struct Attributes<'a> {
    // Never read: the list points into this allocation, which must stay put
    // and alive for the list's lifetime.
    _buffer: Vec<usize>,
    list: *mut c_void,
    _attached: PhantomData<&'a ()>,
}

impl<'a> Attributes<'a> {
    fn new(handles: &'a [HANDLE]) -> io::Result<Self> {
        let mut bytes = 0;
        // SAFETY: the first call only reports the required size.
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes);
        }
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0_usize; bytes.div_ceil(size_of::<usize>())];
        let list = buffer.as_mut_ptr().cast::<c_void>();
        // SAFETY: the buffer is at least `bytes` long, `usize`-aligned, and
        // outlives the list.
        if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut bytes) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let this = Self {
            _buffer: buffer,
            list,
            _attached: PhantomData,
        };
        // SAFETY: the list was initialized for one attribute; the handle array
        // outlives the list.
        if unsafe {
            UpdateProcThreadAttribute(
                this.list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast::<c_void>(),
                size_of_val(handles),
                null_mut(),
                null(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(this)
    }

    fn list(&self) -> *mut c_void {
        self.list
    }
}

impl Drop for Attributes<'_> {
    fn drop(&mut self) {
        // SAFETY: the list was successfully initialized and is unused after.
        unsafe {
            DeleteProcThreadAttributeList(self.list);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::PipeMetadata;
    use windows_sys::Win32::System::JobObjects::IsProcessInJob;

    fn text(value: &[u16]) -> String {
        String::from_utf16(value).unwrap()
    }

    fn test_request(program: &str, args: &[&str]) -> CreatePipe {
        CreatePipe {
            program: program.into(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            cwd: std::env::current_dir().unwrap(),
            env: ["PATH", "SystemRoot", "TEMP"]
                .into_iter()
                .filter_map(|name| Some((name.to_string(), std::env::var(name).ok()?)))
                .collect(),
            group_id: "test".into(),
            output_path: std::env::temp_dir().join(format!(
                "opencode-pty-pipe-test-{:032x}.out",
                rand::random::<u128>()
            )),
            metadata: PipeMetadata::new(),
        }
    }

    #[test]
    fn command_lines_are_terminated_and_quoted_for_msvcrt_parsing() {
        let line = command_line("cmd.exe", &["/d".into(), "/c".into(), "echo hi".into()]).unwrap();
        assert_eq!(line.last(), Some(&0));
        assert_eq!(
            text(&line[..line.len() - 1]),
            r#""cmd.exe" /d /c "echo hi""#
        );

        let line = command_line("a b.exe", &[String::new(), r#"echo "hi""#.into()]).unwrap();
        assert_eq!(
            text(&line[..line.len() - 1]),
            r#""a b.exe" "" "echo \"hi\"""#
        );

        // A quoted argument with a trailing backslash keeps the closing quote.
        let line = command_line("x.exe", &[r"C:\a b\".into()]).unwrap();
        assert_eq!(text(&line[..line.len() - 1]), r#""x.exe" "C:\a b\\""#);
    }

    #[test]
    fn command_lines_reject_unrepresentable_programs_and_arguments() {
        assert!(command_line("a\0b", &[]).is_err());
        assert!(command_line("a\"b", &[]).is_err());
        assert!(command_line("x.exe", &["a\0b".into()]).is_err());
    }

    #[test]
    fn environment_blocks_are_sorted_and_double_terminated() {
        let env = HashMap::from([
            ("B".to_string(), "2".to_string()),
            ("A".to_string(), "1".to_string()),
        ]);
        let block = environment_block(&env).unwrap();
        assert_eq!(block, "A=1\0B=2\0\0".encode_utf16().collect::<Vec<_>>());

        let empty = environment_block(&HashMap::new()).unwrap();
        assert_eq!(empty, [0, 0]);
    }

    #[test]
    fn environment_blocks_accept_drive_directories_and_collapse_case_variants() {
        let env = HashMap::from([
            ("=C:".to_string(), r"C:\work".to_string()),
            ("PATH".to_string(), "upper".to_string()),
            ("Path".to_string(), "lower".to_string()),
        ]);
        let block = environment_block(&env).unwrap();
        let block = text(&block);
        // The ordinal-largest case variant wins, deterministically.
        assert_eq!(block, "=C:=C:\\work\0Path=lower\0\0");

        for invalid in [("", "x"), ("=", "x"), ("A=B", "x"), ("A\0B", "x")] {
            let env = HashMap::from([(invalid.0.to_string(), invalid.1.to_string())]);
            assert!(environment_block(&env).is_err(), "{:?}", invalid.0);
        }
    }

    #[test]
    fn environment_blocks_are_ordered_like_compare_string_ordinal() {
        let env = HashMap::from([
            ("a".to_string(), "1".to_string()),
            ("B".to_string(), "2".to_string()),
        ]);
        let block = environment_block(&env).unwrap();
        // Case-insensitive ordinal puts `a` before `B`; raw UTF-16 orders `B`
        // first because its code unit is smaller.
        assert_eq!(text(&block), "a=1\0B=2\0\0");
    }

    /// Distinct non-null stand-ins for inherited handles; only identity is asserted.
    fn fake_handle(n: usize) -> HANDLE {
        std::ptr::without_provenance_mut(n)
    }

    #[test]
    fn child_startup_carries_the_no_window_pair_by_default() {
        // The flag delivery is the whole fix, so it is pinned here rather than left to
        // someone noticing a console flash on their desktop.
        let startup = child_startup_hidden(fake_handle(1), fake_handle(2), fake_handle(3));
        assert_eq!(startup.StartupInfo.cb as usize, size_of::<STARTUPINFOEXW>());
        assert_eq!(
            startup.StartupInfo.dwFlags,
            STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW,
            "the show state must be honored, not just the std handles"
        );
        assert_eq!(startup.StartupInfo.wShowWindow, SW_HIDE);
        assert_eq!(startup.StartupInfo.hStdInput, fake_handle(1));
        assert_eq!(startup.StartupInfo.hStdOutput, fake_handle(2));
        assert_eq!(startup.StartupInfo.hStdError, fake_handle(3));
        assert!(
            startup.lpAttributeList.is_null(),
            "the caller attaches the list"
        );
    }

    #[test]
    fn child_startup_asks_for_the_default_show_state_when_told_to_show() {
        // The shown side must own the show state explicitly and avoid the extended
        // startup info: omitting the flag lets the console host inherit a hidden creating
        // context (observed: a policy-shown cmd attached to a console with no window), and
        // EXTENDED_STARTUPINFO_PRESENT suppresses the window even with the flag set.
        // create_process gives this STARTUPINFOW no attribute list at all.
        let startup = child_startup_shown(fake_handle(1), fake_handle(2), fake_handle(3));
        assert_eq!(startup.cb as usize, size_of::<STARTUPINFOW>());
        assert_eq!(startup.dwFlags, STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW);
        assert_eq!(startup.wShowWindow, SW_SHOWNORMAL);
        assert_eq!(startup.hStdOutput, fake_handle(2));
    }

    #[test]
    fn window_policy_reads_the_three_documented_spellings() {
        assert_eq!(window_policy_from(None), WindowPolicy::Auto);
        assert_eq!(window_policy_from(Some("".into())), WindowPolicy::Auto);
        assert_eq!(
            window_policy_from(Some("garbage".into())),
            WindowPolicy::Auto
        );
        for yes in ["1", "TRUE", " yes ", "All"] {
            assert_eq!(
                window_policy_from(Some(yes.into())),
                WindowPolicy::ShowAll,
                "{yes}"
            );
        }
        for no in ["0", "False", " NO ", "none"] {
            assert_eq!(
                window_policy_from(Some(no.into())),
                WindowPolicy::HideAll,
                "{no}"
            );
        }
    }

    #[test]
    fn pe_subsystem_classifies_the_two_system_binaries_that_define_the_filter() {
        // notepad is the reason the filter exists; cmd is what it must still hide.
        let root = std::env::var("SystemRoot").expect("SystemRoot");
        let notepad = Path::new(&root).join(r"System32\notepad.exe");
        let cmd = Path::new(&root).join(r"System32\cmd.exe");
        assert_eq!(pe_subsystem(&notepad), Some(SUBSYSTEM_WINDOWS_GUI));
        assert_eq!(pe_subsystem(&cmd), Some(SUBSYSTEM_WINDOWS_CUI));
    }

    #[test]
    fn pe_subsystem_is_total_and_never_panics_on_junk() {
        let dir =
            std::env::temp_dir().join(format!("opencode-pty-pe-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let junk = dir.join("junk.exe");
        std::fs::write(&junk, b"not a pe file at all").unwrap();
        assert_eq!(pe_subsystem(&junk), None);
        assert_eq!(pe_subsystem(&dir.join("missing.exe")), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn auto_spares_gui_children_and_hides_consoles_and_unknowns() {
        // The user-visible contract: notepad shows, shells and unresolvable programs hide.
        assert!(!child_should_hide("notepad.exe", &WindowPolicy::Auto));
        assert!(child_should_hide("cmd.exe", &WindowPolicy::Auto));
        assert!(
            child_should_hide("definitely-not-a-real-program-xyz", &WindowPolicy::Auto),
            "an unreadable header must default to the hidden side"
        );
    }

    #[test]
    fn the_explicit_policies_override_the_subsystem_filter() {
        assert!(!child_should_hide("cmd.exe", &WindowPolicy::ShowAll));
        assert!(child_should_hide("notepad.exe", &WindowPolicy::HideAll));
    }

    #[test]
    fn a_list_value_becomes_filter_rules_that_amend_the_subsystem_default() {
        // "+cmd.exe" forces the cmd console visible, "-notepad" forces Word's notepad
        // hidden, and everything unlisted keeps the PE-subsystem decision. Matching is
        // on the lowercase file stem, so spelling the name with or without .exe is equal.
        let policy = window_policy_from(Some(" +cmd.exe , -NOTEPAD, junk-entry ".into()));
        let WindowPolicy::Filter(rules) = &policy else {
            panic!("a list must parse to filter rules, got {policy:?}");
        };
        assert_eq!(rules.len(), 2, "entries without a sign are not rules");
        assert!(
            !child_should_hide("cmd.exe", &policy),
            "+cmd forces the console shown"
        );
        assert!(
            !child_should_hide("cmd", &policy),
            "the stem matches with or without the extension"
        );
        assert!(
            child_should_hide("notepad.exe", &policy),
            "-notepad hides it over GUI"
        );
        assert!(
            !child_should_hide("charmap.exe", &policy),
            "unlisted GUI programs keep the auto decision"
        );
        assert!(
            child_should_hide("definitely-not-a-real-program-xyz", &policy),
            "unlisted unknowns keep the safe default"
        );
    }

    /// `AttachConsole` is process-wide state; serialize probes across test threads.
    static CONSOLE_PROBE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Whether the child has a console window on the user's desktop, probed by attaching
    /// this process to its console and asking for the console's window. An attach can only
    /// succeed if a console exists, so there are no false positives from outside; and
    /// `GetConsoleWindow` tells the two kinds of console apart: `CREATE_NO_WINDOW` attaches
    /// a headless console whose window is null, while an ordinary console has the painted
    /// host window the whole switch is about. `patience` covers the gap between resume and
    /// console creation; a hidden child spends it finding no window, so keep it short.
    /// The probe detaches its own console first - a process may be attached to exactly one
    /// console - and releases every attach before returning.
    fn console_window_for(pid: u32, patience: std::time::Duration) -> bool {
        use windows_sys::Win32::System::Console::{AttachConsole, FreeConsole, GetConsoleWindow};
        let _guard = CONSOLE_PROBE.lock().unwrap_or_else(PoisonError::into_inner);
        let deadline = Instant::now() + patience;
        loop {
            // SAFETY: FreeConsole is always callable, and at most one attach is
            // live at a time; it is released before the probe returns or retries.
            // GetConsoleWindow only reads the just-attached console's own state.
            unsafe { FreeConsole() };
            if unsafe { AttachConsole(pid) } != 0 {
                let shown = !unsafe { GetConsoleWindow() }.is_null();
                unsafe { FreeConsole() };
                if shown {
                    return true;
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// Spawns `cmd` (a console program, so `Auto` hides it and `ShowAll` shows it)
    /// sitting in `ping`, and reports whether it got a console window. The job makes the
    /// kill reach the whole tree, and the ping keeps the child alive while the probe runs.
    fn console_child_gets_a_console(policy: &WindowPolicy) -> bool {
        let request = test_request("cmd.exe", &["/d", "/c", "ping", "-n", "5", "127.0.0.1"]);
        let OutputPipe { client, server } = output_pipe().unwrap();
        let process = Arc::new(
            spawn_at(
                3,
                &request,
                Job::new(3),
                client,
                child_should_hide("cmd.exe", policy),
            )
            .unwrap(),
        );
        let seen = console_window_for(process.pid(), std::time::Duration::from_secs(2));
        process.kill();
        let _ = wait_exit(&process);
        drop(server);
        let _ = std::fs::remove_file(&request.output_path);
        seen
    }

    /// The pair the Settings switch promises, told by the OS rather than by our own
    /// flags: shown children really do paint a console (the flash the switch must be
    /// able to bring back), hidden ones really get no console window at all (which is
    /// what keeps them off the desktop).
    #[test]
    fn shown_console_children_get_a_console_and_hidden_ones_do_not() {
        assert!(
            console_child_gets_a_console(&WindowPolicy::ShowAll),
            "the Settings switch off (policy `all`) must restore the ordinary console window, or the switch is a lie"
        );
        assert!(
            !console_child_gets_a_console(&WindowPolicy::Auto),
            "under the automatic rule a console child must have no console window: headless console, no flash"
        );
    }

    /// EnumWindows callback: one entry of (target pid, found) behind the LPARAM.
    unsafe extern "system" fn window_is_mine(
        hwnd: windows_sys::Win32::Foundation::HWND,
        lparam: isize,
    ) -> i32 {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindowThreadProcessId, IsWindowVisible,
        };
        // SAFETY: the caller passes a live `&mut (u32, bool)` for the duration of the walk.
        let (pid, found) = unsafe { &mut *(lparam as *mut (u32, bool)) };
        let mut window_pid = 0;
        // SAFETY: the hwnd is valid for the callback, and the out-parameter is live.
        unsafe { GetWindowThreadProcessId(hwnd, &mut window_pid) };
        if window_pid == *pid && unsafe { IsWindowVisible(hwnd) } != 0 {
            *found = true;
            return 0; // stop the walk
        }
        1
    }

    /// Whether a process owns a visible top-level window, polled for `patience` so a
    /// slow start (the packaged Notepad) does not read as "hidden".
    fn visible_window_for(pid: u32, patience: std::time::Duration) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::EnumWindows;
        let deadline = Instant::now() + patience;
        loop {
            let mut state = (pid, false);
            // SAFETY: the callback only touches `state`, which outlives the call,
            // and reads window handles the enumerator hands it.
            unsafe {
                EnumWindows(
                    Some(window_is_mine),
                    &mut state as *mut (u32, bool) as isize,
                )
            };
            if state.1 {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// Pids of processes named `name` (lowercase compare), for before/after diffs.
    fn pids_named(name: &str) -> std::collections::HashSet<u32> {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        };
        let mut pids = std::collections::HashSet::new();
        // SAFETY: snapshot of all processes; each entry is checked before use.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return pids;
            }
            let mut entry = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..std::mem::zeroed()
            };
            if Process32FirstW(snapshot, &mut entry) != 0 {
                loop {
                    let text = String::from_utf16_lossy(&entry.szExeFile)
                        .trim_end_matches('\0')
                        .to_ascii_lowercase();
                    if text == name {
                        pids.insert(entry.th32ProcessID);
                    }
                    if Process32NextW(snapshot, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snapshot);
        }
        pids
    }

    /// Spawns `program` with the policy's verdict for it and reports whether it (or,
    /// with `follow_reparents`, any fresh process of the same image name) shows a visible
    /// window. The full environment, as the real shells pass: packaged children need it.
    /// The job, plus kills of any fresh same-name pids, cleans everything up.
    fn child_shows_a_window(program: &str, policy: &WindowPolicy, follow_reparents: bool) -> bool {
        let name = program.to_ascii_lowercase();
        let before = follow_reparents.then(|| pids_named(&name));
        // Etiquette: this diffs process names, so a notepad the *user* starts mid-test would
        // count as ours (and get closed). Fine on a test machine you own; the spawn itself is
        // what pins the policy.
        let mut request = test_request(program, &[]);
        request.env = std::env::vars().collect();
        let OutputPipe { client, server } = output_pipe().unwrap();
        let process = Arc::new(
            spawn_at(
                4,
                &request,
                Job::new(4),
                client,
                child_should_hide(program, policy),
            )
            .unwrap(),
        );
        let deadline =
            Instant::now() + std::time::Duration::from_secs(if follow_reparents { 8 } else { 5 });
        let mut seen = false;
        let mut fresh: Vec<u32> = Vec::new();
        while Instant::now() < deadline {
            let mut candidates = vec![process.pid()];
            if let Some(before) = &before {
                for pid in pids_named(&name).difference(before).copied() {
                    if !fresh.contains(&pid) {
                        fresh.push(pid);
                    }
                    candidates.push(pid);
                }
            }
            seen = candidates
                .iter()
                .any(|pid| visible_window_for(*pid, std::time::Duration::ZERO));
            if seen {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        process.kill();
        let _ = wait_exit(&process);
        drop(server);
        let _ = std::fs::remove_file(&request.output_path);
        for pid in fresh {
            // A reparented packaged child outlives our job; close what it showed
            // (or was supposed to hide) so the next run starts clean.
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/F", "/T"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
        seen
    }

    /// The user-facing promise for GUI children, told by the OS. charmap (classic GUI,
    /// own pid, own window) pins both directions of the PE-subsystem rule; notepad pins
    /// the realistic case - the Win11 packaged Notepad runs its window under a brokered
    /// process, so only its shown direction is assertable here (startup show state does
    /// not cross the reparent; the strict-hide path for it is the whole-image `all`
    /// policy, verified live).
    #[test]
    fn gui_children_show_by_default_and_hide_when_the_policy_says_so() {
        assert!(
            child_shows_a_window("charmap.exe", &WindowPolicy::Auto, false),
            "a GUI child must appear under the automatic rule: hiding it is the bug the PE filter exists to avoid"
        );
        assert!(
            !child_shows_a_window("charmap.exe", &WindowPolicy::HideAll, false),
            "strict hide (Settings list `all`) must keep even a GUI child off the desktop"
        );
        assert!(
            child_shows_a_window("notepad.exe", &WindowPolicy::Auto, true),
            "notepad from a background shell must appear, packaged-broker reparenting and all"
        );
    }

    #[test]
    fn signal_kills_a_jobless_child() {
        let request = test_request("ping.exe", &["-n", "30", "127.0.0.1"]);
        let OutputPipe { client, .. } = output_pipe().unwrap();
        let process = Arc::new(spawn(1, &request, None, client).unwrap());
        assert!(!is_signalled(&process.process_handle().unwrap()));
        process.signal(ProcessSignal::Kill).unwrap();
        assert!(matches!(
            wait_exit(&process).unwrap(),
            Exit::Signal(name) if name == "SIGKILL"
        ));
        assert!(process.process_handle().is_none());
    }

    /// A duplicate of `job` with only query access: joining it needs
    /// JOB_OBJECT_ASSIGN_PROCESS.
    fn query_only_job(job: HANDLE) -> OwnedHandle {
        const JOB_OBJECT_QUERY: u32 = 4;
        let mut restricted = null_mut();
        // SAFETY: both process handles are pseudo-handles for this process and
        // the job handle is live; the duplicate is adopted below.
        assert_ne!(
            unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    job,
                    GetCurrentProcess(),
                    &mut restricted,
                    JOB_OBJECT_QUERY,
                    0,
                    0,
                )
            },
            0
        );
        owned_handle(restricted).unwrap()
    }

    #[test]
    fn a_job_handle_without_assign_access_falls_back_to_a_jobless_spawn() {
        let job = Job::new(2).unwrap();
        let query = query_only_job(job.handle());
        let restricted = Job(query_only_job(job.handle()));
        let request = test_request("cmd.exe", &["/d", "/c", "exit /b 5"]);
        let OutputPipe { client, .. } = output_pipe().unwrap();
        let process = Arc::new(spawn(2, &request, Some(restricted), client).unwrap());
        let mut in_job = 0;
        // SAFETY: the process and job handles stay open through this call.
        assert_ne!(
            unsafe {
                IsProcessInJob(
                    process.process_handle().unwrap().as_raw_handle(),
                    query.as_raw_handle(),
                    &mut in_job,
                )
            },
            0
        );
        assert_eq!(in_job, 0, "the restricted job must have been refused");
        assert!(matches!(wait_exit(&process).unwrap(), Exit::Code(5)));
        assert!(process.process_handle().is_none());
    }

    #[test]
    fn store_powershell_joins_its_job_while_another_instance_runs() {
        struct Guarded {
            process: Process,
            _server: OwnedHandle,
        }
        impl Drop for Guarded {
            fn drop(&mut self) {
                self.process.kill();
            }
        }

        struct TempGate(std::path::PathBuf);
        impl Drop for TempGate {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        // Only where PowerShell 7 is installed from the Microsoft Store.
        let Some(alias) = std::env::var_os("LOCALAPPDATA")
            .map(|dir| Path::new(&dir).join(r"Microsoft\WindowsApps\pwsh.exe"))
            .filter(|alias| alias.exists())
        else {
            return;
        };
        let alias = alias.to_str().unwrap();
        let gate = TempGate(std::env::temp_dir().join(format!(
            "opencode-pty-store-pwsh-gate-{:032x}",
            rand::random::<u128>()
        )));
        std::fs::write(&gate.0, "").unwrap();
        let gate_arg = gate.0.display().to_string().replace('\'', "''");

        let start = |id, command: &str| {
            let mut request = test_request(
                alias,
                &[
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    command,
                ],
            );
            // The full environment, as OpenCode passes it to the shell.
            request.env = std::env::vars().collect();
            let OutputPipe { server, client } = output_pipe().unwrap();
            Guarded {
                process: spawn(id, &request, Job::new(id), client).unwrap(),
                _server: server,
            }
        };
        let in_job = |guarded: &Guarded| {
            guarded
                .process
                .lock()
                .handles
                .as_ref()
                .is_some_and(|handles| handles.job.is_some())
        };

        let running = start(3, "Start-Sleep 30");
        let hold = format!(
            "while ([System.IO.File]::Exists('{gate_arg}')) {{ Start-Sleep -Milliseconds 10 }}; exit 3"
        );
        let second = start(4, &hold);
        assert!(in_job(&running));
        assert!(in_job(&second), "the second instance must join its job");

        // Kill the first while the second is still alive: our job must sit
        // inside the Store container job, not the other way round.
        running.process.kill();
        assert!(matches!(
            wait_exit(&running.process).unwrap(),
            Exit::Signal(name) if name == "SIGKILL"
        ));

        std::fs::remove_file(&gate.0).unwrap();
        assert!(matches!(wait_exit(&second.process).unwrap(), Exit::Code(3)));
    }
}
