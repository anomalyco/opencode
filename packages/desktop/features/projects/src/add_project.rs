//! Add project dialog for this computer's server: clone a Git repository from a URL into a
//! destination folder, or choose an existing folder. Remote/WSL/SSH servers keep the remote
//! directory picker (`crate::remote_picker`).
//!
//! The dialog is an explicit state machine ([`State`], [`Mode`], [`Event`], [`Effect`]): one
//! transition function [`step`] and effects run by [`dispatch`]. Git runs off the UI thread
//! through [`ProjectsJob::Clone`]; replies carry their [`Attempt`], so a late clone reply for
//! an earlier submit changes nothing.

use std::path::Path;

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_ui::dialog::TITLE;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::widgets::{DialogSize, Fit, button, dialog_window, sized_modal};
use rune::machine::{Attempt, Effects, Seq};
use rune::{Cx, El, FileDialogOptions, Key, KeyEvent, TextEdit, TextStyle, Tx, col, icon, row, spacer, text};
use rune_kit::{ButtonVariant, TextInput};
use rune_theme_opencode::icons as ic;

use crate::host::ProjectsHost;
use crate::jobs::ProjectsJob;
use crate::remote_picker::{OnCancel, OnPick};

/// Overlay stack identifier for the Add project dialog.
pub const OVERLAY_ID: &str = "dialog.add_project";

/// Why a clone could not be started or finished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    UrlMissing,
    UrlInvalid,
    DestinationMissing,
    DestinationNotFound,
    GitNotFound,
    CloneFailed(String),
}

/// What the dialog is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Mode {
    Editing,
    Cloning { attempt: Attempt },
    Failed { error: Error },
}

struct Open {
    server: ServerKey,
    title: String,
    home: String,
    url: TextEdit,
    destination: TextEdit,
    mode: Mode,
    target: String,
    on_pick: OnPick,
    on_cancel: Option<OnCancel>,
}

#[derive(Default)]
enum State {
    #[default]
    Closed,
    Open(Box<Open>),
}

/// Add project dialog state (`opencode_kernel::StateSlots`).
#[derive(Default)]
pub struct Dialog {
    seq: Seq,
    state: State,
}

impl Dialog {
    /// Whether the dialog is open.
    pub fn is_open(&self) -> bool {
        matches!(self.state, State::Open(_))
    }

    fn open(&self) -> Option<&Open> {
        match &self.state {
            State::Open(o) => Some(o),
            State::Closed => None,
        }
    }

    fn open_mut(&mut self) -> Option<&mut Open> {
        match &mut self.state {
            State::Open(o) => Some(o),
            State::Closed => None,
        }
    }

    fn take_open(&mut self) -> Option<Box<Open>> {
        match std::mem::take(&mut self.state) {
            State::Open(o) => Some(o),
            State::Closed => None,
        }
    }
}

enum Event<'a> {
    Open(Box<Open>),
    Edited,
    Submitted { url: &'a str, destination: &'a str, home: &'a str },
    Browse,
    DestinationPicked(String),
    ChooseExisting,
    Cancelled,
    Cloned { attempt: Attempt, result: Result<(), Error> },
}

enum Effect {
    Opened,
    Picked { target: String, on_pick: OnPick },
    Cancelled { on_cancel: Option<OnCancel> },
    ExistingFolder { server: ServerKey, title: String, on_pick: OnPick, on_cancel: Option<OnCancel> },
    Clone { attempt: Attempt, url: String, target: String },
    Browse { start: String, home: String },
}

