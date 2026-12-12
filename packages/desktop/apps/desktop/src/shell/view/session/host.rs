//! The Desktop window as a host for the shared session timeline.

use opencode_kit::client::Request;
use opencode_kit::model::{Inbox, Transcript};
use rune::Tx;

use crate::pickers::PickerHost as _;
use crate::{
    App, Route, Source, agent_rows, background, copied, diagram, disclosure, jump, line_reveal,
    narrow, palette, pickers, plugin_host, popup, queue, quote, rewind, send_failed, settings,
    speech, subagents, tool_open, working,
};
use crate::app::{AGENT_HOVER, CODE_WRAP};

impl session_view::TimelineHost for App {
    fn knobs(&self) -> &rune_knobs::Knobs {
        &self.diag.knobs
    }
    fn assistive(&self) -> bool {
        speech::listening(self)
    }
    fn clock(&self) -> f64 {
        *self.clock
    }
    fn display_hz(&self) -> Option<f64> {
        self.kernel.slots.untracked(&crate::app::DISPLAY_HZ).0.get()
    }
    fn render_tier(&self) -> Option<rune::RenderTier> { App::render_tier(self) }
    fn now_ms(&self) -> i64 {
        *self.now_ms
    }
    fn now_ms_untracked(&self) -> i64 {
        *self.now_ms
    }
    fn now_minute_ms(&self) -> i64 {
        App::now_minute_ms(self)
    }
    fn now_second_ms(&self) -> i64 {
        App::now_second_ms(self)
    }
    fn reduced_motion(&self) -> bool {
        *self.appearance_state.reduced_motion
    }
    fn smooth_timeline(&self) -> bool {
        self.settings.effective_smooth_timeline(session_view::TimelineHost::is_settled_software(self)) && !*self.appearance_state.reduced_motion
    }
    fn smooth_scroll(&self) -> bool { self.settings.smooth_timeline() && !*self.appearance_state.reduced_motion }
    fn timeline_tiles(&self) -> bool {
        self.settings.timeline_tiles()
    }
    fn timeline_highlighted_row(&self, session: &str) -> Option<&str> {
        plugin_host::services::timeline::highlighted_row(self, session)
    }
    fn timeline_detail(&self) -> session_view::detail::Detail {
        self.settings.timeline_detail
    }
    fn code_block_lang(&self, language: &str) -> bool {
        plugin_host::surfaces::code_block_lang(self, language)
    }
    fn code_block(&self, p: &palette::Pal, language: &str, key: &str, code: &str, streaming: bool, version: u64, native: rune::El) -> Option<rune::El> {
        plugin_host::surfaces::code_block(self, p, language, key, code, streaming, version, native)
    }
    fn shell_output(&self, shell: &str) -> Option<&str> {
        self.kernel.slots.untracked(&crate::subagents::SHELLS).follow.output(shell)
    }

