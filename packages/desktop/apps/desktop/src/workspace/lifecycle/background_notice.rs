//! First-quit notice that the OpenCode background service keeps running, plus the quit-policy
//! check that stops the local service when "Keep running in the background" is turned off
//! (packages/desktop/src/main/lifecycle/background-notice-machine.ts, background-notice.ts,
//! packages/desktop/src/main/service/keep-running.ts, lifecycle/machine.ts:107, opencode#66499).

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use opencode_i18n::t;
use opencode_kernel::{Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::widgets::{self, DialogSize, Fit, dialog_window, sized};
use rune::{Cx, El, Key, KeyEvent, TextStyle, Tx, col, row, spacer, text};
use rune_kit::ButtonVariant;

use crate::App;

/// Overlay stack identifier for the first-quit background-service notice.
pub const OVERLAY_ID: &str = "dialog.background_notice";

/// dialog-title: 15 on 20 at 530, -0.13 tracking.
const TITLE: TextStyle = TextStyle::new(15.0, 530.0).lh(20.0).tracking(-0.13);

/// Explicit state machine matching packages/desktop/src/main/lifecycle/background-notice-machine.ts:
/// Pending until shown, Showing while its dialog is open, Done once answered or skipped
/// because the user already disabled keeping the service running.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Pending,
    Showing,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Quit,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A quit the user started; keep_running is the setting as it stands.
    QuitRequested { keep_running: bool },
    /// The notice closed with the user choice.
    DialogClosed { choice: Choice },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Show,
    PersistShown,
    Quit,
    OpenSettings,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transition {
    /// True when the quit that raised the event waits; the app quits again via Command::Quit.
    pub holds_quit: bool,
    pub commands: Vec<Command>,
}

/// Pure transition function (background-notice-machine.ts:24-46).
pub fn step(state: &mut State, event: Event) -> Transition {
    let (holds_quit, commands) = match (event, *state) {
        (Event::QuitRequested { .. }, State::Showing) => (true, Vec::new()),
        (Event::QuitRequested { .. }, State::Done) | (Event::DialogClosed { .. }, State::Pending | State::Done) => {
            (false, Vec::new())
        }
        // Someone who already turned the service off has nothing to be told.
        (Event::QuitRequested { keep_running: false }, State::Pending) => {
            *state = State::Done;
            (false, vec![Command::PersistShown])
        }
        (Event::QuitRequested { keep_running: true }, State::Pending) => {
            *state = State::Showing;
            (true, vec![Command::Show])
        }
        (Event::DialogClosed { choice }, State::Showing) => {
            *state = State::Done;
            let next = match choice {
                Choice::Settings => Command::OpenSettings,
                Choice::Quit => Command::Quit,
            };
            (false, vec![Command::PersistShown, next])
        }
    };
    Transition { holds_quit, commands }
}

/// Why the process is exiting (endsApp in packages/desktop/src/main/lifecycle/machine.ts:107):
/// only a plain user quit may stop the background service, never a relaunch or an update handoff.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
enum ExitKind {
    #[default]
    Quit = 0,
    Relaunch = 1,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
static EXIT_KIND: AtomicU8 = AtomicU8::new(ExitKind::Quit as u8);
static KEEP_SERVICE_RUNNING: AtomicBool = AtomicBool::new(true);
#[cfg(target_os = "macos")]
static MACOS_BUNDLE_RELAUNCH: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
const MACOS_RELAUNCH_SCRIPT: &str = r#"pid=$1
bundle=$2
shift 2
i=0
while /bin/kill -0 "$pid" 2>/dev/null; do
    i=$((i + 1))
    [ "$i" -ge 600 ] && exit 1
    /bin/sleep 0.05
done
if [ -x /usr/bin/lsappinfo ]; then
    j=0
    while true; do
        out=$(/usr/bin/lsappinfo find "pid=$pid" 2>/dev/null || true)
        case "$out" in
            *ASN:*) ;;
            *) break ;;
        esac
        j=$((j + 1))
        [ "$j" -ge 40 ] && break
        /bin/sleep 0.05
    done
fi
k=0
while [ "$k" -lt 10 ]; do
    if [ "$#" -gt 0 ]; then
        /usr/bin/open --env "RUNE_RELAUNCH_AFTER=$pid" "$bundle" --args "$@" && exit 0
    else
        /usr/bin/open --env "RUNE_RELAUNCH_AFTER=$pid" "$bundle" && exit 0
    fi
    k=$((k + 1))
    [ "$k" -lt 10 ] && /bin/sleep 0.1
done
exit 1"#;

/// Records that the upcoming exit is a relaunch (App/Restart, updater restart, trace relaunch).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub fn mark_relaunch() {
    EXIT_KIND.store(ExitKind::Relaunch as u8, Ordering::Release);
}

