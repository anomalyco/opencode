//! Lightweight snapshot of the active session transcript and reusable stream UI primitives.

use opencode_kit::model::{Message, Part, ToolStatus};
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::scroller::{Bar, scroller};
use opencode_ui::style::{UI_SMALL, activity_ring_sized};
use rune::{El, ScrollFade, Tracked, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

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

/// Snapshot of the currently viewed session for the expanded reply card.
#[derive(Clone, Debug)]
pub(super) struct StreamSnapshot {
    pub busy: bool,
    pub status_label: String,
    pub turns: Vec<TurnSnap>,
}

impl StreamSnapshot {
    pub fn latest(&self) -> Option<&TurnSnap> {
        self.turns.last()
    }
}

/// Captures a reactive snapshot of session `session_id` (reads `own_transcript_version` narrowly).
pub(super) fn capture(s: &App, session_id: &str) -> StreamSnapshot {
    // Subscribe cleanly to transcript mutations for this session without hashing every session.
    let _ = s.own_transcript_version(session_id);
    let busy = s.session_busy(session_id);
    let run = session_view::run_state::derive(s, session_id);
    let status_label = match run.activity() {
        Some(act) => act.words().to_owned(),
        None if busy => opencode_i18n::t!("session.timeline.status.working").to_owned(),
        None => "Done".to_owned(),
    };
    let mut turns: Vec<TurnSnap> = Vec::new();
    let transcripts = Tracked::untracked(&s.transcripts);
    if let Some(t) = transcripts.get(session_id) {
        let mut current: Option<TurnSnap> = None;
        for msg in &t.messages {
            match msg {
                Message::User { text, .. } => {
                    if let Some(done) = current.take() {
                        turns.push(done);
                    }
                    let prompt = text.as_cow().trim().to_owned();
                    current = Some(TurnSnap {
                        user_prompt: prompt,
                        tools: Vec::new(),
                        reply_md: String::new(),
                        streaming: false,
                        error: None,
                    });
                }
                Message::Assistant(a) => {
                    let turn = current.get_or_insert_with(|| TurnSnap {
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
        if let Some(done) = current {
            turns.push(done);
        }
    }
    StreamSnapshot { busy, status_label, turns }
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

/// Shared vertical scroll viewport with bottom-stick and soft top edge fade.
pub(super) fn scroll_body(p: &Pal, key: &str, max_h: f32, content: El) -> El {
    let viewport = col()
        .w_full()
        .max_h(max_h)
        .min_h(0.0)
        .scroll_fade(ScrollFade::feather(14.0));
    scroller(key)
        .stick_bottom()
        .bar(Bar::Native)
        .build::<App>(p, viewport, content.w_full())
}

/// Compact clickable tool-step chip.
pub(super) fn tool_chip(p: &Pal, tool: &ToolSnap, idx: usize, selected: bool) -> El {
    let glyph = match tool.status {
        ToolStatus::Pending | ToolStatus::Running => activity_ring_sized(p, 12.0),
        ToolStatus::Completed => icon(&ic::CHECK_SMALL, 12.0).color(p.success),
        ToolStatus::Error => icon(&ic::CIRCLE_X, 12.0).color(p.danger),
    };
    let label = if tool.title.is_empty() {
        tool.name.clone()
    } else {
        format!("{}: {}", tool.name, truncate_chars(&tool.title, 28))
    };
    let fill = if selected { p.row_active } else { p.layer2 };
    let border = if matches!(tool.status, ToolStatus::Error) {
        p.danger_border
    } else if selected {
        p.accent
    } else {
        p.border_muted
    };
    row()
        .key(format!("focus-tool-{idx}"))
        .role("button")
        .h(24.0)
        .px(8.0)
        .gap(5.0)
        .center_y()
        .radius(999.0)
        .fill(fill)
        .border(1.0, border)
        .hover(p.hover)
        .press(p.pressed)
        .child(glyph)
        .child(text(label).font(UI_SMALL).color(p.text).truncate_fade().max_w(220.0))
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
        .fill(if active { p.row_active } else { p.bg_base.alpha(0.0) })
        .hover(p.hover)
        .press(p.pressed)
        .child(icon(glyph, 14.0).color(if active { p.accent } else { p.icon_muted }))
        .on_press(on_press)
}
