//! Shared OpenCode session timeline (`p255`).
//!
//! Renders an [`opencode_kit::model::Transcript`] in a virtualized, bottom-following timeline with
//! user bubbles (long-prompt folding, `@` mention badges, quote cards, images, hover copy),
//! assistant turns (Markdown, `genui`, Mermaid diagrams, reasoning, folded tool groups, subagent
//! cards, question rows, inline images, turn errors/retries, compactions, notices, streamed line
//! reveal, Working/Copy/Interrupted tail), linear bottom fade, two-layer live overlay scroll bar,
//! and "Jump to latest", with no OpenCode (Rune)-only shell or side-panel assumptions inside.

#![forbid(unsafe_code)]

pub use opencode_runtime::detail;
pub use opencode_ui::keymap::base as keymap;
pub use opencode_ui::{dialog, focus, inline, keycap, odometer, palette, portal, roll, scroller, sheet, themes, virtual_key};

pub mod activity;
pub mod arrivals;
pub mod compaction;
pub mod composer;
pub mod copied;
pub mod diagram;
pub mod disclosure;
pub mod experiments;
pub mod dock;
pub mod fold;
pub mod follow;
pub mod genui;
pub mod images;
pub mod media;
mod video;
pub mod jump;
pub mod knobs;
pub mod line_reveal;
pub mod popover;
pub mod question_row;
pub mod recall;
pub mod returning;
pub mod run_state;
pub mod session_chips;
pub mod sources_chip;
pub mod style;
pub mod subagent_card;
mod table_fmt;
pub mod timeline;
pub mod title;
pub mod tools;
pub mod turn_diff;
pub mod turn_errors;
pub mod turns;
pub mod usage;
pub use timeline::group_hash::{code_wrap_entry_hash, for_each_code_wrap_row};
pub use timeline::user_markdown;
pub use tools::fallback::ScriptFileFallback;

/// Trims UI-thread timeline and tool TLS caches to active session(s) (`keep_sessions`), shrinking
/// map/buffer capacities while keeping active sessions warm for 0 ms resume.
/// Pass `full_rest = true` on `App::on_rest` idle passes and `false` on periodic maintenance.
pub fn trim_caches_at_rest(keep_sessions: Option<&[&str]>, full_rest: bool) {
    timeline::rest_trim(keep_sessions, full_rest);
    tools::rest_trim(keep_sessions, full_rest);
}

/// Active 30-second UI-thread TLS trim: retains per-session timeline caches and execute-code
/// `VIEWABLE` sets against all open/kept sessions (preserving 0 ms tab switches and keeping
/// visible active tool diffs warm; tool byte LRUs trim on 5-minute maintenance and full rest).
pub fn trim_caches_active(keep_sessions: &[&str]) {
    timeline::retain_sessions(keep_sessions);
    tools::plain::retain_viewable_sessions(keep_sessions);
}

/// Trims inline tool diff TLS caches (`OPEN_DIFFS`, `CHAINED_DIFFS`, `DIFF_PREP_CACHE`) on tab switch.
pub fn trim_diff_caches() { tools::trim_diff_caches(); }

/// Immediately drops closed/hibernated `session_ids` from timeline and tool TLS caches.
pub fn forget_sessions(session_ids: &[String]) {
    if session_ids.is_empty() {
        return;
    }
    timeline::forget_sessions(session_ids);
    tools::forget_sessions(session_ids);
}
pub mod user_parts;
pub mod user_quotes;
pub mod working;

use std::ops::Range;

use opencode_kit::client::Request;
use opencode_kit::model::{Inbox, InboxItem, ModelRef, ToolStatus, Transcript};
use rune::{Cx, El, SelectionChange, TextHighlight, Tx, col};
use rune_knobs::Knobs;

mod view_state;
pub use view_state::ViewState;

/// The path base used by each kind of timeline file row.
pub enum ChangedFile {
    /// An inline tool result and the call whose snapshot can disambiguate it.
    Edit { path: String, call: String },
    /// A Git snapshot path, relative to the worktree.
    Turn(String),
}

