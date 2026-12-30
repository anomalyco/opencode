pub(crate) mod host;
pub(crate) mod pose;
mod regions;
pub(crate) mod stamps;

pub(crate) use host::CodeWrapState;
pub(crate) use regions::{
    SESSION_OVERLAY_REGIONS, invalidate_session_header, invalidate_session_jump_controls,
    invalidate_session_jump_controls_for,
};

use opencode_ui::virtual_key::with_prefixed_key;
use rune_kit::ScrollBar;

use super::*;

#[allow(unused_imports)]
pub(crate) use session_view::timeline::{
    BUBBLE_MAX, EAGER_ROWS, Place, ROW_BUILDS, RowContent, RowSpec, divider_runs, interrupted,
    joins, markdown_style, prompts_join, readable, row_keys, timeline, timeline_reset_row_builds,
    timeline_row_builds,
};

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) fn markdown_tinted(p: &Pal, src: &str, fade: f32, streaming: bool, color: Color, width: f32) -> El {
    session_view::style::markdown_tinted::<App>(p, src, fade, streaming, color, width)
}

pub(super) use stamps::session_chrome_stamp;
use stamps::{fork_origin_stamp, running_shells_stamp, subagent_children_stamp, timeline_fx_stamp, transcript_refs_stamp};

// ---------------------------------------------------------------------------------------------
// Session

pub(crate) fn session_page(s: &App, p: &Pal, id: &str) -> El {
    // A session its server can't give: what Desktop's route shows instead (`session_state`).
    if let Some(panel) = crate::session_state::panel(s, p, id) {
        super::clear_rendered_dock(s);
        return col().key("session").grow(1.0).w_full().child(panel);
    }
    // A narrow window hides the header under its view switcher (`screen.tsx`'s `hideHeader`).
    if s.narrow() {
        let mut showed_conversation = false;
        let page = crate::narrow::session::page(s, p, id, || {
            showed_conversation = true;
            session_body(s, p, id, "conversation", false)
        });
        if !showed_conversation {
            super::clear_rendered_dock(s);
        }
        return page;
    }
    session_body(s, p, id, "session", true)
}

