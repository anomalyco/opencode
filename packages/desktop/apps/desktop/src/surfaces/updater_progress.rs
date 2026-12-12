//! What a check someone asked for shows while it runs (Check for Updates… in the app menu or the
//! ≡ Help menu, the palette, Settings › Updates): one persistent toast with the app's loader that
//! says each step as it happens (checking, downloading with its bytes and a 3 pt bar, applying,
//! verifying) and turns in place into what the check found (Update Ready with Restart Now and
//! Later, up to date, a download to open, or the error with Retry).
//!
//! Deliberate difference from official, which shows nothing until a native dialog
//! (`packages/gui-plugins/src/updater/main.ts:69-128`): the download, the delta patch and the
//! signature and Gatekeeper checks take ten seconds or more, and a click that seems to do nothing
//! gets clicked again. Asking again while the check runs brings its toast to the front with a
//! pulse; closing the toast leaves the check running behind a titlebar pill (Updating 67%) that
//! opens it again. The service wakes this window for progress only while someone waits on the
//! check, and the pill is drawn here, so the `updater` plugin's VM stays asleep throughout.

use opencode_feature_updater::StateView;
use opencode_feature_updater::machine::View;
use opencode_feature_updater::platform::StagePhase;
use rune::Tx;

use super::{MenuItem, UPDATER, UpdateButton, msg};
use crate::App;
use crate::status_toast::{self, DesktopToastAction, Entry, ToastButton};

/// What this window shows of a check someone asked for; `ticket` is the check's, which the
/// window lets go of when it closes.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub(crate) enum Watch {
    #[default]
    Idle,
    /// Toast `toast` shows how far the check is.
    Showing { ticket: u64, toast: u64 },
    /// The person closed the toast: the check runs on behind the titlebar pill.
    Background { ticket: u64 },
}

#[derive(Debug)]
enum Event {
    /// Check for Updates…, from wherever it was asked.
    Requested,
    /// The check started as `ticket` with its toast up as `toast`.
    Started { ticket: Option<u64>, toast: u64 },
    /// The check's toast is up again as `toast`.
    Shown(u64),
    /// The updater moved on (a step, its bytes, its view).
    Changed,
    /// Toast `id` left the stack: its ×, Escape, or its time.
    Closed(u64),
    /// The titlebar pill was pressed.
    PillPressed,
    /// The check answered (`None` when its waiter was dropped).
    Settled(Option<StateView>),
    /// The window closes.
    Closing,
}

#[derive(Debug)]
enum Effect {
    None,
    /// Start the check and show its toast.
    Check,
    /// Show the toast of the check under way again.
    Show,
    Update(u64),
    /// Bring the toast to the front with a pulse.
    Raise(u64),
    /// Say what the check found, in toast `toast` when it still shows.
    Report { toast: Option<u64>, view: Option<StateView> },
    /// Let go of check `ticket`: it runs on for whoever else waits, waking no one here.
    Forget(u64),
}

fn step(state: &mut Watch, event: Event) -> Effect {
    match (*state, event) {
        (Watch::Idle, Event::Requested) => Effect::Check,
        (Watch::Idle, Event::Started { ticket: Some(ticket), toast }) | (Watch::Background { ticket }, Event::Shown(toast)) => {
            *state = Watch::Showing { ticket, toast };
            Effect::None
        }
        (Watch::Showing { toast, .. }, Event::Requested) => Effect::Raise(toast),
        (Watch::Showing { toast, .. }, Event::Changed) => Effect::Update(toast),
        (Watch::Showing { ticket, toast }, Event::Closed(id)) if id == toast => {
            *state = Watch::Background { ticket };
            Effect::None
        }
        (Watch::Background { .. }, Event::Requested | Event::PillPressed) => Effect::Show,
        (Watch::Showing { toast, .. }, Event::Settled(view)) => {
            *state = Watch::Idle;
            Effect::Report { toast: Some(toast), view }
        }
        // Answered at once (no updater here), or after the toast closed.
        (Watch::Idle | Watch::Background { .. }, Event::Settled(view)) => {
            *state = Watch::Idle;
            Effect::Report { toast: None, view }
        }
        (Watch::Showing { ticket, .. } | Watch::Background { ticket }, Event::Closing) => {
            *state = Watch::Idle;
            Effect::Forget(ticket)
        }
        _ => Effect::None,
    }
}

pub(super) static WATCH: opencode_kernel::Slot<Watch> = opencode_kernel::Slot::new();

