//! Pending action payloads, origin validation, replay helpers, and loading/failure popover
//! chrome for the split `wasm32` `composer_input` chunk.

#![deny(unsafe_code)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use opencode_i18n::t;
use opencode_kernel::SlashComplete;
use opencode_ui::palette::Elevate;
use rune::lazy::{LazyError, LazyView};
use rune::split::SplitError;
use rune::{
    Cx, El, FileHandle, KeyEvent, MarkRange, PointerPress, Tracked, Transition, Tx, Waker, col, el,
    row, text,
};
use rune_kit::ButtonVariant;
use session_view::palette::Pal;

use super::ComposerInputSplit;
use super::lazy::{dismiss_overlay, retry_popover};
use super::vtable::ComposerInputModule;
use crate::palette::kit;
use crate::send::{PromptOrigin, SubmitMode};
use crate::slash::{CommandRead, SlashHost, parse_slash};
use crate::submit::ComposerStamp;
use crate::suggestions::{SUGGEST, mention_trigger};
use crate::surfaces::split::{ActionOrigin, reload_browser_page, skeleton_bar, toast_load_failure};
use crate::{App, Route, Source, widgets};

pub(super) const SURFACE_NAME: &str = "Composer";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PopoverSlot {
    Slash,
    History,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum InputTrigger {
    Slash,
    Context,
    Directory,
}

/// Captures [`ActionOrigin`] alongside the active draft's folder (`Route::Draft` only), because
/// `App::set_draft_dir` updates the target project directory without changing `Route` or `nav`.
#[derive(Clone)]
pub(super) struct ComposerOrigin {
    origin: ActionOrigin,
    draft_dir: Option<String>,
}

impl ComposerOrigin {
    pub(super) fn capture(s: &mut App) -> Self {
        s.sync_history();
        let origin = ActionOrigin::capture(s);
        let draft_dir = {
            let _paused = rune::tracked::Paused::new();
            matches!(&*s.route, Route::Draft(_)).then(|| s.draft_dir().to_owned())
        };
        Self { origin, draft_dir }
    }

    pub(super) fn is_valid(&self, s: &App, tracked: bool) -> bool {
        let check = || {
            self.origin.token_alive()
                && self.origin.matches_foreground(s)
                && source_matches_origin(s, &self.origin)
                && draft_dir_matches(s, self.draft_dir.as_deref())
                && composer_visible(s, tracked)
        };
        if tracked { check() } else { let _paused = rune::tracked::Paused::new(); check() }
    }
}

pub(super) enum PendingAttach {
    AttachPath { path: PathBuf, origin: Box<ComposerOrigin> },
    AttachHandles { handles: Vec<FileHandle>, origin: Box<ComposerOrigin> },
    PickedHandles { handles: Vec<FileHandle>, origin: Box<ComposerOrigin> },
    UploadClipboard { name: String, mime: String, bytes: Vec<u8>, origin: Box<ComposerOrigin> },
    StageIncompatibleAudio { origin: Box<ComposerOrigin> },
}

impl PendingAttach {
    fn origin(&self) -> &ComposerOrigin {
        match self {
            Self::AttachPath { origin, .. }
            | Self::AttachHandles { origin, .. }
            | Self::PickedHandles { origin, .. }
            | Self::UploadClipboard { origin, .. }
            | Self::StageIncompatibleAudio { origin, .. } => origin,
        }
    }

    pub(super) fn is_valid(&self, s: &App) -> bool {
        let _paused = rune::tracked::Paused::new();
        if !self.origin().is_valid(s, false) {
            return false;
        }
        match self {
            Self::UploadClipboard { .. } => s.live() && crate::dropzone::accepts_attachments(s),
            Self::StageIncompatibleAudio { .. } => !shell_mode(s, false) && has_incompatible_inline_audio(s),
            Self::AttachPath { .. } | Self::AttachHandles { .. } | Self::PickedHandles { .. } => {
                crate::dropzone::accepts_attachments(s)
            }
        }
    }
}

pub(super) enum PendingSuggest {
    Input { origin: Box<ComposerOrigin>, trigger: InputTrigger },
    OpenCommands { origin: Box<ComposerOrigin> },
    OpenContext { origin: Box<ComposerOrigin> },
    HistoryKey { origin: Box<ComposerOrigin>, event: Box<KeyEvent>, popover: bool },
}

impl PendingSuggest {
    fn origin(&self) -> &ComposerOrigin {
        match self {
            Self::Input { origin, .. }
            | Self::OpenCommands { origin }
            | Self::OpenContext { origin }
            | Self::HistoryKey { origin, .. } => origin,
        }
    }

    pub(super) fn into_origin(self) -> Box<ComposerOrigin> {
        match self {
            Self::Input { origin, .. }
            | Self::OpenCommands { origin }
            | Self::OpenContext { origin }
            | Self::HistoryKey { origin, .. } => origin,
        }
    }

    pub(super) fn popover_slot(&self) -> Option<PopoverSlot> {
        match self {
            Self::Input { trigger: InputTrigger::Slash, .. } | Self::OpenCommands { .. } => Some(PopoverSlot::Slash),
            Self::HistoryKey { popover: true, .. } => Some(PopoverSlot::History),
            Self::Input { trigger: InputTrigger::Context | InputTrigger::Directory, .. }
            | Self::OpenContext { .. }
            | Self::HistoryKey { popover: false, .. } => None,
        }
    }

    pub(super) fn is_input(&self) -> bool {
        matches!(self, Self::Input { .. })
    }

    pub(super) fn is_valid(&self, s: &App, tracked: bool) -> bool {
        if !self.origin().is_valid(s, tracked) {
            return false;
        }
        match self {
            Self::Input { trigger, .. } => {
                suggest_open(s, tracked) || detect_input_trigger(s, tracked) == Some(*trigger)
            }
            Self::OpenCommands { .. } | Self::OpenContext { .. } => !shell_mode(s, tracked),
            Self::HistoryKey { popover, .. } => {
                let composer = if tracked { &*s.composer } else { Tracked::untracked(&s.composer) };
                composer.focused && (!*popover || composer.text.is_empty())
            }
        }
    }
}

pub(super) struct StalePopover {
    pub(super) origin: Box<ComposerOrigin>,
    pub(super) slot: PopoverSlot,
    pub(super) from_input: bool,
}

impl StalePopover {
    pub(super) fn is_valid(&self, s: &App, tracked: bool) -> bool {
        if !self.origin.is_valid(s, tracked) {
            return false;
        }
        match self.slot {
            PopoverSlot::Slash if self.from_input => {
                detect_input_trigger(s, tracked) == Some(InputTrigger::Slash)
            }
            PopoverSlot::Slash => !shell_mode(s, tracked),
            PopoverSlot::History => {
                let composer = if tracked { &*s.composer } else { Tracked::untracked(&s.composer) };
                composer.focused && composer.text.is_empty()
            }
        }
    }
}

enum SlashKind {
    Submit { wire_text: String, mode: SubmitMode },
    Pick { id: String, name: String, menu: bool },
}

pub(super) struct PendingSlash {
    origin: Box<ComposerOrigin>,
    stamp: ComposerStamp,
    composer_text: String,
    marks: Vec<MarkRange>,
    kind: SlashKind,
}

impl PendingSlash {
    fn capture(s: &mut App, kind: SlashKind) -> Self {
        let origin = Box::new(ComposerOrigin::capture(s));
        let stamp = {
            let _paused = rune::tracked::Paused::new();
            ComposerStamp::of(s)
        };
        let composer = Tracked::untracked(&s.composer);
        Self {
            origin,
            stamp,
            composer_text: composer.text.clone(),
            marks: composer.marks().to_vec(),
            kind,
        }
    }

    pub(super) fn capture_submit(s: &mut App, wire_text: String, mode: SubmitMode) -> Self {
        Self::capture(s, SlashKind::Submit { wire_text, mode })
    }

    pub(super) fn capture_pick(s: &mut App, id: String, name: String, menu: bool) -> Self {
        Self::capture(s, SlashKind::Pick { id, name, menu })
    }

    fn command_name(&self) -> Option<&str> {
        match &self.kind {
            SlashKind::Submit { wire_text, .. } => parse_slash(wire_text.trim()).map(|(name, _)| name),
            SlashKind::Pick { name, .. } => Some(name.as_str()),
        }
    }

    pub(super) fn is_valid(&self, s: &App) -> bool {
        if !self.origin.is_valid(s, false) || shell_mode(s, false) {
            return false;
        }
        let stamp_ok = {
            let _paused = rune::tracked::Paused::new();
            ComposerStamp::of(s) == self.stamp
        };
        if !stamp_ok {
            return false;
        }
        let composer = Tracked::untracked(&s.composer);
        composer.text == self.composer_text && composer.marks() == self.marks.as_slice()
    }
}

#[derive(Default)]
pub(super) struct WakeGate {
    next_gen: AtomicU64,
    armed_gen: AtomicU64,
    bits: AtomicU64,
    failed: AtomicBool,
}

impl WakeGate {
    fn arm(&self, bits: u64, now_past_due: bool) -> Option<u64> {
        let same = self.bits.load(Ordering::Acquire) == bits;
        if same
            && (self.armed_gen.load(Ordering::Acquire) != 0
                || (self.failed.load(Ordering::Acquire) && !now_past_due))
        {
            return None;
        }
        let mut id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if id == 0 {
            id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        }
        self.bits.store(bits, Ordering::Release);
        self.failed.store(false, Ordering::Release);
        self.armed_gen.store(id, Ordering::Release);
        Some(id)
    }

    fn mark_failed(&self, id: u64) {
        if self.take_fired(id) {
            self.failed.store(true, Ordering::Release);
        }
    }

    pub(super) fn disarm(&self) {
        self.armed_gen.store(0, Ordering::Release);
        self.failed.store(false, Ordering::Release);
    }

    fn take_fired(&self, id: u64) -> bool {
        self.armed_gen.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

pub(super) fn arm_wake_timer(gate: &Arc<WakeGate>, schedule: Waker, due: f64, now: f64) {
    let Some(window) = web_sys::window() else { return };
    let Some(id) = gate.arm(due.to_bits(), now >= due) else { return };
    let gate = Arc::clone(gate);
    let delay_ms = ((due - now).max(0.0) * 1000.0).ceil().clamp(1.0, 300_000.0);
    let mut scheduled = false;
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Ok(val) = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("setTimeout"))
            && let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(val)
            && func.call2(&window, &resolve, &wasm_bindgen::JsValue::from_f64(delay_ms)).is_ok()
        {
            scheduled = true;
            return;
        }
        drop(resolve.call0(&wasm_bindgen::JsValue::UNDEFINED));
    });
    if !scheduled {
        gate.mark_failed(id);
        return;
    }
    wasm_bindgen_futures::spawn_local(async move {
        drop(wasm_bindgen_futures::JsFuture::from(promise).await);
        if gate.take_fired(id) {
            schedule();
        }
    });
}

