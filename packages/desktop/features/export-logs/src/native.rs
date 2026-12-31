//! Native export-logs state machine, background worker dispatch, polling, and file-manager reveal.

#![forbid(unsafe_code)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, TryRecvError};

use opencode_i18n::t;

use super::archive::{ExportInputs, write_archive};
use super::diagnostics;
use super::host::ExportLogsHost;

/// Per-window export-logs state machine state stored in the host's slot map.
#[derive(Default)]
pub struct ExportLogs {
    next_attempt: u64,
    phase: Phase,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Exporting {
        attempt: u64,
        waiting_toast: u64,
        rx: mpsc::Receiver<Outcome>,
    },
}

struct Outcome {
    attempt: u64,
    result: Result<PathBuf, String>,
}

enum Event {
    Request,
    Started {
        attempt: u64,
        waiting_toast: u64,
        rx: mpsc::Receiver<Outcome>,
    },
    WaitingToastUpdated {
        attempt: u64,
        waiting_toast: u64,
    },
    Finished(Outcome),
    ChannelClosed {
        attempt: u64,
    },
}

enum Effect {
    None,
    BeginExport {
        attempt: u64,
    },
    PulseWaiting {
        attempt: u64,
        waiting_toast: u64,
    },
    Complete {
        waiting_toast: u64,
        result: Result<PathBuf, String>,
    },
}

fn step(state: &mut ExportLogs, event: Event) -> Effect {
    match (&mut state.phase, event) {
        (Phase::Idle, Event::Request) => {
            state.next_attempt = state.next_attempt.wrapping_add(1);
            Effect::BeginExport {
                attempt: state.next_attempt,
            }
        }
        (
            Phase::Exporting {
                attempt,
                waiting_toast,
                ..
            },
            Event::Request,
        ) => Effect::PulseWaiting {
            attempt: *attempt,
            waiting_toast: *waiting_toast,
        },
        (
            Phase::Idle,
            Event::Started {
                attempt,
                waiting_toast,
                rx,
            },
        ) => {
            state.phase = Phase::Exporting {
                attempt,
                waiting_toast,
                rx,
            };
            Effect::None
        }
        (
            Phase::Exporting {
                attempt,
                waiting_toast,
                ..
            },
            Event::WaitingToastUpdated {
                attempt: a,
                waiting_toast: id,
            },
        ) if a == *attempt => {
            *waiting_toast = id;
            Effect::None
        }
        (
            Phase::Exporting {
                attempt,
                waiting_toast,
                ..
            },
            Event::Finished(outcome),
        ) if outcome.attempt == *attempt => {
            let waiting_toast = *waiting_toast;
            state.phase = Phase::Idle;
            Effect::Complete {
                waiting_toast,
                result: outcome.result,
            }
        }
        (
            Phase::Exporting {
                attempt,
                waiting_toast,
                ..
            },
            Event::ChannelClosed { attempt: a },
        ) if a == *attempt => {
            let waiting_toast = *waiting_toast;
            state.phase = Phase::Idle;
            Effect::Complete {
                waiting_toast,
                result: Err(worker_stopped()),
            }
        }
        _ => Effect::None,
    }
}

/// The worker's channel closed without an outcome; outlined off `step`'s common transitions.
#[cold]
#[inline(never)]
fn worker_stopped() -> String {
    "The export worker stopped unexpectedly.".to_owned()
}

