//! Desktop host adapter for `opencode-feature-find` (`features/find`).
//!
//! `FIND: Slot<Find>` stays registered eagerly (starting at `State::Closed`) because existing
//! callers across `apps/desktop` read it directly via `StateSlots::get` / `untracked` / `get_mut`
//! and query per-row highlights (`row_version`, `text_highlights`, `markdown_highlights`,
//! `row_hits`) without a split guard. Every interactive Find entrypoint, view (`bar`,
//! `preview_overlay`), polling loop, indexing/matching pipeline, and `impl FindHost for App` sit
//! behind `#[rune::split("find")]` in [`split`].

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod console_logs_split;
pub(crate) mod split;

use std::borrow::Cow;

pub use opencode_feature_find::State;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub use opencode_feature_find::typed;
use opencode_feature_find::{Find, FindHost, HighlightBatchCallback};
use opencode_kernel::{CommandEntry, EscapeLayer, Feature, KernelBuilder, Slot};
use opencode_kit::model::Transcript;
#[cfg(not(target_arch = "wasm32"))]
use rune::MenuItem;
use rune::{El, KeyEvent, Tx};
use session_view::disclosure::Disclosures;
use session_view::palette::Pal;

use crate::keymap::Bind;
use crate::pickers::PickerHost;
use crate::{App, Route};
use split::FIND_SPLIT;

pub(crate) static FIND: Slot<Find> = Slot::new();

fn timeline_visible(s: &App) -> bool {
    !s.narrow() || s.narrow_view() == crate::narrow::CONVERSATION
}

fn reveal_timeline(s: &mut App, session: &str, tx: &mut Tx) {
    if !s.narrow() {
        return;
    }
    if s.layout.narrow.tabs.is_open() {
        s.tabs_drawer(crate::narrow::TabsEvent::Changed { open: false }, tx);
    }
    if s.layout.narrow.more.is_open() {
        s.more_drawer(crate::narrow::MoreEvent::Close, tx);
    }
    if s.narrow_view() != crate::narrow::CONVERSATION {
        s.select_narrow_view(session, crate::narrow::CONVERSATION, tx);
    }
}

fn close_picker(s: &mut App) {
    PickerHost::close_picker(s, false);
}

impl FindHost for App {
    fn find(&self) -> &Find {
        self.kernel.slots.get(&FIND)
    }

    fn find_mut(&mut self) -> &mut Find {
        self.kernel.slots.get_mut(&FIND)
    }

    fn is_home(&self) -> bool {
        matches!(*self.route, Route::Home)
    }

    fn transcript(&self, session: &str) -> Option<&Transcript> {
        self.transcripts.get(session)
    }

    fn prepare_full_transcript(&mut self, session: &str) {
        self.unpack_all_cold(session);
    }

    fn transcript_version(&self, session: &str) -> u64 {
        self.own_transcript_version(session)
    }

    fn transcript_source_id(&self) -> u64 {
        session_view::TimelineHost::transcript_source_id(self)
    }

    fn session_revert(&self, session: &str) -> Option<&str> {
        self.session_untracked(session).and_then(opencode_kit::model::SessionInfo::revert)
    }

    fn is_session_stopped(&self, session: &str) -> bool {
        self.stops.has(session)
    }

    fn code_block_lang(&self, language: &str) -> bool {
        crate::plugin_host::surfaces::code_block_lang(self, language)
    }

