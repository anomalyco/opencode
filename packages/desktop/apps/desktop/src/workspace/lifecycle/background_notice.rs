//! First-quit notice that the OpenCode background service keeps running, plus the quit-policy
//! check that stops the local service when "Keep running in the background" is turned off
//! (packages/desktop/src/main/lifecycle/background-notice-machine.ts, background-notice.ts,
//! packages/desktop/src/main/service/keep-running.ts, lifecycle/machine.ts:107, opencode#66499).

#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

#[cfg(not(target_arch = "wasm32"))]
use opencode_i18n::t;
use opencode_kernel::{Feature, KernelBuilder};
#[cfg(not(target_arch = "wasm32"))]
use opencode_kernel::{OverlayRegistration, Slot};
#[cfg(not(target_arch = "wasm32"))]
use opencode_ui::palette::{Elevate as _, Pal, kit};
#[cfg(not(target_arch = "wasm32"))]
use opencode_ui::widgets::{self, DialogSize, Fit, dialog_window, sized};
#[cfg(not(target_arch = "wasm32"))]
use rune::{Cx, El, Key, KeyEvent, TextStyle, Tx, col, row, spacer, text};
#[cfg(not(target_arch = "wasm32"))]
use rune_kit::ButtonVariant;

use crate::App;

/// Overlay stack identifier for the first-quit background-service notice.
#[cfg(not(target_arch = "wasm32"))]
pub const OVERLAY_ID: &str = "dialog.background_notice";

/// dialog-title: 15 on 20 at 530, -0.13 tracking.
#[cfg(not(target_arch = "wasm32"))]
const TITLE: TextStyle = TextStyle::new(15.0, 530.0).lh(20.0).tracking(-0.13);

/// Explicit state machine matching packages/desktop/src/main/lifecycle/background-notice-machine.ts:
/// Pending until shown, Showing while its dialog is open, Done once answered or skipped
/// because the user already disabled keeping the service running.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Pending,
    Showing,
    Done,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Quit,
    Settings,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A quit the user started; keep_running is the setting as it stands.
    QuitRequested { keep_running: bool },
    /// The notice closed with the user choice.
    DialogClosed { choice: Choice },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Show,
    PersistShown,
    Quit,
    OpenSettings,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transition {
    /// True when the quit that raised the event waits; the app quits again via Command::Quit.
    pub holds_quit: bool,
    pub commands: Vec<Command>,
}

/// Pure transition function (background-notice-machine.ts:24-46).
#[cfg(not(target_arch = "wasm32"))]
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
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
enum ExitKind {
    #[default]
    Quit = 0,
    Relaunch = 1,
}

#[cfg(not(target_arch = "wasm32"))]
static EXIT_KIND: AtomicU8 = AtomicU8::new(ExitKind::Quit as u8);
#[cfg(not(target_arch = "wasm32"))]
static KEEP_SERVICE_RUNNING: AtomicBool = AtomicBool::new(true);
/// Set by the tray's quit action so it stops the managed local service even when the user left
/// "Keep running in the background" enabled.
#[cfg(not(target_arch = "wasm32"))]
static STOP_SERVICE_ON_QUIT: AtomicBool = AtomicBool::new(false);

/// Records that the upcoming exit is a relaunch (App/Restart, updater restart, trace relaunch).
#[cfg(not(target_arch = "wasm32"))]
pub fn mark_relaunch() {
    EXIT_KIND.store(ExitKind::Relaunch as u8, Ordering::Release);
}

/// Marks the upcoming exit as a relaunch and restarts the app.
///
/// When a verified update is staged to install passively on quit, quits cleanly so the updater
/// installs and relaunches (or falls back to `rune::spawn_relaunch` in `finish_quit`).
#[cfg(not(target_arch = "wasm32"))]
pub fn relaunch(tx: &mut Tx) {
    mark_relaunch();
    if crate::updater::arm_relaunch_on_quit() {
        #[cfg(target_os = "macos")]
        rune::fast_exit_hide_after_last(true);
        tx.quit();
        return;
    }
    tx.relaunch();
}

/// Records the latest persisted value of "Keep running in the background" for quit_last.
#[cfg(not(target_arch = "wasm32"))]
pub fn sync_keep_running(enabled: bool) {
    KEEP_SERVICE_RUNNING.store(enabled, Ordering::Release);
}

/// No-op on `wasm32`, where no local background service is managed on quit.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn sync_keep_running(_enabled: bool) {}

/// True only for a user quit — not a relaunch or an update handoff (endsApp, machine.ts:107).
#[cfg(not(target_arch = "wasm32"))]
pub fn ends_app() -> bool {
    if EXIT_KIND.load(Ordering::Acquire) != ExitKind::Quit as u8 {
        return false;
    }
    if matches!(rune::quit_reason(), Some(rune::QuitReason::Update | rune::QuitReason::SessionEnd))
        || crate::updater::installs_on_quit()
        || crate::updater::handoff_quit()
    {
        return false;
    }
    true
}

/// Makes the upcoming quit stop the managed local background service regardless of the
/// "Keep running in the background" setting (the tray's quit action).
#[cfg(not(target_arch = "wasm32"))]
pub fn stop_service_on_quit() {
    STOP_SERVICE_ON_QUIT.store(true, Ordering::Release);
}

/// Whether quit_last should stop the local background service (background-service.ts:51-53).
#[cfg(not(target_arch = "wasm32"))]
pub fn should_stop_service_on_quit() -> bool {
    ends_app()
        && (STOP_SERVICE_ON_QUIT.load(Ordering::Acquire) || !KEEP_SERVICE_RUNNING.load(Ordering::Acquire))
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct NoticeSlot {
    state: State,
}

#[cfg(not(target_arch = "wasm32"))]
static NOTICE: Slot<NoticeSlot> = Slot::new();

#[cfg(not(target_arch = "wasm32"))]
fn sync_slot(s: &mut App) {
    let shown = s.settings.background_notice_shown;
    let slot = s.kernel.slots.get_mut(&NOTICE);
    if shown && slot.state == State::Pending {
        slot.state = State::Done;
    }
}

#[cfg(not(target_arch = "wasm32"))]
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
            Some(e) => crate::settings::reveal_setting(s, e, tx),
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
#[cfg(not(target_arch = "wasm32"))]
pub fn is_open(s: &App) -> bool {
    s.kernel.slots.get(&NOTICE).state == State::Showing
}

/// Always `false` on `wasm32`, where the first-quit notice can never open.
#[cfg(target_arch = "wasm32")]
#[inline]
pub fn is_open(_s: &App) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
fn choose(s: &mut App, choice: Choice, tx: &mut Tx) {
    tx.instant();
    let _ = dispatch(s, Event::DialogClosed { choice }, tx);
}

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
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

    #[cfg(not(target_arch = "wasm32"))]
    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&NOTICE);
        builder.register_overlay(
            OverlayRegistration::<App>::new(OVERLAY_ID)
                .with_is_open(is_open)
                .with_render(crate::overlays::layer::ELEVATED_DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    view(s, p, cx)
                })
                .with_key(key)
                .with_dismiss(|s, tx| choose(s, Choice::Quit, tx)),
        );
    }

    #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
    #[inline]
    fn register(&self, _builder: &mut KernelBuilder<App>) {
        crate::session::pages::cold_pack::install_eager();
    }

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    #[inline]
    fn register(&self, builder: &mut KernelBuilder<App>) {
        // Hosted here because `BackgroundNoticeFeature` is registered unconditionally on `wasm32`
        // in `kernel.rs` with no per-frame poll system or `on_close` hook.
        crate::session::pages::cold_pack::split::register(builder);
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
