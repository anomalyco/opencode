//! The Desktop window as a host for the shared session timeline.

pub(crate) mod state;

pub(crate) use state::CodeWrapState;

use opencode_kit::client::Request;
use opencode_kit::model::{Inbox, Message, ModelRef, Transcript};
use rune::Tx;

use crate::app::{AGENT_HOVER, CODE_WRAP};
use crate::pickers::PickerHost as _;
use crate::{
    App, Source, agent_rows, background, copied, diagram, disclosure, jump, line_reveal, narrow,
    palette, pickers, plugin_host, popup, queue, quote, rewind, send_failed, settings, speech,
    tool_open, working,
};

#[derive(Hash)]
pub(super) enum ForkSourceRef<'a> {
    Known { id: &'a str, title: &'a str },
    Unloaded { id: &'a str },
    Missing,
}

pub(super) fn resolve_fork_source<'a>(app: &'a App, session: &str, trigger_lookup: bool) -> Option<ForkSourceRef<'a>> {
    let source_id = app.session_untracked(session).filter(|i| i.parent.is_none())?.fork_source().filter(|&id| id != session)?;
    if crate::session_state::is_missing(app, source_id) {
        return Some(ForkSourceRef::Missing);
    }
    let srv = crate::servers::runtime::active(app);
    let same = crate::servers::runtime::same_peer_key;
    let find = |id: &str| {
        app.session_untracked(id)
            .or_else(|| app.inbox_archived().iter().find(|a| a.id == id))
            .or_else(|| app.kernel.slots.untracked(&crate::mentions::MENTIONS).found_session_matching(srv, id, same))
    };
    if let Some(parent) = find(source_id) {
        return Some(ForkSourceRef::Known { id: source_id, title: &parent.title });
    }
    let Source::Live { requests, .. } = rune::Tracked::untracked(&app.source) else {
        return Some(ForkSourceRef::Missing);
    };
    if trigger_lookup
        && let Some(r) = requests
        && app.kernel.slots.untracked(&crate::mentions::SESSION_REFS).mark_asked_on(srv, source_id, |old| find(old).is_some(), same)
    {
        r.send(Request::Lookup(source_id.to_owned())).ok();
    }
    Some(ForkSourceRef::Unloaded { id: source_id })
}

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
    fn render_tier(&self) -> Option<rune::RenderTier> {
        App::render_tier(self)
    }
    fn now_ms(&self) -> i64 {
        *self.now_ms
    }
    fn now_ms_untracked(&self) -> i64 {
        // `App::now_ms` is a plain `Box<i64>` (untracked).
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
        self.settings.effective_smooth_timeline(session_view::TimelineHost::is_settled_software(self))
            && !*self.appearance_state.reduced_motion
    }
    fn smooth_scroll(&self) -> bool {
        session_view::TimelineHost::smooth_timeline(self)
    }
    fn timeline_tiles(&self) -> bool {
        self.settings.timeline_tiles()
    }
    fn timeline_highlighted_row(&self, session: &str) -> Option<&str> {
        // `session_body` already tracks and stamps `highlighted_row(s, shown)` into `shown_extras`
        // outside `session-content-*` and `timeline-fade-*`; pause tracking here so `&*app.route`
        // and `TIMELINE_NAV` never subscribe parked tab regions to cross-tab switches.
        let _paused = rune::tracked::Paused::new();
        plugin_host::services::timeline::highlighted_row(self, session)
    }
    fn timeline_detail(&self) -> session_view::detail::Detail {
        self.settings.timeline_detail
    }
    fn code_block_lang(&self, language: &str) -> bool {
        plugin_host::surfaces::code_block_lang(self, language)
    }
    fn code_block(
        &self,
        p: &palette::Pal,
        language: &str,
        key: &str,
        code: &str,
        streaming: bool,
        version: u64,
        native: rune::El,
    ) -> Option<rune::El> {
        plugin_host::surfaces::code_block(self, p, language, key, code, streaming, version, native)
    }
    fn code_blocks_version(&self) -> u64 { plugin_host::surfaces::code_blocks_version(self) }
    fn enter_code_blocks<R>(&self, session: Option<&str>, f: impl FnOnce() -> R) -> R {
        plugin_host::bridge::cx::enter_view(self, session, f)
    }
    fn active_code_blocks_version() -> u64 { plugin_host::surfaces::active_code_blocks_version() }
    fn has_markdown_code_blocks() -> bool { plugin_host::surfaces::has_markdown_code_blocks() }
    fn may_match_markdown_code_block(language: &str) -> bool { plugin_host::surfaces::may_match_markdown_code_block(language) }
    fn has_diff_code_blocks() -> bool { plugin_host::surfaces::has_diff_code_blocks() }
    fn markdown_code_block(
        p: &palette::Pal, language: &str, key: &str, code: &str, streaming: bool,
    ) -> Option<rune::El> {
        plugin_host::surfaces::markdown_code_block(p, language, key, code, streaming)
    }
    fn shell_output(&self, shell: &str) -> Option<&str> {
        self.kernel.slots.untracked(&crate::subagents::SHELLS).follow.output(shell)
    }
    fn output_save_failed(&mut self, reason: String) {
        crate::status_toast::fail(self, opencode_i18n::t!("common.requestFailed"), reason);
    }
    fn output_save_reporter(&mut self) -> Box<dyn FnOnce(String) + Send> {
        let (send, _) = self
            .kernel
            .slots
            .get_mut(&crate::app::OUTPUT_ERRORS)
            .0
            .get_or_insert_with(std::sync::mpsc::channel);
        let (send, wake) = (send.clone(), self.waker.as_ref().cloned());
        Box::new(move |why| {
            if send.send(why).is_ok()
                && let Some(wake) = wake
            {
                wake();
            }
        })
    }
    fn shell_output_version(&self) -> u64 {
        self.kernel.slots.untracked(&crate::subagents::SHELLS).follow.version()
    }
    fn running_job(&self, job_id: &str) -> Option<opencode_kit::model::JobInfo> {
        self.running_jobs_untracked().find(|j| j.id == job_id).cloned()
    }
    fn turn_diffs(&self) -> bool {
        self.settings.turn_diffs
    }
    fn full_codemode(&self, session: &str) -> bool {
        let _paused = rune::tracked::Paused::new();
        crate::session::meta::flags::full_codemode(self, session)
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_apps_enabled(&self, session: &str) -> bool {
        let _paused = rune::tracked::Paused::new();
        crate::session::meta::flags::mcp_apps(self, session)
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_apps_stamp(&self, session: &str) -> u64 {
        crate::surfaces::mcp_apps::stamp(self, session)
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn render_mcp_apps(&self, p: &palette::Pal, session: &str, call: &session_view::tools::Call<'_>) -> Option<rune::El> {
        crate::surfaces::mcp_apps::render(self, p, session, call)
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn mcp_apps_height(&self, session: &str, call: &session_view::tools::Call<'_>) -> f32 {
        crate::surfaces::mcp_apps::height(self, session, call)
    }
    fn flatten_code_mode(&self) -> bool {
        self.settings.new_code_mode_timeline()
    }
    fn wrap_code_blocks(&self) -> bool {
        self.settings.wrap_code_blocks
    }
    fn code_wrap_overrides(&self) -> Option<&std::collections::HashMap<String, bool>> {
        state::code_wrap_overrides(self)
    }
    fn code_wrap_session_stamp(&self, session: &str) -> u64 {
        self.kernel.slots.untracked(&CODE_WRAP).session_stamp(session)
    }
    fn code_wrap_row_info(&self, row_key: &str) -> (u64, bool) {
        self.kernel.slots.untracked(&CODE_WRAP).row_info(row_key)
    }
    fn set_code_wrap_override(&mut self, key: String, value: Option<bool>) {
        if self.kernel.slots.untracked(&CODE_WRAP).get(&key) == value {
            return;
        }
        let sid = state::active_displayed_session(self).map(str::to_owned);
        self.kernel.slots.get_mut(&CODE_WRAP).set(sid.as_deref(), key, value);
    }
    fn turn_diff(&self, session: &str, from: &str) -> session_view::turn_diff::State<'_> {
        state::turn_diff(self, session, from)
    }
    fn retry_turn_diff(&mut self, session: &str, from: &str) {
        self.turn_diffs.retry(session, from);
    }
    fn record_cache_lookup(&self, hit: bool) {
        crate::shell::perf::record_timeline_cache(self, hit);
    }
    fn script_file_fallback(
        &self,
        session: &str,
        msg: &str,
        path: &str,
        request_load: bool,
    ) -> session_view::ScriptFileFallback<'_> {
        state::script_file_fallback(self, session, msg, path, request_load)
    }
    fn script_file_version(&self, session: &str) -> u64 {
        state::script_file_version(self, session)
    }
    fn load_script_file(&mut self, session: &str, path: &str) {
        state::load_script_file(self, session, path);
    }
    fn unpin_script_file(&mut self, session: &str, path: &str) {
        state::unpin_script_file(self, session, path);
    }
    fn can_open_script_file(&self) -> bool {
        true
    }
    fn open_script_file(&mut self, session: &str, path: &str, tx: &mut Tx) {
        state::open_script_file(self, session, path, tx);
    }
    fn lane_align(&self) -> session_view::jump::Align {
        match self.settings.background_activity {
            settings::BackgroundActivity::Center => session_view::jump::Align::Center,
            settings::BackgroundActivity::Right => session_view::jump::Align::End,
            settings::BackgroundActivity::Left | settings::BackgroundActivity::Off => session_view::jump::Align::Start,
        }
    }
    fn composer_rim_card(&self) -> bool {
        state::composer_rim_card(self)
    }
    fn content_width(&self) -> f32 {
        narrow::content_width(self).unwrap_or_else(|| self.settings.timeline_width.width().content())
    }
    fn timeline_frame(&self) -> Option<&'static str> {
        Some("session")
    }
    fn active_session_id(&self) -> Option<&str> {
        state::active_session_id(self)
    }
    fn displayed_session_id(&self) -> Option<&str> {
        state::active_displayed_session(self)
    }
    fn is_timeline_visible(&self) -> bool {
        super::super::session_timeline_visible(self)
    }
    fn transcript(&self, session: &str) -> Option<&Transcript> {
        rune::Tracked::untracked(&self.transcripts).get(session)
    }
    /// Resolve a virtual row's `session` at draw time, handing its own transcript
    /// to `f`. A side timeline must never fall back to the routed conversation.
    fn with_transcript<R>(&self, session: &str, f: impl FnOnce(&Transcript) -> R) -> Option<R> {
        if session.starts_with("btw:") {
            return crate::plugin_host::native::side::transcript(self, session).as_deref().map(f);
        }
        rune::Tracked::untracked(&self.transcripts).get(session).map(f)
    }
    fn transcript_version(&self, session: &str) -> Option<u64> {
        if session.starts_with("btw:") {
            return crate::plugin_host::native::side::transcript(self, session).map(|t| t.structural_rev());
        }
        Some(self.own_transcript_version(session))
    }
    fn transcript_changed_from(&self, session: &str, since: u64) -> Option<usize> {
        if session.starts_with("btw:") { return None; }
        App::transcript_changed_from(self, session, since)
    }
    fn transcript_change_since(&self, session: &str, since: u64) -> Option<(usize, usize)> {
        App::transcript_change_since(self, session, since)
    }
    fn transcript_source_id(&self) -> u64 {
        rune::Tracked::id(&self.transcripts)
    }
    fn session_directory(&self, session: &str) -> Option<&str> {
        self.session_untracked(session).map(|i| i.directory.as_str())
    }
    fn session_title(&self, session: &str) -> Option<String> {
        let _paused = rune::tracked::Paused::new();
        self.mention_title(session)
    }
    fn is_session_live(&self, session: &str) -> bool {
        state::is_session_live(self, session)
    }
    fn is_session_executing(&self, session: &str) -> bool {
        state::is_session_executing(self, session)
    }
    fn timeline_busy(&self, t: &Transcript) -> bool {
        // Unified busy definition (`App::timeline_live` / `App::session_busy`): covers server
        // running set (with `/api/session/active` retry and SSE overlay), queued/steered/compaction
        // inbox work (`project-avatar-state.ts:98-114`), approval-waiting sub-agents,
        // and unsettled-turn fallback before `/api/session/active` syncs, while keeping settled
        // idle sessions idle (`message-timeline.tsx:468-483,549`, `turn-phase-machine.ts:57`).
        state::is_session_live(self, &t.session)
    }
    fn working_label_for(&self, session: &str) -> Option<&'static str> {
        state::working_label_for(self, session)
    }
    fn is_session_stopped(&self, session: &str) -> bool {
        state::is_session_stopped(self, session)
    }
    fn run_state(&self, session: &str) -> session_view::run_state::SessionRunState {
        state::run_state(self, session)
    }
    fn session_waiting(&self, session: &str) -> Option<session_view::working::Waiting> {
        state::session_waiting(self, session)
    }
    fn background_wait_detail(&self, session: &str) -> Option<String> {
        use opencode_kit::model::JobKind;
        use crate::subagents::activity;

        // The wait tool watches only this session, not its descendants (core/src/tool/plugin/wait.ts).
        let mut counts = [0usize; 3];
        let mut task = None;
        for job in self.running_jobs_untracked().filter(|j| j.session_id == session) {
            match &job.kind {
                JobKind::Subagent { description, .. } => {
                    counts[0] += 1;
                    task = description.lines().map(str::trim).find(|s| !s.is_empty());
                }
                JobKind::CodeMode => counts[1] += 1,
                JobKind::Shell { .. } => counts[2] += 1,
                // Don't present a partial inventory, raw command, path or job ID.
                _ => return None,
            }
        }
        match counts {
            [0, 0, 0] => None,
            [1, 0, 0] if task.is_some() => task.map(str::to_owned),
            [agents, scripts, shells] => Some(activity::summary(agents, scripts, activity::MediaCount::default(), shells).label),
        }
    }
    fn session_revert(&self, session: &str) -> Option<&str> {
        self.session_untracked(session).and_then(opencode_kit::model::SessionInfo::revert)
    }
    fn session_fork(&self, session: &str) -> Option<(i64, Option<usize>)> {
        let info = self.session_untracked(session).filter(|i| i.parent.is_none())?;
        let source_id = info.fork_source()?;
        (source_id != session).then(|| (info.created, self.kernel.slots.untracked(&crate::fork::FORK).fixture_cut(session)))
    }
    fn fork_source(&self, session: &str) -> Option<session_view::timeline::ForkSource> {
        let _paused = rune::tracked::Paused::new();
        Some(match resolve_fork_source(self, session, true)? {
            ForkSourceRef::Known { id, title } => session_view::timeline::ForkSource::Known { id: id.to_owned(), title: title.to_owned() },
            ForkSourceRef::Unloaded { id } => session_view::timeline::ForkSource::Unloaded { id: id.to_owned() },
            ForkSourceRef::Missing => session_view::timeline::ForkSource::Missing,
        })
    }
    fn for_each_tracked_session(&self, f: impl FnMut(&str)) {
        state::for_each_tracked_session(self, f);
    }
    fn expanded(&self) -> &disclosure::Disclosures {
        state::expanded(self)
    }
    fn expanded_mut(&mut self) -> &mut disclosure::Disclosures {
        &mut self.timeline_fx.expanded
    }
    fn copied_state(&self) -> &copied::Copied {
        state::copied_state(self)
    }
    fn copied_state_mut(&mut self) -> &mut copied::Copied {
        &mut self.timeline_fx.copied
    }
    fn working_state(&self) -> &working::Working {
        state::working_state(self)
    }
    fn working_state_mut(&mut self) -> &mut working::Working {
        &mut self.timeline_fx.working
    }
    fn diagrams(&self) -> &diagram::Diagrams {
        state::diagrams(self)
    }
    fn diagrams_mut(&mut self) -> &mut diagram::Diagrams {
        &mut self.timeline_fx.diagram
    }
    fn media_store(&self) -> &session_view::images::MediaStore {
        state::media_store(self)
    }
    fn media_store_mut(&mut self) -> &mut session_view::images::MediaStore {
        &mut self.composer_ext.attach.store
    }
    fn line_hold(&self) -> &line_reveal::Hold {
        state::line_hold(self)
    }
    fn line_hold_mut(&mut self) -> &mut line_reveal::Hold {
        &mut self.timeline_fx.line_hold
    }
    fn ends(&self) -> &jump::Ends {
        state::ends(self)
    }
    fn ends_mut(&mut self) -> &mut jump::Ends {
        &mut self.timeline_fx.ends
    }
    fn invalidate_jump_controls(&self, id: &str) -> bool {
        crate::view::invalidate_session_jump_controls_for(self, id)
    }
    fn math_client(&self) -> Option<&rune_kit::math::Client> {
        Some(self.kernel.slots.untracked(&crate::app::MATH))
    }
    fn fold_user_messages(&self) -> bool {
        self.settings.fold_user
    }
    fn open_link(&mut self, url: &str, tx: &mut Tx) {
        if let Some(id) = crate::deep_links::message_session(url) {
            if tx.button() != rune::PointerButton::Middle {
                crate::deep_links::open_message_session(self, id, tx);
            }
            return;
        }
        let click = match self.settings.file_links {
            settings::FileLinks::SidePanel => crate::files::ReplyFileClick::SidePanel,
            settings::FileLinks::FileManager => crate::files::ReplyFileClick::FileManager,
        };
        crate::files::split::click_reply_link(self, url, click, tx);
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
        if let Some(id) = crate::deep_links::message_session(url) {
            self.open_session_chip_menu(id, press, tx);
            return true;
        }
        crate::files::reply::menu(self, url, press, tx)
    }
    fn transcript_media(&self) -> bool {
        self.settings.transcript_media()
    }
    fn sources_enabled(&self) -> bool {
        self.settings.sources()
    }
    fn reply_video_source(&self, session: &str, url: &str) -> Option<String> {
        crate::files::reply::video(self, session, url)
    }
    fn fullscreen_reply_video(&mut self, name: &str, clip: std::rc::Rc<dyn AsRef<rune::Player>>, tx: &mut Tx) {
        crate::files::split::enter_reply_fullscreen(self, name, clip, tx);
    }
    fn load_reply_video(
        &mut self,
        key: &session_view::media::ClipKey,
        token: u64,
        url: &str,
        _tx: &mut Tx,
    ) -> session_view::media::ReplyMediaLoad {
        crate::files::reply::load_video(self, key, token, url)
    }
    fn reply_media_sources(&self, session: &str, files: &[(&str, Option<&str>)], lookup: bool) -> Vec<Option<String>> {
        crate::files::reply::media_sources(self, session, files, lookup)
    }
    fn load_reply_media(
        &mut self,
        kind: session_view::media::ClipKind,
        key: &session_view::media::ClipKey,
        token: u64,
        path: &str,
        folder: Option<&str>,
        lookup: bool,
        _tx: &mut Tx,
    ) -> session_view::media::ReplyMediaLoad {
        crate::files::reply::load_media(self, kind, key, token, path, folder, lookup)
    }
    fn context_menu(&mut self, at: session_view::images::menu::MenuAt, press: rune::PointerPress, tx: &mut Tx) {
        popup::context::open(self, at, press, tx);
    }
    fn code_links(
        &self,
        session: &str,
        body: &str,
        live: bool,
    ) -> Option<std::rc::Rc<std::collections::HashMap<String, Option<String>>>> {
        state::code_links(self, session, body, live)
    }
    fn code_links_version(&self, session: &str) -> u64 {
        state::code_links_version(self, session)
    }
    fn reply_media_version(&self, session: &str) -> u64 {
        crate::files::reply::media_version(self, session) ^ crate::session::media::version(self, session).rotate_left(32)
    }
    fn reply_media_width(&self) -> f32 {
        let width = self.content_width();
        if self.narrow() || !self.side_open() { return width; }
        let window = self.kernel.slots.untracked(&crate::panels::SIDE).laid_w.get();
        if window <= 0.0 { return width; }
        // The bento uses absolute frames, unlike prose which wraps to the available chat width.
        width.min((self.chat_width(window) - 52.0).max(1.0))
    }
    fn reply_index(&self, session: &str) -> Option<&session_view::media::index::ReplyIndex> {
        crate::session::media::index(self, session)
    }
    fn open_turn_media(&mut self, session: &str, messages: &[String], tx: &mut Tx) -> bool {
        if self.active_session_id() != Some(session) || self.reply_index(session).is_none() {
            return false;
        }
        let Ok(ids) = serde_json::to_string(messages) else { return false };
        plugin_host::open_link(self, &format!("opencode-media:{ids}"), tx)
    }
    fn reply_link_help(url: &str) -> Option<String> {
        crate::files::split::link_tip(url)
    }
    fn reply_link_help_version() -> Option<u64> {
        Some(crate::files::split::link_tip_version())
    }
    fn code_block_actions(p: &palette::Pal, language: Option<&str>, source: &str) -> Vec<rune::El> {
        plugin_host::code_block_actions(p, language, source)
    }
    fn send_request(&self, req: Request) {
        if let Source::Live { requests: Some(r), .. } = rune::Tracked::untracked(&self.source) {
            r.send(req).ok();
        }
    }
    /// Official `packages/app/src/session/composer/timeline-actions.ts:45`: child sessions hide
    /// the Switch model action on error cards.
    fn can_switch_model(&self) -> bool {
        state::can_switch_model(self)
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
        let _paused = rune::tracked::Paused::new();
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
        let _paused = rune::tracked::Paused::new();
        let pk = &self.composer_ext.pickers;
        let cat = pk.catalog_untracked();
        let cur_key = model.key();
        let prev_key = previous.key();
        cat.models.find_key(&cur_key)?;
        cat.models.find_key(&prev_key)?;
        (pk.standard_key(&prev_key) == pk.standard_key(&cur_key))
            .then(|| pk.speed_of(&cur_key).map(str::to_owned))
    }
    fn tool_row_action(&self, p: &palette::Pal, session: &str, call: &session_view::tools::Call) -> Option<rune::El> {
        let _paused = rune::tracked::Paused::new();
        tool_open::action(self, p, session, call)
    }
    fn changed_file_actions(&self, p: &palette::Pal, session: &str, file: session_view::ChangedFile, row: &str) -> Option<rune::El> {
        tool_open::file_actions(self, p, session, file, row)
    }
    fn tool_row_action_version(&self, id: &str) -> u64 {
        state::tool_row_action_version(self, id)
    }
    fn can_open_subagent(&self) -> bool {
        true
    }
    fn resolve_subagent<'a>(
        &'a self,
        parent: &str,
        target: session_view::activity::events::SubagentTarget<'a>,
    ) -> Option<&'a str> {
        state::resolve_subagent(self, parent, target)
    }
    fn subagent_model_ref(&self, child: &str) -> Option<&ModelRef> {
        let info = self.session_untracked(child)?;
        info.model.as_deref().filter(|m| !m.id.is_empty()).or_else(|| {
            // Fall back to the last assistant message's model (region.tsx:565-568).
            let t = rune::Tracked::untracked(&self.transcripts).get(child)?;
            t.messages.iter().rev().find_map(|msg| match msg {
                Message::Assistant(a) => a.model.as_deref().filter(|m| !m.id.is_empty()),
                _ => None,
            })
        })
    }
    fn subagent_run(
        &self,
        parent: &str,
        call: &str,
        child: Option<&str>,
        status: &opencode_kit::model::ToolStatus,
    ) -> agent_rows::Run {
        state::subagent_run(self, parent, call, child, status)
    }
    fn subagent_waiting(&self, child: &str) -> bool {
        state::subagent_waiting(self, child)
    }
    fn has_running_subagent(&self, session: &str) -> bool {
        let _paused = rune::tracked::Paused::new();
        agent_rows::has_shown_running_subagent_row(self, session)
    }
    fn drawn_running_subagent(&self, session: &str, wake_on_match: bool) -> Option<bool> {
        let _paused = rune::tracked::Paused::new();
        let running = agent_rows::has_drawn_running_subagent_row(self, session);
        if running && wake_on_match {
            agent_rows::wake_for_reentered_row(self);
        }
        Some(running)
    }
    fn shell_job_running(&self, shell: &str) -> bool {
        self.running_jobs_untracked().any(|j| {
            matches!(&j.kind, opencode_kit::model::JobKind::Shell { shell_id, .. } if shell_id == shell)
        })
    }
    fn shell_running(&self, shell: &str) -> bool {
        state::shell_running(self, shell)
    }
    fn prefetch_subagent(&self, child: &str) {
        self.prefetch_session(child);
    }
    fn subagent_hover(&self) -> Option<&str> {
        state::subagent_hover(self)
    }
    fn set_subagent_hover(&mut self, call: Option<String>) {
        let next = call.map(|c| (state::active_displayed_session(self).unwrap_or("").to_owned(), c));
        if self.kernel.slots.untracked(&AGENT_HOVER) != &next {
            *self.kernel.slots.get_mut(&AGENT_HOVER) = next;
        }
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
        state::session_ref(self, id)
    }
    fn session_chip_menu(&mut self, id: &str, press: rune::PointerPress, tx: &mut Tx) {
        self.open_session_chip_menu(id, press, tx);
    }
    const HAS_CHIP_PREVIEW: bool = true;
    fn chip_preview(&self) -> Option<&session_view::session_chips::preview::ChipPreview> {
        Some(self.kernel.slots.get(&crate::app::CHIP_PREVIEW))
    }
    fn chip_preview_untracked(&self) -> Option<&session_view::session_chips::preview::ChipPreview> {
        self.kernel.slots.try_untracked(&crate::app::CHIP_PREVIEW)
    }
    fn chip_preview_mut(&mut self) -> Option<&mut session_view::session_chips::preview::ChipPreview> {
        Some(self.kernel.slots.get_mut(&crate::app::CHIP_PREVIEW))
    }
    fn loading_error(&self, session: &str) -> Option<&str> {
        state::loading_error(self, session)
    }
    fn retry_loading(&mut self, session: &str, tx: &mut Tx) {
        self.retry_open(session, tx);
    }
    fn partial_output(&self, session: &str) -> Option<&str> {
        state::partial_output(self, session)
    }
    fn loading_older(&self, session: &str) -> bool {
        state::loading_older(self, session)
    }
    fn more_above(&self, session: &str) -> bool {
        state::more_above(self, session)
    }
    fn on_timeline_near_top(&mut self, session: &str, near_top: bool) -> bool {
        super::pose::on_near_top(self, session, near_top)
    }
    fn timeline_pose_layer_id(&self, p: &palette::Pal, session: &str) -> Option<rune::present::RetainedLayerId> {
        super::pose::layer_id(self, p, session)
    }
    fn on_timeline_selection_change(s: &mut Self, change: &rune::SelectionChange, tx: &mut Tx) {
        quote::selection_changed(s, change, tx);
    }
    fn on_timeline_key(&mut self, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
        crate::keys::timeline_key(self, ev, tx)
    }
    fn find_row_version(&self, row_key: &str) -> u64 {
        state::find_row_version(self, row_key)
    }
    fn find_text_highlights(&self, p: &palette::Pal, row_key: &str) -> Vec<rune::TextHighlight> {
        state::find_text_highlights(self, p, row_key)
    }
    fn find_markdown_highlights(
        &self,
        p: &palette::Pal,
        row_key: &str,
    ) -> Vec<(&[std::ops::Range<usize>], rune_kit::Highlight)> {
        state::find_markdown_highlights(self, p, row_key)
    }
    fn find_row_hits(&self, row_key: &str) -> Option<(&[Vec<std::ops::Range<usize>>], Option<usize>)> {
        state::find_row_hits(self, row_key)
    }
    fn user_menu_open_on(&self, id: &str) -> bool {
        state::user_menu_open_on(self, id)
    }
    fn inline_quotes(&self) -> bool {
        // Enabled in every build channel (`opencode#66823`).
        true
    }
    fn quote_more_open(&self, id: &str) -> bool {
        state::quote_more_open(self, id)
    }
    fn open_quote_more(&mut self, id: String) {
        let sid = state::active_displayed_session(self).map(str::to_owned);
        crate::quote::open_more(self, sid.as_deref(), id);
    }
    fn user_actions(&self, p: &palette::Pal, session: &str, id: &str) -> Option<rune::El> {
        let _paused = rune::tracked::Paused::new();
        if session.starts_with("btw:") { return crate::plugin_host::native::side::actions(self, p, session, id); }
        rewind::user_actions(self, p, session, id)
    }
    fn user_actions_version(&self, session: &str, id: &str) -> u64 {
        let _paused = rune::tracked::Paused::new();
        if session.starts_with("btw:") { return crate::plugin_host::native::side::action_stamp(self, session, id); }
        rewind::user_actions_version(self, session, id)
    }
    fn user_status(&self, p: &palette::Pal, id: &str) -> Option<rune::El> {
        let _paused = rune::tracked::Paused::new();
        send_failed::footer(self, p, id)
    }
    fn user_status_version(&self, id: &str) -> u64 {
        state::user_status_version(self, id)
    }
    fn inbox_for(&self, session: &str) -> Option<&Inbox> {
        state::inbox_for(self, session)
    }
    fn queued_compaction(&self, session: &str) -> Option<&str> {
        state::queued_compaction(self, session)
    }
    fn pending_steer_label(&self, item: &opencode_kit::model::InboxItem) -> String {
        queue::pending_label(item)
    }
    fn turn_tail_extra(&self, p: &palette::Pal, session: &str, turn: &str) -> Option<rune::El> {
        let _paused = rune::tracked::Paused::new();
        background::hint(self, p, session, turn)
    }
    fn turn_tail_extra_version(&self, session: &str) -> Option<(&str, u64)> {
        state::turn_tail_extra_version(self, session)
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
        state::secret_form_pending(self, call_id, name)
    }
    fn secret_draft(&self, form_id: &str) -> Option<&session_view::dock::secret::Draft> {
        state::secret_draft(self, form_id)
    }
    fn secret_draft_mut(
        &mut self,
        form_id: &str,
        default_scope: opencode_kit::model::EnvSecretScope,
    ) -> Option<&mut session_view::dock::secret::Draft> {
        Some(
            self.kernel
                .slots
                .get_mut(&crate::question::QUESTION)
                .secret
                .draft_mut(form_id, default_scope),
        )
    }
    fn secret_save(&mut self, req: session_view::dock::secret::SaveRequest, _tx: &mut Tx) {
        self.save_secret_form(req);
    }
    fn secret_dismiss(&mut self, form_id: &str, _tx: &mut Tx) {
        self.kernel.slots.get_mut(&crate::question::QUESTION).secret.forget(form_id);
        self.dismiss_form(form_id);
    }
}