/// Captures lightweight diagnostic snapshots on the UI thread, writes the anonymized debug archive
/// off-thread, reveals it in the file manager, and reports status via toasts.
pub fn start(host: &mut dyn ExportLogsHost) {
    let effect = step(host.state_mut(), Event::Request);
    match effect {
        Effect::PulseWaiting {
            attempt,
            waiting_toast: previous_toast,
        } => {
            let waiting_toast = host.toast_waiting(t!("rune.exportLogs.exporting"));
            if waiting_toast != previous_toast {
                host.toast_dismiss(previous_toast);
                let _ = step(
                    host.state_mut(),
                    Event::WaitingToastUpdated {
                        attempt,
                        waiting_toast,
                    },
                );
            }
        }
        Effect::BeginExport { attempt } => {
            let Some(paths) = host.export_paths() else {
                host.toast_fail(
                    t!("rune.exportLogs.failed"),
                    t!("rune.exportLogs.noDownloads"),
                );
                return;
            };
            let now = host.now_ms();
            let iso = host.format_iso(now as f64);
            let worker = host.worker_hooks();
            let bundle = diagnostics::capture(host, &iso, worker.build);
            let inputs = ExportInputs {
                now,
                iso,
                attempt,
                downloads: paths.downloads,
                data_dir: paths.data_dir,
                logs_dir: paths.logs_dir,
                updates_dir: paths.updates_dir,
                home: paths.home,
                bundle,
                worker,
            };
            let suppress_reveal = worker.suppress_reveal;
            let waker = host.waker();
            let (tx, rx) = mpsc::channel();
            let spawn = std::thread::Builder::new()
                .name("export-logs".into())
                .spawn(move || {
                    let result = write_archive(inputs);
                    match &result {
                        Ok(path) => reveal(path, suppress_reveal),
                        Err(e) => { writeln!(std::io::stderr(), "export logs: {e}").ok(); }
                    }
                    drop(tx.send(Outcome {
                        attempt,
                        result: result.map_err(|e| e.to_string()),
                    }));
                    if let Some(waker) = waker {
                        waker();
                    }
                });
            match spawn {
                Ok(_) => {
                    let waiting_toast = host.toast_waiting(t!("rune.exportLogs.exporting"));
                    let _ = step(
                        host.state_mut(),
                        Event::Started {
                            attempt,
                            waiting_toast,
                            rx,
                        },
                    );
                }
                Err(e) => {
                    writeln!(std::io::stderr(), "export logs: {e}").ok();
                    host.toast_fail_error(t!("rune.exportLogs.failed"), &e.to_string());
                }
            }
        }
        Effect::None | Effect::Complete { .. } => {}
    }
}

/// Polls an in-flight log export; does zero work while idle.
pub fn poll(host: &mut dyn ExportLogsHost) -> bool {
    let event = {
        let slot = host.state_untracked();
        let Phase::Exporting { attempt, rx, .. } = &slot.phase else {
            return false;
        };
        match rx.try_recv() {
            Ok(outcome) => Event::Finished(outcome),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Event::ChannelClosed { attempt: *attempt },
        }
    };
    let Effect::Complete {
        waiting_toast,
        result,
    } = step(host.state_mut(), event)
    else {
        return false;
    };
    host.toast_dismiss(waiting_toast);
    match result {
        Ok(path) => host.toast_done(t!("rune.exportLogs.done"), reveal_label(), path),
        Err(why) => host.toast_fail_error(t!("rune.exportLogs.failed"), &why),
    }
    true
}

fn reveal_label() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        t!("rune.image.revealExplorer")
    }
    #[cfg(target_os = "macos")]
    {
        t!("rune.image.revealFinder")
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        t!("rune.image.revealFolder")
    }
}

/// Shows `file` selected in the system's file manager (`shell.showItemInFolder`).
fn reveal(file: &Path, suppress_reveal: fn() -> bool) {
    let path_str = file.to_string_lossy();
    if harness_log::record("reveal", &[("path", &path_str)]) {
        return;
    }
    if suppress_reveal() {
        writeln!(std::io::stderr(), "export logs: wrote {}", file.display()).ok();
        return;
    }
    if let Err(e) = harness_log::reveal(&path_str) {
        writeln!(std::io::stderr(), "export logs: shell reveal failed ({e}), trying fallback").ok();
        reveal_fallback(file);
    }
}

/// Fallback reveal when `harness_log::reveal` declines a redirected/junction Downloads path.
fn reveal_fallback(file: &Path) {
    #[cfg(target_os = "windows")]
    let spawned = {
        use std::os::windows::process::CommandExt;
        let s = file.to_string_lossy();
        if s.contains(['"', '\0', '\r', '\n']) {
            writeln!(std::io::stderr(), "export logs: reveal fallback refused unsafe path").ok();
            return;
        }
        std::process::Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{s}\""))
            .spawn()
    };
    #[cfg(target_os = "macos")]
    let spawned = std::process::Command::new("/usr/bin/open")
        .args(["-R", "--"])
        .arg(file)
        .spawn();
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let spawned = std::process::Command::new("xdg-open")
        .arg(file.parent().unwrap_or(file))
        .spawn();
    if let Err(e) = spawned {
        writeln!(std::io::stderr(), "export logs: reveal: {e}").ok();
    }
}