pub(super) fn shell_mode(s: &App, tracked: bool) -> bool {
    if tracked {
        s.kernel.slots.get(&crate::add_menu::ADD_MENU).shell()
    } else {
        s.kernel.slots.try_untracked(&crate::add_menu::ADD_MENU).is_some_and(|am| am.shell())
    }
}

fn suggest_open(s: &App, tracked: bool) -> bool {
    if tracked {
        s.kernel.slots.get(&SUGGEST).state.is_open()
    } else {
        s.kernel.slots.try_untracked(&SUGGEST).is_some_and(|sg| sg.state.is_open())
    }
}

fn source_matches_origin(s: &App, origin: &ActionOrigin) -> bool {
    matches!(&*s.source, Source::Live { .. }) == origin.server.is_some()
        && origin.server.as_ref().is_none_or(|k| {
            crate::servers::runtime::same_peer_key(k, crate::servers::runtime::active(s))
        })
}

pub(super) fn composer_visible(s: &App, tracked: bool) -> bool {
    let check = || {
        !s.window.is_settings()
            && !s.settings_open()
            && s.composer_mounted()
            && !s.dock_shown()
            && !crate::location_missing::replaces_composer(s)
            && match &*s.route {
                Route::Session { id, .. } => {
                    (!s.narrow() || s.narrow_view() == crate::narrow::CONVERSATION)
                        && s.displayed_session(id) == Some(id.as_str())
                }
                Route::Draft(_) => true,
                Route::Home | Route::Automations => false,
            }
    };
    if tracked { check() } else { let _paused = rune::tracked::Paused::new(); check() }
}