fn dispatch(s: &mut App, event: Event, tx: Option<&mut Tx>) {
    let mut state = *s.kernel.slots.untracked(&WATCH);
    let effect = step(&mut state, event);
    if state != *s.kernel.slots.untracked(&WATCH) {
        *s.kernel.slots.get_mut(&WATCH) = state;
    }
    match effect {
        Effect::None => {}
        Effect::Check => {
            let deliver = s.deliverer();
            let ticket = opencode_feature_updater::check_with(s, move |view| {
                deliver(Box::new(move |app: &mut App, tx: &mut Tx| dispatch(app, Event::Settled(view), Some(tx))));
            });
            // A check answered at once shows only its answer.
            if ticket.is_some() {
                let toast = status_toast::show(s, progress_entry(s), None);
                dispatch(s, Event::Started { ticket, toast }, tx);
            }
        }
        Effect::Show => {
            let toast = status_toast::show(s, progress_entry(s), None);
            dispatch(s, Event::Shown(toast), tx);
        }
        Effect::Update(toast) => {
            let entry = progress_entry(s);
            if !status_toast::update_id(s, toast, entry, None) {
                dispatch(s, Event::Closed(toast), tx);
            }
        }
        // A toast that left without saying so is shown again.
        Effect::Raise(toast) => {
            if !opencode_ui::toast::raise_id(s, toast) {
                dispatch(s, Event::Closed(toast), None);
                dispatch(s, Event::Requested, tx);
            }
        }
        Effect::Report { toast, view } => {
            report(s, toast, view);
            if let Some(tx) = tx {
                tx.animated();
            }
        }
        Effect::Forget(ticket) => opencode_feature_updater::forget_check(s, ticket),
    }
}

/// Whether the service still works on a check or a staging release, a silent refresh behind a
/// ready update or an offered download included: once it has settled, its answer (on its way
/// through `Settled`) says what happened, not `Checking…`.
fn busy(app: &App) -> bool {
    app.kernel.slots.untracked(&UPDATER).service().is_some_and(|service| {
        let service = service.borrow();
        service.staging_version_now().is_some()
            || service.is_manual_check_active()
            || matches!(service.snapshot().state, View::Checking | View::Starting)
    })
}

/// Check for Updates… in a window that shows: starts the check with its toast, or brings the
/// toast of the one under way to the front.
pub(crate) fn request(s: &mut App) {
    dispatch(s, Event::Requested, None);
}

/// The updater moved on: the progress toast says where it is now.
pub(crate) fn changed(s: &mut App, tx: &mut Tx) {
    if matches!(s.kernel.slots.untracked(&WATCH), Watch::Showing { .. }) && busy(s) {
        dispatch(s, Event::Changed, Some(tx));
    }
}

/// Toast `id` left the stack (its ×, Escape, its time).
pub(crate) fn toast_closed(s: &mut App, id: u64) {
    dispatch(s, Event::Closed(id), None);
}

/// The window closes: a check it waits on carries on without it.
pub(crate) fn closing(s: &mut App) {
    dispatch(s, Event::Closing, None);
}

pub(crate) fn pill_pressed(s: &mut App, tx: &mut Tx) {
    tx.animated();
    dispatch(s, Event::PillPressed, Some(tx));
}

/// A result toast's button.
pub(crate) fn pressed(s: &mut App, id: u64, button: UpdateButton, tx: &mut Tx) {
    status_toast::dismiss_id(s, id);
    tx.animated();
    match button {
        UpdateButton::Restart | UpdateButton::Download => install(s),
        UpdateButton::Later => {}
        UpdateButton::Retry => request(s),
    }
}

/// Restarts into the ready update or opens its download; a failure says why in a toast.
pub(crate) fn install(s: &mut App) {
    let deliver = s.deliverer();
    opencode_feature_updater::install_with(s, move |err| {
        let Some(err) = err else { return };
        deliver(Box::new(move |app: &mut App, tx: &mut Tx| {
            tx.instant();
            status_toast::fail(app, msg("common.requestFailed", "Request failed"), err);
        }));
    });
}

/// The pill's words while the check runs on behind it: `Updating 67%`, `Preparing…` or
/// `Checking…`. Read untracked: the titlebar's surface stamp hashes these words.
pub(crate) fn pill_label(app: &App) -> Option<String> {
    if !matches!(app.kernel.slots.untracked(&WATCH), Watch::Background { .. }) || !busy(app) {
        return None;
    }
    let service = app.kernel.slots.untracked(&UPDATER).service()?;
    let service = service.borrow();
    let updating = |fraction: f64| msg("pill.updating", "Updating {{percent}}%").replace("{{percent}}", &percent(fraction));
    let label = match (service.staging_version_now(), service.snapshot().progress) {
        (Some(_), Some(p)) if p.phase.downloads() => updating(p.fraction().unwrap_or(0.0)),
        (Some(_), Some(_)) => msg("pill.preparing", "Preparing…"),
        (Some(_), None) => updating(0.0),
        (None, _) => msg("pill.checking", "Checking…"),
    };
    Some(label)
}