/// Host state and callbacks required by interactive timeline parts and overlays.
pub trait TimelineHost: Sized + 'static {
    fn knobs(&self) -> &Knobs;
    fn clock(&self) -> f64;
    /// Current display refresh rate in Hz when the host knows it (e.g. from Rune's
    /// `FrameEncoded::refresh_hz`), used to pace streaming text bursts at the display's cadence
    /// rather than Desktop's fixed 24 ms timer. `None` keeps the 24 ms fallback.
    fn display_hz(&self) -> Option<f64> {
        None
    }
    /// Window-scoped settled rendering tier (`Cx::render_tier`), or `None` while probing /
    /// awaiting CPU-first handover or in an unclassified runtime.
    fn render_tier(&self) -> Option<rune::RenderTier> {
        None
    }
    /// Whether this host is settled on a software rendering tier (`SoftwareCpu`, `SoftwareGpu`,
    /// or permanent web `CpuCanvas`). Returns `false` on hardware GPUs and while the tier is
    /// still `None` (probing / pending handover).
    fn is_settled_software(&self) -> bool {
        crate::style::permanent_cpu_canvas()
            || self.render_tier().is_some_and(rune::RenderTier::is_software)
    }
    /// Whether decorative streaming reveals and incidental shimmer/fade/spring loops should adapt
    /// for a settled software renderer: `true` only when settled on software and the user has NOT
    /// explicitly enabled `smoothTimelineV2`. Always `false` on hardware GPUs and pending handover
    /// frames. Callers must still check [`Self::reduced_motion`] first so reduced motion wins.
    fn software_decorative_reduced(&self) -> bool {
        self.is_settled_software() && !self.smooth_timeline()
    }
    /// Raw wall-clock snapshot, without a reactive subscription. Labels use the coarse clocks.
    fn now_ms(&self) -> i64 {
        0
    }
    /// Explicit non-subscribing read, also for hosts whose legacy `now_ms` still tracks reads.
    fn now_ms_untracked(&self) -> i64 {
        self.now_ms()
    }
    fn now_minute_ms(&self) -> i64 {
        self.now_ms().div_euclid(60_000) * 60_000
    }
    fn now_second_ms(&self) -> i64 {
        self.now_ms().div_euclid(1_000) * 1_000
    }
    fn reduced_motion(&self) -> bool {
        false
    }
    /// Animate a live delivery's Pending label in addition to its row geometry.
    fn smooth_timeline(&self) -> bool {
        false
    }
    /// Whether scroll-to-bottom glides should animate: preserves scroll physics on default settled
    /// software renderers while honoring `reduced_motion` and explicit `smoothTimelineV2 = false`.
    fn smooth_scroll(&self) -> bool {
        !self.reduced_motion() && (self.smooth_timeline() || self.software_decorative_reduced())
    }
    /// Settings › Experimental › Timeline icon tiles: draw standalone subagents, background
    /// scripts, shells, and notices on unified 22 pt outline icon tiles.
    fn timeline_tiles(&self) -> bool {
        false
    }

    fn active_session_id(&self) -> Option<&str>;
    /// The outgoing timeline can stay on screen while the active session loads.
    fn displayed_session_id(&self) -> Option<&str> {
        self.active_session_id()
    }
    /// Whether `active_session_id()`'s timeline is currently visible on screen (not covered by a
    /// full-page surface such as Settings), so streaming pacers pause wakes and snap unwatched
    /// bytes cleanly while occluded.
    fn is_timeline_visible(&self) -> bool {
        true
    }
    fn transcript(&self, _session: &str) -> Option<&Transcript> {
        None
    }
    fn with_transcript<R>(&self, session: &str, f: impl FnOnce(&Transcript) -> R) -> Option<R> {
        Self::transcript(self, session).map(f)
    }
    /// A number that moves whenever session `session`'s transcript may have changed (a
    /// `Tracked` cell's version), so the timeline keeps its projection while it holds. `None`,
    /// the default: the host can't say, and the timeline projects its rows on every build.
    fn transcript_version(&self, _session: &str) -> Option<u64> { None }
    /// Session `session`'s first message that may have changed since `transcript_version` read
    /// `since` (past the end when none did). `None`, the default: the host can't say, and every
    /// span's messages are compared.
    fn transcript_changed_from(&self, _session: &str, _since: u64) -> Option<usize> { None }
    /// `(prepended, dirty_from)` since `since` in current indices (`prepended == 0` when none).
    fn transcript_change_since(&self, s: &str, since: u64) -> Option<(usize, usize)> { self.transcript_changed_from(s, since).map(|at| (0, at)) }
    /// Stable identity of the host's active transcript store (e.g. a per-server `Tracked` cell id),
    /// disambiguating thread-local session caches across servers that share a session id.
    fn transcript_source_id(&self) -> u64 {
        0
    }
    fn session_directory(&self, _session: &str) -> Option<&str> {
        None
    }

    /// Save the original bytes, not the cleaned/shortened text in the console. Resolve the
    /// result on press, so a closed card retains neither a second copy nor an open file.
    fn save_tool_output(&mut self, session: &str, id: &str, tx: &mut rune::Tx) {
        let Some(raw) = tools::raw_output(self, session, id) else { return };
        #[cfg(not(target_arch = "wasm32"))]
        {
            let options = rune::FileDialogOptions { title: opencode_i18n::t!("rune.scale.save").into(), file_name: Some("output.txt".into()), ..Default::default() };
            tx.save_file(options, move |s: &mut Self, answer, _| match answer {
                Ok(Some(path)) => {
                    let report = s.output_save_reporter();
                    if let Err(e) = rune::task::spawn("save-tool-output", move || {
                        if let Err(e) = tools::save::write_atomic(&path, raw.as_bytes()) {
                            report(e.to_string());
                        }
                    }) { s.output_save_failed(e.to_string()); }
                }
                Err(e) => s.output_save_failed(e.to_string()),
                Ok(None) => {}
            });
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = tx;
            if let Err(e) = opencode_kit::client::save_download("output.txt", &raw) { self.output_save_failed(e); }
        }
    }

    fn output_save_failed(&mut self, reason: String) { std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("save output: {reason}\n")).ok(); }
    fn output_save_reporter(&mut self) -> Box<dyn FnOnce(String) + Send> { Box::new(|why| { std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("save output: {why}\n")).ok(); }) }
    fn session_title(&self, _session: &str) -> Option<String> {
        None
    }
    /// Hosts with a local outbox can exclude undelivered bubbles from run status.
    fn timeline_busy(&self, transcript: &opencode_kit::model::Transcript) -> bool { transcript.busy() }

    fn is_session_live(&self, session: &str) -> bool {
        Self::with_transcript(self, session, Transcript::busy).unwrap_or(false)
    }
    /// Whether `session`'s own server execution is currently active (matching official
    /// `data.session.status(id) === "running"`), excluding undelivered local inbox prompts and
    /// descendant subagents.
    fn is_session_executing(&self, session: &str) -> bool {
        !self.is_session_stopped(session) && self.is_session_live(session)
    }
    fn is_session_stopped(&self, _session: &str) -> bool {
        false
    }
    /// What session `session`'s run is doing: the one answer the turn's tail reads (Working's
    /// words, Move to background, Copy and Interrupted). Hosts that can stop runs or move work
    /// to the background say so here.
    fn run_state(&self, session: &str) -> run_state::SessionRunState {
        run_state::derive(self, session)
    }
    /// The words in place of "Working" under a session that is still being started (Desktop's
    /// `PreparingSession` status line: "Creating worktree", "Starting session").
    fn working_label_for(&self, _session: &str) -> Option<&'static str> {
        None
    }
    /// What session `session` waits on the user for, which its status line says
    /// (`timeline-next/status.ts`): a permission, or an answer to a question.
    fn session_waiting(&self, _session: &str) -> Option<working::Waiting> {
        None
    }
    /// Short description of the work an explicit background wait is watching.
    fn background_wait_detail(&self, _session: &str) -> Option<String> { None }
    fn session_revert(&self, _session: &str) -> Option<&str> { None }
    fn session_fork(&self, _session: &str) -> Option<(i64, Option<usize>)> { None }
    fn fork_source(&self, _session: &str) -> Option<timeline::ForkSource> { None }
    fn for_each_tracked_session(&self, mut f: impl FnMut(&str)) {
        if let Some(id) = Self::active_session_id(self) {
            f(id);
        }
    }

    /// Whether a plugin renders fenced code blocks of `language` (Desktop's `CodeBlock`): a
    /// reply's ```` ```ui ```` outlines draw as parts only while one does.
    fn code_block_lang(&self, language: &str) -> bool {
        language == "ui"
    }
    /// The plugin's view of one such block, `code` its source between the fences, `key` its
    /// place in the reply; `native` is the host's own view of it (an outline), which the plugin
    /// places (`ui.genUi`), and `version` changes whenever `native` would. None keeps the
    /// block as code.
    #[allow(clippy::too_many_arguments)]
    fn code_block(&self, _p: &palette::Pal, _language: &str, _key: &str, _code: &str, _streaming: bool, _version: u64, native: El) -> Option<El> {
        Some(native)
    }

    fn expanded(&self) -> &disclosure::Disclosures;
    fn expanded_mut(&mut self) -> &mut disclosure::Disclosures;

    fn copied_state(&self) -> &copied::Copied;
    fn copied_state_mut(&mut self) -> &mut copied::Copied;

    fn working_state(&self) -> &working::Working;
    fn working_state_mut(&mut self) -> &mut working::Working;

    fn diagrams(&self) -> &diagram::Diagrams;
    fn diagrams_mut(&mut self) -> &mut diagram::Diagrams;

    fn media_store(&self) -> &images::MediaStore;
    fn media_store_mut(&mut self) -> &mut images::MediaStore;

    fn line_hold(&self) -> &line_reveal::Hold;
    fn line_hold_mut(&mut self) -> &mut line_reveal::Hold;

    fn ends(&self) -> &jump::Ends;
    fn ends_mut(&mut self) -> &mut jump::Ends;
    /// Invalidates the mounted jump-controls `RetainedRegion` for displayed session `id` when
    /// `jump-latest` visibility flips without affecting `at_end` or outer timeline state.
    fn invalidate_jump_controls(&self, _id: &str) -> bool { false }

    /// This window's display math client (`rune_kit::math::Client`): its wake when an equation
    /// finishes rendering, and its say in when cached bitmaps go. `None`: the host doesn't follow
    /// renders, and equations show once something else builds their row.
    fn math_client(&self) -> Option<&rune_kit::math::Client> {
        None
    }

    fn fold_user_messages(&self) -> bool { true }
    /// A sent prompt shows its quotes and comments inline in its bubble (`user_quotes`) in every
    /// build (`packages/session-ui/src/message/message-content.tsx`, `opencode#66823`).
    fn inline_quotes(&self) -> bool {
        true
    }
    /// Desktop supplies contextual actions and resolves media on the session's own machine.
    fn reply_link_menu(&mut self, _url: &str, _press: rune::PointerPress, _tx: &mut Tx) -> bool { false }
    /// Settings › Experimental › Media in the timeline (`general.transcriptMedia`, `opencode#68464`).
    fn transcript_media(&self) -> bool { false }
    fn sources_enabled(&self) -> bool { self.knobs().get(&crate::knobs::SOURCES_ENABLED) > 0.5 }
    fn reply_video_source(&self, _session: &str, _url: &str) -> Option<String> { None }
    /// Borrow the playing timeline clip for the host's full-screen viewer.
    fn fullscreen_reply_video(&mut self, _name: &str, _clip: std::rc::Rc<dyn AsRef<rune::Player>>, _tx: &mut Tx) {}
    fn load_reply_video(&mut self, _key: &media::ClipKey, _token: u64, _url: &str, _tx: &mut Tx) -> media::ReplyMediaLoad { media::ReplyMediaLoad::Failed }
    /// Display paths for a gallery's clips in order, or `None` while checking or missing.
    /// This read performs no disk or network I/O.
    fn reply_media_sources(&self, _session: &str, _files: &[(&str, Option<&str>)], _lookup: bool) -> Vec<Option<String>> { Vec::new() }
    /// Changes when a gallery's sources or available width change.
    fn reply_media_version(&self, _session: &str) -> u64 { 0 }
    fn reply_media_width(&self) -> f32 { self.content_width() }
    fn reply_index(&self, _session: &str) -> Option<&media::index::ReplyIndex> { None }
    /// Return false to let the gallery expand inline when a host has no Media panel.
    fn open_turn_media(&mut self, _session: &str, _messages: &[String], _tx: &mut Tx) -> bool { false }
    /// Verifies and resolves a video or audio file strictly on an explicit user click on Play.
    fn load_reply_media(&mut self, _kind: media::ClipKind, _key: &media::ClipKey, _token: u64, _path: &str, _folder: Option<&str>, _lookup: bool, _tx: &mut Tx) -> media::ReplyMediaLoad { media::ReplyMediaLoad::Failed }

    fn open_link(&mut self, _url: &str, _tx: &mut Tx) {}
    /// Opens a validated external URL in the user's browser (`platform.openExternal`, `<a target="_blank">`).
    fn open_external(&mut self, url: &str, tx: &mut Tx) {
        self.open_link(url, tx);
    }
    /// A right-click in the timeline on `at`: a message, an image, or an image in a message.
    /// By default an image gets its own items (`images::menu`) and a message nothing.
    fn context_menu(&mut self, at: images::menu::MenuAt, press: rune::PointerPress, tx: &mut Tx) {
        images::menu::open_default(self, at, press, tx);
    }
    /// Opens the file at `path` in its default app (an image's Open in Preview).
    fn open_file(&mut self, path: std::path::PathBuf) {
        images::menu::open_with_system(&path);
    }
    /// Shows the file at `path` selected in the file manager (Desktop's `revealPath`); false
    /// when it couldn't.
    fn reveal_file(&mut self, path: &std::path::Path) -> bool {
        images::menu::reveal_with_system(path)
    }
    /// The output the host read from shell shell while its console shows (`tools::shell_follow`).
    fn shell_output(&self, _shell: &str) -> Option<&str> { None }
    /// Changes whenever any [`TimelineHost::shell_output`] does, so the rows showing them build again.
    fn shell_output_version(&self) -> u64 { 0 }
    /// Live background [`opencode_kit::model::JobInfo`] for `job_id`, when still running.
    fn running_job(&self, _job_id: &str) -> Option<opencode_kit::model::JobInfo> { None }
    fn reply_link_help(_url: &str) -> Option<String> {
        None
    }
    /// Changes whenever [`TimelineHost::reply_link_help`] may return a different tooltip for the
    /// same URL (for example when the open session's directory or known file list changes).
    /// Returning `None` leaves Markdown link tooltips unkeyed so custom dynamic implementations
    /// stay fresh without explicit invalidation.
    fn reply_link_help_version() -> Option<u64> {
        None
    }
    /// The inline code in finished reply `body` that names a file the host found, mapped to an
    /// optional hover tooltip shown when the resolved target differs from what was written
    /// (Desktop's `markInlineCode`); `None` while there is none or the reply streams.
    fn code_links(&self, _session: &str, _body: &str, _live: bool) -> Option<std::rc::Rc<std::collections::HashMap<String, Option<String>>>> {
        None
    }
    /// Changes whenever a [`TimelineHost::code_links`] answer may have, so rows with code build again.
    fn code_links_version(&self, _session: &str) -> u64 {
        0
    }
    /// A reply's Markdown as the host wants it drawn, e.g. its own ids made links; `None` draws
    /// it as written. Find highlights index the text as written, so a host that rewrites
    /// shouldn't also use find.
    fn rewrite_markdown(_src: &str) -> Option<String> {
        None
    }
    /// Extra hover buttons for a finished code block in `language` holding `source`, drawn left
    /// of its Copy button (a host's plugins' code block actions). Markdown draws code blocks
    /// without the host's state, so these come from what the host registered up front.
    fn code_block_actions(_p: &palette::Pal, _language: Option<&str>, _source: &str) -> Vec<El> {
        Vec::new()
    }
    fn send_request(&self, _req: Request) {}
    fn can_switch_model(&self) -> bool {
        false
    }
    fn switch_model(&mut self, _tx: &mut Tx) {}
    /// Returns focus to the composer after a keyboard-triggered Jump to latest (`virtualizer.tsx:1171`).
    fn focus_composer(&mut self, _tx: &mut Tx) {}
    fn model_name(&self, model: &ModelRef) -> String {
        if model.id.is_empty() {
            model.provider.clone()
        } else {
            model.id.clone()
        }
    }
    /// If switching from `previous` to `model` is a speed change on the same base model, returns
    /// `Some(Some(speed_id))` for a named speed or `Some(None)` for standard speed (`opencode#69456`).
    fn model_speed_switch(&self, _model: &ModelRef, _previous: &ModelRef) -> Option<Option<String>> {
        None
    }
    /// A button beside call `call`'s row in session `session`: it opens what the call touched in
    /// the host's side panel (a read file at its lines); `None` for none. A press on the row
    /// itself opens the call inline. Rest its glyph hidden with `group_opacity(0.0, 1.0)`, so it
    /// shows while the tool is hovered and stays pressable. Edit cards use `changed_file_actions` instead.
    fn tool_row_action(&self, _p: &palette::Pal, _session: &str, _call: &tools::Call) -> Option<El> {
        None
    }
    /// An optional 24 pt menu button for a non-deleted inline edit or Changed files row.
    fn changed_file_actions(&self, _p: &palette::Pal, _session: &str, _file: ChangedFile, _row: &str) -> Option<El> {
        None
    }
    /// Included in a tool row's memo key: what [`Self::tool_row_action`] shows for call `id` can
    /// change without the call changing.
    fn tool_row_action_version(&self, _id: &str) -> u64 {
        0
    }

    fn can_open_subagent(&self) -> bool {
        false
    }
    /// The subagent call whose row the pointer is over (`subagent_card`), whose chevron slides in
    /// as Desktop's `task-tool-action` does; `None` without one, or in a host that doesn't track it.
    fn subagent_hover(&self) -> Option<&str> {
        None
    }
    fn set_subagent_hover(&mut self, _call: Option<String>) {}
    fn resolve_subagent<'a>(&'a self, _parent: &str, target: activity::events::SubagentTarget<'a>) -> Option<&'a str> {
        target.confirmed()
    }
    /// The resolved child's model, used for its timeline tile even after the run finishes.
    fn subagent_model_ref(&self, _child: &str) -> Option<&ModelRef> {
        None
    }
    fn subagent_run(&self, _parent: &str, _call: &str, _child: Option<&str>, status: &ToolStatus) -> subagent_card::Run {
        subagent_card::Run::from_status(status)
    }
    /// Whether child session `child` (or a subagent below it) has an open permission or question
    /// waiting on the user.
    fn subagent_waiting(&self, _child: &str) -> bool {
        false
    }
    /// Whether `session` has a running subagent row whose live elapsed timer may need refreshing.
    fn has_running_subagent(&self, _session: &str) -> bool {
        false
    }
    /// Whether `session`'s drawn window holds a running subagent row (`None` falls back to
    /// `Marks::has_drawn_subagent_row`). `wake_on_match` clears quiet poll caches on re-entry.
    fn drawn_running_subagent(&self, _session: &str, _wake_on_match: bool) -> Option<bool> { None }
    /// Whether background shell `shell` is currently running on the server.
    fn shell_running(&self, _shell: &str) -> bool {
        false
    }
    /// A live job owns this shell independently of its launching call.
    fn shell_job_running(&self, _shell: &str) -> bool { false }
    fn prefetch_subagent(&self, _child: &str) {}
    fn open_subagent(&mut self, _parent: &str, _child: &str, _title: &str, _agent: &str, _tx: &mut Tx) {}
    /// Whether a session mention's badge in a prompt opens that session ([`open_session`]).
    ///
    /// [`open_session`]: TimelineHost::open_session
    fn can_open_session(&self) -> bool {
        false
    }
    fn open_session(&mut self, _id: &str, _tx: &mut Tx) {}
    /// What session `id`, named in a reply or a prompt, stands for: `None` while the host doesn't
    /// know it, and for good when the server doesn't either, so it stays text. A host that
    /// looks one up remembers asking, as this runs on every build of the row.
    fn session_ref(&self, _id: &str) -> Option<session_chips::SessionRef> {
        None
    }
    /// A right-click on the chip of session `id` (`session_chips`): its menu at `press`.
    fn session_chip_menu(&mut self, _id: &str, _press: rune::PointerPress, _tx: &mut Tx) {}
    /// Whether this host mounts [`session_chips::preview::view`] for rich session-chip hover cards.
    const HAS_CHIP_PREVIEW: bool = false;
    fn chip_preview(&self) -> Option<&session_chips::preview::ChipPreview> {
        None
    }
    /// Non-subscribing read for polls and hover/dismiss handlers.
    fn chip_preview_untracked(&self) -> Option<&session_chips::preview::ChipPreview> {
        self.chip_preview()
    }
    fn chip_preview_mut(&mut self) -> Option<&mut session_chips::preview::ChipPreview> {
        None
    }

    fn loading_error(&self, _session: &str) -> Option<&str> {
        None
    }
    /// The loading row's Retry, after `loading_error`: read the messages again.
    fn retry_loading(&mut self, _session: &str, _tx: &mut Tx) {}
    fn partial_output(&self, _session:&str) -> Option<&str>{None}
    fn loading_older(&self, _session: &str) -> bool {
        false
    }
    fn more_above(&self, _session: &str) -> bool {
        false
    }
    /// Whether an assistive client reads the window: what only a screen reader uses (a turn's
    /// heading) is built only then, and costs nothing without one. A change re-runs the rows.
    fn assistive(&self) -> bool {
        true
    }
    fn on_timeline_near_top(&mut self, _session: &str, _near_top: bool) -> bool { false }
    fn timeline_pose_layer_id(&self, p: &palette::Pal, session: &str) -> Option<rune::present::RetainedLayerId> {
        (!self.assistive()).then(|| timeline::pose_layer_id(1, session, p, scroller::device_scale()))
    }
    fn on_timeline_selection_change(_s: &mut Self, _change: &SelectionChange, _tx: &mut Tx) {}
    /// Key handler checked on the timeline viewport ahead of Rune's `caret_browsing` keys when
    /// the chat timeline holds focus (`tx.focused() == Some("timeline")`).
    fn on_timeline_key(&mut self, _ev: &rune::KeyEvent, _tx: &mut Tx) -> bool {
        false
    }

    fn find_row_version(&self, _row_key: &str) -> u64 {
        0
    }
    fn find_text_highlights(&self, _p: &palette::Pal, _row_key: &str) -> Vec<TextHighlight> {
        Vec::new()
    }
    fn find_markdown_highlights(&self, _p: &palette::Pal, _row_key: &str) -> Vec<(&[Range<usize>], rune_kit::Highlight)> {
        Vec::new()
    }
    #[allow(clippy::type_complexity)]
    fn find_row_hits(&self, _row_key: &str) -> Option<(&[Vec<Range<usize>>], Option<usize>)> {
        None
    }

    fn user_glow_at(&self, _id: &str) -> Option<f64> {
        None
    }
    fn user_menu_open_on(&self, _id: &str) -> bool {
        false
    }
    fn quote_more_open(&self, id: &str) -> bool {
        Self::expanded(self).contains(&format!("quote-more:{id}"))
    }
    fn open_quote_more(&mut self, id: String) {
        Self::expanded_mut(self).insert(format!("quote-more:{id}"));
    }
    /// A delivered prompt's actions after Copy in its hover footer (`timeline::user_action_button`s,
    /// such as Fork and Undo); its menu opens from a right-click. `None` for none.
    fn user_actions(&self, _p: &palette::Pal, _session: &str, _id: &str) -> Option<El> { None }
    /// Included in the user-row memo key: [`Self::user_actions`] can change without the message.
    fn user_actions_version(&self, _session: &str, _id: &str) -> u64 { 0 }
    /// Delivery status belongs below its own bubble, even inside a run of user messages.
    fn user_status(&self, _p: &palette::Pal, _id: &str) -> Option<El> { None }
    /// Included in the user-row memo key; a receipt can change without changing the message.
    fn user_status_version(&self, _id: &str) -> u64 { 0 }

    fn inbox_for(&self, _session: &str) -> Option<&Inbox> {
        None
    }
    fn queued_compaction(&self, _session: &str) -> Option<&str> {
        None
    }
    fn pending_steer_label(&self, item: &InboxItem) -> String {
        item.text.clone()
    }
    /// What sits beside the status line in a turn's lane, 8 after its words and centred on it
    /// (OpenCode (Rune)'s "Move to background" hint).
    fn turn_tail_extra(&self, _p: &palette::Pal, _session: &str, _turn: &str) -> Option<El> {
        None
    }
    /// The owning prompt id and stamp, including while the extra fades on a sealed turn.
    fn turn_tail_extra_version(&self, _session: &str) -> Option<(&str, u64)> {
        None
    }
    /// Extra elements rendered beneath an assistant turn's footer (`session.message.footer`).
    fn message_footer(&self, _p: &palette::Pal, _info: &timeline::MessageFooterInfo<'_>) -> Vec<El> {
        Vec::new()
    }
    /// Memo invalidation stamp for [`Self::message_footer`]. Returning `0` when no plugin registers
    /// `session.message.footer` keeps finished turn footers cached without extra rebuilds.
    fn message_footer_version(&self) -> u64 {
        0
    }
    /// Row key briefly pulse-highlighted on `session` after a programmatic timeline jump.
    fn timeline_highlighted_row(&self, _session: &str) -> Option<&str> {
        None
    }

    /// Settings › Preferences › Timeline detail: what of a turn's work shows, and how.
    fn timeline_detail(&self) -> detail::Detail {
        detail::Detail::default()
    }
    /// Settings › Preferences › Changed files: a finished turn lists the files it changed.
    fn turn_diffs(&self) -> bool {
        false
    }
    /// The server's `full_codemode` flag (`GET /api/experimental/flag`, `opencode#66509`):
    /// gates script file diffs/counts and enables the flat execute layout.
    fn full_codemode(&self, _session: &str) -> bool {
        false
    }
    fn mcp_apps_enabled(&self, _session: &str) -> bool { false }
    fn mcp_apps_stamp(&self, _session: &str) -> u64 { 0 }
    fn render_mcp_apps(&self, _p: &palette::Pal, _session: &str, _call: &tools::Call<'_>) -> Option<El> { None }
    fn mcp_apps_height(&self, _session: &str, _call: &tools::Call<'_>) -> f32 { 0.0 }

    /// Settings › Experimental › New Code Mode timeline (`opencode#67515`): flatten Code Mode
    /// `execute` scripts into native timeline rows even when `full_codemode` is enabled.
    fn flatten_code_mode(&self) -> bool {
        false
    }
    /// Settings › Preferences › Wrap code blocks (`general.wrapCodeBlocks`, anomalyco/opencode#64545).
    fn wrap_code_blocks(&self) -> bool {
        false
    }
    /// Per-block code-wrap overrides keyed by `"{row_key}:{block_index}"`.
    fn code_wrap_overrides(&self) -> Option<&std::collections::HashMap<String, bool>> {
        None
    }
    /// Order-independent stamp of code-wrap overrides affecting `session` (`0` when none apply).
    /// Hosts tracking per-session ownership should override this in O(1) to avoid scanning all
    /// overrides and invalidating unrelated sessions.
    fn code_wrap_session_stamp(&self, _session: &str) -> u64 { timeline::group_hash::code_wrap_session_stamp(self.code_wrap_overrides()) }
    /// Order-independent `(stamp, has_unwrap)` for code-wrap overrides scoped to `row_key`.
    fn code_wrap_row_info(&self, row_key: &str) -> (u64, bool) { timeline::group_hash::code_wrap_row_info(self.code_wrap_overrides(), row_key) }
    /// Sets or clears a per-block code-wrap override (`None` resumes following `wrap_code_blocks`).
    fn set_code_wrap_override(&mut self, _key: String, _override: Option<bool>) {}
    /// The diff of session `session`'s run from prompt `from`, for Changed files; a host loads
    /// it when first asked.
    fn turn_diff(&self, _session: &str, _from: &str) -> turn_diff::State<'_> {
        turn_diff::State::Failed
    }
    /// Loads that diff again after a failure.
    fn retry_turn_diff(&mut self, _session: &str, _from: &str) {}
    /// Fallback content for a script file change that arrived without an inline `patch`.
    /// When `request_load` is true (the row is expanded) and the file is not yet loaded, the host
    /// may queue an async read and return [`ScriptFileFallback::Loading`].
    fn script_file_fallback(
        &self,
        _session: &str,
        _msg: &str,
        _path: &str,
        _request_load: bool,
    ) -> ScriptFileFallback<'_> {
        ScriptFileFallback::Unloaded
    }
    /// Monotonic version bumped whenever a script fallback file starts, finishes loading, or
    /// changes state in `session`, invalidating open fallback rows without idle repaint churn.
    fn script_file_version(&self, _session: &str) -> u64 {
        0
    }
    /// Starts (or retries) an asynchronous read of `path` for `session`.
    fn load_script_file(&mut self, _session: &str, _path: &str) {}
    /// Releases any script-fallback cache pin held for `path` when its row collapses.
    fn unpin_script_file(&mut self, _session: &str, _path: &str) {}
    /// Whether [`Self::open_script_file`] can open a script-changed file in the host's file viewer.
    fn can_open_script_file(&self) -> bool {
        false
    }
    /// Opens `path` (workspace-relative or absolute) in the host's file viewer.
    fn open_script_file(&mut self, _session: &str, _path: &str, _tx: &mut Tx) {}
    /// The key of the pane the timeline scrolls in, header and composer included: Desktop's
    /// timeline viewport runs under both, and Jump to latest shows past its height from the end.
    /// Rune measures it as the timeline scrolls, so no view reads it. None: the timeline's own.
    fn timeline_frame(&self) -> Option<&'static str> {
        None
    }
    /// Settings › Preferences › Background activity: where the pills over the composer sit.
    fn lane_align(&self) -> jump::Align {
        jump::Align::Start
    }
    /// Whether a raised composer-surface card (`Pal::ring_out(p.bg_base)` + `p.raised`) sits
    /// directly below `timeline-area`'s bottom edge, so `JumpStyle::ComposerTab` can dock flush
    /// onto its top rim; `false` falls back to a self-contained closed capsule.
    fn composer_rim_card(&self) -> bool {
        false
    }
    /// Settings › Preferences › Timeline width: the column the timeline draws at.
    fn content_width(&self) -> f32 {
        style::CONTENT_W
    }
    /// Pending primary-session `env-secret` form matching `call_id` or `name` (`request_secret`).
    fn secret_form_pending(&self, _call_id: &str, _name: &str) -> Option<dock::secret::PendingSecretForm> {
        None
    }
    /// Ephemeral masked-input draft for pending `env-secret` form `form_id`.
    fn secret_draft(&self, _form_id: &str) -> Option<&dock::secret::Draft> {
        None
    }
    /// Mutable ephemeral draft for pending `env-secret` form `form_id`, initializing with `default_scope`.
    fn secret_draft_mut(
        &mut self,
        _form_id: &str,
        _default_scope: opencode_kit::model::EnvSecretScope,
    ) -> Option<&mut dock::secret::Draft> {
        None
    }
    /// Saves a write-only environment secret and replies to its `env-secret` form.
    fn secret_save(&mut self, _req: dock::secret::SaveRequest, _tx: &mut Tx) {}
    /// Dismisses/cancels a pending `env-secret` form.
    fn secret_dismiss(&mut self, _form_id: &str, _tx: &mut Tx) {}
    /// Records one per-window timeline cache (`projection`, `stamp_cache`, `group_hash`) lookup.
    fn record_cache_lookup(&self, _hit: bool) {}
}

