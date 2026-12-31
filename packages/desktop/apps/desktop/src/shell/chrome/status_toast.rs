//! Desktop host adapter for `opencode_ui::toast` (`crates/opencode-ui`).
//!
//! Defines desktop-only toast actions (rewind undo, deferred undo, onboarding tips, crash recovery
//! buttons, and plugin buttons) and implements [`ToastHost`] for [`App`].

pub use opencode_ui::toast::{
    ActionMeta, ComposerClearance, DURATION, FailureNotice, ToastButton, ToastHost, dismiss,
    dismiss_id, fail, fail_details, fail_id, from_server, hotkey, key, plain, poll, retitle, say, show,
    succeed, update_id, uploads_shown, view, visibility, waiting, write_title,
};
pub(crate) use opencode_ui::toast::noted;

use std::path::Path;
#[cfg(all(not(target_arch = "wasm32"), feature = "perf-monitor"))]
use std::path::PathBuf;

use rune::{El, LiveRegion, Tx};

use crate::App;
use crate::palette::Pal;
use crate::rewind::UndoRewind;

/// Built-in recovery toast buttons (`crate::crash_notice`): first is primary neutral, rest ghost.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeButton {
    OpenSkippedSession,
    OpenAppearanceSettings,
    ExportLogs,
}

/// A plugin toast's button (`ToastAction` with `run`): it closes the toast, then runs `run` in its
/// plugin or opens `url`. `secondary` is Desktop's ghost button, the rest its neutral one.
#[derive(Clone)]
pub struct PluginButton {
    pub label: String,
    pub secondary: bool,
    pub plugin: std::rc::Rc<str>,
    pub run: Option<rune_psychoscript::JsFn>,
    pub url: Option<String>,
}

impl std::fmt::Debug for PluginButton {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginButton")
            .field("label", &self.label)
            .field("secondary", &self.secondary)
            .field("plugin", &self.plugin)
            .field("run", &self.run.as_ref().map(|_| "<JsFn>"))
            .field("url", &self.url)
            .finish()
    }
}

/// Desktop-specific toast action payloads carried by `opencode_ui::toast`.
#[derive(Clone, Debug)]
pub enum DesktopToastAction {
    UndoRewind(UndoRewind),
    /// Puts back what the toast says was done (`crate::undo`): its offer goes with the toast.
    Undo,
    /// A tip's Install (`crate::tips`): the tip is done and its page opens.
    Tip(crate::tips::queue::Tip),
    /// Built-in recovery button (`crate::crash_notice`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Native(NativeButton),
    /// A button of the toast a check for updates ends in (`crate::updater`).
    Updater(crate::updater::UpdateButton),
    /// Stops an adopted mismatched local background service and starts the bundled CLI.
    #[cfg(not(target_arch = "wasm32"))]
    RestartLocalServer,
    /// Copies a saved local file to the OS clipboard when the user clicks the toast button.
    #[cfg(all(not(target_arch = "wasm32"), feature = "perf-monitor"))]
    CopyFile(PathBuf),
    /// Opens Settings › Extensions › Plugins revealed to the plugin that failed to start.
    OpenPluginSettings(String),
    /// Plugin toast button.
    Plugin(PluginButton),
}

pub type StatusToast = opencode_ui::toast::StatusToast<DesktopToastAction>;
pub type Entry = opencode_ui::toast::Entry<DesktopToastAction>;
pub type ToastAction = opencode_ui::toast::ToastAction<DesktopToastAction>;

impl ToastHost for App {
    type CustomAction = DesktopToastAction;

    fn toast(&self) -> &StatusToast {
        &self.toast
    }

    fn toast_mut(&mut self) -> &mut StatusToast {
        &mut self.toast
    }

    fn clock(&self) -> f64 {
        *self.clock
    }

    fn reduced_motion(&self) -> bool {
        *self.appearance_state.reduced_motion
    }

    fn viewport_width(&self) -> f32 {
        self.layout.narrow.width()
    }

    fn composer_clearance(&self) -> ComposerClearance {
        if self.settings_open() {
            return ComposerClearance::None;
        }
        match &*self.route {
            crate::Route::Session { .. }
                if !self.narrow() || self.narrow_view() == crate::narrow::machine::CONVERSATION =>
            {
                ComposerClearance::Session
            }
            crate::Route::Draft(_) => ComposerClearance::Draft,
            _ => ComposerClearance::None,
        }
    }