    fn output_save_failed(&mut self, reason: String) {
        crate::status_toast::fail(self, opencode_i18n::t!("common.requestFailed"), reason);
    }
    fn output_save_reporter(&mut self) -> Box<dyn FnOnce(String) + Send> {
        let (send, _) = self.kernel.slots.get_mut(&crate::app::OUTPUT_ERRORS).0.get_or_insert_with(std::sync::mpsc::channel);
        let (send, wake) = (send.clone(), self.waker.as_ref().cloned());
        Box::new(move |why| { if send.send(why).is_ok() && let Some(wake) = wake { wake(); } })
    }
    fn shell_output_version(&self) -> u64 {
        self.kernel.slots.untracked(&crate::subagents::SHELLS).follow.version()
    }
    fn turn_diffs(&self) -> bool {
        self.settings.turn_diffs
    }
    fn full_codemode(&self, session: &str) -> bool {
        crate::session::meta::flags::full_codemode(self, session)
    }
    fn flatten_code_mode(&self) -> bool {
        self.settings.new_code_mode_timeline()
    }
    fn wrap_code_blocks(&self) -> bool {
        self.settings.wrap_code_blocks
    }
    fn code_wrap_overrides(&self) -> Option<&std::collections::HashMap<String, bool>> {
        Some(self.kernel.slots.get(&CODE_WRAP))
    }
    fn set_code_wrap_override(&mut self, key: String, value: Option<bool>) {
        match value {
            Some(v) => { self.kernel.slots.get_mut(&CODE_WRAP).insert(key, v); }
            None => { self.kernel.slots.get_mut(&CODE_WRAP).remove(&key); }
        }
    }
    fn turn_diff(&self, session: &str, from: &str) -> session_view::turn_diff::State<'_> {
        self.turn_diffs.view(session, from)
    }
    fn retry_turn_diff(&mut self, session: &str, from: &str) {
        self.turn_diffs.retry(session, from);
    }
    fn record_cache_lookup(&self, hit: bool) { crate::shell::perf::record_timeline_cache(self, hit); }
    fn script_file_fallback(&self, session: &str, msg: &str, path: &str, request_load: bool) -> session_view::ScriptFileFallback<'_> {
        use opencode_code_view::Content;
        use session_view::ScriptFileFallback;

        let dir = self.session_untracked(session).map(|i| i.directory.as_str());
        let turn_diffs = rune::Tracked::untracked(&self.turn_diffs);
        if !msg.is_empty()
            && turn_diffs.has_ready_for(session)
            && let Some(t) = rune::Tracked::untracked(&self.transcripts).get(session)
            && let Some(from) = turn_prompt_for_msg(t, msg)
            && let Some(tf) = turn_diffs.file_in_turn(session, from, path, dir)
        {
            return ScriptFileFallback::Diff(tf);
        }

        let Some(key) = script_doc_path(path, dir) else {
            return ScriptFileFallback::Failed;
        };
        let pane = self.kernel.slots.untracked(&crate::files::FILES);
        if pane.reads.running(session, &key) {
            return ScriptFileFallback::Loading;
        }
        if let Some(ws) = pane.sessions.get(session)
            && let Some(doc) = ws.docs.get(&key)
        {
            return match doc.content() {
                Content::Text { .. } => {
                    if request_load {
                        pane.pin_script_doc(session, &key);
                    }
                    ScriptFileFallback::Text(doc.text())
                }
                Content::Binary { size } => {
                    if request_load {
                        pane.pin_script_doc(session, &key);
                    }
                    if ws.pdfs.contains_key(&key) {
                        ScriptFileFallback::Pdf
                    } else if ws.images.contains_key(&key)
                        || ws.has_evicted_image(&key)
                        || crate::files::image::is_image(&key)
                    {
                        ScriptFileFallback::Image
                    } else {
                        ScriptFileFallback::Binary(*size)
                    }
                }
                Content::Missing => ScriptFileFallback::Missing,
                Content::Failed { .. } => ScriptFileFallback::Failed,
                Content::Loading => {
                    if request_load && can_auto_read_script_file(self, dir, &key) {
                        pane.queue_script_read(session, key);
                        ScriptFileFallback::Loading
                    } else {
                        ScriptFileFallback::Unloaded
                    }
                }
            };
        }
        if request_load && can_auto_read_script_file(self, dir, &key) {
            pane.queue_script_read(session, key);
            return ScriptFileFallback::Loading;
        }
        ScriptFileFallback::Unloaded
    }
    fn script_file_version(&self, session: &str) -> u64 {
        let need_docs = rune::Tracked::untracked(&self.settings)
            .timeline_detail
            .expanded(session_view::detail::Category::Edit)
            || rune::Tracked::untracked(&self.timeline_fx.expanded).any_script_file_active();
        let docs = if need_docs {
            self.kernel.slots.untracked(&crate::files::FILES).docs_version(session)
        } else {
            self.kernel.slots.untracked(&crate::files::FILES).clear_script_pins(session);
            0
        };
        let diffs = rune::Tracked::untracked(&self.turn_diffs).ready_stamp(session);
        docs.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ diffs
    }
    fn load_script_file(&mut self, session: &str, path: &str) {
        let dir = self.session_untracked(session).map(|i| i.directory.as_str());
        let Some(key) = script_doc_path(path, dir) else { return };
        if matches!(*rune::Tracked::untracked(&self.source), Source::Live { .. }) {
            let force = self
                .kernel
                .slots
                .untracked(&crate::files::FILES)
                .sessions
                .get(session)
                .and_then(|w| w.docs.get(&key))
                .is_some_and(|d| d.content().is_missing() || d.content().is_failed());
            crate::files::read_script_file(self, session, &key, force);
        } else {
            self.ensure_file_loaded(session, &key);
        }
    }
    fn unpin_script_file(&mut self, session: &str, path: &str) {
        let dir = self.session_untracked(session).map(|i| i.directory.as_str());
        let Some(key) = script_doc_path(path, dir) else { return };
        if has_open_script_disclosure(self, session, dir, &key) {
            return;
        }
        self.kernel
            .slots
            .untracked(&crate::files::FILES)
            .unpin_script_doc(session, &key);
    }
    fn can_open_script_file(&self) -> bool {
        true
    }
    fn open_script_file(&mut self, session: &str, path: &str, tx: &mut Tx) {
        let dir = self.session_untracked(session).map(|i| i.directory.as_str());
        let Some(key) = script_doc_path(path, dir) else { return };
        self.open_workspace_file_viewer(session, &key, false, None, true, tx);
    }
    fn lane_align(&self) -> session_view::jump::Align {
        match self.settings.background_activity {
            settings::BackgroundActivity::Center => session_view::jump::Align::Center,
            settings::BackgroundActivity::Right => session_view::jump::Align::End,
            settings::BackgroundActivity::Left | settings::BackgroundActivity::Off => session_view::jump::Align::Start,
        }
    }
    fn composer_rim_card(&self) -> bool {
        let Route::Session { id, .. } = rune::Tracked::untracked(&self.route) else {
            return false;
        };
        if self.session_untracked(id).is_some_and(|i| i.parent.is_some())
            || crate::location_missing::replaces_composer(self)
            || session_view::dock::bare(self)
        {
            return false;
        }
        let has_queued = rune::Tracked::untracked(&self.inboxes)
            .get(id)
            .is_some_and(|i| i.queued().next().is_some());
        let has_ops = self.kernel.slots.untracked(&crate::queue::QUEUE_OPS).contains_key(id);
        !((has_queued || has_ops) && !crate::queue::rows(self, id).is_empty())
            && !crate::go_limit::shown_for(self, id)
    }
    fn content_width(&self) -> f32 {
        narrow::content_width(self).unwrap_or_else(|| self.settings.timeline_width.width().content())
    }
    fn timeline_frame(&self) -> Option<&'static str> {
        Some("session")
    }
    fn active_session_id(&self) -> Option<&str> {
        match &*self.route {
            Route::Session { id, .. } => Some(id.as_str()),
            _ => None,
        }
    }
    fn is_timeline_visible(&self) -> bool {
        super::super::session_timeline_visible(self)
    }
    fn transcript(&self, session: &str) -> Option<&Transcript> {
        rune::Tracked::untracked(&self.transcripts).get(session)
    }
    fn transcript_version(&self, session: &str) -> Option<u64> {
        Some(self.own_transcript_version(session))
    }
    fn transcript_changed_from(&self, session: &str, since: u64) -> Option<usize> {
        App::transcript_changed_from(self, session, since)
    }
    fn transcript_source_id(&self) -> u64 {
        rune::Tracked::id(&self.transcripts)
    }
    fn session_directory(&self, session: &str) -> Option<&str> {
        self.session_untracked(session).map(|i| i.directory.as_str())
    }
    fn session_title(&self, session: &str) -> Option<String> {
        self.mention_title(session)
    }
    fn is_session_live(&self, session: &str) -> bool {
        self.subtree_busy(session)
    }
    fn is_session_executing(&self, session: &str) -> bool {
        self.session_executing(session)
    }
    fn timeline_busy(&self, t: &Transcript) -> bool {
        // Unified busy definition (`App::subtree_busy` / `App::session_busy`): covers server
        // running set (with `/api/session/active` retry and SSE overlay), queued/steered/compaction
        // inbox work (`project-avatar-state.ts:98-114`), running or approval-waiting sub-agents,
        // and unsettled-turn fallback before `/api/session/active` syncs, while keeping settled
        // idle sessions idle (`message-timeline.tsx:468-483,549`, `turn-phase-machine.ts:57`).
        self.subtree_busy(&t.session)
    }
    fn working_label_for(&self, session: &str) -> Option<&'static str> {
        self.queue.starts.status(session)
    }
    fn is_session_stopped(&self, session: &str) -> bool {
        self.stops.has(session)
    }
    fn run_state(&self, session: &str) -> session_view::run_state::SessionRunState {
        use session_view::run_state::{SessionRunState, derive};
        // Liveness and stops each have one owner here (`App::subtree_busy`, `Stops`);
        // this is where the tail reads them together.
        match derive(self, session) {
            SessionRunState::Interrupted if self.stops.pending(session) => SessionRunState::Stopping,
            run => run,
        }
    }
    fn session_waiting(&self, session: &str) -> Option<session_view::working::Waiting> {
        let family = self.pending_for(session);
        if family.iter().any(|p| matches!(p, opencode_kit::model::Pending::Permission { .. })) {
            return Some(session_view::working::Waiting::Approval);
        }
        if family.iter().any(|p| matches!(p, opencode_kit::model::Pending::Form { .. })) {
            return Some(session_view::working::Waiting::Answer);
        }
        None
    }
    fn subagents_awaited(&self, session: &str) -> usize {
        // The capsule's count (`subagents::capsule`), once the session's own run is over.
        if self.session_busy(session) { 0 } else { self.running_subagents(session).len() }
    }
    fn session_revert(&self, session: &str) -> Option<&str> {
        self.session_untracked(session).and_then(opencode_kit::model::SessionInfo::revert)
    }
    fn for_each_tracked_session(&self, mut f: impl FnMut(&str)) {
        for id in self.transcripts.keys().chain(self.running.iter()) {
            f(id);
        }
    }
    fn expanded(&self) -> &disclosure::Disclosures {
        &self.timeline_fx.expanded
    }
    fn expanded_mut(&mut self) -> &mut disclosure::Disclosures {
        &mut self.timeline_fx.expanded
    }
    fn copied_state(&self) -> &copied::Copied {
        &self.timeline_fx.copied
    }
    fn copied_state_mut(&mut self) -> &mut copied::Copied {
        &mut self.timeline_fx.copied
    }
    fn working_state(&self) -> &working::Working {
        &self.timeline_fx.working
    }
    fn working_state_mut(&mut self) -> &mut working::Working {
        &mut self.timeline_fx.working
    }
    fn diagrams(&self) -> &diagram::Diagrams {
        &self.timeline_fx.diagram
    }
    fn diagrams_mut(&mut self) -> &mut diagram::Diagrams {
        &mut self.timeline_fx.diagram
    }
    fn media_store(&self) -> &session_view::images::MediaStore {
        &self.composer_ext.attach.store
    }
    fn media_store_mut(&mut self) -> &mut session_view::images::MediaStore {
        &mut self.composer_ext.attach.store
    }
    fn line_hold(&self) -> &line_reveal::Hold {
        &self.timeline_fx.line_hold
    }
    fn line_hold_mut(&mut self) -> &mut line_reveal::Hold {
        &mut self.timeline_fx.line_hold
    }
    fn ends(&self) -> &jump::Ends {
        &self.timeline_fx.ends
    }
    fn ends_mut(&mut self) -> &mut jump::Ends {
        &mut self.timeline_fx.ends
    }
    fn math_client(&self) -> Option<&rune_kit::math::Client> {
        Some(self.kernel.slots.get(&crate::app::MATH))
    }
    fn fold_user_messages(&self) -> bool {
        self.settings.fold_user
    }
    fn open_link(&mut self, url: &str, tx: &mut Tx) {
        let click = match self.settings.file_links {
            settings::FileLinks::SidePanel => crate::files::ReplyFileClick::SidePanel,
            settings::FileLinks::FileManager => crate::files::ReplyFileClick::FileManager,
        };
        crate::files::click_reply_link(self, url, click, tx);
    }
    fn open_external(&mut self, url: &str, tx: &mut Tx) {
        crate::open_in::open_external(tx, url);
    }
    fn open_file(&mut self, path: std::path::PathBuf) {
        crate::open_in::reveal_abs(self, path.to_string_lossy().into_owned());
    }
    fn reveal_file(&mut self, path: &std::path::Path) -> bool {
        let Ok(verified) = browser_policy::verify_local_path(&path.to_string_lossy()) else {
            return false;
        };
        crate::open_in::reveal_abs(self, verified.path);
        true
    }
    fn reply_link_menu(&mut self, url: &str, press: rune::PointerPress, tx: &mut Tx) -> bool {
        crate::files::reply::menu(self, url, press, tx)
    }
    fn transcript_media(&self) -> bool {
        self.settings.transcript_media()
    }
    fn reply_video_source(&self, session: &str, url: &str) -> Option<String> {
        crate::files::reply::video(self, session, url)
    }
    fn load_reply_video(&mut self, key: &session_view::media::ClipKey, token: u64, url: &str, _tx: &mut Tx) -> session_view::media::ReplyMediaLoad {
        crate::files::reply::load_video(self, key, token, url)
    }
    fn reply_media_sources(&self, session: &str, files: &[(&str, Option<&str>)], lookup: bool) -> Vec<Option<String>> {
        crate::files::reply::media_sources(self, session, files, lookup)
    }
    fn load_reply_media(&mut self, kind: session_view::media::ClipKind, key: &session_view::media::ClipKey, token: u64, path: &str, folder: Option<&str>, lookup: bool, _tx: &mut Tx) -> session_view::media::ReplyMediaLoad {
        crate::files::reply::load_media(self, kind, key, token, path, folder, lookup)
    }
    fn context_menu(&mut self, at: session_view::images::menu::MenuAt, press: rune::PointerPress, tx: &mut Tx) {
        popup::context::open(self, at, press, tx);
    }
    fn code_links(&self, session: &str, body: &str, live: bool) -> Option<std::rc::Rc<std::collections::HashMap<String, Option<String>>>> {
        self.reply_code_links(session, body, live)
    }
    fn code_links_version(&self, session: &str) -> u64 {
        let sid = if session.is_empty() { self.active_session_id() } else { Some(session) };
        sid.map_or(0, |sid| self.kernel.slots.untracked(&crate::files::FILES).reply_version(sid))
    }
    fn reply_media_version(&self, session: &str) -> u64 {
        crate::files::reply::media_version(self, session)
    }
    fn reply_link_help(url: &str) -> Option<String> {
        crate::files::link_tip::tip(url, "")
    }
    fn reply_link_help_version() -> Option<u64> {
        Some(crate::files::link_tip::version())
    }
    fn code_block_actions(p: &palette::Pal, language: Option<&str>, source: &str) -> Vec<rune::El> {
        plugin_host::code_block_actions(p, language, source)
    }
    fn send_request(&self, req: Request) {
        if let Source::Live { requests: Some(r), .. } = &*self.source {
            r.send(req).ok();
        }
    }
    /// Official `packages/app/src/session/composer/timeline-actions.ts:45`: child sessions hide
    /// the Switch model action on error cards.
    fn can_switch_model(&self) -> bool {
        self.subagent_page().is_none()
    }
    fn switch_model(&mut self, _tx: &mut Tx) {
        if self.composer_ext.pickers.open() != Some(pickers::Kind::Model) {
            self.open_picker(pickers::Kind::Model);
        }
    }
    fn focus_composer(&mut self, tx: &mut Tx) {
        App::focus_composer(self, tx);
    }
    fn model_name(&self, model: &opencode_kit::model::ModelRef) -> String {
        self.composer_ext.pickers.model_name(model)
    }
    fn model_speed_switch(
        &self,
        model: &opencode_kit::model::ModelRef,
        previous: &opencode_kit::model::ModelRef,
    ) -> Option<Option<String>> {
        if previous.provider != model.provider || previous.id == model.id {
            return None;
        }
        let pk = &self.composer_ext.pickers;
        let cur_key = model.key();
        let prev_key = previous.key();
        pk.catalog.models.find_key(&cur_key)?;
        pk.catalog.models.find_key(&prev_key)?;
        (pk.standard_key(&prev_key) == pk.standard_key(&cur_key))
            .then(|| pk.speed_of(&cur_key).map(str::to_owned))
    }
    fn tool_row_action(&self, p: &palette::Pal, session: &str, call: &session_view::tools::Call) -> Option<rune::El> {
        tool_open::action(self, p, session, call)
    }
    fn tool_row_action_version(&self, id: &str) -> u64 {
        u64::from(self.tool_step_showing(id))
    }
    fn can_open_subagent(&self) -> bool {
        true
    }
    fn resolve_subagent<'a>(&'a self, parent: &str, session: Option<&'a str>, title: &str) -> Option<&'a str> {
        subagents::child_of(self, parent, session, title)
    }
    fn subagent_run(&self, parent: &str, call: &str, child: Option<&str>, status: &opencode_kit::model::ToolStatus) -> agent_rows::Run {
        self.agent_run(parent, call, child, status)
    }
    fn subagent_waiting(&self, child: &str) -> bool {
        self.pending.iter().any(|p| self.descends(p.session(), child))
    }
    fn shell_running(&self, shell: &str) -> bool {
        let shells = self.kernel.slots.untracked(&crate::subagents::SHELLS);
        shells.running().iter().any(|sh| sh.id == shell)
            || shells
                .jobs
                .get(opencode_feature_subagents::SubagentsHost::server_scope(self))
                .into_iter()
                .flat_map(opencode_kit::model::JobTracker::running)
                .any(|j| matches!(&j.kind, opencode_kit::model::JobKind::Shell { shell_id, .. } if shell_id == shell))
    }
    fn prefetch_subagent(&self, child: &str) {
        self.prefetch_session(child);
    }
    fn subagent_hover(&self) -> Option<&str> {
        self.kernel.slots.get(&AGENT_HOVER).as_deref()
    }
    fn set_subagent_hover(&mut self, call: Option<String>) {
        *self.kernel.slots.get_mut(&AGENT_HOVER) = call;
    }
    fn open_subagent(&mut self, parent: &str, child: &str, title: &str, agent: &str, tx: &mut Tx) {
        self.open_child(parent, child, title, agent, tx);
    }
    fn can_open_session(&self) -> bool {
        true
    }
    fn open_session(&mut self, id: &str, tx: &mut Tx) {
        self.open_mentioned(id, tx);
    }
    fn session_ref(&self, id: &str) -> Option<session_view::session_chips::SessionRef> {
        self.session_ref_of(id)
    }
    fn session_chip_menu(&mut self, id: &str, press: rune::PointerPress, tx: &mut Tx) {
        self.open_session_chip_menu(id, press, tx);
    }
    fn loading_error(&self, session: &str) -> Option<&str> {
        self.opening.as_ref().filter(|o| o.id == session).and_then(|o| o.error())
    }
    fn retry_loading(&mut self, session: &str, tx: &mut Tx) {
        self.retry_open(session, tx);
    }
    fn partial_output(&self, session: &str) -> Option<&str> {
        self.opening.as_ref().filter(|o| o.id == session).and_then(|o| o.partial())
    }
    fn loading_older(&self, session: &str) -> bool { self.pages.loading_older(session) }
    fn more_above(&self, session: &str) -> bool {
        // The boot record's preview of a longer session: its older messages land above it once
        // its server answers, so it is drawn as it will stand under them from the first frame.
        // Read `self.transcripts` untracked so unrelated background session deltas do not
        // subscribe `timeline-fade` or `VirtualList::row_reads` to the entire transcripts map;
        // every view caller already keys on `own_transcript_version` / `shown_transcript_stamp`.
        self.pages.more_above(session)
            || rune::Tracked::untracked(&self.transcripts)
                .get(session)
                .is_some_and(opencode_kit::model::Transcript::has_cold)
            || self.launch.cold_transcripts.get(session).copied().unwrap_or(false)
    }
    fn watch_scroll_top(&self, session: &str) -> Option<Box<dyn Fn(rune::ScrollPos)>> {
        // `watch()` only clones an internal `Rc<Cell<f32>>`; read untracked so layout updates to
        // `MESSAGE_NAV.view` / `page` during window resizes don't invalidate `timeline-fade`.
        let (pages, nav) = (self.pages.watch_top(session), self.kernel.slots.untracked(&crate::message_nav::MESSAGE_NAV).watch());
        Some(Box::new(move |at| {
            pages(at);
            nav(at);
        }))
    }
    fn on_timeline_selection_change(s: &mut Self, change: &rune::SelectionChange, tx: &mut Tx) {
        quote::selection_changed(s, change, tx);
    }
    fn on_timeline_key(&mut self, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
        crate::keys::timeline_key(self, ev, tx)
    }
    fn find_row_version(&self, row_key: &str) -> u64 {
        self.kernel.slots.get(&crate::find::FIND).row_version(row_key)
    }
    fn find_text_highlights(&self, p: &palette::Pal, row_key: &str) -> Vec<rune::TextHighlight> {
        self.kernel.slots.get(&crate::find::FIND).text_highlights(p, row_key)
    }
    fn find_markdown_highlights(&self, p: &palette::Pal, row_key: &str) -> Vec<(&[std::ops::Range<usize>], rune_kit::Highlight)> {
        self.kernel.slots.get(&crate::find::FIND).markdown_highlights(p, row_key)
    }
    fn find_row_hits(&self, row_key: &str) -> Option<(&[Vec<std::ops::Range<usize>>], Option<usize>)> {
        self.kernel.slots.get(&crate::find::FIND).row_hits(row_key)
    }
    fn user_menu_open_on(&self, id: &str) -> bool {
        self.kernel.slots.get(&crate::rewind::REWIND).menu_open_on(id)
    }
    fn inline_quotes(&self) -> bool {
        // Enabled in every build channel (`opencode#66823`).
        true
    }
    fn quote_more_open(&self, id: &str) -> bool {
        self.kernel.slots.get(&crate::quote::QUOTE).more.contains(id)
    }
    fn open_quote_more(&mut self, id: String) {
        self.kernel.slots.get_mut(&crate::quote::QUOTE).more.insert(id);
    }
    fn user_menu(&self, p: &palette::Pal, session: &str, id: &str, _body: &str, pending: bool) -> Option<rune::El> {
        rewind::user_menu(self, p, session, id, pending)
    }
    fn user_status(&self, p: &palette::Pal, id: &str) -> Option<rune::El> {
        send_failed::footer(self, p, id)
    }
    fn user_status_version(&self, id: &str) -> u64 {
        send_failed::footer_version(self, id)
    }
    fn inbox_for(&self, session: &str) -> Option<&Inbox> {
        App::inbox_for(self, session)
    }
    fn queued_compaction(&self, session: &str) -> Option<&str> {
        self.inboxes.get(session).and_then(|i| i.compaction.as_deref())
    }
    fn pending_steer_label(&self, item: &opencode_kit::model::InboxItem) -> String {
        queue::pending_label(item)
    }
    fn turn_tail_extra(&self, p: &palette::Pal, session: &str, lane: bool) -> Option<rune::El> {
        background::hint(self, p, session, lane)
    }
    fn turn_tail_extra_version(&self, session: &str) -> u64 {
        background::hint_version(self, session)
    }
    fn message_footer(&self, p: &palette::Pal, info: &session_view::timeline::MessageFooterInfo<'_>) -> Vec<rune::El> {
        plugin_host::message_footer_slots(self, p, info)
    }
    fn message_footer_version(&self) -> u64 {
        plugin_host::message_footer_version(self)
    }
    fn secret_form_pending(
        &self,
        call_id: &str,
        name: &str,
    ) -> Option<session_view::dock::secret::PendingSecretForm> {
        self.pending_secret_form(call_id, name)
    }
    fn secret_draft(&self, form_id: &str) -> Option<&session_view::dock::secret::Draft> {
        self.kernel.slots.get(&crate::question::QUESTION).secret.get(form_id)
    }
    fn secret_draft_mut(
        &mut self,
        form_id: &str,
        default_scope: opencode_kit::model::EnvSecretScope,
    ) -> Option<&mut session_view::dock::secret::Draft> {
        Some(self.kernel.slots.get_mut(&crate::question::QUESTION).secret.draft_mut(form_id, default_scope))
    }
    fn secret_save(&mut self, req: session_view::dock::secret::SaveRequest, _tx: &mut Tx) {
        self.save_secret_form(req);
    }
    fn secret_dismiss(&mut self, form_id: &str, _tx: &mut Tx) {
        self.kernel.slots.get_mut(&crate::question::QUESTION).secret.forget(form_id);
        self.dismiss_form(form_id);
    }
}