/// Full timeline region: virtualized message stack, stationary top/bottom edge overlays, live
/// overlay scroll bar, and floating `pills` + "Jump to latest" button. A session `header` is
/// hoisted as a stationary top-pinned overlay above `jump::over` so `scroll-{id}` stays sticky-free.
pub fn timeline_area<S: TimelineHost>(s: &S, p: &palette::Pal, id: &str, t: Option<&Transcript>, pills: Vec<El>, header: Option<El>) -> El {
    style::set_content_w(s.content_width());
    let lane = jump::lane(!pills.is_empty());
    let top = if header.is_some() { style::HEADER_H } else { 0.0 };
    let body = jump::over(s, p, id, timeline::timeline_with_top(s, p, id, t, lane, top), pills, top);
    let Some(hdr) = header else { return body };
    col().key("timeline-stack").grow(1.0).shrink().min_h(0.0).w_full()
        .child(col().key("session-header-overlay").pin(Some(0.0), Some(0.0), Some(0.0), None).paint_order(1).corners([10.0, 10.0, 0.0, 0.0]).fill(p.bg_base).child(hdr))
        .child(body)
}

/// Read-only session timeline region (`timeline_area` with no composer activity pills).
pub fn read_only<S: TimelineHost>(s: &S, p: &palette::Pal, id: &str, t: Option<&Transcript>) -> El {
    diagram::prepare(s);
    timeline_area(s, p, id, t, Vec::new(), None)
}

