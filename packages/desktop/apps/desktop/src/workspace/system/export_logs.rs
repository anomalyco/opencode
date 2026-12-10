//! Export Logs, as Desktop's `writeDebugArchive` (`desktop/src/main/native/logging.ts`): a zip
//! in the Downloads folder named `opencode-debug-<UTC stamp>.zip`, holding `manifest.json`,
//! the last day's files from this app's logs (`desktop/`) and the local server's
//! (`server-1/`), each cut to its last 50 MB, then shown selected in the file manager with
//! toast feedback.

#[cfg(target_arch = "wasm32")]
mod web {
    use opencode_kernel::Slot;

    use crate::App;

    #[derive(Default)]
    pub(crate) struct ExportLogs;

    pub(crate) static EXPORT_LOGS: Slot<ExportLogs> = Slot::new();

    pub(crate) fn poll(_: &mut App) -> bool {
        false
    }

    impl App {
        pub(crate) fn export_logs(&mut self) {}
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use web::{EXPORT_LOGS, poll};

#[cfg(not(target_arch = "wasm32"))]
mod native {
    mod archive;
    mod collect;
    mod reveal;
    mod zip;

    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{self, TryRecvError};

    use opencode_i18n::t;
    use opencode_kernel::Slot;

    use self::archive::write_archive;
    use self::reveal::reveal;
    use crate::App;
    use crate::status_toast;

    /// Per-window export-logs state machine slot.
    pub(crate) static EXPORT_LOGS: Slot<ExportLogs> = Slot::new();

    #[derive(Default)]
    pub(crate) struct ExportLogs {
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
                Effect::BeginExport { attempt: state.next_attempt }
            }
            (Phase::Exporting { attempt, waiting_toast, .. }, Event::Request) => {
                Effect::PulseWaiting { attempt: *attempt, waiting_toast: *waiting_toast }
            }
            (Phase::Idle, Event::Started { attempt, waiting_toast, rx }) => {
                state.phase = Phase::Exporting { attempt, waiting_toast, rx };
                Effect::None
            }
            (
                Phase::Exporting { attempt, waiting_toast, .. },
                Event::WaitingToastUpdated { attempt: a, waiting_toast: id },
            ) if a == *attempt => {
                *waiting_toast = id;
                Effect::None
            }
            (Phase::Exporting { attempt, waiting_toast, .. }, Event::Finished(outcome))
                if outcome.attempt == *attempt =>
            {
                let waiting_toast = *waiting_toast;
                state.phase = Phase::Idle;
                Effect::Complete { waiting_toast, result: outcome.result }
            }
            (Phase::Exporting { attempt, waiting_toast, .. }, Event::ChannelClosed { attempt: a })
                if a == *attempt =>
            {
                let waiting_toast = *waiting_toast;
                state.phase = Phase::Idle;
                Effect::Complete { waiting_toast, result: Err(worker_stopped()) }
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

    impl App {
        /// Writes the debug log archive off the app's thread, reveals it in the file manager,
        /// and surfaces progress and completion (or any error) via status toasts.
        pub(crate) fn export_logs(&mut self) {
            let effect = step(self.kernel.slots.get_mut(&EXPORT_LOGS), Event::Request);
            match effect {
                Effect::PulseWaiting { attempt, waiting_toast: previous_toast } => {
                    let waiting_toast =
                        status_toast::waiting(self, t!("rune.exportLogs.exporting"));
                    if waiting_toast != previous_toast {
                        status_toast::dismiss_id(self, previous_toast);
                        let _ = step(
                            self.kernel.slots.get_mut(&EXPORT_LOGS),
                            Event::WaitingToastUpdated { attempt, waiting_toast },
                        );
                    }
                }
                Effect::BeginExport { attempt } => {
                    let Some(downloads) = crate::dirs::downloads() else {
                        status_toast::fail(
                            self,
                            t!("rune.exportLogs.failed"),
                            t!("rune.exportLogs.noDownloads"),
                        );
                        return;
                    };
                    let now = *self.now_ms;
                    let logs = crate::dirs::logs();
                    let server_logs = server_log_roots();
                    let engine_profile = self.workspace_panes.browser.host.engine_profile_dir();
                    let waker = (*self.waker).clone();
                    let (tx, rx) = mpsc::channel();
                    let spawn = std::thread::Builder::new().name("export-logs".into()).spawn(move || {
                        let result = write_archive(
                            now,
                            attempt,
                            &downloads,
                            logs.as_deref(),
                            &server_logs,
                            engine_profile.as_deref(),
                        );
                        match &result {
                            Ok(path) => reveal(path),
                            Err(e) => eprintln!("export logs: {e}"),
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
                            let waiting_toast =
                                status_toast::waiting(self, t!("rune.exportLogs.exporting"));
                            let _ = step(
                                self.kernel.slots.get_mut(&EXPORT_LOGS),
                                Event::Started { attempt, waiting_toast, rx },
                            );
                        }
                        Err(e) => {
                            eprintln!("export logs: {e}");
                            status_toast::fail(
                                self,
                                t!("rune.exportLogs.failed"),
                                status_toast::plain(&e.to_string()),
                            );
                        }
                    }
                }
                Effect::None | Effect::Complete { .. } => {}
            }
        }
    }

    /// Polls an in-flight log export; does zero work while idle.
    pub(crate) fn poll(s: &mut App) -> bool {
        let event = {
            let slot = s.kernel.slots.untracked(&EXPORT_LOGS);
            let Phase::Exporting { attempt, rx, .. } = &slot.phase else {
                return false;
            };
            match rx.try_recv() {
                Ok(outcome) => Event::Finished(outcome),
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => Event::ChannelClosed { attempt: *attempt },
            }
        };
        let Effect::Complete { waiting_toast, result } =
            step(s.kernel.slots.get_mut(&EXPORT_LOGS), event)
        else {
            return false;
        };
        status_toast::dismiss_id(s, waiting_toast);
        match result {
            Ok(path) => {
                let (title, description) = status_toast::noted(
                    s,
                    t!("rune.exportLogs.done").to_owned(),
                    path.display().to_string(),
                );
                let entry = status_toast::Entry {
                    icon: Some(&rune_theme_opencode::icons::CIRCLE_CHECK),
                    action: Some(status_toast::ToastAction::Reveal(
                        reveal_label().to_owned(),
                        path,
                    )),
                    ..status_toast::Entry::new(title, description, false)
                };
                status_toast::show(s, entry, Some(status_toast::DURATION));
            }
            Err(why) => {
                status_toast::fail(s, t!("rune.exportLogs.failed"), status_toast::plain(&why));
            }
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

    /// The local server's log folder (`serverLogRoots`): `~/.local/share/opencode/log`.
    fn server_log_roots() -> Vec<PathBuf> {
        let home = crate::dirs::home();
        if home.is_empty() {
            return Vec::new();
        }
        vec![Path::new(&home).join(".local").join("share").join("opencode").join("log")]
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::{EXPORT_LOGS, poll};