/// Returns the first user prompt of the run containing `msg` (matching `TurnDiffs`'s storage key
/// so mid-run steers still resolve the run's ready diff).
fn turn_prompt_for_msg<'a>(t: &'a Transcript, msg: &str) -> Option<&'a str> {
    let pos = t.messages.iter().position(|m| m.id() == msg)?;
    let run_begin = t.messages[..pos]
        .iter()
        .rposition(|m| {
            matches!(
                m,
                opencode_kit::model::Message::Notice(n)
                    if n.kind == opencode_kit::model::NoticeKind::Idle
            )
        })
        .map_or(0, |i| i + 1);
    t.messages[run_begin..pos].iter().find_map(|m| match m {
        opencode_kit::model::Message::User { id, .. } => Some(id.as_str()),
        _ => None,
    })
}

/// Normalizes a script-reported file path into the exact `SessionFiles::docs` key used by
/// `opencode-feature-files` for both workspace-relative files and outside absolute paths.
fn script_doc_path(path: &str, directory: Option<&str>) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || browser_policy::is_raw_unc_href(trimmed) {
        return None;
    }
    if crate::files::data::is_virtual(trimmed) {
        let key = crate::files::data::document_path(trimmed);
        return (!key.is_empty()).then_some(key);
    }
    if opencode_kit::path::is_absolute(trimmed) {
        if let Some(dir) = directory.filter(|d| !d.is_empty())
            && let Some(rel) = crate::files::data::relative_path(trimmed, dir)
        {
            return Some(rel);
        }
        let key = crate::files::data::document_path(trimmed);
        return (!key.is_empty()).then_some(key);
    }
    let fwd = trimmed.replace('\\', "/");
    let rel = crate::files::data::normalize_path(fwd.trim_start_matches("./"));
    (!rel.is_empty()).then_some(rel)
}