/// Modal overlays opened from timeline rows (full-size image viewer, Mermaid diagram lightbox and
/// Execute's View code dialog).
pub fn overlays<S: TimelineHost>(s: &S, p: &palette::Pal, cx: &mut Cx<S>) -> Vec<El> {
    let mut out = Vec::new();
    out.extend(images::viewer(s, p, cx));
    out.extend(diagram::view(s, p, cx));
    out.extend(tools::details_overlay(s, p, cx));
    out.extend(session_chips::preview::view(s, p, cx));
    out
}

/// A press with no modifier key held. A link to another session in the timeline opens only on
/// one: Desktop's `navigate` returns on `altKey || ctrlKey || metaKey || shiftKey`
/// (`tool-renderer.tsx`, `session-timeline-row.tsx`), and its window-open handler refuses the
/// app's own address a modified click would open.
pub(crate) fn plain_click(tx: &Tx) -> bool {
    let m = tx.mods();
    !(m.shift || m.alt || m.ctrl || m.cmd || m.logo)
}

/// Advances all shared timeline animations and timers for one frame.
pub fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    changed |= turn_errors::poll(s, tx);
    changed |= disclosure::poll(s, now, tx);
    changed |= timeline::projection_poll(s, tx);
    changed |= line_reveal::poll(s, now, tx);
    changed |= working::sync(s, tx);
    changed |= copied::poll(s, now, tx);
    changed |= diagram::poll(s, now, tx);
    changed |= session_chips::preview::poll(s, now, tx);
    changed |= images::poll(s, now, tx);
    changed |= poll_math(s);
    changed
}

/// True on this window's frame after background LaTeX renders finish, so the rows that drew them
/// (only those: `rune_kit::math::version`) swap from the code fallback to the rendered equation
/// without waiting for user input.
pub fn poll_math<S: TimelineHost>(s: &S) -> bool {
    let changed = s.math_client().is_some_and(rune_kit::math::Client::changed);
    if changed {
        timeline::note_math_changed();
    }
    changed
}

/// All ⌥⇧⌘K knob groups owned by `session-view`.
pub const KNOB_GROUPS: &[rune_knobs::Group] = &[
    knobs::TIMELINE_GROUP,
    jump::GROUP,
    knobs::TILES,
    knobs::TABLES,
    disclosure::GROUP,
    knobs::WORKING,
];