    fn bubble_text<'a>(&self, id: &str, body: &'a str) -> Cow<'a, str> {
        App::bubble_text(self, id, body)
    }

    fn expanded(&self) -> &Disclosures {
        &self.timeline_fx.expanded
    }

    fn expanded_mut(&mut self) -> &mut Disclosures {
        &mut self.timeline_fx.expanded
    }

    fn fold_user_messages(&self) -> bool {
        self.settings.fold_user
    }

    fn user_markdown_enabled(&self) -> bool {
        self.diag.knobs.get(&session_view::knobs::USER_MARKDOWN) > 0.5
    }

    fn wrap_code_blocks(&self) -> bool {
        self.settings.wrap_code_blocks
    }

    fn find_previews_enabled(&self) -> bool {
        self.settings.find_previews()
    }

    fn composer_focused_mut(&mut self) -> &mut bool {
        crate::panels::blur_side_focus(self);
        &mut self.composer.focused
    }

    fn visible_timeline_rows(&self, session: &str) -> Vec<String> {
        self.timeline_fx.ends.recall.marks(session).visible()
    }

    fn with_visible_timeline_rows(&self, session: &str, visit: &mut dyn FnMut(&[String])) {
        self.timeline_fx.ends.recall.with_visible(session, visit);
    }

    fn surrounding_timeline_rows(&self, session: &str, accept: &dyn Fn(&str) -> bool) -> (Option<String>, Option<String>) {
        let marks = self.timeline_fx.ends.recall.marks(session);
        let Some((rows, shown)) = marks.drawn_rows() else { return (None, None) };
        let key = |i| rows.get(i).filter(|r| accept(&r.key)).map(|r| r.key.clone());
        ((0..shown.start).rev().find_map(key), (shown.end..rows.len()).find_map(key))
    }

    fn timeline_header_inset(&self, session: &str) -> f32 {
        self.timeline_fx.ends.recall.marks(session).header_inset()
    }

    fn timeline_view_drawn_rect(&self, session: &str) -> Option<[f32; 4]> {
        self.timeline_fx.ends.recall.marks(session).view_drawn_rect()
    }

    fn timeline_row_drawn_rect(&self, session: &str, row_key: &str) -> Option<[f32; 4]> {
        self.timeline_fx.ends.recall.marks(session).row_drawn_rect(row_key)
    }

    fn read_timeline_highlights(&mut self, session: &str, keys: Vec<String>, tx: &mut Tx, done: HighlightBatchCallback) -> bool {
        tx.read_highlights_after_layout(format!("scroll-{session}"), keys, move |app: &mut App, batch, tx| done(app, batch, tx));
        true
    }

    fn timeline_view_rect(&self) -> Option<[f32; 4]> {
        self.kernel.slots.untracked(&crate::message_nav::MESSAGE_NAV).view.get()
    }

    fn timeline_page_rect(&self) -> Option<[f32; 4]> {
        self.kernel.slots.untracked(&crate::message_nav::MESSAGE_NAV).page.get()
    }

    fn timeline_visible(&self) -> bool {
        timeline_visible(self)
    }

    fn reveal_timeline(&mut self, session: &str, tx: &mut Tx) {
        reveal_timeline(self, session, tx);
    }

    fn has_unloaded_older_messages(&self, session: &str) -> bool {
        !self.pages.first_read_done(session)
            || self.pages.more_above(session)
            || self.transcripts.get(session).is_some_and(Transcript::has_cold)
    }

    fn read_older_messages(&mut self, session: &str, tx: &mut Tx) {
        self.read_older(session, tx);
    }

    fn settings_open(&self) -> bool {
        App::settings_open(self)
    }

    fn session_opening(&self) -> bool {
        self.opening.is_some()
    }

    fn close_picker(&mut self) {
        close_picker(self);
    }

    fn focus_home_search(&mut self, tx: &mut Tx) {
        App::focus_home_search(self, tx);
    }

    fn handle_input_fallback_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        self.switcher_key(ev, tx) || self.shortcut(ev, tx)
    }

    fn view_runs(&self) -> u64 {
        App::view_runs(self)
    }
}

/// Renders the session header Find bar directly on native/unsplit web, or a compact loading/retry
/// bar on split web while a requested `find` chunk downloads.
pub fn bar(s: &App, p: &Pal) -> Option<El> {
    split::bar(s, p)
}

/// Global Find shortcuts (`Cmd/Ctrl+F`, `Cmd/Ctrl+G`, `Shift+Cmd/Ctrl+G`).
pub fn shortcut(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    split::shortcut(s, ev, tx)
}

/// Native Edit menu items (`Find…`, `Find Next`, `Find Previous`) routed through the split facade
/// so constructing the menu bar never pulls `opencode-feature-find` into `main.wasm`.
#[cfg(not(target_arch = "wasm32"))]
pub fn menu_items() -> Vec<MenuItem<App>> {
    let item = |title, id, key: Bind, f: fn(&mut App, &mut Tx)| {
        crate::menubar::keyed(MenuItem::new(title, f).id(id).menu("Edit").after("selectAll:"), key).keys_first()
    };
    vec![
        MenuItem::separator().menu("Edit").after("selectAll:"),
        item(opencode_i18n::t!("rune.menu.edit.find"), "Edit/Find", Bind::Find, split::open_from_menu),
        item(opencode_i18n::t!("rune.menu.edit.findNext"), "Edit/FindNext", Bind::FindNext, |s, tx| split::step(s, 1, tx)),
        item(opencode_i18n::t!("rune.menu.edit.findPrevious"), "Edit/FindPrevious", Bind::FindPrev, |s, tx| split::step(s, -1, tx)),
    ]
}