/// The session page: the timeline with its header stuck over it (`with_header`), and what sits
/// under it.
///
/// The timeline lives in its per-session `"session-content-{target}"` /
/// `"conversation-content-{target}"` `region_with` inside keyed `"session-body-{target}"` /
/// `"conversation-body-{target}"` above `composer_dock_with`, keeping `composer_dock` strictly
/// outside so composer keystrokes and tab switches hit cache with zero `has_retained` propagation
/// onto the timeline. `header_overlay` (`"session-header-overlay"`) and `"session-jump-controls"`
/// (housing `jump::controls_counted` and inner `"session-pills-{id}"`) mount as pinned sibling
/// `RetainedRegion`s ([`SESSION_OVERLAY_REGIONS`]) outside `session-content-{target}` so usage
/// ticks, pill churn (at constant `has_pills`), `jump-latest` toggles, and `fit()` layout reads
/// never bust `session-content-{target}` or `timeline-fade-{shown}`, while returning to a parked
/// tab — even across server switches — reuses the timeline subtree whole and preserves
/// `"session"` / `"conversation"` and `"timeline-area"` layout keys.
pub(super) fn session_body(s: &App, p: &Pal, id: &str, page_key: &'static str, with_header: bool) -> El {
    let parked = super::splits::parked_session(s, id);
    // The column's width and window render tier are thread-locals lower views read too: set
    // every build, even when the region is reused or held.
    let content_w = session_view::TimelineHost::content_width(s);
    session_view::style::set_content_w(content_w);
    let _render_tier = session_view::style::enter_render_tier(s.render_tier());
    // Evaluate `toggle_in_strip` outside the regions so panel-resize mutations to `panels::SIDE`
    // do not invalidate the session page while `toggle_in_strip` and `content_w` are unchanged.
    let toggle_in_strip = with_header
        && crate::panels::view::toggle_in_strip(s)
        && !crate::panels::hold_header_side_slot(s);
    // Capture before `side_region` runs `note_committed` and clears `pane_flight` ahead of
    // `expand_retained`; keep false during `leaving_panel_w` so remounting headers snap.
    let animate_side_slot = with_header
        && s.kernel.slots.untracked(&crate::panels::SIDE).pane_flight.get()
            == crate::panels::state::flight::PaneFlight::Owed
        && crate::panels::leaving_panel_w(s).is_none()
        && !super::splits::shown(s);
    let displayed = if parked.is_some() { Some(id) } else { s.displayed_session(id) };
    let loading = parked.is_none() && s.loading_session(id);
    let opening_inert = parked.is_none() && s.opening.as_ref().is_some_and(|o| !o.loading());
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
    let speech_listening = (crate::speech::listening(s), crate::speech::screen_reader(s));
    let perf_spans = crate::shell::perf::active_span_handle(s);
    let (
        session_chrome_id,
        children_stamp,
        shown_stamp,
        shown_fx,
        catalog_stamp,
        mention_found_stamp,
        shown_extras,
    ) = crate::shell::perf::spans::record_opt(
        perf_spans.as_ref(),
        crate::shell::perf::spans::VIEW_SESSION_STAMPS,
        Some("view.session_stamps"),
        || {
            let session_chrome_id = session_chrome_stamp(s, id);
            let sessions_lineage = crate::session_cost::sessions_lineage_version(s);
            let children_stamp = displayed.map(|shown| (subagent_children_stamp(s, shown, sessions_lineage), transcript_refs_stamp(s, shown)));
            let shown_stamp = displayed.map(|shown| s.shown_transcript_stamp(shown));
            let shown_fx = displayed.map(|shown| timeline_fx_stamp(s, shown));
            // Narrow untracked display stamps for `TimelineHost::{model_name, model_speed_switch, session_title}`:
            // keeps `timeline-fade-{shown}` and per-row memos sealed against global `Tracked<PickerCatalog>`
            // and `MENTIONS` subscriptions while updating immediately on real catalog or mention-title changes.
            let catalog_stamp = {
                let cat = &s.composer_ext.pickers.catalog;
                (rune::Tracked::id(cat), rune::Tracked::version(cat))
            };
            let mention_found_stamp = if children_stamp.is_some_and(|(_, refs)| refs != 0) {
                cached_mention_found_stamp(s)
            } else {
                0
            };
            let shown_extras = displayed.map(|shown| {
                (
                    {
                        let (rv, rmv) = crate::files::split::ready_module(s).map_or((0, 0), |m| { let (a, b) = (m.reply_versions)(s, shown); (a.wrapping_add(1), b.wrapping_add(1)) });
                        (rv, rmv, crate::session::media::version(s, shown))
                    },
                    session_view::TimelineHost::script_file_version(s, shown),
                    running_shells_stamp(s, shown),
                    session_view::TimelineHost::more_above(s, shown),
                    crate::plugin_host::services::timeline::highlighted_row(s, shown),
                    if shown == id { session_chrome_id } else { session_chrome_stamp(s, shown) },
                    s.session_executing(shown),
                    session_view::TimelineHost::full_codemode(s, shown),
                    session_view::TimelineHost::mcp_apps_enabled(s, shown),
                    session_view::TimelineHost::mcp_apps_stamp(s, shown),
                    fork_origin_stamp(s, shown),
                )
            });
            (session_chrome_id, children_stamp, shown_stamp, shown_fx, catalog_stamp, mention_found_stamp, shown_extras)
        },
    );
    let header_target = displayed.unwrap_or(id);
    let frame_env = regions::capture_env(content_w, hover_none);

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
    let location_missing = parked.is_none() && crate::location_missing::replaces_composer(s);
    // Keep dormant `goal` wake checks strictly outside `timeline_area_inputs` and `pills_inputs`:
    // once `goal` is running, settling `{ output: null }` never changes the timeline or pills;
    // while dormant, waking it only needs `dormant::want_now` until the VM starts and bumps
    // `composer_surfaces_ver`.
    let child = s.session_untracked(id).is_some_and(|i| i.parent.is_some());
    let plugins_untracked = rune::Tracked::untracked(&s.plugins);
    let dormant_goal_wake = parked.is_none() && !plugins_untracked.is_builtin_plugin("goal")
        && !plugins_untracked.is_disabled("goal")
        && (plugins_untracked
            .dormant
            .asleep
            .get("goal")
            .is_some_and(|a| a.wait < crate::plugin_host::dormant::Wait::Next)
            || plugins_untracked.is_deferred("goal"))
        && displayed.is_some()
        && !location_missing
        && !child
        && crate::plugin_host::dormant::goal_needs_wake(s, id);
    if dormant_goal_wake {
        crate::plugin_host::dormant::want_now(s, "goal");
    }
    // Keep pill stamps and `jump::controls_counted` state outside `session-content-{target}`:
    // only `has_pills` enters `timeline_area_inputs` (for `jump::lane(has_pills)` bottom clearance),
    // so pill churn, `subagents.shells` updates, `fit()` width reads, and `shown_far` flips leave
    // `session-content-{target}` and `timeline-fade-{shown}` warm.
    let projection_wanted = session_view::timeline::projection_wanted_for(
        session_view::TimelineHost::transcript_source_id(s),
        displayed,
    );
    let timeline_area_base = (
        (id, displayed, loading, loading_older, with_header, opening_inert, opening_err, timeline_pose),
        palette_key,
        locale_id,
        chrome_now,
        (content_w.to_bits(), session_view::style::dock_w().to_bits(), device_scale),
        (hover_none, settled_software, speech_listening, projection_wanted, web_gen, location_missing),
        (session_surfaces_ver, session_tip_ver),
        (s.own_transcript_version(id), shown_stamp, shown_fx, shown_extras, (catalog_stamp, mention_found_stamp), children_stamp),
        (session_chrome_id, crate::keymap::overrides::version(), s.narrow(), s.layout.narrow.sm()),
    );
    // Evaluate only `has_pills` (untracked) here for `jump::lane(has_pills)` bottom clearance;
    // `pills_region` and its coarse tracked reads run solely inside `session-jump-controls`.
    let (has_pills, plugin_pills) =
        regions::probe_pills(s, id, displayed.is_some() && !child && !location_missing);
    let content_prefix = if page_key == "conversation" { "conversation-content-" } else { "session-content-" };
    let timeline_area_inputs = (page_key, header_target, parked.is_some(), timeline_area_base, has_pills);
    let timeline = with_prefixed_key(content_prefix, header_target, |content_key| {
        rune::region_with(content_key, timeline_area_inputs, || {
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
                                projection_wanted,
                                web_gen,
                                device_scale,
                                shown_extras,
                                (has_pills, timeline_pose),
                                (loading, opening_err),
                                session_chrome_id,
                                children_stamp,
                                (catalog_stamp, mention_found_stamp),
                            ),
                        );
                        let lane = session_view::jump::lane(has_pills);
                        let top = if with_header { session_view::style::HEADER_H } else { 0.0 };
                        let scroll_fade = crate::shell::perf::spans::record_opt(
                            perf_spans.as_ref(),
                            crate::shell::perf::spans::VIEW_TIMELINE,
                            Some("view.timeline"),
                            || with_prefixed_key("timeline-fade-", shown, |fade_key| {
                                rune::region_with(fade_key, (shown, parked.is_some(), fade_inputs), || {
                                    let t = rune::Tracked::untracked(&s.transcripts).get(shown).filter(|_| !loading);
                                    let scroll = if let Some(target) = parked.cloned() {
                                        session_view::timeline::preview(s, p, shown, t, lane, top)
                                            .on_background_press(move |s: &mut App, tx: &mut Tx| super::splits::activate(s, &target, tx))
                                    } else {
                                        session_view::timeline::timeline_with_top(s, p, shown, t, lane, top)
                                            .on_focus_within_change(|s: &mut App, focused, tx| {
                                                if !focused || !crate::panels::blur_side_focus(s) {
                                                    tx.live_only();
                                                }
                                            })
                                    };
                                    session_view::jump::timeline_scroll_with_top(s, p, shown, scroll, top)
                                })
                            }),
                        );
                        // Previous and Next message read the prompt in view from where it lies (`message_nav`).
                        let area = session_view::jump::scroll_area(s, p, shown, scroll_fade, top);
                        if parked.is_some() { area } else {
                            area.on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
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
        })
    });
    let body_prefix = if page_key == "conversation" { "conversation-body-" } else { "session-body-" };
    let mut content = with_prefixed_key(body_prefix, header_target, |body_key| col().key(body_key))
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .w_full()
        .child(timeline);
    let allow_bar_hover = crate::panels::leaving_panel_w(s).is_none()
        && !s.kernel.slots.untracked(&crate::panels::SIDE).is_side_flying();
    if let Some(shown) = displayed {
        // Mount `jump-lane` (with `session-pills-{id}`) and the jump-button overlay inside a
        // pinned sibling `RetainedRegion` outside `session-content-{target}`, preserving Tab order
        // (`timeline-area` -> pills -> `jump-latest`), paint order (above timeline, below
        // header/popovers), and scrollbar hover scoped above `composer_dock` (matching `jump::over`
        // and official `screen.tsx:446-455` + `session-composer-region.tsx:52-60`).
        let jump_controls = regions::mount_jump_controls(
            s,
            p,
            regions::JumpMount { id, shown, child, location_missing, has_pills, plugin_pills, env: frame_env, parked: parked.is_some() },
        );
        content = content.child(if parked.is_some() { jump_controls.inert() } else { jump_controls });
        if allow_bar_hover {
            content = with_prefixed_key("scroll-", shown, |scroll_key| content.scroll_bar_hover(scroll_key));
        }
    } else {
        regions::clear_jump_state(s);
    }
    if opening_inert {
        content = content.inert();
    }
    let content = crate::plugin_host::services::shaders::apply(
        s,
        opencode_plugin_spec::ShaderTarget::Timeline,
        content,
    );
    // Keep the header first in Tab order and above the independently cached timeline.
    let header_overlay = with_header.then(|| {
        let mut wrap = col()
            .key("session-header-overlay")
            .pin(Some(0.0), Some(0.0), Some(0.0), None)
            .h(session_view::style::HEADER_H)
            .paint_order(1)
            .corners([10.0, 10.0, 0.0, 0.0])
            .fill(p.bg_base);
        if allow_bar_hover && let Some(shown) = displayed {
            wrap = with_prefixed_key("scroll-", shown, |scroll_key| wrap.scroll_bar_hover(scroll_key));
        }
        if opening_inert || parked.is_some() {
            wrap = wrap.inert();
        }
        regions::mount_header(
            s,
            p,
            wrap,
            regions::HeaderMount {
                target: header_target,
                loading,
                toggle_in_strip,
                animate_side_slot,
                env: frame_env,
                parked: parked.is_some(),
            },
        )
    });
    // Let the transcript and composer share the toggle's animated layout. Holding the old
    // column until settle sends the text past its destination, then snaps it back.
    let transcript_wrap = col().key("timeline-width-frame").grow(1.0).shrink().min_h(0.0).w_full();
    let timeline_stack = col()
        .key("timeline-stack")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .w_full()
        .children(header_overlay)
        .child(transcript_wrap.child(content));
    // In the narrow layout the wide sticky header (which hosts `find-bar`) is hidden, so mount
    // the Find bar as a full-width strip directly above the timeline (#2792).
    let narrow_find = (s.narrow() && !with_header)
        .then(|| narrow_find_bar(s, p, chrome_now.hairline))
        .flatten()
        .map(|bar| if opening_inert { bar.inert() } else { bar });
    // Unconditional `.shrink().min_h(0.0)` keeps the flex spine above `scroll-{id}` definite under
    // Flexbox §4.5 so Rune's bounded `CommitKind::Remount` validates 100% of timeline scrollports.
    let page = col()
        .key(super::header::scoped(if super::splits::shown(s) { id } else { "" }, page_key))
        .transition(rune::Transition::none())
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .w_full();
    let page = if parked.is_some() {
        page.child(timeline_stack).child(super::splits::parked_dock(s, p, id, child))
    } else {
        let hide_composer = crate::shell::focus_mode::is_active_for_shell(s, p)
            || crate::panels::leaving_panel_w(s).is_some();
        let dock = if hide_composer {
            let gap_h = rune::memo::layout_with("composer-dock", |r| r[3].max(0.0))
                .filter(|h| h.is_finite())
                .unwrap_or(0.0);
            el().key("composer-flight-gap")
                .transition(rune::Transition::none())
                .w_full()
                .h(gap_h)
                .inert()
                .a11y_hidden()
        } else {
            let composer_hash = composer_dock_hash(s, p, composer_surfaces_ver, Some((id, session_chrome_id)));
            composer_dock_with(s, p, composer_hash)
        };
        page.on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
            let nav = s.kernel.slots.untracked(&crate::message_nav::MESSAGE_NAV);
            if nav.page.get() != Some(r) {
                nav.page.set(Some(r));
            }
            tx.live_only();
        })
        .children(narrow_find)
        .child(timeline_stack)
        .child(dock)
    };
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