#[cfg(target_os = "macos")]
fn macos_app_bundle(exe: &std::path::Path) -> Option<std::path::PathBuf> {
    let macos = exe.parent().filter(|p| p.file_name().is_some_and(|n| n == "MacOS"))?;
    let bundle = macos.parent().filter(|p| p.file_name().is_some_and(|n| n == "Contents"))?.parent()?;
    bundle
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        .then(|| bundle.to_path_buf())
}

#[cfg(target_os = "macos")]
fn current_macos_app_bundle() -> Option<std::path::PathBuf> {
    std::env::current_exe().ok().and_then(|exe| macos_app_bundle(&exe))
}

#[cfg(target_os = "macos")]
fn spawn_macos_bundle_relaunch(bundle: &std::path::Path) {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let pid = std::process::id().to_string();
    let args: Vec<OsString> = rune::handoff::without_relaunch_drops(std::env::args_os().skip(1).collect())
        .into_iter()
        .filter(|arg| !arg.as_bytes().starts_with(b"-psn_"))
        .collect();
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(MACOS_RELAUNCH_SCRIPT)
        .arg("_")
        .arg(pid)
        .arg(bundle)
        .args(args)
        .current_dir("/")
        .env_remove("RUNE_RELAUNCH_AFTER")
        .env_remove("RUNE_INSTANCE_HANDED")
        .env_remove("RUNE_INSPECT_SOCKET")
        .env_remove("RUNE_INSPECT_BACKGROUND")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Err(err) = cmd.spawn() {
        eprintln!("opencode: failed to spawn macOS relaunch helper: {err}");
    }
}

/// Marks the upcoming exit as a relaunch and restarts the app.
///
/// On macOS `.app` bundles (non-headless), quits cleanly and defers reopening to
/// [`finish_relaunch_on_quit`] so Launch Services reattaches to a pinned Dock icon without `-n`.
pub fn relaunch(tx: &mut Tx) {
    mark_relaunch();
    #[cfg(target_os = "macos")]
    if !crate::headless() && current_macos_app_bundle().is_some() {
        MACOS_BUNDLE_RELAUNCH.store(true, Ordering::Release);
        crate::updater::set_relaunch_on_quit(true);
        tx.quit();
        return;
    }
    tx.relaunch();
}

/// Completes a deferred macOS `.app` bundle relaunch during `quit_last` by spawning a detached
/// non-GUI helper that waits for this process and its Launch Services registration to exit before
/// reopening the bundle without `-n`. No-op on other platforms or when the updater handed off.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub fn finish_relaunch_on_quit() {
    #[cfg(target_os = "macos")]
    {
        if !MACOS_BUNDLE_RELAUNCH.swap(false, Ordering::AcqRel) {
            return;
        }
        let handled_by_updater =
            crate::updater::handoff_quit() || crate::updater::quit_install_handed_off();
        crate::updater::set_relaunch_on_quit(false);
        if handled_by_updater {
            return;
        }
        let Some(bundle) = current_macos_app_bundle() else {
            return;
        };
        spawn_macos_bundle_relaunch(&bundle);
    }
}

/// Records the latest persisted value of "Keep running in the background" for quit_last.
pub fn sync_keep_running(enabled: bool) {
    KEEP_SERVICE_RUNNING.store(enabled, Ordering::Release);
}

/// True only for a user quit — not a relaunch or an update handoff (endsApp, machine.ts:107).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub fn ends_app() -> bool {
    if EXIT_KIND.load(Ordering::Acquire) != ExitKind::Quit as u8 {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if matches!(rune::quit_reason(), Some(rune::QuitReason::Update | rune::QuitReason::SessionEnd))
        || crate::updater::installs_on_quit()
        || crate::updater::handoff_quit()
    {
        return false;
    }
    true
}

/// Whether quit_last should stop the local background service (background-service.ts:51-53).
#[cfg(not(target_arch = "wasm32"))]
pub fn should_stop_service_on_quit() -> bool {
    ends_app() && !KEEP_SERVICE_RUNNING.load(Ordering::Acquire)
}

#[derive(Default)]
struct NoticeSlot {
    state: State,
}

static NOTICE: Slot<NoticeSlot> = Slot::new();

fn sync_slot(s: &mut App) {
    let shown = s.settings.background_notice_shown;
    let slot = s.kernel.slots.get_mut(&NOTICE);
    if shown && slot.state == State::Pending {
        slot.state = State::Done;
    }
}

fn dispatch(s: &mut App, event: Event, tx: &mut Tx) -> bool {
    sync_slot(s);
    let tr = step(&mut s.kernel.slots.get_mut(&NOTICE).state, event);
    let (mut should_quit, mut should_open_settings) = (false, false);
    for cmd in tr.commands {
        match cmd {
            Command::Show => tx.instant(),
            Command::PersistShown => s.change_settings(|st| st.background_notice_shown = true),
            Command::Quit => should_quit = true,
            Command::OpenSettings => should_open_settings = true,
        }
    }
    if should_open_settings {
        tx.instant();
        let entry = crate::settings::search::index(s)
            .into_iter()
            .find(|e| e.target.as_deref() == Some("settings-keep-service-running"));
        match entry {
            Some(e) => crate::settings::search::reveal(s, &e, tx),
            None => s.open_settings_page(crate::settings::pages::Page::General, tx),
        }
    } else if should_quit {
        tx.quit();
    }
    tr.holds_quit
}