fn step(seq: &mut Seq, state: &mut State, event: Event<'_>) -> Effects<Effect> {
    match event {
        Event::Open(open) => {
            *state = State::Open(open);
            Effects::one(Effect::Opened)
        }
        Event::Edited => {
            let State::Open(o) = state else { return Effects::none() };
            if !matches!(o.mode, Mode::Cloning { .. }) {
                o.mode = Mode::Editing;
            }
            Effects::none()
        }
        Event::Submitted { url, destination, home } => {
            let State::Open(o) = state else { return Effects::none() };
            if matches!(o.mode, Mode::Cloning { .. }) {
                return Effects::none();
            }
            match plan_clone(url, destination, home) {
                Ok((url, target)) => {
                    let attempt = seq.next();
                    o.target = target.clone();
                    o.mode = Mode::Cloning { attempt };
                    Effects::one(Effect::Clone { attempt, url, target })
                }
                Err(error) => {
                    o.mode = Mode::Failed { error };
                    Effects::none()
                }
            }
        }
        Event::Browse => {
            let State::Open(o) = state else { return Effects::none() };
            if matches!(o.mode, Mode::Cloning { .. }) {
                return Effects::none();
            }
            let typed = o.destination.text.trim();
            let start = if typed.is_empty() {
                o.home.clone()
            } else {
                crate::remote_picker::resolve(typed, &o.home, &o.home)
            };
            Effects::one(Effect::Browse { start, home: o.home.clone() })
        }
        Event::DestinationPicked(path) => {
            let State::Open(o) = state else { return Effects::none() };
            if matches!(o.mode, Mode::Cloning { .. }) {
                return Effects::none();
            }
            let shown = crate::remote_picker::display(&path, &o.home);
            let end = shown.len();
            o.destination = TextEdit::new(&shown);
            o.destination.anchor = end;
            o.destination.focus = end;
            o.destination.focused = true;
            o.url.focused = false;
            if matches!(o.mode, Mode::Failed { .. }) {
                o.mode = Mode::Editing;
            }
            Effects::none()
        }
        Event::ChooseExisting => {
            let State::Open(o) = state else { return Effects::none() };
            if matches!(o.mode, Mode::Cloning { .. }) {
                return Effects::none();
            }
            let State::Open(o) = std::mem::replace(state, State::Closed) else { unreachable!() };
            Effects::one(Effect::ExistingFolder {
                server: o.server,
                title: o.title,
                on_pick: o.on_pick,
                on_cancel: o.on_cancel,
            })
        }
        Event::Cancelled => {
            let State::Open(o) = state else { return Effects::none() };
            if matches!(o.mode, Mode::Cloning { .. }) {
                return Effects::none();
            }
            let State::Open(o) = std::mem::replace(state, State::Closed) else { unreachable!() };
            Effects::one(Effect::Cancelled { on_cancel: o.on_cancel })
        }
        Event::Cloned { attempt, result } => {
            let State::Open(o) = state else { return Effects::none() };
            let Mode::Cloning { attempt: current } = o.mode else { return Effects::none() };
            if current != attempt {
                return Effects::none();
            }
            match result {
                Ok(()) => {
                    let State::Open(o) = std::mem::replace(state, State::Closed) else { unreachable!() };
                    Effects::one(Effect::Picked { target: o.target, on_pick: o.on_pick })
                }
                Err(error) => {
                    o.mode = Mode::Failed { error };
                    Effects::none()
                }
            }
        }
    }
}

/// Opens the Add project dialog on `server`.
pub fn open(
    host: &mut dyn ProjectsHost,
    server: &ServerKey,
    title: String,
    tx: &mut Tx,
    on_pick: OnPick,
    on_cancel: Option<OnCancel>,
) {
    tx.instant();
    let return_focus = tx.focused().map(str::to_owned);
    let was_open = host.add_project().is_open();
    if let Some(old) = host.add_project_mut().take_open()
        && let Some(cancel) = old.on_cancel
    {
        cancel(host, tx);
    }
    host.project_state_mut().home_menu_open = false;
    let home = host.home_dir().to_owned();
    let shown = crate::remote_picker::display(&home, &home);
    let mut destination = TextEdit::new(&shown);
    destination.anchor = shown.len();
    destination.focus = shown.len();
    let mut url = TextEdit::new("");
    url.focused = true;
    let dialog = Open {
        server: server.clone(),
        title,
        home,
        url,
        destination,
        mode: Mode::Editing,
        target: String::new(),
        on_pick,
        on_cancel,
    };
    let effects = {
        let d = host.add_project_mut();
        step(&mut d.seq, &mut d.state, Event::Open(Box::new(dialog)))
    };
    for effect in effects {
        if let Effect::Opened = effect
            && !was_open
        {
            host.on_overlay_opened(OVERLAY_ID, return_focus.clone());
        }
    }
}

