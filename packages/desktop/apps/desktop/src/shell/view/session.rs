mod host;

use rune_kit::ScrollBar;

use super::*;

#[allow(unused_imports)]
pub(crate) use session_view::timeline::{
    BUBBLE_MAX, EAGER_ROWS, Place, ROW_BUILDS, RowContent, RowSpec, divider_runs, interrupted,
    joins, markdown_style, prompts_join, readable, row_keys, timeline, timeline_reset_row_builds,
    timeline_row_builds,
};

pub(crate) fn markdown_tinted(p: &Pal, src: &str, fade: f32, streaming: bool, color: Color, width: f32) -> El {
    session_view::style::markdown_tinted::<App>(p, src, fade, streaming, color, width)
}

fn running_shells_stamp(s: &App) -> (bool, u64) {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let on = s.settings.timeline_tiles();
    if !on {
        return (false, 0);
    }
    let shells = s.kernel.slots.untracked(&crate::subagents::SHELLS);
    let mut sum = 0u64;
    for sh in shells.running() {
        let mut h = DefaultHasher::new();
        sh.id.hash(&mut h);
        sum = sum.wrapping_add(h.finish());
    }
    if let Some(tracker) = shells.jobs.get(opencode_feature_subagents::SubagentsHost::server_scope(s)) {
        for j in tracker.running() {
            if let opencode_kit::model::JobKind::Shell { shell_id, .. } = &j.kind
                && !shells.running().iter().any(|sh| sh.id == *shell_id)
            {
                let mut h = DefaultHasher::new();
                shell_id.hash(&mut h);
                sum = sum.wrapping_add(h.finish());
            }
        }
    }
    (true, sum)
}

/// Narrow structural session stamp covering everything rendered by `timeline-area`,
/// `timeline-fade`, `composer-dock`, and non-cost `session-header` chrome for `id`, explicitly
/// excluding `SessionInfo.cost` and token usage (and excluding `updated` for root sessions) so
/// `session.usage.updated` ticks invalidate only `session-header-context`.
pub(super) fn session_chrome_stamp(s: &App, id: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    let info = s.session_untracked(id);
    let busy = s.session_busy(id);
    let executing = s.session_executing(id);
    let dir = s.queue.starts.directory(id).or_else(|| info.map(|i| i.directory.as_str()));
    let generating = s
        .kernel
        .slots
        .get(&crate::session_menu::MENUS)
        .generating(crate::servers::runtime::active(s), id);
    (id, info.is_some(), dir, busy, executing, generating).hash(&mut h);
    if let Some(i) = info {
        let model = i.model.as_deref();
        let proj_id = crate::plugin_host::services::session::session_project_id(s, i);
        // Subagent status bar (`subagents::reply::status_line`) displays outcome, elapsed duration
        // (`busy`/`idle`/`created`/`updated`), and fallback transcript model when `info.model` is unset.
        let subagent_dock = i.parent.is_some().then(|| {
            (
                s.subtree_running(&i.id),
                i.outcome_str(),
                i.busy,
                i.idle,
                i.created,
                i.updated,
                model.is_none_or(|m| m.id.is_empty()).then(|| s.own_transcript_version(&i.id)),
            )
        });
        (
            &*i.title,
            i.parent.as_deref(),
            i.project.as_str(),
            proj_id,
            i.revert(),
            i.archived,
            i.agent.as_str(),
            model.map(|m| (m.provider.as_str(), m.id.as_str(), m.variant.as_str())),
            subagent_dock,
        )
            .hash(&mut h);
        super::header::hash_ancestors(s, i, &mut h);
    }
    h.finish()
}

