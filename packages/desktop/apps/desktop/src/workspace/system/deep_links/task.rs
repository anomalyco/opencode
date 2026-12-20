//! The jump list tasks OpenCode Desktop (Electron) registered on Windows: each starts the app with
//! a flag instead of a link (`--opencode-task=new-window`, `--opencode-task=new-session`;
//! `packages/desktop/src/main/native/jump-list.ts`, `opencode#65327`). Windows keeps that list
//! after Rune replaces the app, until Rune's own list goes out (`jump_list`), so a click on one
//! in between does what the link of the same name does (`parse::jump`).

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use rune::{LaunchArgs, Tx};

use super::parse::Jump;
use super::{run_jump, run_new_session_here};
use crate::App;

const FLAG: &str = "--opencode-task=";
/// Cap on queued jump-list tasks waiting on boot or server readiness.
const MAX_PENDING: usize = 16;

/// A Windows Electron jump-list task queued until its destination window is ready.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Task {
    NewWindow,
    NewSession,
}

/// Jump-list tasks waiting until their destination window is ready (`run_startup`).
static PENDING: Mutex<VecDeque<Task>> = Mutex::new(VecDeque::new());

fn parse(arg: &str) -> Option<Task> {
    match arg.strip_prefix(FLAG)? {
        "new-window" => Some(Task::NewWindow),
        "new-session" => Some(Task::NewSession),
        _ => None,
    }
}

fn enqueue(task: Task) {
    let mut q = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if q.len() >= MAX_PENDING {
        q.pop_front();
    }
    q.push_back(task);
}

/// Whether any startup or forwarded jump-list task is waiting to run.
pub(super) fn has_pending() -> bool {
    !PENDING.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
}

fn request_default_dir_if_needed(s: &mut App) {
    if s.live()
        && !s.window.is_settings()
        && s.home_selected().is_none()
        && s.last_used_project().is_none()
        && s.projects.is_empty()
        && crate::start_location::server_directory(s).is_none()
    {
        crate::start_location::ask(s);
    }
}

/// Whether `s` can create a new session on its active server now without hitting a cold-start
/// no-op (`Start::Loading` or unhydrated restore/projects).
fn can_start_new_session(s: &App) -> bool {
    if !s.live()
        || s.window.is_settings()
        || !matches!(s.checkout.boot, crate::servers::runtime::Boot::Ready)
        || !s.kernel.slots.get(&crate::restore::RESTORE).hydrated()
        || !matches!(&*s.source, crate::Source::Live { writes: Some(_), .. })
    {
        return false;
    }
    let home = s.settings_open() || *s.route == crate::Route::Home;
    if !home {
        return true;
    }
    if crate::projects::home::is_verifying(s) {
        return false;
    }
    s.home_selected().is_some()
        || s.last_used_project().is_some()
        || !s.projects.is_empty()
        || crate::start_location::server_directory(s).is_some()
}

/// Whether `s` is ready to run `task` against its own state and active server.
fn ready_here(s: &App, task: Task) -> bool {
    match task {
        Task::NewWindow => s.live() && matches!(s.checkout.boot, crate::servers::runtime::Boot::Ready),
        Task::NewSession => can_start_new_session(s),
    }
}

/// Whether `s` is the destination window for `task` and ready to run it now.
fn can_run_here(s: &App, task: Task) -> bool {
    match task {
        Task::NewWindow => ready_here(s, Task::NewWindow),
        Task::NewSession => {
            if let Some((id, _, _)) = crate::windows::focused_main()
                && id != s.window.id
            {
                return false;
            }
            ready_here(s, Task::NewSession)
        }
    }
}

/// Whether any argument in `launch` is a URL on this build's own scheme (or a notification click),
/// which Rune's `handoff::deliver` already routed to `on_open_url` before calling `on_open_args`.
fn has_own_scheme_arg(launch: &LaunchArgs) -> bool {
    let product = crate::launch::product();
    let own = product.scheme();
    launch.args().iter().any(|a| {
        a.to_str().is_some_and(|arg| {
            arg.trim().split_once("://").is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case(own))
                || rune_notify::click_from_url(arg).is_some()
        })
    })
}

/// Keeps the task among this process's own arguments (`rune::extra_args`), if any.
pub(crate) fn take_startup(args: &[String]) {
    if let Some(task) = args.iter().find_map(|a| parse(a)) {
        enqueue(task);
    }
}

/// Runs any queued tasks (`take_startup` or an early `open_args`) that `s` is ready to handle.
/// Returns `true` when at least one task ran.
pub(super) fn run_startup(s: &mut App, tx: &mut Tx) -> bool {
    let mut ran = false;
    loop {
        let next = {
            let mut q = PENDING.lock().unwrap_or_else(|e| e.into_inner());
            let idx = q.iter().position(|&task| can_run_here(s, task));
            let task = idx.and_then(|i| q.remove(i));
            if q.is_empty() && q.capacity() > MAX_PENDING {
                q.shrink_to_fit();
            }
            task
        };
        let Some(task) = next else { break };
        match task {
            Task::NewWindow => run_jump(s, Jump::NewWindow, tx),
            Task::NewSession => run_new_session_here(s, tx),
        }
        ran = true;
    }
    ran
}

/// `App::on_open_args`: a later launch's arguments, handed to the running app. A task runs in its
/// destination window (or queues until that window is ready); a bare or non-scheme launch brings
/// the window forward, while a URL on our own scheme was already handled by `on_open_url`.
pub(crate) fn open_args(s: &mut App, launch: LaunchArgs, tx: &mut Tx) {
    match launch.args().iter().find_map(|a| a.to_str().and_then(parse)) {
        Some(Task::NewWindow) => {
            if ready_here(s, Task::NewWindow) {
                run_jump(s, Jump::NewWindow, tx);
            } else {
                enqueue(Task::NewWindow);
                tx.wake_after(Duration::from_millis(100));
            }
        }
        Some(Task::NewSession) => {
            if let Some((id, _, app)) = crate::windows::focused_main()
                && id != s.window.id
            {
                app.update(|win, tx| {
                    if ready_here(win, Task::NewSession) {
                        run_new_session_here(win, tx);
                    } else {
                        request_default_dir_if_needed(win);
                        enqueue(Task::NewSession);
                        tx.wake_after(Duration::from_millis(100));
                    }
                });
                return;
            }
            if ready_here(s, Task::NewSession) {
                run_new_session_here(s, tx);
            } else {
                request_default_dir_if_needed(s);
                enqueue(Task::NewSession);
                tx.wake_after(Duration::from_millis(100));
            }
        }
        None if has_own_scheme_arg(&launch) => {}
        None => {
            // Several windows: keep `bring_to_front`'s frontmost-window rule. The launch goes to
            // the first listener, not necessarily the window in front, so revealing `s` here
            // could unhide the wrong one.
            if crate::windows::any_other_live_window(&s.window.id) {
                rune_notify::bring_to_front();
            } else {
                // One window: `reveal` opens a window the app knows is hidden (tray), then the
                // handle restores and focuses it. `bring_to_front` stays after that for its
                // foreground recovery (AttachThreadInput, topmost pulse) when the window is
                // already visible but the second instance's activation grant fails.
                let revealed = s.reveal();
                if let Some(handle) = crate::windows::handle(&s.window.id) {
                    if !revealed {
                        handle.open();
                    }
                    handle.focus();
                }
                rune_notify::bring_to_front();
            }
        }
    }
}