fn dispatch(host: &mut dyn ProjectsHost, event: Event<'_>, tx: &mut Tx) {
    let effects = {
        let d = host.add_project_mut();
        step(&mut d.seq, &mut d.state, event)
    };
    for effect in effects {
        match effect {
            Effect::Opened => {}
            Effect::Picked { target, on_pick } => {
                host.on_overlay_closed(OVERLAY_ID);
                tx.instant();
                on_pick(host, target, tx);
            }
            Effect::Cancelled { on_cancel } => {
                host.on_overlay_closed(OVERLAY_ID);
                tx.instant();
                if let Some(cancel) = on_cancel {
                    cancel(host, tx);
                }
            }
            Effect::ExistingFolder { server, title, on_pick, on_cancel } => {
                host.on_overlay_closed(OVERLAY_ID);
                crate::remote_picker::pick_settling(host, &server, title, tx, on_pick, on_cancel);
            }
            Effect::Clone { attempt, url, target } => {
                host.spawn_job(ProjectsJob::Clone { attempt, url, target });
            }
            Effect::Browse { start, home } => browse(host, &start, &home, tx),
        }
    }
}

fn edited(host: &mut dyn ProjectsHost, tx: &mut Tx) {
    dispatch(host, Event::Edited, tx);
}

/// Validates the URL and destination and starts cloning (Clone button, Enter in either field).
pub fn submit(host: &mut dyn ProjectsHost, tx: &mut Tx) {
    tx.instant();
    let Some((url, destination, home)) = host
        .add_project()
        .open()
        .map(|o| (o.url.text.clone(), o.destination.text.clone(), o.home.clone()))
    else {
        return;
    };
    dispatch(host, Event::Submitted { url: &url, destination: &destination, home: &home }, tx);
}

fn browse_pressed(host: &mut dyn ProjectsHost, tx: &mut Tx) {
    dispatch(host, Event::Browse, tx);
}

fn choose_existing(host: &mut dyn ProjectsHost, tx: &mut Tx) {
    dispatch(host, Event::ChooseExisting, tx);
}

/// Closes the dialog and runs the pick's `on_cancel` (Cancel, close, Escape, outside press).
pub fn cancel(host: &mut dyn ProjectsHost, tx: &mut Tx) {
    dispatch(host, Event::Cancelled, tx);
}

/// Overlay dismiss (Escape, outside press).
pub fn dismiss(host: &mut dyn ProjectsHost, tx: &mut Tx) {
    cancel(host, tx);
}

/// Overlay Escape handler; a clone in flight keeps the dialog open.
pub fn key(host: &mut dyn ProjectsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !host.add_project().is_open() || ev.key != Key::Escape {
        return false;
    }
    cancel(host, tx);
    true
}

/// Applies a clone job reply on the UI thread.
pub fn apply_cloned(host: &mut dyn ProjectsHost, attempt: Attempt, result: Result<(), Error>, tx: &mut Tx) {
    dispatch(host, Event::Cloned { attempt, result }, tx);
}

fn error_text(error: &Error) -> String {
    match error {
        Error::UrlMissing => t!("rune.addProject.error.urlMissing").to_owned(),
        Error::UrlInvalid => t!("rune.addProject.error.urlInvalid").to_owned(),
        Error::DestinationMissing => t!("rune.addProject.error.destinationMissing").to_owned(),
        Error::DestinationNotFound => t!("rune.addProject.error.destinationNotFound").to_owned(),
        Error::GitNotFound => t!("rune.addProject.error.gitNotFound").to_owned(),
        Error::CloneFailed(message) => t!("rune.addProject.error.cloneFailed", message = message.as_str()),
    }
}

/// Validates `url` and derives the clone destination under `destination` (a parent folder).
fn plan_clone(url: &str, destination: &str, home: &str) -> Result<(String, String), Error> {
    let url = url.trim();
    let name = repo_folder(url)?;
    let destination = destination.trim();
    if destination.is_empty() {
        return Err(Error::DestinationMissing);
    }
    let parent = crate::remote_picker::resolve(destination, home, home);
    if parent.is_empty() {
        return Err(Error::DestinationNotFound);
    }
    let target = Path::new(&parent).join(&name);
    Ok((url.to_owned(), target.to_string_lossy().into_owned()))
}