fn percent(fraction: f64) -> String {
    format!("{}", (fraction * 100.0).floor().clamp(0.0, 100.0) as u32)
}

/// `12.4` for 12,400,000 bytes.
fn megabytes(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / 1_000_000.0)
}

/// What Settings › Updates says under Check for updates while a download or staging step runs,
/// and how far the bar is. Mirrors `plugins/updater/init.js`'s `progressLine`.
pub(crate) fn summary(app: &App) -> Option<(String, Option<f32>)> {
    let service = app.kernel.slots.untracked(&UPDATER).service()?;
    let service = service.borrow();
    let version = service.staging_version_now()?;
    let version_label = if version.is_empty() {
        String::new()
    } else {
        msg("toast.staging.description", "OpenCode {{version}}").replace("{{version}}", version)
    };
    let with_version = |prefix: String| {
        if version_label.is_empty() {
            prefix
        } else {
            format!("{prefix} · {version_label}")
        }
    };
    let (line, fraction) = match service.snapshot().progress {
        Some(p) if p.phase.downloads() && p.total > 0 => {
            let bytes = msg("row.downloading.bytes", "{{done}} / {{total}} MB")
                .replace("{{done}}", &megabytes(p.downloaded))
                .replace("{{total}}", &megabytes(p.total));
            let line = if version_label.is_empty() {
                bytes
            } else {
                format!("{version_label} · {bytes}")
            };
            (line, p.fraction().map(|f| f as f32))
        }
        Some(p) if matches!(p.phase, StagePhase::Patching | StagePhase::Unpacking) => {
            (with_version(msg("toast.applying.title", "Applying update…")), p.fraction().map(|f| f as f32))
        }
        Some(p) if p.phase == StagePhase::Verifying => {
            (with_version(msg("toast.verifying.title", "Verifying update…")), None)
        }
        None if matches!(service.snapshot().state, View::Downloading(_)) && !version_label.is_empty() => {
            (version_label, None)
        }
        _ => return None,
    };
    Some((line, fraction))
}

/// The toast of the check under way, from the service's snapshot.
fn progress_entry(app: &App) -> Entry {
    let checking = || Entry { loading: true, ..Entry::new(msg("toast.checking", "Checking for updates…"), None, true) };
    let Some(service) = app.kernel.slots.untracked(&UPDATER).service() else { return checking() };
    let service = service.borrow();
    let Some(version) = service.staging_version_now() else { return checking() };
    let named = |key: &str, fallback: &str| msg(key, fallback).replace("{{version}}", version);
    let (title, description, progress) = match service.snapshot().progress {
        Some(p) if p.phase.downloads() && p.total > 0 => {
            let line = if p.phase == (StagePhase::Downloading { delta: true }) {
                msg("toast.downloadingDelta.description", "{{done}} / {{total}} MB · Delta · {{percent}}%")
            } else {
                msg("toast.downloading.description", "{{done}} / {{total}} MB · {{percent}}%")
            };
            let fraction = p.fraction().unwrap_or(0.0);
            let line = line.replace("{{done}}", &megabytes(p.downloaded)).replace("{{total}}", &megabytes(p.total)).replace("{{percent}}", &percent(fraction));
            (named("toast.downloading.title", "Downloading OpenCode {{version}}…"), Some(line), Some(fraction as f32))
        }
        Some(p) if matches!(p.phase, StagePhase::Patching | StagePhase::Unpacking) => {
            let fraction = p.fraction();
            let line = match fraction {
                Some(f) => msg("toast.applying.description", "OpenCode {{version}} · {{percent}}%").replace("{{version}}", version).replace("{{percent}}", &percent(f)),
                None => named("toast.staging.description", "OpenCode {{version}}"),
            };
            (msg("toast.applying.title", "Applying update…"), Some(line), fraction.map(|f| f as f32))
        }
        Some(p) if p.phase == StagePhase::Verifying => {
            (msg("toast.verifying.title", "Verifying update…"), Some(named("toast.staging.description", "OpenCode {{version}}")), None)
        }
        _ => (named("toast.downloading.title", "Downloading OpenCode {{version}}…"), None, None),
    };
    Entry { loading: true, progress, ..Entry::new(title, description, true) }
}