/// Narrow stamp of descendant subagent `SessionInfo` fields read by `AgentRowsHost::session_info`
/// and subagent rows (`title`, `agent`, `revert`, `outcome_str`, `busy`, `idle`, `created`,
/// `updated`) for `shown`. Caches descendant indices per `(sessions_cell_id, lineage, shown)` so
/// sessions without subagents return `0` in O(1) and unrelated background session metadata ticks
/// never rebuild `timeline-area` or `timeline-fade`.
fn subagent_children_stamp(s: &App, shown: &str, lineage: (u64, u64)) -> u64 {
    use std::hash::{Hash, Hasher};
    struct CacheEntry {
        lineage: (u64, u64),
        shown: String,
        indices: Vec<usize>,
    }
    const CAP: usize = 4;
    thread_local! {
        static CACHE: std::cell::RefCell<std::collections::VecDeque<CacheEntry>> =
            const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    }
    let sessions = rune::Tracked::untracked(&s.sessions);
    CACHE.with_borrow_mut(|entries| {
        let pos = entries.iter().position(|e| e.shown == shown && e.lineage.0 == lineage.0);
        let idx = match pos {
            Some(i) if entries[i].lineage == lineage => i,
            existing => {
                let mut indices = Vec::new();
                for (i, info) in sessions.iter().enumerate() {
                    if info.parent.is_some()
                        && info.id.as_str() != shown
                        && (info.parent.as_deref() == Some(shown) || s.descends(&info.id, shown))
                    {
                        indices.push(i);
                    }
                }
                indices.shrink_to_fit();
                if let Some(i) = existing {
                    entries[i].lineage = lineage;
                    entries[i].indices = indices;
                    i
                } else {
                    if entries.len() >= CAP {
                        entries.pop_front();
                    }
                    entries.push_back(CacheEntry { lineage, shown: shown.to_owned(), indices });
                    entries.len() - 1
                }
            }
        };
        let kids = &entries[idx].indices;
        if kids.is_empty() {
            return 0;
        }
        let mut h = std::hash::DefaultHasher::new();
        kids.len().hash(&mut h);
        for &i in kids {
            if let Some(info) = sessions.get(i) {
                (
                    info.id.as_str(),
                    &*info.title,
                    info.agent.as_str(),
                    info.revert(),
                    info.outcome_str(),
                    info.busy,
                    info.idle,
                    info.created,
                    info.updated,
                )
                    .hash(&mut h);
            }
        }
        h.finish()
    })
}