impl App {
    pub fn find_focused(&self) -> bool {
        split::is_input_focused(self)
    }

    pub fn open_find(&mut self, tx: &mut Tx) {
        split::open(self, tx);
    }

    pub fn open_find_at(&mut self, query: &str, message: &str, tx: &mut Tx) {
        split::open_at(self, query, message, tx);
    }

    pub fn close_find(&mut self, tx: &mut Tx) {
        split::close(self, tx);
    }

    pub fn step_find(&mut self, delta: i32, tx: &mut Tx) {
        split::step(self, delta, tx);
    }
}

/// Kernel feature registration for session timeline Find.
pub struct FindFeature;

impl Feature<App> for FindFeature {
    fn id(&self) -> &'static str {
        "feature.find"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&FIND_SPLIT);
        builder.register_slot(&FIND);
        builder.add_command(
            CommandEntry::<App>::from_key(
                "find",
                opencode_i18n::key!("rune.command.session.find"),
                crate::commands::order::FIND,
                |s, tx| s.open_find(tx),
            )
            .bind_id(Bind::Find.id())
            .when(|s| s.active_session_id().is_some()),
        );
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new("overlay.find_preview")
                .with_render(crate::overlays::layer::SURFACE_POPOVER, |s, cx| {
                    if s.window.is_settings()
                        || App::settings_open(s)
                        || !matches!(*s.route, Route::Session { .. })
                        || !timeline_visible(s)
                    {
                        return Vec::new();
                    }
                    split::preview_overlay(s, cx)
                })
                .above("overlay.add_menu"),
        );
        builder.register_escape_layer(
            EscapeLayer::<App>::new(
                "escape.find",
                crate::overlays::escape_band::PAGE_POPOVER,
                |s| {
                    split::is_open(s)
                        && matches!(*s.route, Route::Session { .. })
                        && timeline_visible(s)
                },
                split::dismiss_key,
            )
            .after("escape.todo"),
        );
        builder.add_setup("find.waker", |s, w| {
            rune::split::set_stale_build_waker(w.clone());
            split::set_waker(s, w);
        });
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        {
            builder.add_setup("console_logs.waker", console_logs_split::setup_waker);
            builder.add_setup("attachment_chips.waker", attachment_chips_split::setup_waker);
            builder.add_close("attachment_chips.close", attachment_chips_split::on_close);
            builder.add_setup("find.markdown_waker", |s, _| markdown_find_bridge::setup_waker(s));
            builder.add_close("find.markdown_close", |_| markdown_find_bridge::on_close());
        }
        // Scheduled outside `find.poll` because `find.poll` carries `SKIP_FIND_IDLE | SKIP_DRAG`
        // while `FIND` is still `State::Closed` during chunk download; `O(1)` untracked exit when idle.
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        builder.schedule(crate::tick::stage::INGEST_LOCAL, "find.split", |s, _, tx| split::poll_load(s, tx));
        // Known: `find::matches` reads and writes `expanded` and reads timeline projection.
        builder
            .schedule(crate::tick::stage::DERIVE_TIMELINE, "find.poll", |s, _, tx| split::poll_find(s, tx))
            .after("timeline.projection");
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod attachment_chips_split {
    use opencode_kernel::Slot;
    use rune::{Tx, WakeKey, Waker};
    use session_view::composer::attachments::split_bridge::{
        AttachmentChipsLoadState, has_deferred, has_request, install_split_hooks, register_host,
        reset_on_close, set_load_state, take_deferred, take_requests,
    };

    use crate::App;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookSplitDriver, HookSplitLocal, HookSplitSpec, StaleToast,
        invalidate_instant, reload_or_toast,
    };

    /// Unique even ASCII `WakeKey` (`b"att_chp0"`, LSB `0`).
    const WAKE_KEY: WakeKey = WakeKey::new(0x6174_745f_6368_7030);
    const SURFACE_NAME: &str = "attachments";

    static SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &SPLIT, local: &LOCAL, wake_key: WAKE_KEY, load: load_boxed, poll_fn: poll,
        register_host: || register_host(|| SPEC.wake(), |h| reload_or_toast(h, SURFACE_NAME)),
        has_request, take_requests,
        set_loading: || set_load_state(AttachmentChipsLoadState::Loading),
        set_failed: |stale| set_load_state(AttachmentChipsLoadState::Failed { stale }),
        on_close_discard: Some(reset_on_close),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME, stale_toast: StaleToast::Once,
            on_failed: Some(|_, tx, changed| { if changed && has_deferred() { invalidate_instant(tx); } }),
            on_retry_pending: Some(|_, tx| { if has_deferred() { invalidate_instant(tx); } }),
        },
    };

    fn install_hooks(_: &mut App, tx: &mut Tx) {
        install_split_hooks::<App>();
        set_load_state(AttachmentChipsLoadState::Ready);
        if take_deferred() { invalidate_instant(tx); }
        tx.instant();
    }

    mod loader {
        use super::install_hooks;
        use crate::surfaces::split::hook_driver::HookModule;
        #[rune::split("attachment_chips")]
        pub(super) async fn load_attachment_chips_module() -> HookModule { HookModule(install_hooks) }
    }

    fn load_boxed() -> HookFuture { Box::pin(loader::load_attachment_chips_module()) }
    fn poll(s: &mut App, tx: &mut Tx) -> bool { SPEC.poll(s, tx) }
    pub(super) fn setup_waker(s: &mut App, waker: Waker) { SPEC.setup_waker(s, waker); }
    pub(super) fn on_close(s: &mut App) { SPEC.on_close(s); }
}