/// Accepts scheme URLs (`https://…`, `ssh://…`, `file://…`) and scp-like `user@host:path` /
/// `host:path` (no single-letter Windows drive), then derives the repository folder name.
fn repo_folder(url: &str) -> Result<String, Error> {
    if url.is_empty() {
        return Err(Error::UrlMissing);
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(Error::UrlInvalid);
    }
    if let Some((scheme, rest)) = url.split_once("://") {
        let mut chars = scheme.chars();
        let valid_scheme = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        if !valid_scheme || rest.is_empty() {
            return Err(Error::UrlInvalid);
        }
    } else if let Some((host, path)) = url.split_once(':') {
        if host.is_empty() || host.len() == 1 || host.contains(['/', '\\']) || path.is_empty() {
            return Err(Error::UrlInvalid);
        }
    } else {
        return Err(Error::UrlInvalid);
    }
    let trimmed = url.trim_end_matches('/');
    let trimmed = if trimmed.len() >= 4 && trimmed.as_bytes()[trimmed.len() - 4..].eq_ignore_ascii_case(b".git") {
        trimmed[..trimmed.len() - 4].trim_end_matches('/')
    } else {
        trimmed
    };
    let name = trimmed.rsplit(['/', '\\', ':']).next().unwrap_or("");
    let valid_name = !name.is_empty()
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'));
    if !valid_name {
        return Err(Error::UrlInvalid);
    }
    Ok(name.to_owned())
}

/// Runs `git clone -- <url> <target>` off the UI thread. Destination existence is checked here
/// so a slow or unmounted folder never blocks the UI thread.
pub(crate) fn clone_repo(url: &str, target: &str) -> Result<(), Error> {
    let parent = Path::new(target).parent().unwrap_or_else(|| Path::new(""));
    if parent.as_os_str().is_empty() || !parent.is_dir() {
        return Err(Error::DestinationNotFound);
    }
    let mut cmd = std::process::Command::new("git");
    cmd.arg("clone").arg("--").arg(url).arg(target);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd.output().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Error::GitNotFound,
        _ => Error::CloneFailed(e.to_string()),
    })?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lines = || stderr.lines().map(str::trim).filter(|l| !l.is_empty());
    let reason = lines()
        .clone()
        .find(|l| l.starts_with("fatal:") || l.starts_with("error:"))
        .or_else(|| lines().next());
    let message = reason.map_or_else(|| format!("git exited with {}", output.status), str::to_owned);
    Err(Error::CloneFailed(message))
}

fn browse(host: &mut dyn ProjectsHost, start: &str, home: &str, tx: &mut Tx) {
    let directory = [start, home]
        .into_iter()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(std::path::PathBuf::from)
        .find(|p| p.is_dir());
    let options = FileDialogOptions {
        title: t!("rune.addProject.destination").to_owned(),
        directory,
        ..Default::default()
    };
    host.open_folder_dialog(
        options,
        tx,
        Box::new(move |h, result, tx| match result {
            Ok(Some(path)) => dispatch(h, Event::DestinationPicked(crate::clean_dir(&path.to_string_lossy())), tx),
            Ok(None) => {}
            Err(e) => h.toast_fail(t!("rune.status.folderPickerFailed"), &e),
        }),
    );
}

fn field_label(p: &Pal, words: &str) -> El {
    text(words.to_owned()).font(TextStyle::new(13.0, 530.0).lh(16.0)).color(p.text)
}

fn hint(p: &Pal, words: &str) -> El {
    text(words.to_owned()).font(TextStyle::new(12.0, 440.0).lh(18.0)).color(p.muted).wrap().w_full()
}

