use opencode_i18n::t;
use opencode_kit::client::Server;
use opencode_kit::json::__serde as serde;
use opencode_kit::servers::ServerKey;
use opencode_kit::wire_error::WireError;
use rune::Tx;
use serde::Deserialize;
use serde_json::json;

use crate::host::SettingsHost;
use crate::jobs::{SettingsJob, SettingsRequest};

const CONFIG: &str = "/api/config";
const UPDATE_CONFIG: &str = "/api/experimental/config";

#[derive(Default)]
pub(crate) enum State {
    #[default]
    NotLoaded,
    Reading,
    Ready(Option<String>),
    Picking(Option<String>),
    Saving,
    Failed,
}

enum Event {
    Load,
    Pick,
    Picked(Option<String>),
    Reset,
    Finished(Result<Option<String>, Error>),
}

#[derive(Clone, Debug)]
pub enum Request {
    Read,
    Save(Option<String>),
}

#[derive(Clone, Debug)]
pub enum Error {
    Wire(WireError),
    NotApplied,
}

#[derive(Clone, Debug)]
pub struct Reply(Result<Option<String>, Error>);

fn step(state: &mut State, event: Event) -> Option<Request> {
    match event {
        Event::Load if matches!(state, State::NotLoaded | State::Ready(_) | State::Failed) => {
            *state = State::Reading;
            Some(Request::Read)
        }
        Event::Pick => {
            if let State::Ready(current) = state {
                *state = State::Picking(current.take());
            }
            None
        }
        Event::Picked(directory) => {
            let State::Picking(previous) = state else {
                return None;
            };
            if directory.is_none() || directory == *previous {
                *state = State::Ready(previous.take());
                return None;
            }
            *state = State::Saving;
            Some(Request::Save(directory))
        }
        Event::Reset if matches!(state, State::Ready(Some(_))) => {
            *state = State::Saving;
            Some(Request::Save(None))
        }
        Event::Finished(result) if matches!(state, State::Reading | State::Saving) => {
            *state = match result {
                Ok(current) => State::Ready(current),
                Err(_) => State::Failed,
            };
            None
        }
        _ => None,
    }
}

pub(super) fn load(host: &mut dyn SettingsHost) {
    if cfg!(not(target_arch = "wasm32")) && local_server(host) {
        dispatch(host, Event::Load);
    }
}

fn local_server(host: &dyn SettingsHost) -> bool {
    host.active_server_key().is_sidecar()
        && crate::pages::servers::inventory::selected(host)
            .connection
            .is_some_and(|connection| connection.is_local_builtin())
}

fn dispatch(host: &mut dyn SettingsHost, event: Event) {
    if let Some(request) = step(&mut host.settings_pages_mut().worktrees.folder, event) {
        host.spawn_job(SettingsJob::ForServer {
            server: ServerKey::sidecar(),
            request: SettingsRequest::WorktreeFolder(request),
        });
    }
}

pub(crate) fn apply_reply(host: &mut dyn SettingsHost, Reply(result): Reply, tx: &mut Tx) {
    tx.instant();
    match &result {
        Err(Error::Wire(error)) => host.toast_failed_wire(t!("common.requestFailed").into(), error),
        Err(Error::NotApplied) => host.toast_fail(
            t!("common.requestFailed").into(),
            t!("rune.settings.workspaces.folder.notSaved").into(),
        ),
        Ok(_) => {}
    }
    dispatch(host, Event::Finished(result));
}

#[derive(Deserialize)]
#[serde(crate = "serde", tag = "type", rename_all = "lowercase")]
enum ConfigEntry {
    Document { info: ConfigInfo },
    Directory,
}

#[derive(Deserialize)]
#[serde(crate = "serde")]
struct ConfigInfo {
    worktree: Option<WorktreeConfig>,
}

#[derive(Deserialize)]
#[serde(crate = "serde")]
struct WorktreeConfig {
    directory: String,
}

fn global_folder(bytes: &[u8]) -> Result<Option<String>, String> {
    let entries: Vec<ConfigEntry> =
        opencode_kit::json::from_slice(bytes).map_err(|error| error.to_string())?;
    let mut directory = None;
    for entry in entries {
        match entry {
            ConfigEntry::Directory => break,
            ConfigEntry::Document {
                info: ConfigInfo {
                    worktree: Some(worktree),
                },
            } => {
                directory = Some(worktree.directory);
            }
            ConfigEntry::Document { .. } => {}
        }
    }
    Ok(directory)
}