/// Preloads the existing `find` split chunk on demand when rendered-Markdown file find runs before
/// timeline Find has loaded `rune_kit::markdown::find_with`.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod markdown_find_bridge {
    use std::cell::RefCell;

    use opencode_feature_files::markdown::split_bridge::{self, MarkdownFindFn};
    use rune::{Tx, Waker};

    use super::{FIND_SPLIT, split};
    use crate::App;
    use crate::surfaces::split::{LoadPhase, build_poll_waker};

    thread_local! {
        static WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) };
    }

    fn fire_wake() {
        let wake = WAKE.with(|cell| cell.borrow().clone());
        if let Some(wake) = wake { wake(); }
    }

    pub(super) fn setup_waker(s: &App) {
        if split_bridge::has_markdown_find() { return; }
        let wake = build_poll_waker(s, preload);
        WAKE.with(|cell| *cell.borrow_mut() = Some(wake));
        split_bridge::register_find_wake(fire_wake);
        if split_bridge::has_find_request() { fire_wake(); }
    }

    pub(super) fn on_close() {
        WAKE.with(|cell| *cell.borrow_mut() = None);
        split_bridge::reset_find_on_close();
    }

    pub(super) fn on_ready(s: &mut App, find_md: MarkdownFindFn, tx: &mut Tx) {
        WAKE.with(|cell| *cell.borrow_mut() = None);
        if !split_bridge::install_markdown_find(find_md) { return; }
        let shown = s
            .kernel
            .slots
            .try_untracked(&crate::files::FILES)
            .and_then(split_bridge::shown_file);
        if let Some((sid, path)) = shown && s.sync_rendered_find(&sid, &path, tx) {
            tx.instant();
        }
    }

    pub(super) fn on_failed(stale: bool) {
        split_bridge::mark_find_failed(stale);
    }

    fn preload(s: &mut App, tx: &mut Tx) -> bool {
        if !split_bridge::has_find_request() || split_bridge::has_markdown_find() {
            return false;
        }
        if let Some(module) = split::ready_module(s) {
            on_ready(s, module.markdown_find, tx);
            return true;
        }
        let phase = s.kernel.slots.try_untracked(&FIND_SPLIT).map(|st| st.phase);
        match phase {
            None | Some(LoadPhase::Idle | LoadPhase::Failed { stale: false }) => split::preload(s, tx),
            Some(LoadPhase::Requested { .. } | LoadPhase::Initialized) => {}
            Some(LoadPhase::Failed { stale: true }) => split_bridge::mark_find_failed(true),
        }
        false
    }
}
