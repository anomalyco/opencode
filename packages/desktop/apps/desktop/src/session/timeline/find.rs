//! Desktop host adapter for `opencode-feature-find` (`features/find`).

pub use opencode_feature_find::*;

use std::borrow::Cow;

use opencode_kernel::{CommandEntry, EscapeLayer, Feature, KernelBuilder, Slot};
use opencode_kit::model::Transcript;
use rune::{KeyEvent, Tx};
use session_view::disclosure::Disclosures;

use crate::keymap::Bind;
use crate::pickers::PickerHost;
use crate::{App, Route};

pub(crate) static FIND: Slot<Find> = Slot::new();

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
        !self.narrow() || self.narrow_view() == crate::narrow::CONVERSATION
    }

    fn reveal_timeline(&mut self, session: &str, tx: &mut Tx) {
        if !self.narrow() {
            return;
        }
        if self.layout.narrow.tabs.is_open() {
            self.tabs_drawer(crate::narrow::TabsEvent::Changed { open: false }, tx);
        }
        if self.layout.narrow.more.is_open() {
            self.more_drawer(crate::narrow::MoreEvent::Close, tx);
        }
        if self.narrow_view() != crate::narrow::CONVERSATION {
            self.select_narrow_view(session, crate::narrow::CONVERSATION, tx);
        }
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
        PickerHost::close_picker(self, false);
    }

    fn focus_home_search(&mut self, tx: &mut Tx) {
        App::focus_home_search(self, tx);
    }

    fn handle_input_fallback_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        self.switcher_key(ev, tx) || self.shortcut(ev, tx)
    }
}

impl App {
    pub fn find_focused(&self) -> bool {
        is_focused(self)
    }

    pub fn open_find(&mut self, tx: &mut Tx) {
        open(self, tx);
    }

    pub fn open_find_at(&mut self, query: &str, message: &str, tx: &mut Tx) {
        open_at(self, query, message, tx);
    }

    pub fn close_find(&mut self, tx: &mut Tx) {
        close(self, tx);
    }

    pub fn step_find(&mut self, delta: i32, tx: &mut Tx) {
        step(self, delta, tx);
    }
}

/// Kernel feature registration for session timeline Find.
pub struct FindFeature;

impl Feature<App> for FindFeature {
    fn id(&self) -> &'static str {
        "feature.find"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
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
                        || s.settings_open()
                        || !matches!(*s.route, Route::Session { .. })
                        || !FindHost::timeline_visible(s)
                    {
                        return Vec::new();
                    }
                    let p = &crate::palette::pal(s.dark(cx));
                    preview_overlay(s, p).into_iter().collect()
                })
                .above("overlay.add_menu"),
        );
        builder.register_escape_layer(
            EscapeLayer::<App>::new(
                "escape.find",
                crate::overlays::escape_band::PAGE_POPOVER,
                |s| {
                    s.kernel.slots.get(&FIND).is_open()
                        && matches!(*s.route, Route::Session { .. })
                        && (!s.narrow() || s.narrow_view() == crate::narrow::CONVERSATION)
                },
                |s, ev, tx| {
                    dismiss_key(s, ev, tx);
                },
            )
            .after("escape.todo"),
        );
        builder.add_setup("find.waker", |s, w| setup(s, w));
        // Known: `find::matches` reads and writes `expanded` and reads timeline projection.
        builder
            .schedule(crate::tick::stage::DERIVE_TIMELINE, "find.poll", |s, _, tx| poll(s, tx))
            .after("timeline.projection");
    }
}