/// Narrow stamp of non-descendant sessions referenced directly by `shown`'s transcript or pending
/// inbox items (`@session:ses_…` mentions, inline `ses_…` chips, fork-copied subagent tool call
/// `subagent_session()` IDs, and finished-notice child IDs). Incrementally scans only changed
/// messages via `transcript_changed_from` and returns `0` in O(1) when no cross-session links
/// exist; caps tracked IDs at 64 and falls back to `sessions_structural_version(s)` on overflow.
fn transcript_refs_stamp(s: &App, shown: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    use opencode_kit::model::{Message, NoticeKind, Part};
    struct RefCacheEntry {
        t_cell_id: u64,
        shown: String,
        own_ver: u64,
        msg_len: usize,
        overflow: bool,
        ids: Vec<String>,
    }
    const CAP: usize = 4;
    const MAX_IDS: usize = 64;
    thread_local! {
        static REF_CACHE: std::cell::RefCell<std::collections::VecDeque<RefCacheEntry>> =
            const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    }
    fn push_id(ids: &mut Vec<String>, overflow: &mut bool, shown: &str, sid: &str) {
        if *overflow || sid.is_empty() || sid == shown || ids.iter().any(|x| x == sid) {
            return;
        }
        if ids.len() >= MAX_IDS {
            *overflow = true;
            ids.clear();
            ids.shrink_to_fit();
        } else {
            ids.push(sid.to_owned());
        }
    }
    fn scan_text(ids: &mut Vec<String>, overflow: &mut bool, shown: &str, text: &str) {
        if *overflow || !text.contains("ses_") {
            return;
        }
        for (_, sid) in opencode_kit::mention::session_tokens(text) {
            push_id(ids, overflow, shown, sid);
        }
        for (_, sid) in opencode_kit::mention::find_session_ids(text) {
            push_id(ids, overflow, shown, sid);
        }
    }
    fn hash_ref(s: &App, sid: &str, h: &mut std::hash::DefaultHasher) {
        sid.hash(h);
        if let Some(i) = s.session_untracked(sid) {
            (
                true,
                &*i.title,
                i.agent.as_str(),
                i.revert(),
                i.archived,
                i.outcome_str(),
                (i.busy, i.idle, i.created, i.updated, i.directory.as_str(), i.project.as_str()),
            )
                .hash(h);
        } else {
            false.hash(h);
        }
    }
    let t_cell_id = rune::Tracked::id(&s.transcripts);
    let own_ver = s.own_transcript_version(shown);
    let transcript = rune::Tracked::untracked(&s.transcripts).get(shown);
    let inbox = rune::Tracked::untracked(&s.inboxes).get(shown);
    let mut inbox_ids: Vec<&str> = Vec::new();
    if let Some(ib) = inbox {
        for item in &ib.items {
            if item.text.contains("ses_") {
                for (_, sid) in opencode_kit::mention::session_tokens(&item.text) {
                    if sid != shown && !inbox_ids.contains(&sid) {
                        inbox_ids.push(sid);
                    }
                }
                for (_, sid) in opencode_kit::mention::find_session_ids(&item.text) {
                    if sid != shown && !inbox_ids.contains(&sid) {
                        inbox_ids.push(sid);
                    }
                }
            }
        }
        for notice in ib.waiting_notices() {
            if let NoticeKind::Finished(f) = &notice.kind
                && let Some(cid) = f.child.as_deref()
                && cid != shown
                && !inbox_ids.contains(&cid)
            {
                inbox_ids.push(cid);
            }
        }
    }
    REF_CACHE.with_borrow_mut(|entries| {
        let (overflow, ids_ref): (bool, &[String]) = if let Some(t) = transcript {
            let pos = entries.iter().position(|e| e.shown == shown && e.t_cell_id == t_cell_id);
            let idx = match pos {
                Some(i) if entries[i].own_ver == own_ver && entries[i].msg_len == t.messages.len() => i,
                existing => {
                    let from = existing
                        .filter(|&i| t.messages.len() >= entries[i].msg_len)
                        .and_then(|i| s.transcript_changed_from(shown, entries[i].own_ver))
                        .unwrap_or(0);
                    let idx = match existing {
                        Some(i) => {
                            if from == 0 {
                                entries[i].ids.clear();
                                entries[i].overflow = false;
                            }
                            i
                        }
                        None => {
                            if entries.len() >= CAP {
                                entries.pop_front();
                            }
                            entries.push_back(RefCacheEntry {
                                t_cell_id,
                                shown: shown.to_owned(),
                                own_ver: 0,
                                msg_len: 0,
                                overflow: false,
                                ids: Vec::new(),
                            });
                            entries.len() - 1
                        }
                    };
                    let entry = &mut entries[idx];
                    for msg in &t.messages[from.min(t.messages.len())..] {
                        if entry.overflow {
                            break;
                        }
                        match msg {
                            Message::User { text, .. } => scan_text(&mut entry.ids, &mut entry.overflow, shown, text),
                            Message::Assistant(a) => {
                                for part in &a.parts {
                                    match part {
                                        Part::Text { text } => {
                                            scan_text(&mut entry.ids, &mut entry.overflow, shown, text);
                                        }
                                        Part::Reasoning { text, .. } => {
                                            if text.may_have_session_id() {
                                                scan_text(&mut entry.ids, &mut entry.overflow, shown, &text.as_cow());
                                            }
                                        }
                                        Part::Tool(tool) => {
                                            if let Some(sid) = tool.payload.summary().subagent_session() {
                                                push_id(&mut entry.ids, &mut entry.overflow, shown, sid);
                                            }
                                        }
                                    }
                                }
                            }
                            Message::Note { step, .. } => {
                                for part in &step.parts {
                                    if let Part::Tool(tool) = part
                                        && let Some(sid) = tool.payload.summary().subagent_session()
                                    {
                                        push_id(&mut entry.ids, &mut entry.overflow, shown, sid);
                                    }
                                }
                            }
                            Message::Notice(n) => {
                                if let NoticeKind::Finished(f) = &n.kind
                                    && let Some(cid) = f.child.as_deref()
                                {
                                    push_id(&mut entry.ids, &mut entry.overflow, shown, cid);
                                }
                            }
                            Message::Compaction(_) => {}
                        }
                    }
                    entry.own_ver = own_ver;
                    entry.msg_len = t.messages.len();
                    idx
                }
            };
            (entries[idx].overflow, entries[idx].ids.as_slice())
        } else {
            (false, &[])
        };
        if overflow {
            let mut h = std::hash::DefaultHasher::new();
            (true, crate::session_cost::sessions_structural_version(s)).hash(&mut h);
            return h.finish();
        }
        if ids_ref.is_empty() && inbox_ids.is_empty() {
            return 0;
        }
        let mut h = std::hash::DefaultHasher::new();
        false.hash(&mut h);
        for sid in ids_ref {
            hash_ref(s, sid, &mut h);
        }
        for sid in inbox_ids {
            if !ids_ref.iter().any(|x| x == sid) {
                hash_ref(s, sid, &mut h);
            }
        }
        h.finish()
    })
}