    fn set_status(&mut self, status: String) {
        *self.diag.status = status;
    }

    fn announce(&mut self, words: String, region: LiveRegion) {
        let now = *self.clock;
        self.kernel.slots.get_mut(&crate::speech::SPEECH).say(words, region, now);
    }

    fn announce_urgent(&mut self) {
        self.kernel.slots.get_mut(&crate::speech::SPEECH).urgent();
    }

    fn on_focus_taken(&mut self) {
        self.composer.focused = false;
    }

    fn has_uploads(&self) -> bool {
        !self.composer_ext.attach.uploads.is_empty()
    }

    fn uploads_card(&self, p: &Pal, content_shows: bool) -> Option<El> {
        Some(crate::attachments::toast::card(self, p, content_shows))
    }

    fn custom_action_meta(&self, action: &DesktopToastAction) -> ActionMeta {
        match action {
            DesktopToastAction::UndoRewind(_) | DesktopToastAction::Undo => ActionMeta {
                key: "toast-undo",
                label: opencode_i18n::t!("session.rewind.toast.undo").to_owned(),
                dedup: "undo".to_owned(),
            },
            DesktopToastAction::Tip(tip) => ActionMeta {
                key: "toast-tip-install",
                label: tip.install().to_owned(),
                dedup: tip.install().to_owned(),
            },
            DesktopToastAction::Native(_) | DesktopToastAction::Plugin(_) | DesktopToastAction::Updater(_) => {
                ActionMeta { key: "toast-action", label: String::new(), dedup: String::new() }
            }
            #[cfg(not(target_arch = "wasm32"))]
            DesktopToastAction::RestartLocalServer => ActionMeta {
                key: "toast-restart-local-server",
                label: opencode_i18n::t!("rune.sidecar.versionMismatch.restart").to_owned(),
                dedup: "restart-local-server".to_owned(),
            },
            #[cfg(all(not(target_arch = "wasm32"), feature = "perf-monitor"))]
            DesktopToastAction::CopyFile(_) => ActionMeta {
                key: "toast-copy-file",
                label: "Copy file".to_owned(),
                dedup: "copy-file".to_owned(),
            },
            DesktopToastAction::OpenPluginSettings(plugin_id) => ActionMeta {
                key: "toast-open-plugin-settings",
                label: opencode_i18n::t!("rune.plugins.startFailed.action").to_owned(),
                dedup: format!("open-plugin-settings:{plugin_id}"),
            },
        }
    }

    fn custom_action_blocks_escape(&self, action: &DesktopToastAction) -> bool {
        // A tip isn't a failure: it stays until its own × (Sonner's toasts take no Escape).
        matches!(action, DesktopToastAction::Tip(_))
    }

    fn on_custom_action(&mut self, id: u64, action: DesktopToastAction, tx: &mut Tx) {
        match action {
            DesktopToastAction::Undo => {
                // The offer is taken before its toast goes, which would withdraw it.
                crate::undo::pressed(self, id, tx);
                dismiss_id(self, id);
            }
            DesktopToastAction::UndoRewind(undo) => {
                dismiss_id(self, id);
                self.undo_rewind(undo, tx);
            }
            DesktopToastAction::Tip(tip) => {
                dismiss_id(self, id);
                crate::tips::installed(self, id, tip, tx);
            }
            DesktopToastAction::Native(button) => match button {
                NativeButton::OpenSkippedSession => crate::crash_notice::open_anyway(self, id, tx),
                NativeButton::OpenAppearanceSettings => {
                    dismiss_id(self, id);
                    self.open_settings_page(crate::settings::pages::Page::Appearance, tx);
                }
                NativeButton::ExportLogs => self.export_logs(),
            },
            DesktopToastAction::Updater(button) => crate::updater::toast_pressed(self, id, button, tx),
            #[cfg(not(target_arch = "wasm32"))]
            DesktopToastAction::RestartLocalServer => crate::servers::sidecar::restart_from_toast(self, tx),
            #[cfg(all(not(target_arch = "wasm32"), feature = "perf-monitor"))]
            DesktopToastAction::CopyFile(path) => {
                dismiss_id(self, id);
                tx.copy_formats(rune::ClipboardOffer::new().files([path]));
            }
            DesktopToastAction::OpenPluginSettings(plugin_id) => {
                dismiss_id(self, id);
                crate::plugin_host::ui::view::open_plugin_settings(self, &plugin_id, tx);
            }
            DesktopToastAction::Plugin(b) => {
                dismiss_id(self, id);
                if let Some(url) = &b.url {
                    let trimmed = url.trim();
                    let is_http = trimmed.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://"))
                        || trimmed.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"));
                    if browser_policy::is_safe_os_external_url(trimmed) {
                        if !is_http || self.external_url_allowed_for_session(self.active_session_id(), trimmed) {
                            crate::open_in::open_external(tx, trimmed);
                        }
                    } else if browser_policy::classify_app_link(trimmed, browser_policy::AppSchemeSource::Conversation).is_some() {
                        tx.copy(trimmed.to_owned());
                        say(self, opencode_i18n::t!("common.copied").to_owned(), String::new());
                    }
                }
                let Some(run) = &b.run else { return };
                let Some(index) = self.plugins.running().find(|(_, pl)| pl.half.id == b.plugin).map(|(i, _)| i) else {
                    return;
                };
                crate::plugin_host::commands::spawn(self, index, run, &[], tx);
            }
        }
    }