/// Bounded UI-thread cache for the untracked digest of `MENTIONS.found_sessions(srv)`, keyed by
/// `(cell_id, version, srv)`.
///
/// `MENTIONS` uses `Slot::new()` (so every mutable borrow goes through `Tracked::deref_mut` and
/// bumps its version), and `Mentions::by_server`, `ServerMentions::found`, and
/// `SessionInfo::{id, title}` contain no interior mutability. Keeps the existing `Paused` and
/// untracked reads (`cell_id`, `version`, and `untracked` record no `Tracked` subscriptions).
fn cached_mention_found_stamp(s: &App) -> u64 {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::hash::{DefaultHasher, Hash, Hasher};

    struct Entry {
        cell_id: u64,
        ver: u64,
        srv: opencode_kit::servers::ServerKey,
        stamp: u64,
    }

    const CAP: usize = 4;
    thread_local! {
        static CACHE: RefCell<VecDeque<Entry>> = const { RefCell::new(VecDeque::new()) };
    }

    let _paused = rune::tracked::Paused::new();
    let srv = crate::servers::runtime::active(s);
    let cell_id = s.kernel.slots.cell_id(&crate::mentions::MENTIONS);
    let ver = s.kernel.slots.version(&crate::mentions::MENTIONS);
    if let Some(stamp) = CACHE.with_borrow_mut(|entries| {
        let pos = entries
            .iter()
            .rposition(|e| e.cell_id == cell_id && e.ver == ver && e.srv == *srv)?;
        let stamp = entries[pos].stamp;
        let len = entries.len();
        if pos + 1 < len
            && let Some(item) = entries.remove(pos)
        {
            entries.push_back(item);
        }
        Some(stamp)
    }) {
        return stamp;
    }
    let found = s.kernel.slots.untracked(&crate::mentions::MENTIONS).found_sessions(srv);
    let stamp = if found.is_empty() {
        0
    } else {
        let mut h = DefaultHasher::new();
        found.len().hash(&mut h);
        for info in found {
            (info.id.as_str(), &*info.title).hash(&mut h);
        }
        h.finish()
    };
    CACHE.with_borrow_mut(|entries| {
        if let Some(pos) = entries.iter().rposition(|e| e.cell_id == cell_id && e.srv == *srv) {
            entries[pos].ver = ver;
            entries[pos].stamp = stamp;
            let len = entries.len();
            if pos + 1 < len
                && let Some(item) = entries.remove(pos)
            {
                entries.push_back(item);
            }
        } else {
            if entries.len() >= CAP {
                entries.pop_front();
            }
            entries.push_back(Entry {
                cell_id,
                ver,
                srv: srv.clone(),
                stamp,
            });
        }
    });
    stamp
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

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct CapsulePillStamp {
    counts: (usize, usize, usize),
    images: usize,
    videos: usize,
    seen: bool,
    open: bool,
    split_tag: u8,
}

/// Narrow per-session stamp for the activity capsule pill (`None` when hidden), ignoring unrelated
/// sessions' `SHELLS`/`running` writes and follow-output churn while tracking every visible field.
fn capsule_pill_stamp(s: &App, id: &str) -> Option<CapsulePillStamp> {
    use opencode_feature_subagents::SubagentsHost;
    let _paused = rune::tracked::Paused::new();
    let counts = crate::subagents::counts(s, id);
    if counts == (0, 0, 0) {
        return None;
    }
    let shells = s.kernel.slots.untracked(&crate::subagents::SHELLS);
    let (mut images, mut videos) = (0usize, 0usize);
    if counts.1 > 0
        && let Some(tracker) = shells.jobs.get(SubagentsHost::server_scope(s))
    {
        for job in tracker.running() {
            if job.session_id == id {
                match job.kind {
                    model::JobKind::Image { .. } => images += 1,
                    model::JobKind::Video { .. } => videos += 1,
                    _ => {}
                }
            }
        }
    }
    Some(CapsulePillStamp { counts, images, videos, seen: shells.capsule_seen(id), open: shells.activity.is_open(), split_tag: crate::subagents::fallback_visual_tag(s, id) })
}

/// Narrow per-session stamp for the todo pill (`None` when hidden), memoized per
/// `(host, transcripts_cell, summary_ver, scope, session, revert)` so unrelated `running` writes
/// and non-todo tool calls that leave the pill unchanged keep `session-pills-{id}` warm.
fn todo_pill_stamp(s: &App, id: &str) -> Option<(u64, bool)> {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::hash::{DefaultHasher, Hash, Hasher};

    struct Entry {
        host_addr: usize,
        t_cell: u64,
        summary_ver: u64,
        scope: String,
        session: String,
        revert: Option<String>,
        stamp: u64,
    }

    const CAP: usize = 16;
    thread_local! {
        static CACHE: RefCell<VecDeque<Entry>> = const { RefCell::new(VecDeque::new()) };
    }

    let _paused = rune::tracked::Paused::new();
    if !rune::Tracked::untracked(&s.running).contains(id)
        || !rune::Tracked::untracked(&s.transcripts).contains_key(id)
    {
        return None;
    }
    let host_addr = std::ptr::from_ref(s).cast::<()>().addr();
    let t_cell = rune::Tracked::id(&s.transcripts);
    let summary_ver = s.own_transcript_summary_version(id);
    let scope = crate::agent_rows::active_server_scope(s);
    let revert = s.session_untracked(id).and_then(SessionInfo::revert);
    let stamp = CACHE.with_borrow_mut(|entries| {
        let pos = entries.iter().rposition(|e| {
            e.host_addr == host_addr && e.t_cell == t_cell && e.summary_ver == summary_ver
                && e.scope == scope && e.session == id && e.revert.as_deref() == revert
        })?;
        let stamp = entries[pos].stamp;
        if pos + 1 < entries.len() && let Some(item) = entries.remove(pos) {
            entries.push_back(item);
        }
        Some(stamp)
    }).unwrap_or_else(|| {
        let todos = s.shown_todos(id);
        let stamp = match crate::todos::current(&todos) {
            Some(now) => {
                let done = todos.iter().filter(|t| t.status == crate::todos::Status::Completed).count();
                let more = todos.iter().filter(|t| t.status == crate::todos::Status::InProgress).count().saturating_sub(1);
                let mut h = DefaultHasher::new();
                (todos.len(), done, more, now.status as u8, now.content.as_str()).hash(&mut h);
                h.finish().max(1)
            }
            None => 0,
        };
        CACHE.with_borrow_mut(|entries| {
            if let Some(pos) = entries.iter().rposition(|e| e.host_addr == host_addr && e.scope == scope && e.session == id) {
                let e = &mut entries[pos];
                (e.t_cell, e.summary_ver, e.stamp) = (t_cell, summary_ver, stamp);
                if e.revert.as_deref() != revert { e.revert = revert.map(str::to_owned); }
                if pos + 1 < entries.len() && let Some(item) = entries.remove(pos) {
                    entries.push_back(item);
                }
            } else {
                if entries.len() >= CAP { entries.pop_front(); }
                entries.push_back(Entry {
                    host_addr, t_cell, summary_ver, stamp,
                    scope: scope.to_owned(), session: id.to_owned(), revert: revert.map(str::to_owned),
                });
            }
        });
        stamp
    });
    if stamp == 0 {
        return None;
    }
    let open = matches!(*s.kernel.slots.untracked(&crate::pill_menu::PILL_MENU), crate::pill_menu::PillMenu::Todos);
    Some((stamp, open))
}

/// Isolates [`pills`] in its own `"session-pills-{id}"` region keyed on narrow per-session stamps
/// while LRU-caching exact pill count so empty frames skip mounting an empty pill group.
fn pills_region(s: &App, p: &Pal, id: &str, pills_inputs: impl std::hash::Hash) -> (usize, Vec<El>) {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::hash::{DefaultHasher, Hasher};
    const CAP: usize = 32;
    thread_local! {
        static PRESENT: RefCell<VecDeque<(u64, usize)>> = const { RefCell::new(VecDeque::new()) };
    }
    let store_present = |key: u64, n: usize| {
        PRESENT.with_borrow_mut(|entries| {
            if let Some(pos) = entries.iter().position(|(k, _)| *k == key) {
                entries.remove(pos);
            } else if entries.len() >= CAP {
                entries.pop_front();
            }
            entries.push_back((key, n));
        });
    };
    // Keep the enclosing retained builder (or inline fallback) subscribed to the tracked cells
    // behind `pills_inputs` on cached-empty returns without subscribing `session_body`.
    let _ = (
        s.kernel.slots.get(&crate::subagents::SHELLS),
        s.kernel.slots.get(&crate::pill_menu::PILL_MENU),
        &*s.running,
        &*s.settings,
        &*s.appearance_state.reduced_motion,
        &*s.diag.knobs,
        &*s.source,
    );
    let mut h = DefaultHasher::new();
    pills_inputs.hash(&mut h);
    let key = h.finish();
    let cached = PRESENT.with_borrow_mut(|entries| {
        let pos = entries.iter().position(|(k, _)| *k == key)?;
        let entry = entries.remove(pos)?;
        entries.push_back(entry);
        Some(entry.1)
    });
    if cached == Some(0) {
        return (0, Vec::new());
    }
    let built_count = Cell::new(None);
    let region_el = with_prefixed_key("session-pills-", id, |pills_region_key| {
        rune::region_with(pills_region_key, &pills_inputs, || {
            // Pause direct `Tracked` reads so coarse `SHELLS`/`running`/`settings` writes cannot
            // bypass `pills_inputs`; nested plugin-pill `region_with` scopes still open their own
            // `ReadScope` (e.g. to track `knobs`).
            let _paused = rune::tracked::Paused::new();
            let built = pills(s, p, id);
            built_count.set(Some(built.len()));
            row().key(pills_region_key).shrink().min_w(0.0).center_y().children(built)
        })
    });
    let count = match built_count.get() {
        Some(n) => {
            store_present(key, n);
            n
        }
        None => match cached {
            Some(n) => n,
            None => {
                let _paused = rune::tracked::Paused::new();
                let n = pills(s, p, id).len();
                store_present(key, n);
                n
            }
        },
    };
    if count > 0 { (count, vec![region_el]) } else { (0, Vec::new()) }
}

/// The pills over the composer: the subagent capsule, then the todo pill.
fn pills(s: &App, p: &Pal, id: &str) -> Vec<El> {
    // Background activity's Hidden takes the running work's capsule away (`activity-chips.tsx`).
    let capsule = (s.settings.background_activity != crate::settings::BackgroundActivity::Off).then(|| crate::subagents::capsule(s, p, id)).flatten();
    // The timeline's edge rises over their row first, so a pill fades in only once nothing is
    // under it, and goes at once so the edge can come back down (t1129).
    let enter = |pill: El| pill.transition(rune::Transition::asymmetric(rune::Transition::opacity(), rune::Transition::none())).enter_delay(PILL_WAIT);
    let gap = if capsule.is_some() { crate::jump::GAP } else { 0.0 };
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
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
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
#[cfg_attr(not(feature = "stories"), allow(dead_code))]
pub(crate) fn story_header(s: &App, p: &Pal) -> El {
    let Route::Session { id, .. } = &*s.route else { return el() };
    header(s, p, s.session(id), s.transcripts.get(id), crate::panels::view::toggle_in_strip(s))
}

#[cfg(any(not(target_arch = "wasm32"), feature = "web-preview"))]
#[cfg_attr(all(not(target_arch = "wasm32"), not(feature = "stories")), allow(dead_code))]
pub(crate) fn story_composer(s: &App, p: &Pal) -> El {
    let Route::Session { id, .. } = &*s.route else { return composer_dock(s, p) };
    let pills = if s.session(id).is_some_and(|i| i.parent.is_some()) { Vec::new() } else { pills(s, p, id) };
    col().key("session")
        .w_full()
        .children((!pills.is_empty()).then(|| col().key("activity").w_full().center().px(DOCK_SIDE).pb(8.0)
            .child(row().key("activity-lane").w_full().max_w(session_view::style::dock_w()).children(pills))))
        .child(composer_dock(s, p))
}