// ---------------------------------------------------------------------------------------------
// Session

pub(crate) fn session_page(s: &App, p: &Pal, id: &str) -> El {
    // A session its server can't give: what Desktop's route shows instead (`session_state`).
    if let Some(panel) = crate::session_state::panel(s, p, id) {
        return col().key("session").grow(1.0).w_full().child(panel);
    }
    // A narrow window hides the header under its view switcher (`screen.tsx`'s `hideHeader`).
    if s.narrow() {
        return crate::narrow::session::page(s, p, id, || session_body(s, p, id, "conversation", true, false));
    }
    session_body(s, p, id, "session", false, true)
}

/// The session page: the timeline with its header stuck over it (`with_header`), and what sits
/// under it.
///
/// Wrapped as a top-level page region (`session` / `conversation`, matching `home`, `draft`,
/// `automations`, and `settings`) so global edge-slot refreshes (such as 4 Hz `plugin:perf` in
/// `window.bottom` / `window.right`) and unrelated sidebar/panel updates reuse the entire session
/// subtree whole. Inside, `timeline-area` isolates `over_scroll` + `pills` + `timeline-fade` from
/// composer keystrokes, and `timeline-fade` keeps activity-pill churn from rebuilding the timeline.
///
/// Stays `region_with` rather than `RetainedRegion`: Rune's retained splicer rejects subtrees
/// containing `scroll`, `virtual_rows`, `growth`, `sticky`, `portal`, or `input` (as well as
/// any focused descendant or variable-height multiline growth via `FocusOrIme` /
/// `LayoutBoundsChanged`), whereas embedding a `RetainedRegion` here propagates `has_retained`
/// onto enclosing caches and defeats `keeps_windows` / `same_root_el` flattened-node reuse on
/// composer keystrokes (see also `header.rs` and `composer.rs`). Keystroke isolation therefore
/// combines `timeline-area` reuse, O(1) `Tracked::version(&s.composer)` hashing, zero-dirty
/// `ADD_MENU`/`SUGGEST` guards, and a nested `composer-toolbar-items` `region_with`.
pub(super) fn session_body(s: &App, p: &Pal, id: &str, page_key: &'static str, min_h_zero: bool, with_header: bool) -> El {
    // The column's width is a thread-local the composer reads too: set every build, even
    // when the region is reused or held.
    let content_w = session_view::TimelineHost::content_width(s);
    session_view::style::set_content_w(content_w);
    // Evaluate `toggle_in_strip` outside the regions so panel-resize mutations to `panels::SIDE`
    // do not invalidate the session page while `toggle_in_strip` and `content_w` are unchanged.
    let toggle_in_strip = with_header && crate::panels::view::toggle_in_strip(s);
    let displayed = s.displayed_session(id);
    let loading = s.loading_session(id);
    let opening_inert = s.opening.as_ref().is_some_and(|o| !o.loading());
    let opening_err = displayed.and_then(|shown| s.opening.as_ref().filter(|o| o.id == shown).and_then(|o| o.error()));
    let palette_key = (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp());
    let locale_id = opencode_i18n::locale().id();
    let chrome_now = super::chrome::chrome();
    let device_scale = session_view::scroller::device_scale().to_bits();
    let hover_none = session_view::style::hover_none();
    let permanent_cpu = session_view::style::permanent_cpu_canvas();
    let session_surfaces_ver = crate::plugin_host::session_surfaces_version(s);
    let session_tip_ver = crate::plugin_host::ui::tooltip::slot_version_any(
        s,
        &["slot:session.message.footer:", "code:"],
    );
    let composer_surfaces_ver = crate::plugin_host::composer_surfaces_version(s);
    let pill_tip_ver = crate::plugin_host::ui::tooltip::slot_version_any(s, &["pill:"]);
    let speech_listening = crate::speech::listening(s);
    let shells = s.kernel.slots.untracked(&crate::subagents::SHELLS);
    let shells_follow_ver = shells.follow.version();
    let capsule_seen = shells.capsule_seen(id);
    let capsule_stamp = shells.capsule_stamp();
    let session_chrome_id = session_chrome_stamp(s, id);
    let sessions_lineage = crate::session_cost::sessions_lineage_version(s);
    let children_stamp = displayed.map(|shown| (subagent_children_stamp(s, shown, sessions_lineage), transcript_refs_stamp(s, shown)));
    let id_children_stamp = (displayed != Some(id)).then(|| subagent_children_stamp(s, id, sessions_lineage));
    let shown_stamp = displayed.map(|shown| s.shown_transcript_stamp(shown));
    let shown_extras = displayed.map(|shown| {
        (
            s.kernel.slots.untracked(&crate::files::FILES).reply_version(shown),
            running_shells_stamp(s),
            session_view::TimelineHost::more_above(s, shown),
            crate::plugin_host::services::timeline::highlighted_row(s, shown),
            if shown == id { session_chrome_id } else { session_chrome_stamp(s, shown) },
            s.session_executing(shown),
            s.kernel.slots.version(&crate::session::meta::flags::FLAGS),
        )
    });
    let header_target = displayed.unwrap_or(id);
    let header_ctx = with_header.then(|| {
        let t = rune::Tracked::untracked(&s.transcripts).get(header_target).filter(|_| !loading);
        super::header::plugins::context_snapshot(s, header_target, t)
    });
    let header_page_inputs = with_header.then(|| {
        let chrome_target = if header_target == id { session_chrome_id } else { session_chrome_stamp(s, header_target) };
        (
            header_target,
            loading,
            opening_inert,
            toggle_in_strip,
            (
                session_view::style::touch_controls(),
                crate::icons::finish(s),
                opencode_kit::model::project_sandboxes_version(),
                s.kernel.slots.version(&crate::new_worktree::NEW_WORKTREE),
                crate::servers::version(),
                chrome_target,
            ),
            (
                super::header::plugins::version(s),
                header_ctx.map(|c| c.stamp),
                crate::plugin_host::header_surfaces_version(s),
                crate::plugin_host::ui::tooltip::slot_version_any(s, &["slot:session.header:"]),
            ),
        )
    });
    let knobs_ref = rune::Tracked::untracked(&s.diag.knobs);
    let jump_knobs = session_view::knobs::jump_knobs_stamp(knobs_ref.as_ref());
    let composer_rim = session_view::jump::styles::JumpStyle::from_knob(
        knobs_ref.get(&session_view::knobs::JUMP_STYLE),
    ) == session_view::jump::styles::JumpStyle::ComposerTab
        && session_view::TimelineHost::composer_rim_card(s);
    let timeline_area_inputs = (
        (id, displayed, loading, with_header, opening_inert, opening_err, jump_knobs, composer_rim),
        palette_key,
        locale_id,
        chrome_now,
        (content_w.to_bits(), session_view::style::dock_w().to_bits(), device_scale),
        (hover_none, permanent_cpu, speech_listening, session_view::timeline::projection_wanted()),
        (session_surfaces_ver, session_tip_ver, composer_surfaces_ver, pill_tip_ver),
        (s.own_transcript_version(id), shown_stamp, shown_extras, shells_follow_ver, capsule_seen, capsule_stamp, (sessions_lineage, children_stamp, id_children_stamp)),
        (session_chrome_id, crate::keymap::overrides::version(), s.narrow(), s.layout.narrow.sm()),
    );
    let composer_hash = composer_dock_hash(s, p, composer_surfaces_ver, pill_tip_ver, Some((id, session_chrome_id)));
    let page_inputs = (min_h_zero, timeline_area_inputs, header_page_inputs, composer_hash);
    let page = rune::region_with(page_key, page_inputs, || {
        let timeline = rune::region_with("timeline-area", timeline_area_inputs, || {
            let area = match displayed {
                Some(shown) => {
                    let child = s.session_untracked(id).is_some_and(|i| i.parent.is_some());
                    // Pills sit outside `"timeline-fade"` so job updates and activity ticks never dirty
                    // the timeline region while `has_pills` stays the same (`ours.md` §3.2).
                    // Nor does a session whose folder is gone (`region.tsx`: `above` hides while `missing()`).
                    let pill_list = if child || crate::location_missing::replaces_composer(s) { Vec::new() } else { pills(s, p, id) };
                    let has_pills = !pill_list.is_empty();
                    let pill_lift_bits = session_view::jump::pills_lift(s, shown, has_pills).to_bits();
                    // A long transcript's projection fills in above its newest rows on the frame after its first.
                    let fade_inputs = (
                        palette_key,
                        locale_id,
                        chrome_now,
                        content_w.to_bits(),
                        with_header,
                        hover_none,
                        permanent_cpu,
                        session_surfaces_ver,
                        session_tip_ver,
                        shown_stamp,
                        (
                            speech_listening,
                            session_view::timeline::projection_wanted(),
                            device_scale,
                            shown_extras,
                            shells_follow_ver,
                            (has_pills, pill_lift_bits),
                            (loading, opening_err),
                            session_chrome_id,
                            (sessions_lineage, children_stamp),
                        ),
                    );
                    let lane = session_view::jump::lane(has_pills);
                    let top = if with_header { session_view::style::HEADER_H } else { 0.0 };
                    let scroll_fade = rune::region_with("timeline-fade", (shown, fade_inputs), || {
                        let t = rune::Tracked::untracked(&s.transcripts).get(shown).filter(|_| !loading);
                        // Keep an inert 48 pt `.sticky_top(0.0)` spacer inside `scroll` so
                        // `below_sticky()` clipping/fade, top clearance, and `sticky_top` stay
                        // identical while the live `session-header` sits as an overlay sibling.
                        let sticky_spacer = with_header.then(|| {
                            el().key("header-sticky-spacer")
                                .w_full()
                                .h(session_view::style::HEADER_H)
                                .sticky_top(0.0)
                                .inert()
                                .a11y_hidden()
                        });
                        let scroll = session_view::timeline::timeline(s, p, shown, t, lane, sticky_spacer)
                            .on_focus_change(|s: &mut App, focused, _| {
                                if focused { crate::panels::blur_side_focus(s); }
                            });
                        session_view::jump::timeline_scroll(s, p, shown, scroll, has_pills)
                    });
                    // Previous and Next message read the prompt in view from where it lies (`message_nav`).
                    // Scope scrollbar hover to the timeline area above `composer_dock`, matching
                    // `jump::over` (`jump.rs:308`) and official `screen.tsx:446-455` + `session-composer-region.tsx:52-60`
                    // (where the composer dock is a `z-[70]` sibling above `viewRoot`, not inside it).
                    session_view::jump::over_scroll(s, p, shown, scroll_fade, pill_list, top)
                        .scroll_bar_hover(&format!("scroll-{shown}"))
                        .on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
                            let nav = s.kernel.slots.untracked(&crate::message_nav::MESSAGE_NAV);
                            if nav.view.get() != Some(r) {
                                nav.view.set(Some(r));
                            }
                            if let Some((id, row, place_y)) = s.layout.narrow.reading.borrow_mut().take()
                                && s.narrow() && s.active_session_id() == Some(id.as_str()) && !s.timeline_fx.ends.due(&id)
                            {
                                // Official preserves `scrollTop` across the wide-to-narrow crossing while
                                // dropping the 48 pt wide header offset (`virtualizer.tsx:155,1206`: 64 -> 16).
                                tx.scroll_key_to(row, place_y - session_view::style::HEADER_H);
                                return;
                            }
                            tx.live_only();
                        })
                }
                None => col().key("timeline-area").grow(1.0).w_full(),
            };
            // Only held content belongs to the tab we left. In particular a completed size
            // refusal contains real, selectable output and a working Copy preview action.
            // Applied inside `timeline-area` so the region's placeholder stays unmodified for `same_root_el`.
            if opening_inert { area.inert() } else { area }
        });
        // Mounted as a sibling overlay ahead of `timeline-area` (preserving Tab order) with
        // `paint_order(1)` so active-family `session.usage.updated` ticks rebuild only
        // `session-header` / `session-header-context` while `timeline-area`, `timeline-fade`, and
        // `composer-dock` reuse their cached subtrees whole.
        let header_overlay = with_header.then(|| {
            let t = rune::Tracked::untracked(&s.transcripts).get(header_target).filter(|_| !loading);
            // A session its server hasn't listed yet (a launch offline) is named by what its tab saved.
            let saved = s.session_untracked(header_target).is_none().then(|| {
                s.tabs
                    .iter()
                    .find(|t| t.id == header_target && t.kind == crate::tabs::TabKind::Session && !t.title.is_empty())
            }).flatten().map(|t| {
                opencode_kit::model::SessionInfo {
                    id: opencode_kit::model::SharedStr::from(t.id.as_str()),
                    title: Box::from(t.title.as_str()),
                    directory: opencode_kit::model::intern_directory(&t.directory),
                    ..Default::default()
                }
            });
            let bar = header_with_context(
                s,
                p,
                s.session_untracked(header_target).or(saved.as_ref()),
                t,
                toggle_in_strip,
                header_ctx,
            );
            let mut wrap = col()
                .key("session-header-overlay")
                .pin(Some(0.0), Some(0.0), Some(0.0), None)
                .paint_order(1)
                .child(bar);
            if let Some(shown) = displayed {
                wrap = wrap.scroll_bar_hover(&format!("scroll-{shown}"));
            }
            if opening_inert {
                wrap = wrap.inert();
            }
            wrap
        });
        let timeline_stack = col()
            .key("timeline-stack")
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .w_full()
            .children(header_overlay)
            .child(timeline);
        // In the narrow layout the wide sticky header (which hosts `find-bar`) is hidden, so mount
        // the Find bar as a full-width strip directly above the timeline (#2792).
        let narrow_find = (s.narrow() && !with_header)
            .then(|| narrow_find_bar(s, p, chrome_now.hairline))
            .flatten()
            .map(|bar| if opening_inert { bar.inert() } else { bar });
        let mut page = col().key(page_key).transition(rune::Transition::none()).grow(1.0).w_full();
        if min_h_zero {
            page = page.min_h(0.0);
        }
        page
            .on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
                let nav = s.kernel.slots.untracked(&crate::message_nav::MESSAGE_NAV);
                if nav.page.get() != Some(r) {
                    nav.page.set(Some(r));
                }
                tx.live_only();
            })
            .children(narrow_find)
            .child(timeline_stack)
            .child(composer_dock_with(s, p, composer_hash))
    });
    if *s.diag.debug {
        let mut wrap = col().key("session-debug-wrap").grow(1.0).w_full();
        if min_h_zero {
            wrap = wrap.min_h(0.0);
        }
        wrap.child(page).child(status_bar(s, p, s.session_untracked(id)))
    } else {
        page
    }
}

