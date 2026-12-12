mod host;
pub(crate) mod pose;
mod stamps;

pub(crate) use host::CodeWrapState;

use rune_kit::ScrollBar;

use super::*;

#[allow(unused_imports)]
pub(crate) use session_view::timeline::{
    BUBBLE_MAX, EAGER_ROWS, Place, ROW_BUILDS, RowContent, RowSpec, divider_runs, interrupted,
    joins, markdown_style, prompts_join, readable, row_keys, timeline, timeline_reset_row_builds,
    timeline_row_builds,
};

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn markdown_tinted(p: &Pal, src: &str, fade: f32, streaming: bool, color: Color, width: f32) -> El {
    session_view::style::markdown_tinted::<App>(p, src, fade, streaming, color, width)
}

pub(super) use stamps::session_chrome_stamp;
use stamps::{running_shells_stamp, subagent_children_stamp, timeline_fx_stamp, transcript_refs_stamp};

#[inline]
pub(in crate::shell::view) fn stack_region_key<'a>(
    buf: &'a mut [u8; 160],
    overflow: &'a mut String,
    prefix: &str,
    id: &str,
) -> &'a str {
    let len = prefix.len() + id.len();
    if let Some(dst) = buf.get_mut(..len) {
        dst[..prefix.len()].copy_from_slice(prefix.as_bytes());
        dst[prefix.len()..].copy_from_slice(id.as_bytes());
        if let Ok(s) = std::str::from_utf8(dst) {
            return s;
        }
    }
    overflow.clear();
    overflow.reserve(len);
    overflow.push_str(prefix);
    overflow.push_str(id);
    overflow.as_str()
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
        return crate::narrow::session::page(s, p, id, || session_body(s, p, id, "conversation", false));
    }
    session_body(s, p, id, "session", true)
}