fn can_auto_read_script_file(app: &App, dir: Option<&str>, key: &str) -> bool {
    match &*rune::Tracked::untracked(&app.source) {
        Source::Live { .. } => dir.is_some_and(|d| {
            !d.is_empty() || (!crate::files::data::is_virtual(key) && opencode_kit::path::is_absolute(key))
        }),
        Source::Fixture => !rune::Tracked::untracked(&app.fixture_run.fixture).is_null(),
    }
}

fn script_change_in_transcript(t: &Transcript, change: &str) -> bool {
    t.messages.iter().any(|m| {
        let a: &opencode_kit::model::Assistant = match m {
            opencode_kit::model::Message::Assistant(a) => a,
            opencode_kit::model::Message::Note { step, .. } => step,
            _ => return false,
        };
        let Some(rest) = change.strip_prefix(a.id.as_str()).and_then(|r| r.strip_prefix('-')) else {
            return false;
        };
        a.parts.iter().any(|p| {
            matches!(
                p,
                opencode_kit::model::Part::Tool(tp)
                    if rest.strip_prefix(&*tp.id).is_some_and(|tail| tail.starts_with("-file-"))
            )
        })
    })
}

/// True when any currently open script file disclosure in `session` still references `key`.
fn has_open_script_disclosure(app: &App, session: &str, dir: Option<&str>, key: &str) -> bool {
    let Some(t) = rune::Tracked::untracked(&app.transcripts).get(session) else {
        return false;
    };
    let expanded = rune::Tracked::untracked(&app.timeline_fx.expanded);
    if expanded.iter().any(|k| {
        let Some((change, shown)) = k.strip_prefix("tool:").and_then(|r| r.split_once("/file:")) else {
            return false;
        };
        change.contains("-file-")
            && script_doc_path(shown, dir).as_deref() == Some(key)
            && script_change_in_transcript(t, change)
    }) {
        return true;
    }
    if !rune::Tracked::untracked(&app.settings)
        .timeline_detail
        .expanded(session_view::detail::Category::Edit)
    {
        return false;
    }
    let mut run_discs: Vec<(&str, String, bool)> = Vec::new();
    let flush = |run: &mut Vec<(&str, String, bool)>| {
        run.drain(..).any(|(_, disc, has_lazy)| {
            has_lazy && expanded.get(&disc).is_none_or(session_view::disclosure::Disclosure::is_open)
        })
    };
    for m in &t.messages {
        let a: &opencode_kit::model::Assistant = match m {
            opencode_kit::model::Message::Assistant(a) => a,
            opencode_kit::model::Message::Note { step, .. } => step,
            _ => {
                if flush(&mut run_discs) {
                    return true;
                }
                continue;
            }
        };
        for p in &a.parts {
            let opencode_kit::model::Part::Tool(tp) = p else {
                if flush(&mut run_discs) {
                    return true;
                }
                continue;
            };
            let mut had_change = false;
            for (raw_index, file) in session_view::activity::rules::script_change_summaries(
                tp.name.as_str(),
                &tp.status,
                tp.payload.summary(),
            ) {
                had_change = true;
                let expandable = file.is_card()
                    || file.status != Some(opencode_kit::model::FileChangeStatus::Deleted);
                if expandable && script_doc_path(&file.file, dir).as_deref() == Some(key) {
                    let is_lazy = !file.is_card();
                    match run_discs.iter_mut().find(|entry| entry.0 == &*file.file) {
                        Some((_, _, has_lazy)) => *has_lazy |= is_lazy,
                        None => {
                            let shown = session_view::tools::relative(&file.file, dir);
                            let disc = session_view::tools::sub_key(
                                &session_view::tools::script::change_id(&a.id, &tp.id, raw_index),
                                format!("file:{shown}"),
                            );
                            run_discs.push((&file.file, disc, is_lazy));
                        }
                    }
                }
            }
            if (!had_change || tp.payload.summary().has_clean_output()) && flush(&mut run_discs) {
                return true;
            }
        }
    }
    flush(&mut run_discs)
}