fn draft_dir_matches(s: &App, expected: Option<&str>) -> bool {
    matches!(&*s.route, Route::Draft(_)).then(|| s.draft_dir()) == expected
}

pub(super) fn has_incompatible_inline_audio(s: &App) -> bool {
    let has_audio = s
        .composer_ext
        .attach
        .files
        .iter()
        .any(|f| f.mime.starts_with("audio/") && f.media.is_none() && !f.bytes.is_empty());
    has_audio && s.live() && !s.attachment_input().audio
}

pub(super) fn detect_input_trigger(s: &App, tracked: bool) -> Option<InputTrigger> {
    let composer = if tracked { &*s.composer } else { Tracked::untracked(&s.composer) };
    let text = &composer.text;
    let caret = text.floor_char_boundary(composer.range().1.min(text.len()));
    let before = &text[..caret];
    if before.contains('@')
        && mention_trigger(before, false)
            .is_some_and(|(at, _)| !composer.pills().any(|(r, _)| r.start <= at && at < r.end))
    {
        return Some(InputTrigger::Context);
    }
    let rest = text.strip_prefix('/')?;
    match rest.find(char::is_whitespace) {
        None => Some(InputTrigger::Slash),
        Some(space) => {
            let name = &rest[..space];
            let check = || {
                s.kernel.commands.iter().any(|c| {
                    c.complete == Some(SlashComplete::Directory) && c.slash == Some(name) && c.is_enabled(s)
                })
            };
            let is_dir = if tracked { check() } else { let _paused = rune::tracked::Paused::new(); check() };
            is_dir.then_some(InputTrigger::Directory)
        }
    }
}