/// Called when the user initiates a quit (e.g. closing the last window on Windows/Linux).
/// Returns true when the quit must wait while the one-time first-quit notice is shown.
#[cfg(not(target_arch = "wasm32"))]
pub fn holds_quit(s: &mut App, tx: &mut Tx) -> bool {
    if crate::headless()
        || crate::flag("--launch-trace")
        || crate::flag("--fixture")
        || crate::demo::requested()
        || !crate::servers::sidecar::managed()
        || rune::quitting()
        || !ends_app()
    {
        return false;
    }
    let keep = s.settings.keep_service_running;
    sync_keep_running(keep);
    dispatch(s, Event::QuitRequested { keep_running: keep }, tx)
}

/// Syncs keep_service_running and marks the notice done on quit if the user already turned
/// off keeping the service running (e.g. macOS Cmd+Q before ever seeing the notice).
#[cfg(not(target_arch = "wasm32"))]
pub fn on_quit(s: &mut App) {
    let keep = s.settings.keep_service_running;
    sync_keep_running(keep);
    if !crate::servers::local_server_disabled() && !keep && !s.settings.background_notice_shown {
        s.change_settings(|st| st.background_notice_shown = true);
    }
}

/// True while the first-quit notice overlay is visible in this window.
pub fn is_open(s: &App) -> bool {
    s.kernel.slots.get(&NOTICE).state == State::Showing
}

fn choose(s: &mut App, choice: Choice, tx: &mut Tx) {
    tx.instant();
    let _ = dispatch(s, Event::DialogClosed { choice }, tx);
}

fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !is_open(s) {
        return false;
    }
    // Escape matches Electron cancelId: 0 (Quit) in background-notice.ts:41-42.
    let quits = matches!(ev.key, Key::Enter | Key::Escape);
    if quits {
        choose(s, Choice::Quit, tx);
    }
    quits
}

fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    if !is_open(s) {
        return Vec::new();
    }
    let title = t!("desktop.backgroundNotice.message");
    let k = &kit(p);
    let open_settings = widgets::button(t!("desktop.backgroundNotice.openSettings"), ButtonVariant::Neutral)
        .on_press(|s: &mut App, tx: &mut Tx| choose(s, Choice::Settings, tx))
        .build(k)
        .key("background-notice-settings");
    let quit = widgets::button(t!("desktop.backgroundNotice.quit"), ButtonVariant::Contrast)
        .on_press(|s: &mut App, tx: &mut Tx| choose(s, Choice::Quit, tx))
        .build(k)
        .key("background-notice-quit")
        .autofocus();
    let band = |el: El| el.w_full().padding(16.0).gap(8.0);
    let header = band(col().key("background-notice-header"))
        .child(text(title).font(TITLE).color(p.text).wrap().w_full())
        .child(text(t!("desktop.backgroundNotice.detail")).font(widgets::BODY).color(p.muted).wrap().w_full());
    let footer = band(row().key("background-notice-footer")).child(spacer()).child(open_settings).child(quit);
    let inner = col().w_full().clip_rounded(12.0).child(header).child(footer);
    let card = col()
        .key("background-notice-card")
        .role("dialog")
        .label(title)
        .radius(12.0)
        .fill(p.layer1)
        .elevate(p.overlay)
        .modal_tx(true, |s: &mut App, tx: &mut Tx| choose(s, Choice::Quit, tx))
        .child(inner);
    let card = sized(card, DialogSize::Normal, Fit::Content, dialog_window(cx, s.effective_zoom()));
    widgets::modal("background-notice", p, card, None)
}

/// Kernel feature registration for the first-quit background-service notice overlay.
pub struct BackgroundNoticeFeature;

impl Feature<App> for BackgroundNoticeFeature {
    fn id(&self) -> &'static str {
        "feature.background_notice"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&NOTICE);
        builder.register_overlay(
            OverlayRegistration::<App>::new(OVERLAY_ID)
                .with_render(crate::overlays::layer::ELEVATED_DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    view(s, p, cx)
                })
                .with_key(key)
                .with_dismiss(|s, tx| choose(s, Choice::Quit, tx)),
        );
    }
}

/// Shows the notice directly for --scene background-notice visual and interactive verification.
#[cfg(not(target_arch = "wasm32"))]
fn preview_notice(s: &mut App) {
    crate::open_scene(s);
    s.finish_stream();
    s.settings.keep_service_running = true;
    s.settings.background_notice_shown = false;
    s.kernel.slots.get_mut(&NOTICE).state = State::Pending;
    let _ = dispatch(s, Event::QuitRequested { keep_running: true }, &mut Tx::default());
}

#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("background-notice", preview_notice),
]);