pub(crate) async fn execute(server: &Server, request: Request) -> Reply {
    let result = async {
        if let Request::Save(directory) = &request {
            let worktree = directory
                .as_ref()
                .map(|directory| json!({ "directory": directory }));
            server
                .write(
                    "PATCH",
                    UPDATE_CONFIG,
                    Some(json!({ "worktree": worktree })),
                )
                .await
                .map_err(Error::Wire)?;
        }
        let current = server
            .get_json_with(CONFIG, global_folder)
            .await
            .map_err(Error::Wire)?;
        if let Request::Save(Some(directory)) = request
            && current.as_ref() != Some(&directory)
        {
            return Err(Error::NotApplied);
        }
        Ok(current)
    }
    .await;
    Reply(result)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn view<H: SettingsHost + 'static>(
    host: &H,
    p: &opencode_ui::palette::Pal,
) -> Option<rune::El> {
    use opencode_ui::palette::kit;
    use opencode_ui::widgets::{BODY, BODY_MED, button};
    use rune::{col, row, text};
    use rune_kit::ButtonVariant;

    if !local_server(host) {
        return None;
    }
    let state = &host.settings_pages().worktrees.folder;
    let theme = kit(p);
    let mut actions = row().gap(8.0);
    let value = match state {
        State::Ready(directory) | State::Picking(directory) => {
            let writable = host.can_write() && matches!(state, State::Ready(_));
            if directory.is_some() {
                actions = actions.child(
                    button(t!("common.reset"), ButtonVariant::Ghost)
                        .disabled(!writable)
                        .build(&theme)
                        .key("worktree-folder-reset")
                        .on_press(|host: &mut H, tx: &mut Tx| {
                            if host.can_write() && local_server(host) {
                                tx.instant();
                                dispatch(host, Event::Reset);
                            }
                        }),
                );
            }
            actions = actions.child(
                button(
                    t!("rune.settings.workspaces.folder.choose"),
                    ButtonVariant::Neutral,
                )
                .disabled(!writable)
                .build(&theme)
                .key("worktree-folder-choose")
                .on_press(|host: &mut H, tx: &mut Tx| choose(host, tx)),
            );
            directory
                .as_deref()
                .unwrap_or(t!("rune.settings.workspaces.folder.default"))
        }
        State::Failed => {
            actions = actions.child(
                button(t!("common.retry"), ButtonVariant::Neutral)
                    .build(&theme)
                    .key("worktree-folder-retry")
                    .on_press(|host: &mut H, tx: &mut Tx| {
                        tx.instant();
                        load(host);
                    }),
            );
            t!("rune.settings.workspaces.folder.failed")
        }
        State::Saving => t!("common.saving"),
        State::NotLoaded | State::Reading => t!("common.loading"),
    };
    Some(
        col()
            .key("worktree-folder")
            .w_full()
            .gap(8.0)
            .mb(20.0)
            .child(
                text(t!("rune.settings.workspaces.folder.title"))
                    .font(BODY_MED)
                    .color(p.text),
            )
            .child(
                text(t!("rune.settings.workspaces.folder.description"))
                    .font(BODY)
                    .color(p.muted)
                    .wrap(),
            )
            .child(
                text(value.to_owned())
                    .font(BODY)
                    .color(p.text)
                    .wrap_anywhere(),
            )
            .child(actions),
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn choose<H: SettingsHost + 'static>(host: &mut H, tx: &mut Tx) {
    use std::path::Path;

    if !host.can_write() || !local_server(host) {
        return;
    }
    let State::Ready(current) = &host.settings_pages().worktrees.folder else {
        return;
    };
    let options = rune::FileDialogOptions {
        title: t!("rune.settings.workspaces.folder.title").to_owned(),
        directory: current
            .as_deref()
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .map(Path::to_path_buf),
        ..Default::default()
    };
    dispatch(host, Event::Pick);
    tx.open_folder(options, |host: &mut H, result, tx| {
        tx.instant();
        if !host.can_write() || !local_server(host) {
            dispatch(host, Event::Picked(None));
            return;
        }
        let directory = match result {
            Ok(Some(path)) => match path.to_str().filter(|value| value.trim() == *value) {
                Some(value) => Some(value.to_owned()),
                None => {
                    host.toast_fail(
                        t!("common.requestFailed").into(),
                        t!("rune.settings.workspaces.folder.notSaved").into(),
                    );
                    None
                }
            },
            Ok(None) => None,
            Err(error) => {
                host.toast_fail(
                    t!("rune.status.folderPickerFailed").into(),
                    error.to_string(),
                );
                None
            }
        };
        dispatch(host, Event::Picked(directory));
    });
}