/// The session page: the timeline with its header stuck over it (`with_header`), and what sits
/// under it.
///
/// Wrapped as a top-level page region (`session` / `conversation`, matching `home`, `draft`,
/// `automations`, and `settings`) so global edge-slot refreshes (such as 4 Hz `plugin:perf` in
/// `window.bottom` / `window.right`) and unrelated sidebar/panel updates reuse the entire session
/// subtree whole. Inside, the per-session cold timeline region (`session-content-{target}` /
/// `conversation-content-{target}`) strictly excludes `header_overlay` (which subscribes to
/// `checkout.state`), `composer_dock` (which subscribes to window-scoped picker state),
/// and `location_missing` (which reads `s.route`) so
/// returning to a parked tab — even across server switches — reuses the timeline subtree whole
/// while preserving `"session"` / `"conversation"` and `"timeline-area"` layout keys.
///
/// Stays `region_with` rather than `RetainedRegion`: Rune's retained splicer rejects subtrees
/// containing `scroll`, `virtual_rows`, `growth`, `sticky`, `portal`, or `input` (as well as
/// any focused descendant or variable-height multiline growth via `FocusOrIme` /
/// `LayoutBoundsChanged`), whereas embedding a `RetainedRegion` here propagates `has_retained`
/// onto enclosing caches and defeats `keeps_windows` / `same_root_el` flattened-node reuse on
/// composer keystrokes (see also `header.rs` and `composer.rs`). Keystroke isolation therefore
/// combines `timeline-area` reuse, O(1) `Tracked::version(&s.composer)` hashing, zero-dirty
/// `ADD_MENU`/`SUGGEST` guards, and a nested `composer-toolbar-items` `region_with`.
pub(super) fn session_body(s: &App, p: &Pal, id: &str, page_key: &'static str, with_header: bool) -> El {
    // The column's width and window render tier are thread-locals lower views read too: set
    // every build, even when the region is reused or held.
    let content_w = session_view::TimelineHost::content_width(s);
    session_view::style::set_content_w(content_w);
    let _render_tier = session_view::style::enter_render_tier(s.render_tier());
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
    let settled_software = session_view::style::settled_software();
    let session_surfaces_ver = crate::plugin_host::session_surfaces_version(s);
    let session_tip_ver = crate::plugin_host::ui::tooltip::slot_version_any(
        s,
        &["slot:session.message.footer:", "code:"],
    );
    let composer_surfaces_ver = crate::plugin_host::composer_surfaces_version(s);
    let pill_tip_ver = crate::plugin_host::ui::tooltip::slot_version_any(s, &["pill:"]);
    let speech_listening = crate::speech::listening(s);
    let shells = s.kernel.slots.untracked(&crate::subagents::SHELLS);
    let capsule_seen = shells.capsule_seen(id);
    let capsule_stamp = shells.capsule_stamp();
    let session_chrome_id = session_chrome_stamp(s, id);
    let sessions_lineage = crate::session_cost::sessions_lineage_version(s);
    let children_stamp = displayed.map(|shown| (subagent_children_stamp(s, shown, sessions_lineage), transcript_refs_stamp(s, shown)));
    let id_children_stamp = (displayed != Some(id)).then(|| subagent_children_stamp(s, id, sessions_lineage));
    let shown_stamp = displayed.map(|shown| s.shown_transcript_stamp(shown));
    let shown_fx = displayed.map(|shown| timeline_fx_stamp(s, shown));
    let shown_far = displayed.is_some_and(|shown| rune::Tracked::untracked(&s.timeline_fx.ends).is_far_untracked(shown));
    let shown_extras = displayed.map(|shown| {
        (
            {
                // A landed link check redraws its reply; a landed media check shows or drops a clip's tile.
                let files = s.kernel.slots.untracked(&crate::files::FILES);
                (files.reply_version(shown), files.reply_media_version(shown))
            },
            session_view::TimelineHost::script_file_version(s, shown),
            running_shells_stamp(s, shown),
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
    let loading_older = displayed.is_some_and(|shown| {
        session_view::TimelineHost::loading_older(s, shown) && {
            let ends = rune::Tracked::untracked(&s.timeline_fx.ends);
            !ends.at_end(shown) && !ends.due(shown)
        }
    });
    let web_gen = (rune_kit::syntax::web_ready_generation(), rune_kit::mermaid::web_ready_generation());
    let timeline_pose = pose::timeline_owns_pose(s).is_some();
    // Evaluate `location_missing` (reads `&*s.route`) outside the per-session cold timeline region
    // so tab and cross-server switches never attach route subscriptions to `session-content-{target}`.
    let location_missing = crate::location_missing::replaces_composer(s);
    // Keep dormant `goal` wake checks strictly outside `timeline_area_inputs` and `pills_inputs`:
    // once `goal` is running, settling `{ output: null }` never changes the timeline or pills;
    // while dormant, waking it only needs `dormant::want_now` until the VM starts and bumps
    // `composer_surfaces_ver`.
    let plugins_untracked = rune::Tracked::untracked(&s.plugins);
    let dormant_goal_wake = !plugins_untracked.is_builtin_plugin("goal")
        && !plugins_untracked.is_disabled("goal")
        && (plugins_untracked
            .dormant
            .asleep
            .get("goal")
            .is_some_and(|a| a.wait < crate::plugin_host::dormant::Wait::Next)
            || plugins_untracked.is_deferred("goal"))
        && displayed.is_some()
        && !location_missing
        && !s.session_untracked(id).is_some_and(|i| i.parent.is_some())
        && crate::plugin_host::dormant::goal_needs_wake(s, id);
    if dormant_goal_wake {
        crate::plugin_host::dormant::want_now(s, "goal");
    }
    // Exclude `composer_surfaces_ver` and `pill_tip_ver` from `timeline_area_base`:
    // `pills_region` evaluates them in its own isolated `session-pills-{id}` region so
    // `plugin:goal` `changed.Fire()` route churn that leaves a session with zero pills never
    // invalidates `session-content-{target}`.
    let timeline_area_base = (
        (id, displayed, loading, loading_older, with_header, opening_inert, opening_err, jump_knobs, composer_rim, timeline_pose, shown_far),
        palette_key,
        locale_id,
        chrome_now,
        (content_w.to_bits(), session_view::style::dock_w().to_bits(), device_scale),
        (hover_none, settled_software, speech_listening, session_view::timeline::projection_wanted(), web_gen, location_missing),
        (session_surfaces_ver, session_tip_ver),
        (s.own_transcript_version(id), shown_stamp, shown_fx, shown_extras, capsule_seen, capsule_stamp, (sessions_lineage, children_stamp, id_children_stamp)),
        (session_chrome_id, crate::keymap::overrides::version(), s.narrow(), s.layout.narrow.sm()),
    );
    let composer_hash = composer_dock_hash(s, p, composer_surfaces_ver, pill_tip_ver, Some((id, session_chrome_id)));
    let content_inputs = (timeline_area_base, header_page_inputs);
    let page = rune::region_with(page_key, (header_target, content_inputs, composer_hash), || {
    let (pill_count, pill_list, pills_rev, pill_lift_bits) = match displayed {
        Some(shown) => {
            let child = s.session_untracked(id).is_some_and(|i| i.parent.is_some());
            // Pills sit outside `"timeline-fade"` and inside their own `"session-pills-{id}"`
            // region (excluding `shown_stamp` and `s.line_hold`) so job updates never dirty
            // the timeline while `has_pills` stays constant (`ours.md` §3.2) and 1-line
            // `line_reveal` ticks reuse `pills`, `session-header`, and `composer-dock` whole.
            // Nor does a session whose folder is gone (`region.tsx`: `above` hides while `missing()`).
            let native_pills_inputs = (
                (id, palette_key, locale_id, hover_none, settled_software, device_scale),
                (s.narrow(), s.layout.narrow.sm()),
                (capsule_seen, capsule_stamp, session_chrome_id, sessions_lineage),
                id_children_stamp.or_else(|| children_stamp.map(|(c, _)| c)),
                (
                    rune::Tracked::id(&s.transcripts),
                    s.own_transcript_summary_version(id),
                    rune::Tracked::id(&s.source),
                    rune::Tracked::version(&s.source),
                ),
                (
                    (rune::Tracked::id(&s.running), rune::Tracked::version(&s.running)),
                    (rune::Tracked::id(&s.settings), rune::Tracked::version(&s.settings)),
                    (rune::Tracked::id(&s.appearance_state.reduced_motion), rune::Tracked::version(&s.appearance_state.reduced_motion)),
                    (rune::Tracked::id(&s.diag.knobs), rune::Tracked::version(&s.diag.knobs)),
                    (s.kernel.slots.cell_id(&crate::subagents::SHELLS), s.kernel.slots.version(&crate::subagents::SHELLS)),
                    (s.kernel.slots.cell_id(&crate::todos::TODO_OPEN), s.kernel.slots.version(&crate::todos::TODO_OPEN)),
                ),
            );
            let pills_inputs = (native_pills_inputs, composer_surfaces_ver, pill_tip_ver);
            let (pill_count, pill_list, pills_rev) = if child || location_missing {
                (0, Vec::new(), 0)
            } else {
                pills_region(s, p, id, pills_inputs, native_pills_inputs, pill_tip_ver)
            };
            let pill_lift_bits = session_view::jump::pills_lift(s, shown, pill_count > 0).to_bits();
            (pill_count, pill_list, pills_rev, pill_lift_bits)
        }
        None => (0, Vec::new(), 0, 0),
    };
    let has_pills = pill_count > 0;
    let content_prefix = if page_key == "conversation" { "conversation-content-" } else { "session-content-" };
    let (mut content_key_buf, mut content_key_owned) = ([0u8; 160], String::new());
    let content_key = stack_region_key(&mut content_key_buf, &mut content_key_owned, content_prefix, header_target);
    let timeline_area_inputs = (timeline_area_base, pill_count, pill_lift_bits, pills_rev);
    let timeline = rune::region_with(content_key, timeline_area_inputs, || {
        let area = match displayed {
            Some(shown) => {
                    // A long transcript's projection fills in above its newest rows on the frame after its first.
                    let fade_inputs = (
                        palette_key,
                        locale_id,
                        chrome_now,
                        content_w.to_bits(),
                        with_header,
                        hover_none,
                        settled_software,
                        session_surfaces_ver,
                        session_tip_ver,
                        (shown_stamp, shown_fx),
                        (
                            speech_listening,
                            session_view::timeline::projection_wanted(),
                            web_gen,
                            device_scale,
                            shown_extras,
                            (has_pills, pill_lift_bits, timeline_pose),
                            (loading, opening_err),
                            session_chrome_id,
                            children_stamp,
                        ),
                    );
                    let lane = session_view::jump::lane(has_pills);
                    let top = if with_header { session_view::style::HEADER_H } else { 0.0 };
                    let (mut fade_key_buf, mut fade_key_owned) = ([0u8; 160], String::new());
                    let fade_key = stack_region_key(&mut fade_key_buf, &mut fade_key_owned, "timeline-fade-", shown);
                    let scroll_fade = rune::region_with(fade_key, (shown, fade_inputs), || {
                        let t = rune::Tracked::untracked(&s.transcripts).get(shown).filter(|_| !loading);
                        let scroll = session_view::timeline::timeline_with_top(s, p, shown, t, lane, top)
                            .on_focus_change(|s: &mut App, focused, _| {
                                if focused { crate::panels::blur_side_focus(s); }
                            });
                        session_view::jump::timeline_scroll_with_top(s, p, shown, scroll, has_pills, top)
                    });
                    // Previous and Next message read the prompt in view from where it lies (`message_nav`).
                    // Scope scrollbar hover to the timeline area above `composer_dock`, matching
                    // `jump::over` (`jump.rs:308`) and official `screen.tsx:446-455` + `session-composer-region.tsx:52-60`
                    // (where the composer dock is a `z-[70]` sibling above `viewRoot`, not inside it).
                    session_view::jump::over_scroll_counted(s, p, shown, scroll_fade, pill_count, pill_list, top)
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
                None => col().key("timeline-area").grow(1.0).shrink().min_h(0.0).w_full(),
            };
        // Only held content belongs to the tab we left. In particular a completed size refusal
        // contains real, selectable output and a working Copy preview action. Keep inner
        // `.key("timeline-area")` intact for `opencode_ui::popover::layout_size("timeline-area")`
        // while `rune::region_with` keys the thin flex wrapper with `content_key`.
        let area = if opening_inert { area.inert() } else { area };
        col()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .w_full()
            .child(area)
    });
    // Mounted outside `session-content-{target}` as a sibling overlay ahead of `timeline`
    // (preserving Tab order) with `paint_order(1)` so `header.rs`'s `checkout.state` read and
    // active-family `session.usage.updated` ticks never invalidate the per-session cold timeline.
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
            .corners([10.0, 10.0, 0.0, 0.0])
            .fill(p.bg_base)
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
    let content = col()
        .key("session-body")
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .w_full()
        .children(narrow_find)
        .child(timeline_stack);
    // Unconditional `.shrink().min_h(0.0)` keeps the flex spine above `scroll-{id}` definite under
    // Flexbox §4.5 so Rune's bounded `CommitKind::Remount` validates 100% of timeline scrollports.
    col()
        .key(page_key)
        .transition(rune::Transition::none())
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .w_full()
        .on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
            let nav = s.kernel.slots.untracked(&crate::message_nav::MESSAGE_NAV);
            if nav.page.get() != Some(r) {
                nav.page.set(Some(r));
            }
            tx.live_only();
        })
        .child(content)
        .child(composer_dock_with(s, p, composer_hash))
    });
    if *s.diag.debug {
        col()
            .key("session-debug-wrap")
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .w_full()
            .child(page)
            .child(status_bar(s, p, s.session_untracked(id)))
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

/// Deterministic semantic fingerprint of visible plugin composer pills for `id` (label, title,
/// icon, tone, rows, VM id, open menu state, and — only when a plugin pill is shown —
/// `pill_tip_ver`), keeping `session-content-{target}` warm across unchanged `plugin:goal` churn.
fn plugin_pills_semantic_hash(s: &App, id: &str, pill_tip_ver: u64) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let plugins = rune::Tracked::untracked(&s.plugins);
    let mut h = DefaultHasher::new();
    let mut any_shown = false;
    for ((key, sid), entry) in plugins.pill_answers.borrow().iter() {
        if sid != id {
            continue;
        }
        let Some(view) = entry.value.as_ref() else {
            continue;
        };
        any_shown = true;
        (*key, entry.vm, view.label.as_str(), view.title.as_deref(), view.icon.as_deref(), view.tone.map(|t| t.as_str()))
            .hash(&mut h);
        if let Some(rows) = view.rows.as_ref() {
            rows.len().hash(&mut h);
            for row in rows {
                (row.id.as_str(), row.label.as_str(), row.icon.as_deref(), row.tone.map(|t| t.as_str()), row.detail.as_deref())
                    .hash(&mut h);
            }
        }
    }
    if !any_shown {
        return 0;
    }
    let open_pill = match &plugins.overlay {
        crate::plugin_host::Overlay::PillMenu { plugin, id: pill_id, anchor, .. } => {
            Some((plugin.as_ref(), pill_id.as_str(), anchor.as_str()))
        }
        _ => None,
    };
    (open_pill, pill_tip_ver).hash(&mut h);
    h.finish().max(1)
}

/// Isolates [`pills`] in its own `"session-pills-{id}"` region keyed without `shown_stamp` or
/// `s.line_hold` while LRU-caching exact pill count and semantic revision so empty frames skip
/// mounting an empty pill group and unchanged pill frames keep `session-content-{target}` warm.
fn pills_region(
    s: &App,
    p: &Pal,
    id: &str,
    pills_inputs: impl std::hash::Hash,
    native_pills_inputs: impl std::hash::Hash,
    pill_tip_ver: u64,
) -> (usize, Vec<El>, u64) {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::hash::{DefaultHasher, Hash, Hasher};
    const CAP: usize = 32;
    thread_local! {
        static PRESENT: RefCell<VecDeque<(u64, usize, u64)>> = const { RefCell::new(VecDeque::new()) };
    }
    let store_present = |key: u64, n: usize, rev: u64| {
        PRESENT.with_borrow_mut(|entries| {
            if let Some(pos) = entries.iter().position(|(k, _, _)| *k == key) {
                entries.remove(pos);
            } else if entries.len() >= CAP {
                entries.pop_front();
            }
            entries.push_back((key, n, rev));
        });
    };
    let semantic_rev = |n: usize| -> u64 {
        if n == 0 {
            return 0;
        }
        let mut sh = DefaultHasher::new();
        (n, &native_pills_inputs, plugin_pills_semantic_hash(s, id, pill_tip_ver)).hash(&mut sh);
        sh.finish().max(1)
    };
    // Keep enclosing `page` subscribed to `SHELLS` and `TODO_OPEN` even on cached-empty
    // early returns so pill openings/toggles always invalidate.
    let _ = (
        s.kernel.slots.get(&crate::subagents::SHELLS),
        s.kernel.slots.get(&crate::todos::TODO_OPEN),
    );
    let mut h = DefaultHasher::new();
    pills_inputs.hash(&mut h);
    let key = h.finish();
    let cached = PRESENT.with_borrow_mut(|entries| {
        let pos = entries.iter().position(|(k, _, _)| *k == key)?;
        let entry = entries.remove(pos)?;
        entries.push_back(entry);
        Some((entry.1, entry.2))
    });
    if matches!(cached, Some((0, _))) {
        return (0, Vec::new(), 0);
    }
    let built_count = Cell::new(None);
    let (mut pills_key_buf, mut pills_key_owned) = ([0u8; 160], String::new());
    let pills_region_key = stack_region_key(&mut pills_key_buf, &mut pills_key_owned, "session-pills-", id);
    let region_el = rune::region_with(pills_region_key, &pills_inputs, || {
        let built = pills(s, p, id);
        built_count.set(Some(built.len()));
        row().key(pills_region_key).shrink().min_w(0.0).center_y().children(built)
    });
    let (count, rev) = match built_count.get() {
        Some(n) => {
            let rev = semantic_rev(n);
            store_present(key, n, rev);
            (n, rev)
        }
        None => match cached {
            Some((n, rev)) => (n, rev),
            None => {
                let n = pills(s, p, id).len();
                let rev = semantic_rev(n);
                store_present(key, n, rev);
                (n, rev)
            }
        },
    };
    if count > 0 { (count, vec![region_el], rev) } else { (0, Vec::new(), 0) }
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
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn story_session(s: &App, p: &Pal) -> El {
    let Route::Session { id, .. } = &*s.route else { return el() };
    session_body(s, p, id, "session", false)
}

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) fn story_session_with_header(s: &App, p: &Pal) -> El {
    let Route::Session { id, .. } = &*s.route else { return el() };
    session_body(s, p, id, "session", true)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn story_header(s: &App, p: &Pal) -> El {
    let Route::Session { id, .. } = &*s.route else { return el() };
    header(s, p, s.session(id), s.transcripts.get(id), crate::panels::view::toggle_in_strip(s))
}

#[cfg(any(not(target_arch = "wasm32"), feature = "web-preview"))]
pub(crate) fn story_composer(s: &App, p: &Pal) -> El {
    let Route::Session { id, .. } = &*s.route else { return composer_dock(s, p) };
    let pills = if s.session(id).is_some_and(|i| i.parent.is_some()) { Vec::new() } else { pills(s, p, id) };
    col().key("session")
        .w_full()
        .children((!pills.is_empty()).then(|| col().key("activity").w_full().center().px(DOCK_SIDE).pb(8.0)
            .child(row().key("activity-lane").w_full().max_w(session_view::style::dock_w()).children(pills))))
        .child(composer_dock(s, p))
}