    fn on_dismissed(&mut self, id: u64, tx: &mut Tx) {
        crate::tips::dismissed(self, id, tx);
    }

    fn on_closed(&mut self, id: u64) {
        crate::undo::toast_closed(self, id);
        crate::crash_notice::toast_closed(self, id);
        crate::updater::toast_closed(self, id);
        #[cfg(not(target_arch = "wasm32"))]
        crate::servers::sidecar::toast_closed(self, id);
    }

    fn reveal_path(&mut self, path: &Path) {
        crate::open_in::reveal_abs(self, path.to_string_lossy().into_owned());
    }
}

/// Converts plugin toast buttons into shared `opencode_ui::toast::ToastButton` items.
pub fn plugin_buttons(buttons: Vec<PluginButton>) -> Vec<ToastButton<DesktopToastAction>> {
    buttons
        .into_iter()
        .map(|b| {
            let label = b.label.clone();
            if b.secondary {
                ToastButton::secondary(label, DesktopToastAction::Plugin(b))
            } else {
                ToastButton::primary(label, DesktopToastAction::Plugin(b))
            }
        })
        .collect()
}

/// Non-modal next-launch notice after an unexpected close (`crate::crash_notice`).
#[cfg(not(target_arch = "wasm32"))]
pub fn crash_notice(
    s: &mut App,
    title: String,
    description: String,
    restored_line: Option<String>,
    native_buttons: Vec<NativeButton>,
) -> u64 {
    let summary = match &restored_line {
        Some(r) => [title.as_str(), ": ", description.as_str(), " ", r.as_str()].concat(),
        None => [title.as_str(), ": ", description.as_str()].concat(),
    };
    *s.diag.status = summary;
    let buttons = native_buttons
        .into_iter()
        .enumerate()
        .map(|(i, b)| {
            let (key, label) = match b {
                NativeButton::OpenSkippedSession => ("toast-open-anyway", opencode_i18n::t!("rune.crash.openAnyway")),
                NativeButton::OpenAppearanceSettings => ("toast-open-appearance-settings", opencode_i18n::t!("command.settings.open")),
                NativeButton::ExportLogs => ("toast-export-logs", opencode_i18n::t!("command.logs.export")),
            };
            let btn = if i > 0 {
                ToastButton::secondary(label, DesktopToastAction::Native(b))
            } else {
                ToastButton::primary(label, DesktopToastAction::Native(b))
            };
            btn.with_key(key)
        })
        .collect();
    let id = show(
        s,
        Entry {
            next: restored_line,
            buttons,
            ..Entry::new(title, Some(description), true)
        },
        None,
    );
    s.kernel.slots.get_mut(&crate::speech::SPEECH).urgent();
    id
}