/// What the check found, in toast `toast` when it still shows, or a new one.
fn report(s: &mut App, toast: Option<u64>, view: Option<StateView>) {
    let Some((entry, secs, urgent)) = view.and_then(|view| result_entry(s, view)) else {
        if let Some(toast) = toast {
            status_toast::dismiss_id(s, toast);
        }
        return;
    };
    let words = match &entry.description {
        Some(d) => format!("{}. {d}", entry.title),
        None => entry.title.clone(),
    };
    if toast.is_some_and(|toast| status_toast::update_id(s, toast, entry.clone(), secs)) {
        // A toast that turns into the answer is announced as a new one would be.
        opencode_ui::toast::ToastHost::announce(s, words, rune::LiveRegion::Polite);
    } else {
        status_toast::show(s, entry, secs);
    }
    if urgent {
        opencode_ui::toast::ToastHost::announce_urgent(s);
    }
}

fn button(label: String, key: &'static str, primary: bool, action: UpdateButton) -> ToastButton<DesktopToastAction> {
    let action = DesktopToastAction::Updater(action);
    if primary { ToastButton::primary(label, action) } else { ToastButton::secondary(label, action) }.with_key(key)
}

/// The toast for what the check found, how long it stays (`None`: until dismissed), and whether
/// it interrupts a screen reader; `None` for an answer that is still work under way.
fn result_entry(app: &App, view: StateView) -> Option<(Entry, Option<f64>, bool)> {
    let version = view.version.as_deref().unwrap_or_default().to_owned();
    let later = || button(msg("dialog.later", "Later"), "toast-update-later", false, UpdateButton::Later);
    Some(match view.phase {
        "up-to-date" => {
            let description = msg("toast.latest.description", "You're running the latest version of OpenCode.").replace("{{version}}", &super::display_version(app));
            let entry = Entry { icon: Some(&rune_theme_opencode::icons::CIRCLE_CHECK), ..Entry::new(msg("toast.latest.title", "You're up to date"), Some(description), false) };
            (entry, Some(status_toast::DURATION), false)
        }
        "ready" => {
            let description = msg("toast.ready.description", "OpenCode {{version}} is ready to install").replace("{{version}}", &version);
            let buttons = vec![button(msg("toast.restartNow", "Restart Now"), "toast-update-restart", true, UpdateButton::Restart), later()];
            (Entry { buttons, ..Entry::new(msg("dialog.ready.title", "Update Ready"), Some(description), true) }, None, false)
        }
        "download-required" => {
            let description = msg("dialog.available.message", "OpenCode {{version}} is available to download.").replace("{{version}}", &version);
            let buttons = vec![button(msg("action.download", "Download OpenCode"), "toast-update-download", true, UpdateButton::Download), later()];
            (Entry { buttons, ..Entry::new(msg("dialog.available.title", "Update Available"), Some(description), true) }, None, false)
        }
        "installed" => {
            let description = msg("toast.installed.description", "Version {{version}} is installed. It will run the next time you open OpenCode.").replace("{{version}}", &version);
            (Entry::new(msg("section.title", "Updates"), Some(description), false), Some(status_toast::DURATION), false)
        }
        "disabled" => {
            let description = if view.error.as_deref() == Some(opencode_feature_updater::ISOLATED) {
                msg("check.isolated", "Updates are off in this isolated run (RUNE_DIRS_ROOT).")
            } else {
                msg("check.unavailable", "This build is updated outside OpenCode, for example by your package manager.")
            };
            (Entry::new(msg("action.unavailable", "Updates unavailable"), Some(description), false), Some(status_toast::DURATION), false)
        }
        "error" => {
            let description = view.error.unwrap_or_else(|| msg("dialog.checkFailed.message", "Update check failed."));
            let buttons = vec![button(msg("toast.retry", "Retry"), "toast-update-retry", true, UpdateButton::Retry)];
            let entry = Entry { icon: Some(&rune_theme_opencode::icons::CIRCLE_EXCLAMATION), buttons, ..Entry::new(msg("dialog.checkFailed.title", "Update Error"), Some(description), true) };
            (entry, None, true)
        }
        _ => return None,
    })
}

/// The app menu's Check for Updates… item now: its words follow the updater's discrete phase,
/// never its bytes, so the menu bar is rebuilt a handful of times per update.
pub(crate) fn menu_item() -> MenuItem {
    opencode_feature_updater::with_shared_snapshot(|snap| match (&snap.state, snap.progress) {
        (View::Checking, _) => MenuItem::Checking,
        (View::Downloading(_), Some(p)) if !p.phase.downloads() => MenuItem::Preparing,
        (View::Downloading(_), _) => MenuItem::Downloading,
        (View::Installing(_), _) => MenuItem::Preparing,
        (View::Ready(v), _) => MenuItem::Restart(v.clone()),
        (View::DownloadRequired(v), _) => MenuItem::Download(v.clone()),
        _ => MenuItem::Check,
    })
    .unwrap_or(MenuItem::Check)
}