/// Full-width inline Find bar row shown under `narrow-location` in narrow windows so Find works
/// at every narrow/mobile width with the same `find-bar` / `find-input` keys as the wide header.
fn narrow_find_bar(s: &App, p: &Pal, hairline: f32) -> Option<El> {
    let bar = crate::find::bar(s, p)?
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0);
    Some(
        row()
            .key("narrow-find")
            .w_full()
            .h(40.0)
            .min_h(40.0)
            .px(8.0)
            .pb(hairline)
            .center_y()
            .border_sides([0.0, 0.0, 1.0, 0.0], p.border)
            .child(bar),
    )
}

/// The pills over the composer: the subagent capsule, then the todo pill beside it.
fn pills(s: &App, p: &Pal, id: &str) -> Vec<El> {
    // Background activity's Hidden takes the running work's capsule away (`activity-chips.tsx`).
    let capsule = (s.settings.background_activity != crate::settings::BackgroundActivity::Off).then(|| crate::subagents::capsule(s, p, id)).flatten();
    let gap = if capsule.is_some() { crate::jump::GAP } else { 0.0 };
    // The timeline's edge rises over their row first, so a pill fades in only once nothing is
    // under it, and goes at once so the edge can come back down (t1129).
    let enter = |pill: El| pill.transition(rune::Transition::asymmetric(rune::Transition::opacity(), rune::Transition::none())).enter_delay(PILL_WAIT);
    let todo = crate::todos::pill(s, p, id).map(|t| t.ml(gap));
    let plugin_pills = crate::plugin_host::pill_views(s, p, id);
    let own_count = usize::from(capsule.is_some()) + usize::from(todo.is_some());
    let total = own_count + plugin_pills.len();
    if total == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(total);
    if let Some(c) = capsule {
        out.push(enter(c));
    }
    if let Some(t) = todo {
        out.push(enter(t));
    }
    // Plugins' pills follow the app's (`SessionPluginPills`), 8 apart.
    let gap = if own_count == 0 { 0.0 } else { 8.0 };
    // Keep each plugin pill's `region_with` placeholder unmodified for Rune's `same_root_el`
    // flattened-node reuse by applying margin and enter transition to a thin keyed wrapper.
    for (k, pill) in plugin_pills.into_iter().enumerate() {
        let wrap_key = pill.key_ref().map_or_else(|| format!("plugin-pill-wrap-{id}-{k}"), |name| format!("{name}-wrap"));
        out.push(enter(el().key(wrap_key).shrink().min_w(0.0).ml(if k == 0 { gap } else { 8.0 }).child(pill)));
    }
    out
}