/// Shows a persistent failure toast when an enabled plugin fails to start, linking to Settings.
pub fn plugin_start_failed(s: &mut App, plugin_id: String, name: &str) -> u64 {
    let title = opencode_i18n::t!("rune.plugins.startFailed.title", name = name);
    let description = opencode_i18n::t!("rune.plugins.startFailed.description").to_owned();
    let (title, description) = noted(s, title, description);
    let id = show(
        s,
        Entry {
            icon: Some(&rune_theme_opencode::icons::CIRCLE_EXCLAMATION),
            action: Some(ToastAction::Custom(DesktopToastAction::OpenPluginSettings(plugin_id))),
            ..Entry::new(title, description, true)
        },
        None,
    );
    s.kernel.slots.get_mut(&crate::speech::SPEECH).urgent();
    id
}

/// Shows `title` for [`DURATION`] s with a "Copy file" button that copies `path` to the OS
/// clipboard when clicked.
#[cfg(all(not(target_arch = "wasm32"), feature = "perf-monitor"))]
pub fn say_copy_file(s: &mut App, title: impl Into<String>, path: PathBuf) -> u64 {
    let (title, description) = noted(s, title.into(), String::new());
    let e = Entry {
        action: Some(ToastAction::Custom(DesktopToastAction::CopyFile(path))),
        ..Entry::new(title, description, false)
    };
    show(s, e, Some(DURATION))
}

/// Shows `"Reverted"` with an `"Undo"` button bound to `undo`.
pub fn rewound(s: &mut App, undo: UndoRewind) -> u64 {
    let e = Entry {
        action: Some(ToastAction::Custom(DesktopToastAction::UndoRewind(undo))),
        ..Entry::new(opencode_i18n::t!("session.rewind.toast.title"), None, false)
    };
    show(s, e, Some(DURATION))
}

/// Shows `title` with an `Undo` button for [`crate::undo::SECS`] s; its id, which the offer goes by.
pub fn undoable(s: &mut App, title: &str) -> u64 {
    let e = Entry {
        action: Some(ToastAction::Custom(DesktopToastAction::Undo)),
        ..Entry::new(title, None, false)
    };
    show(s, e, Some(crate::undo::SECS))
}

/// Shows `tip` until the person closes it or presses Install (`tips/model.ts`: `persistent`,
/// one action); its id.
pub fn tip(s: &mut App, tip: crate::tips::queue::Tip) -> u64 {
    let e = Entry {
        action: Some(ToastAction::Custom(DesktopToastAction::Tip(tip))),
        ..Entry::new(tip.title(), Some(tip.description().to_owned()), true)
    };
    show(s, e, None)
}

/// A call titled `what` failed with `wire`: why and what next, the server's words quoted where
/// it gave them, built from the typed error (`crate::errors`).
pub fn failed_wire(s: &mut App, what: &str, wire: &opencode_kit::wire_error::WireError) {
    let server = crate::servers::runtime::active(s).clone();
    failed_wire_on(s, &server, what, wire);
}

/// [`failed_wire`] for a request sent to `server` while another server may be checked out.
pub fn failed_wire_on(
    s: &mut App,
    server: &opencode_kit::servers::ServerKey,
    what: &str,
    wire: &opencode_kit::wire_error::WireError,
) {
    let label = crate::servers::runtime::label(server);
    error(s, &crate::errors::UserError::from_wire(what, &label, wire));
}

/// A read or write that failed (`Incoming::Failed`): a write shows Desktop's toast for it, said
/// from the typed error; a read stays in the debug bar, since the app retries those itself.
pub fn from_wire(s: &mut App, e: opencode_kit::wire_error::WireError) {
    if e.method == "GET" {
        *s.diag.status = e.to_string();
        return;
    }
    let server = crate::servers::runtime::label(crate::servers::runtime::active(s));
    let title = if e.method.is_empty() { opencode_i18n::t!("common.requestFailed") } else { write_title(e.method, &e.path) };
    error(s, &crate::errors::UserError::from_wire(title, &server, &e));
}

/// Shows `e`: what happened, why and what to do, with Copy details, until dismissed.
pub fn error(s: &mut App, e: &crate::errors::UserError) {
    let status_summary = e.description().replace('\n', " ");
    fail_details(
        s,
        FailureNotice {
            what: &e.what,
            why: &e.why,
            quote: e.quote.as_deref(),
            next: e.next.as_deref(),
            details: &e.details,
            status_summary: &status_summary,
        },
    );
}