pub(super) fn replay_attach(s: &mut App, m: ComposerInputModule, item: PendingAttach, tx: &mut Tx) -> bool {
    if !item.is_valid(s) {
        return false;
    }
    match item {
        PendingAttach::AttachPath { path, .. } => (m.attach_path)(s, &path),
        PendingAttach::AttachHandles { handles, .. } => (m.attach_handles)(s, handles),
        PendingAttach::PickedHandles { handles, .. } => (m.handle_picked_file_handles)(s, Ok(Some(handles)), tx),
        PendingAttach::UploadClipboard { name, mime, bytes, .. } => (m.upload_clipboard)(s, name, &mime, bytes),
        PendingAttach::StageIncompatibleAudio { .. } => { let _staged = (m.stage_incompatible_audio)(s); }
    }
    true
}

pub(super) fn replay_suggest(s: &mut App, m: ComposerInputModule, item: PendingSuggest, tx: &mut Tx) -> bool {
    if !item.is_valid(s, false) {
        return false;
    }
    match item {
        PendingSuggest::Input { .. } => (m.suggest_input)(s, tx),
        PendingSuggest::OpenCommands { .. } => (m.open_commands)(s, tx),
        PendingSuggest::OpenContext { .. } => (m.open_context)(s, tx),
        PendingSuggest::HistoryKey { event, .. } => { let _handled = (m.history_key)(s, &event, tx); }
    }
    true
}

#[derive(Clone, Copy)]
pub(super) enum CatalogState {
    Loaded { is_server: bool },
    Pending,
    Failed,
}

/// True when a connected live composer can fetch `GET /api/command` (including empty-directory
/// drafts, where `location_query(None)` queries the server's default location). Returns `false`
/// for fixtures and disconnected/unconfigured sessions (`requests: None`) so sends never deadlock.
pub(super) fn can_fetch_catalog(s: &App) -> bool {
    let _paused = rune::tracked::Paused::new();
    s.has_composer() && matches!(&*s.source, Source::Live { requests: Some(_), .. })
}

pub(super) fn catalog_state_for(s: &App, name: Option<&str>) -> CatalogState {
    let srv = crate::servers::runtime::active(s);
    let dir = s.composer_directory();
    let slash = SlashHost::slash(s);
    match slash.command_read(srv, &dir) {
        CommandRead::Loaded(commands) => CatalogState::Loaded {
            is_server: name.is_some_and(|n| commands.iter().any(|c| c.name == n)),
        },
        CommandRead::Pending if slash.has_pending_fetch() => CatalogState::Pending,
        CommandRead::Pending | CommandRead::Failed => CatalogState::Failed,
    }
}

fn finish_builtin_slash(s: &mut App, trimmed: &str, typed: bool, tx: &mut Tx) {
    let has_args = trimmed.contains(char::is_whitespace);
    let is_local = matches!(trimmed.split_whitespace().next(), Some("/cd" | "/secret"));
    if has_args && !is_local && s.composer.text.is_empty() {
        if session_view::TimelineHost::smooth_timeline(s)
            && !session_view::TimelineHost::reduced_motion(s)
        {
            tx.animated();
            tx.motion(opencode_ui::roll::SLIDE);
            tx.follow_edge();
        } else {
            tx.instant();
        }
    }
    if s.narrow() && typed && s.composer.text.is_empty() {
        s.composer.focused = false;
    }
}