/// How long the timeline's edge takes to clear the pills' row (the page's spring).
const PILL_WAIT: f32 = 0.3;

/// The storybook's stages (`stories.rs`): the open session's timeline and what sits under it,
/// its header, and its composer with the subagent capsule over it.
pub(crate) fn story_session(s: &App, p: &Pal) -> El {
    let Route::Session { id, .. } = &*s.route else { return el() };
    session_body(s, p, id, "session", true, false)
}

pub(crate) fn story_header(s: &App, p: &Pal) -> El {
    let Route::Session { id, .. } = &*s.route else { return el() };
    header(s, p, s.session(id), s.transcripts.get(id), crate::panels::view::toggle_in_strip(s))
}

pub(crate) fn story_composer(s: &App, p: &Pal) -> El {
    let Route::Session { id, .. } = &*s.route else { return composer_dock(s, p) };
    let pills = if s.session(id).is_some_and(|i| i.parent.is_some()) { Vec::new() } else { pills(s, p, id) };
    col().key("session")
        .w_full()
        .children((!pills.is_empty()).then(|| col().key("activity").w_full().center().px(DOCK_SIDE).pb(8.0)
            .child(row().key("activity-lane").w_full().max_w(session_view::style::dock_w()).children(pills))))
        .child(composer_dock(s, p))
}
