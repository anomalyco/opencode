//! Lightweight snapshot of the active session transcript and reusable stream UI primitives.

use opencode_kit::model::{Message, Part, ToolStatus};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::scroller::{Bar, scroller};
use opencode_ui::style::{UI_SMALL, activity_ring_sized};
use rune::{El, ScrollFade, Tracked, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::state::BodyScroll;
use crate::App;

/// Single tool-call summary row inside a turn.
#[derive(Clone, Debug)]
pub(super) struct ToolSnap {
    pub name: String,
    pub title: String,
    pub status: ToolStatus,
    pub preview: String,
}

/// One user → assistant exchange extracted for Focus Mode overlays.
#[derive(Clone, Debug)]
pub(super) struct TurnSnap {
    pub user_prompt: String,
    pub tools: Vec<ToolSnap>,
    pub reply_md: String,
    pub streaming: bool,
    pub error: Option<String>,
}

/// Snapshot of the latest turn in the currently viewed session for the expanded reply card.
#[derive(Clone, Debug)]
pub(super) struct StreamSnapshot {
    pub latest: Option<TurnSnap>,
}

impl StreamSnapshot {
    pub fn latest(&self) -> Option<&TurnSnap> {
        self.latest.as_ref()
    }
}

/// Allocation-free check for whether the latest turn in `session_id` ended with an error.
pub(super) fn latest_has_error(s: &App, session_id: &str) -> bool {
    let transcripts = Tracked::untracked(&s.transcripts);
    let Some(t) = transcripts.get(session_id) else {
        return false;
    };
    for msg in t.messages.iter().rev() {
        match msg {
            Message::User { .. } => return false,
            Message::Assistant(a) if a.error().is_some() => return true,
            _ => {}
        }
    }
    false
}

/// Returns `(busy, status_label, has_error)` for the expanded card header without calling `capture`.
pub(super) fn header_status(s: &App, session_id: &str) -> (bool, String, bool) {
    let busy = s.session_busy(session_id);
    let run = session_view::run_state::derive(s, session_id);
    let status_label = match run.activity() {
        Some(act) => act.words().to_owned(),
        None if busy => opencode_i18n::t!("session.timeline.status.working").to_owned(),
        None => "Done".to_owned(),
    };
    (busy, status_label, latest_has_error(s, session_id))
}

/// Captures only the latest user → assistant turn of `session_id` (`O(latest turn)`).
pub(super) fn capture(s: &App, session_id: &str) -> StreamSnapshot {
    // Subscribe cleanly to transcript mutations for this session without hashing every session.
    let _ = s.own_transcript_version(session_id);
    let mut latest: Option<TurnSnap> = None;
    let transcripts = Tracked::untracked(&s.transcripts);
    if let Some(t) = transcripts.get(session_id) {
        let start = t
            .messages
            .iter()
            .rposition(|m| matches!(m, Message::User { .. }))
            .unwrap_or(0);
        for msg in &t.messages[start..] {
            match msg {
                Message::User { text, .. } => {
                    latest = Some(TurnSnap {
                        user_prompt: text.as_cow().trim().to_owned(),
                        tools: Vec::new(),
                        reply_md: String::new(),
                        streaming: false,
                        error: None,
                    });
                }
                Message::Assistant(a) => {
                    let turn = latest.get_or_insert_with(|| TurnSnap {
                        user_prompt: String::new(),
                        tools: Vec::new(),
                        reply_md: String::new(),
                        streaming: false,
                        error: None,
                    });
                    if a.completed.is_none() {
                        turn.streaming = true;
                    }
                    if let Some(err) = a.error() {
                        turn.error = Some(err.to_owned());
                    }
                    for part in a.parts.iter() {
                        match part {
                            Part::Text { text } => {
                                let chunk = text.as_cow();
                                if !chunk.trim().is_empty() {
                                    if !turn.reply_md.is_empty() {
                                        turn.reply_md.push_str("\n\n");
                                    }
                                    turn.reply_md.push_str(chunk.trim());
                                }
                            }
                            Part::Reasoning { .. } => {}
                            Part::Tool(tool) => {
                                let name = tool.name.to_string();
                                let title = tool.title();
                                let summary = tool.payload.summary();
                                let preview = summary
                                    .error()
                                    .map(ToOwned::to_owned)
                                    .or_else(|| summary.command().map(ToOwned::to_owned))
                                    .or_else(|| tool.payload.output_prefix(&tool.status, 240).map(|c| c.into_owned()))
                                    .unwrap_or_default();
                                turn.tools.push(ToolSnap {
                                    name,
                                    title,
                                    status: tool.status.clone(),
                                    preview: truncate_chars(preview.trim(), 220),
                                });
                            }
                        }
                    }
                }
                Message::Note { .. } | Message::Compaction(_) | Message::Notice(_) => {}
            }
        }
    }
    StreamSnapshot { latest }
}

pub(super) fn truncate_chars(s: &str, max: usize) -> String {
    let mut it = s.chars();
    let head: String = it.by_ref().take(max).collect();
    if it.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Renders Markdown using the desktop's shared `session-view` styling.
pub(super) fn render_markdown(p: &Pal, src: &str, streaming: bool, width: f32) -> El {
    session_view::style::markdown_tinted::<App>(p, src, 0.0, streaming, p.text, width.max(120.0))
}

/// Renders the shared AI activity spinner when busy, an error icon on failure, or a check dot.
pub(super) fn status_glyph(p: &Pal, busy: bool, has_error: bool) -> El {
    if has_error {
        icon(&ic::CIRCLE_X, 14.0).color(p.danger)
    } else if busy {
        activity_ring_sized(p, 14.0)
    } else {
        icon(&ic::CHECK_SMALL, 14.0).color(p.success)
    }
}

/// Shared vertical scroll viewport with bottom-stick, selection-safe release, and soft top fade.
///
/// It follows its bottom only once its content outgrows `max_h` (`follows`, which it reports
/// through `FocusState::body_scroll`). Until then the content stays at the top: a
/// stick-to-bottom viewport pins its content's bottom to its own while the two grow on separate
/// springs, which drifts the top rows (the user's prompt) down, or up under the top fade.
///
/// Leaves `content` un-mutated so a `rune::region_with` placeholder passed in keeps `same_root_el`
/// reuse intact (callers should apply `.w_full()` inside their returned root column).
pub(super) fn scroll_body(
    p: &Pal,
    key: &'static str,
    max_h: f32,
    content: El,
    growth: Option<rune::Spring>,
    follows: bool,
) -> El {
    let assistive = opencode_ui::style::a11y_active();
    let mut viewport = col()
        .w_full()
        .max_h(max_h)
        .min_h(0.0)
        .scroll_fade(ScrollFade::feather(14.0))
        .focusable(!assistive)
        .tab_index(-1)
        .no_focus_ring()
        .on_selection_change(move |_: &mut App, change: &rune::SelectionChange, tx: &mut Tx| {
            if !change.dragging() && change.selection().is_some_and(|sel| !sel.text().is_empty()) {
                tx.release_stick_bottom(key);
            }
        })
        .on_scroll_offset_state(move |s: &mut App, pos: rune::ScrollPos, tx: &mut Tx| {
            let next = if pos.max[1] > 0.5 && pos.viewport[1] + 0.5 >= max_h { BodyScroll::Follows } else { BodyScroll::Fits };
            let Some(st) = s.kernel.slots.try_untracked(&super::FOCUS_MODE) else { return };
            match (st.body_scroll.replace(next), next) {
                (prev, next) if prev == next => tx.live_only(),
                // Glides to the bottom and re-attaches bottom-following.
                (_, BodyScroll::Follows) => tx.scroll_to_bottom(key),
                (_, BodyScroll::Fits) => {}
            }
        });
    if !assistive {
        viewport = viewport.label_static(opencode_i18n::t!("settings.timeline.title"));
    }
    if let Some(spring) = growth {
        viewport = viewport.animate_layout().motion(spring).animated_changes();
    }
    let mut sc = scroller(key).bar(Bar::Native);
    if follows {
        sc = sc.stick_bottom();
    }
    if opencode_ui::style::touch_controls() {
        sc = sc.dismiss_keyboard_on_drag();
    }
    sc.build::<App>(p, viewport, content)
}

/// Compact clickable tool-step chip, muted so it reads as metadata under the prompt bubble: a quiet
/// hairline outline, no fill until selected, muted ink, and status color only for errors.
pub(super) fn tool_chip(p: &Pal, tool: &ToolSnap, idx: usize, selected: bool) -> El {
    let glyph = match tool.status {
        ToolStatus::Pending | ToolStatus::Running => activity_ring_sized(p, 12.0),
        // `CHECK_SMALL` leaves 2.65 pt blank either side of its ink at 12 pt; pulling it left by 2 pt
        // evens the ink's inset against the label's on the right, like the ring and `CIRCLE_X`.
        ToolStatus::Completed => {
            icon(&ic::CHECK_SMALL, 12.0).ml(-2.0).color(if selected { p.icon } else { p.icon_muted })
        }
        ToolStatus::Error => icon(&ic::CIRCLE_X, 12.0).color(p.danger),
    };
    let label = if tool.title.is_empty() {
        tool.name.clone()
    } else {
        format!("{}: {}", tool.name, truncate_chars(&tool.title, 28))
    };
    let fill = match (selected, matches!(tool.status, ToolStatus::Error)) {
        (false, _) => p.bg_base.alpha(0.0),
        (true, true) if opencode_ui::glass::is_active() => p.danger_bg,
        (true, _) => p.row_active,
    };
    row()
        .key(format!("focus-tool-{idx}"))
        .role("button")
        .h(22.0)
        .px(7.0)
        .gap(4.0)
        .center_y()
        .radius(999.0)
        .focus_inset(p)
        .fill(fill)
        .border(1.0, p.border_muted)
        .hover(p.hover)
        .press(p.pressed)
        .child(glyph)
        .child(text(label).font(UI_SMALL).color(if selected { p.text } else { p.muted }).truncate_fade().max_w(220.0))
        .on_press(move |s: &mut App, tx: &mut Tx| {
            super::dispatch(s, super::Event::SelectTool(Some(idx)), tx);
        })
}

/// Standard floating surface styling with crisp elevation and outer contrast ring over any webpage.
pub(super) fn card_surface(p: &Pal, radius: f32) -> El {
    let base = col().corners([radius; 4]).clip_soft(0.0);
    if opencode_ui::glass::is_active() {
        opencode_ui::glass::apply(base, opencode_ui::glass::GlassTier::Popover)
    } else {
        base.fill(if p.dark { p.layer1 } else { p.bg_base }).border(1.0, p.border).elevate(p.floating)
    }
}

/// Tiny 24×24 icon button used in overlay headers.
pub(super) fn mini_icon_btn<F>(
    p: &Pal,
    key: &'static str,
    glyph: &'static rune::Icon,
    tip: &'static str,
    active: bool,
    on_press: F,
) -> El
where
    F: Fn(&mut App, &mut Tx) + 'static,
{
    el().key(key)
        .role("button")
        .label_static(tip)
        .help(tip)
        .help_side(rune::Side::Top)
        .size(24.0, 24.0)
        .radius(5.0)
        .center()
        .focus_inset(p)
        .fill(if active { p.row_active } else { p.bg_base.alpha(0.0) })
        .hover(p.hover)
        .press(p.pressed)
        .child(icon(glyph, 14.0).color(if active { p.accent } else { p.icon_muted }))
        .on_press(on_press)
}