pub(super) fn try_dispatch_slash(
    s: &mut App,
    m: ComposerInputModule,
    slash: PendingSlash,
    tx: &mut Tx,
) -> (bool, Option<PendingSlash>) {
    if !slash.is_valid(s) {
        return (false, None);
    }
    let is_server = if can_fetch_catalog(s) {
        match catalog_state_for(s, slash.command_name()) {
            CatalogState::Pending => return (false, Some(slash)),
            CatalogState::Failed => {
                crate::status_toast::fail(s, t!("rune.send.failed"), t!("common.requestFailed"));
                return (true, None);
            }
            CatalogState::Loaded { is_server } => is_server,
        }
    } else {
        false
    };
    match slash.kind {
        SlashKind::Submit { wire_text, mode } => {
            if is_server {
                s.submit_mode_from(mode, PromptOrigin::Deferred, tx);
                return (true, None);
            }
            let mut ran = false;
            s.record_sent(|app| {
                ran = (m.run_slash)(app, &wire_text, tx);
            });
            if ran {
                finish_builtin_slash(s, wire_text.trim(), !slash.composer_text.is_empty(), tx);
            } else {
                s.submit_mode_from(mode, PromptOrigin::Deferred, tx);
            }
        }
        SlashKind::Pick { id, name, menu } => {
            let target = if is_server { name.as_str() } else { id.as_str() };
            (m.pick_command)(s, target, menu, tx);
        }
    }
    (true, None)
}

fn dismiss_scrim(key: &'static str) -> El {
    el().key(key).a11y_hidden().absolute(0.0, 0.0).w_full().h_full()
        .focusable(false).press_focuses_below().hover_passes_below().transition(Transition::none())
        .on_background_press(|s: &mut App, tx: &mut Tx| { tx.instant(); dismiss_overlay(s, tx); })
        .on_secondary_press(|s: &mut App, _: PointerPress, tx: &mut Tx| { tx.instant(); dismiss_overlay(s, tx); })
}

fn skeleton(p: &Pal, key: &'static str) -> El {
    col().key(key).w_full().padding(10.0).gap(8.0)
        .child(skeleton_bar(p, 140.0, 12.0, 0.75))
        .child(skeleton_bar(p, 200.0, 10.0, 0.45))
        .child(skeleton_bar(p, 160.0, 10.0, 0.35))
}

fn failed(p: &Pal, err: &LazyError<SplitError>, slot: PopoverSlot) -> El {
    let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
    let (label, fail_key, reload_key, retry_key, close_key) = match slot {
        PopoverSlot::Slash => (
            "commands", "slash-split-failed", "slash-split-reload", "slash-split-retry", "slash-split-close",
        ),
        PopoverSlot::History => (
            "prompt history", "history-split-failed", "history-split-reload", "history-split-retry", "history-split-close",
        ),
    };
    let title = if stale { "A new version is available".to_owned() } else { format!("Couldn't load {label}") };
    let detail = if stale {
        format!("Reload the page to open {label} with the latest build.")
    } else if matches!(err, LazyError::TimedOut) {
        "Loading timed out. Check your connection and try again.".to_owned()
    } else {
        "Check your connection and try again.".to_owned()
    };
    let k = &kit(p);
    let primary = if stale {
        widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| {
                tx.instant();
                if !reload_browser_page() { toast_load_failure(s, SURFACE_NAME, true); }
            })
            .build(k).key(reload_key)
    } else {
        widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); retry_popover(s, tx); })
            .build(k).key(retry_key)
    };
    let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
        .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); dismiss_overlay(s, tx); })
        .build(k).key(close_key);
    col().key(fail_key).w_full().padding(12.0).gap(8.0)
        .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).pt(2.0).child(primary).child(close))
}

pub(super) fn render_popover(split: &ComposerInputSplit, p: &Pal, cx: &Cx<App>, slot: PopoverSlot) -> Vec<El> {
    let (title, region_key, skel_key, frame_key, scrim_key) = match slot {
        PopoverSlot::Slash => (
            t!("ui.promptInput.commands"), "slash-split-region", "slash-split-skeleton", "commands", "slash-split-dismiss",
        ),
        PopoverSlot::History => (
            t!("ui.promptInput.history"), "history-split-region", "history-split-skeleton", "history-split", "history-split-dismiss",
        ),
    };
    let width = cx
        .layout_with("composer", |r| if r[2].is_finite() && r[2] > 0.0 { r[2].round().to_bits() } else { 0 })
        .map_or(0.0, f32::from_bits);
    let body = LazyView::new(&split.slot)
        .region(region_key, title).region_role("group")
        .placeholder(|| skeleton(p, skel_key))
        .failed(|err| failed(p, err, slot))
        .ready(|_| skeleton(p, skel_key))
        .finish().w_full();
    let frame = col()
        .elevate(p.raised).key(frame_key).radius(10.0).fill(opencode_ui::style::composer_fill(p))
        .role("listbox").label(title).above("composer", 8.0)
        .w(if width > 0.0 { width } else { 280.0 }).clip_soft(0.0).transition(Transition::none())
        .preserve_focus_on_press(true).on_press(|_: &mut App| {}).child(body);
    vec![dismiss_scrim(scrim_key), frame]
}
