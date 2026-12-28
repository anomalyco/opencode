//! All entry points share one export per (server, session), from the first page to the save
//! dialog's answer (`app/src/session/commands/export-machine.ts`). No write on cancellation.

use std::collections::HashMap;

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_ui::popup::{self, Menu};
use rune::Tx;

use crate::host::{SessionMenuHost, on_server};
use crate::Line;

pub type ExportTarget = (ServerKey, String);

pub const EXPORT_JSON: &str = "export:json";
pub const EXPORT_MARKDOWN: &str = "export:markdown";

/// What an export writes: the existing JSON payload or the TUI's full Markdown transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Json,
    Markdown,
}

impl ExportFormat {
    fn ext(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Markdown => "md",
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn filter_name(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::Markdown => "Markdown",
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn mime(self) -> &'static str {
        match self {
            Self::Json => "application/json",
            Self::Markdown => "text/markdown;charset=utf-8",
        }
    }
}

/// The `Export >` submenu for a session; both formats share the session's export lock.
pub fn submenu(enabled: bool) -> Line {
    let sub = Menu::new(t!("common.export"))
        .min_width(164.0)
        .item(popup::Item::new(EXPORT_JSON, t!("rune.session.exportJson")).enabled(enabled))
        .item(popup::Item::new(EXPORT_MARKDOWN, t!("rune.session.exportMarkdown")).enabled(enabled));
    Line::Sub { id: "export-menu".into(), title: t!("common.export").into(), enabled, menu: sub }
}

/// Maps an export menu action id to its format; `None` for any other menu item.
pub fn format(id: &str) -> Option<ExportFormat> {
    match id {
        EXPORT_JSON => Some(ExportFormat::Json),
        EXPORT_MARKDOWN => Some(ExportFormat::Markdown),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Fetch,
    Save,
}

enum Event {
    Request,
    Fetched,
    Finished,
}

#[derive(Default)]
pub struct Exports(HashMap<ExportTarget, Phase>);

impl Exports {
    /// Asked every time a menu paints: matched in place (at most a few exports run at once), so
    /// no key is built for the lookup.
    pub fn is_exporting(&self, server: &ServerKey, id: &str) -> bool {
        self.0.keys().any(|(s, i)| s == server && i == id)
    }

    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut std::collections::HashSet<usize>) -> usize {
        let cap = self.0.capacity();
        let mut total = if cap == 0 {
            0
        } else {
            let raw = cap.saturating_mul(8).saturating_add(6).saturating_div(7).max(4);
            raw.checked_next_power_of_two()
                .unwrap_or(raw)
                .saturating_mul(size_of::<(ExportTarget, Phase)>().saturating_add(1))
                .saturating_add(16)
        };
        for (srv, sid) in self.0.keys() {
            total = total
                .saturating_add(crate::bytes::server_key_bytes(srv, seen_bytes))
                .saturating_add(sid.capacity());
        }
        total
    }

    fn step(&mut self, target: &ExportTarget, event: Event) -> bool {
        match (self.0.get(target), event) {
            (None, Event::Request) => {
                self.0.insert(target.clone(), Phase::Fetch);
            }
            (Some(Phase::Fetch), Event::Fetched) => {
                self.0.insert(target.clone(), Phase::Save);
            }
            (Some(_), Event::Finished) => {
                self.0.remove(target);
            }
            _ => return false,
        }
        true
    }
}

/// Whether `(server, id)` already has an export in flight.
pub fn exporting(host: &dyn SessionMenuHost, server: &ServerKey, id: &str) -> bool {
    host.menus().exports.is_exporting(server, id)
}

/// Fetches session `id` from `server` and prompts to save (native) or downloads it (`wasm32`).
pub fn export_session_on(host: &mut dyn SessionMenuHost, server: &ServerKey, id: &str) {
    export_session_as(host, server, id, ExportFormat::Json);
}

/// Fetches session `id` and saves it in `format`; all formats share the session's export lock.
pub fn export_session_as(host: &mut dyn SessionMenuHost, server: &ServerKey, id: &str, format: ExportFormat) {
    let target = (server.clone(), id.to_owned());
    if !host.menus_mut().exports.step(&target, Event::Request) {
        return;
    }
    let client = on_server(host, server, |h| h.live_server().cloned()).flatten();
    let Some(client) = client else {
        return failed(host, &target, t!("toast.session.export.failed.description").to_owned());
    };
    let Some(deliver) = host.deliverer() else {
        return failed(host, &target, t!("toast.session.export.failed.description").to_owned());
    };
    let job = target.clone();
    if let Err(e) = opencode_kit::async_task::spawn_async("session-export", async move {
        let result = match format {
            ExportFormat::Json => client.export_session(&job.1).await,
            ExportFormat::Markdown => client.export_payload(&job.1).await.map(|(info, messages)| {
                (opencode_kit::client::export_filename_with_ext(&info, &job.1, format.ext()), crate::markdown::render(&info, &messages))
            }),
        };
        deliver(Box::new(move |h, tx| match result {
            Ok((name, text)) if h.menus_mut().exports.step(&job, Event::Fetched) => save(h, tx, job, name, text, format),
            Err(e) => failed(h, &job, e.to_string()),
            _ => {}
        }));
    }) {
        failed(host, &target, e.to_string());
    }
}

fn failed(host: &mut dyn SessionMenuHost, target: &ExportTarget, reason: String) {
    if host.menus_mut().exports.step(target, Event::Finished) {
        host.toast_fail(t!("toast.session.export.failed.title"), &reason);
    }
}

fn saved(host: &mut dyn SessionMenuHost, target: &ExportTarget, name: &str) {
    if host.menus_mut().exports.step(target, Event::Finished) {
        let desc = t!("toast.session.export.success.description", filename = name);
        host.toast_succeed(t!("toast.session.export.success.title"), &desc);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn save(host: &mut dyn SessionMenuHost, tx: &mut Tx, target: ExportTarget, name: String, text: String, format: ExportFormat) {
    let opts = rune::FileDialogOptions { title: t!("desktop.dialog.saveFile").into(), file_name: Some(name.clone()), ..Default::default() }
        .filter(format.filter_name(), &[format.ext()]);
    host.save_file(
        opts,
        tx,
        Box::new(move |h, answer, _| match answer {
            Ok(None) => {
                h.menus_mut().exports.step(&target, Event::Finished);
            }
            Err(e) => failed(h, &target, e),
            Ok(Some(path)) => {
                let Some(deliver) = h.deliverer() else {
                    return failed(h, &target, t!("toast.session.export.failed.description").to_owned());
                };
                let saved_name = path
                    .file_name()
                    .map(|f| f.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(name);
                let job = target.clone();
                if let Err(e) = rune::task::spawn("session-export-save", move || {
                    let result = std::fs::write(&path, text);
                    deliver(Box::new(move |h, _| match result {
                        Ok(()) => saved(h, &job, &saved_name),
                        Err(e) => failed(h, &job, format!("{}: {e}", path.display())),
                    }));
                }) {
                    failed(h, &target, e.to_string());
                }
            }
        }),
    );
}

#[cfg(target_arch = "wasm32")]
fn save(host: &mut dyn SessionMenuHost, _: &mut Tx, target: ExportTarget, name: String, text: String, format: ExportFormat) {
    match opencode_kit::client::save_download_text(&name, &text, format.mime()) {
        Ok(_) => saved(host, &target, &name),
        Err(e) => failed(host, &target, e),
    }
}