/// Renders the Add project dialog while open; returns an empty `Vec` when closed.
pub fn view<H: ProjectsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    let Some(o) = s.add_project().open() else { return Vec::new() };
    let k = &kit(p);
    let title = o.title.clone();
    let cloning = matches!(o.mode, Mode::Cloning { .. });
    let error = match &o.mode {
        Mode::Failed { error } => Some(error.clone()),
        Mode::Editing | Mode::Cloning { .. } => None,
    };
    let url_invalid = matches!(error, Some(Error::UrlMissing | Error::UrlInvalid));
    let destination_invalid = matches!(error, Some(Error::DestinationMissing | Error::DestinationNotFound));

    let close_label = t!("common.close");
    let close = row()
        .key("add-project-close")
        .role("button")
        .label_static(close_label)
        .help(close_label)
        .help_keys([t!("common.key.esc")])
        .size(20.0, 20.0)
        .mt(-2.0)
        .mr(-2.0)
        .radius(4.0)
        .center()
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .child(icon(&ic::CLOSE, 20.0).color(p.icon_muted))
        .on_press(|s: &mut H, tx: &mut Tx| cancel(s, tx));

    let url_label = t!("rune.addProject.url");
    let url_input = TextInput::new(&o.url)
        .large()
        .width(None)
        .label(url_label.to_owned())
        .placeholder(t!("rune.addProject.urlPlaceholder").to_owned())
        .spellcheck(false)
        .selection_style(p.field_selection)
        .invalid(url_invalid)
        .disabled(cloning)
        .on_edit_opt(|s: &mut H| s.add_project_mut().open_mut().map(|o| &mut o.url))
        .on_change(|s: &mut H, tx: &mut Tx| edited(s, tx))
        .on_submit(|s: &mut H, tx: &mut Tx| submit(s, tx))
        .build(k)
        .key("add-project-url");
    let url_input = if error.is_some() { url_input.described_by("add-project-error") } else { url_input };

    let destination_label = t!("rune.addProject.destination");
    let destination_input = TextInput::new(&o.destination)
        .large()
        .width(None)
        .label(destination_label.to_owned())
        .placeholder(t!("rune.addProject.destinationPlaceholder").to_owned())
        .spellcheck(false)
        .selection_style(p.field_selection)
        .invalid(destination_invalid)
        .disabled(cloning)
        .on_edit_opt(|s: &mut H| s.add_project_mut().open_mut().map(|o| &mut o.destination))
        .on_change(|s: &mut H, tx: &mut Tx| edited(s, tx))
        .on_submit(|s: &mut H, tx: &mut Tx| submit(s, tx))
        .build(k)
        .key("add-project-destination")
        .grow(1.0)
        .shrink()
        .min_w(0.0);
    let destination_input = if error.is_some() { destination_input.described_by("add-project-error") } else { destination_input };

    let browse = button(t!("rune.addProject.browse"), ButtonVariant::Neutral)
        .disabled(cloning)
        .on_press(|s: &mut H, tx: &mut Tx| browse_pressed(s, tx))
        .build(k)
        .key("add-project-browse")
        .focus_default(p);

    let alert = error.map(|error| {
        text(error_text(&error))
            .key("add-project-error")
            .role("alert")
            .font(TextStyle::new(12.0, 440.0).lh(18.0))
            .color(p.danger)
            .wrap()
            .w_full()
    });

    let choose = button(t!("rune.addProject.chooseExisting"), ButtonVariant::Ghost)
        .disabled(cloning)
        .on_press(|s: &mut H, tx: &mut Tx| choose_existing(s, tx))
        .build(k)
        .key("add-project-choose-existing")
        .focus_default(p);
    let cancel_btn = button(t!("common.cancel"), ButtonVariant::Neutral)
        .disabled(cloning)
        .on_press(|s: &mut H, tx: &mut Tx| cancel(s, tx))
        .build(k)
        .key("add-project-cancel")
        .focus_default(p);
    let clone_label = if cloning { t!("rune.addProject.cloning") } else { t!("rune.addProject.clone") };
    let clone = button(clone_label, if cloning { ButtonVariant::Loading } else { ButtonVariant::Contrast })
        .disabled(cloning)
        .on_press(|s: &mut H, tx: &mut Tx| submit(s, tx))
        .build(k)
        .key("add-project-clone")
        .focus_default(p);

    let header = row()
        .key("add-project-header")
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .center_y()
        .child(text(title.clone()).font(TITLE).color(p.text).grow(1.0).shrink().min_w(0.0))
        .child(close);
    let body = col()
        .key("add-project-body")
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(16.0)
        .gap(16.0)
        .child(
            col()
                .key("add-project-url-group")
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .child(field_label(p, url_label))
                .child(url_input),
        )
        .child(
            col()
                .key("add-project-destination-group")
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .child(field_label(p, destination_label))
                .child(
                    row()
                        .key("add-project-destination-row")
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(destination_input)
                        .child(browse),
                )
                .child(hint(p, t!("rune.addProject.destinationHint"))),
        )
        .children(alert);
    let footer = row()
        .key("add-project-footer")
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .center_y()
        .child(choose)
        .child(spacer())
        .child(cancel_btn)
        .child(clone);
    let card = col()
        .w_full()
        .radius(12.0)
        .fill(p.layer1)
        .elevate(p.overlay)
        .child(
            col()
                .w_full()
                .clip_rounded(12.0)
                .child(header)
                .child(rune::hairline(p.q.border_strong).w_full())
                .child(body)
                .child(footer),
        );
    let card = col()
        .key("add-project-dialog")
        .role("dialog")
        .label(title)
        .modal_tx(true, |s: &mut H, tx: &mut Tx| cancel(s, tx))
        .child(card);
    sized_modal("add-project-dialog", p, DialogSize::Normal, Fit::Content, dialog_window(cx, s.zoom()), card)
}
