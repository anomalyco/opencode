//! Subagent session status bar (`packages/app/src/session/composer/subagent-bar.tsx`).
//!
//! A subagent session's composer sits under one quiet status line on the timeline's own surface
//! (shown alone on closed, read-only Code Mode workers): the run's state and duration, the agent,
//! provider / model and variant, and the way back (`Main session` / `Esc`).

use opencode_kit::client::{Prompt, Write};
use opencode_kit::model::{self, SessionInfo};
use rune::{El, Key, KeyEvent, TextStyle, Tx, col, el, icon, row, text, text_static};
use rune_theme_opencode::icons as ic;
use session_view::focus::FocusExt;
use session_view::palette::Pal;
use session_view::style::{activity_ring_sized, activity_ring_static};
use session_view::virtual_key::{with_prefixed_key, with_u64_key};

use crate::{SubagentModel, SubagentsHost, open_parent, run_clock, run_time, subtree_running};

/// The open page's session when it's a subagent's.
pub fn subagent_page(host: &dyn SubagentsHost) -> Option<&SessionInfo> {
    let id = host.active_session_id()?;
    host.session_info(id).filter(|i| i.parent.is_some())
}

/// The write that sends `prompt` to `session`, a subagent's as any other.
pub fn send_write(_host: &dyn SubagentsHost, session: &str, prompt: Prompt) -> Write {
    Write::Send { session: session.to_owned(), prompt }
}

/// Esc on a subagent's page: back to the session that started it
/// (`packages/app/src/session/composer/region.tsx:201-205`).
pub fn esc(host: &mut dyn SubagentsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let m = ev.mods;
    ev.key == Key::Escape && !m.cmd && !m.ctrl && !m.alt && !m.shift && subagent_page(host).is_some() && open_parent(host, tx)
}

/// The bar's words (`subagent-bar.tsx`): 12 on 16 at 440, tabular, faint.
const BAR: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0).tracking(-0.04).features("\"tnum\"");
/// The back button's label (`Button size="small"`): 13 on 20 at 530.
const BACK: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0).tracking(-0.04);
/// Trailing linear fade when left metadata overflows a narrow bar (1.5 em at 12 pt `BAR`).
const SUMMARY_FADE: f32 = 18.0;
/// Minimum width the model name keeps while truncating so it never collapses to 0 pt and leaves
/// an orphaned variant label beside `·`.
const MODEL_MIN_W: f32 = 40.0;

/// How long the latest run took, or has taken so far: from when it started (`time.busy`), not
/// from when the session was made, so a follow-up that wakes an old worker counts its own
/// seconds. A running session's `busy` counts only when it's this run's: after its last idle and
/// not ahead of the unrounded clock (in a run's first partial second it is ahead of the
/// whole-second `run_clock`, and is still valid). Without one, a running session counts from when
/// its last run ended (`run_started`) and a finished one from its creation. Never below zero.
fn run_ms(host: &dyn SubagentsHost, info: &SessionInfo, running: bool) -> i64 {
    let (end, start) = if running {
        let now = host.now_ms();
        let since_idle = info.idle.unwrap_or(info.created);
        let start = match info.busy.get() {
            Some(busy) if busy >= info.created && busy >= since_idle && busy <= now => busy,
            _ => host.run_started(&info.id, None),
        };
        (run_clock(host), start)
    } else {
        let end = info.idle.unwrap_or(info.updated);
        let start = match info.busy.get() {
            Some(busy) if busy >= info.created && busy <= end => busy,
            _ => info.created,
        };
        (end, start)
    };
    (end - start).max(0)
}

fn bar_w(s: &str) -> f32 {
    if s.is_empty() { 0.0 } else { rune::text::measure(s, &[], BAR, None).0 }
}

/// Subagent status bar in the composer dock slot (`packages/app/src/session/composer/subagent-bar.tsx`):
/// status icon, status & duration, agent, provider / model & variant, and `Main session` (`Esc`).
/// Only what is known shows, with one `·` separator between neighbours.
pub fn status_line<H: SubagentsHost + 'static>(host: &H, p: &Pal, id: &str) -> Option<El> {
    if host.session_info(id).is_none_or(|i| i.parent.is_none()) {
        return None;
    }
    let glass = opencode_ui::glass::is_active();
    let back = build_back_shell(p, host.shows_esc_keycap(), glass).on_press(|s: &mut H, tx: &mut Tx| back_to_parent(s, tx));
    build_status_line(host, p, id, back, glass)
}

fn back_to_parent(host: &mut dyn SubagentsHost, tx: &mut Tx) {
    tx.instant();
    let _ = open_parent(host, tx);
}

fn build_back_shell(p: &Pal, show_esc: bool, glass: bool) -> El {
    row()
        .key("back")
        .role("button")
        .label_static(opencode_i18n::t!("session.child.backToParent"))
        .h(24.0)
        .px(6.0)
        .gap(6.0)
        .center_y()
        .radius(4.0)
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .child(text(opencode_i18n::t!("session.child.backToParent")).font(BACK).color(if glass { p.muted } else { p.faint }))
        // The key shows only in a window at least 640 wide (`hidden sm:block`, `subagent-bar.tsx:110`).
        .children(show_esc.then(|| session_view::keycap::cap(p, opencode_i18n::t!("common.key.esc"), session_view::keycap::Size::Sm, session_view::keycap::Tone::Row).key("esc")))
}

fn model_view(p: &Pal, m: SubagentModel, glass: bool) -> (El, f32) {
    let (ink, icon_ink) = if glass { (p.muted, p.icon_muted) } else { (p.faint, p.icon_faint) };
    let mut span = row().key("subagent-model").shrink().min_w(0.0).center_y();
    let mut min_w = 0.0f32;
    if let Some(prov) = m.provider.filter(|s| !s.trim().is_empty()) {
        min_w += bar_w(&prov) + 3.25 + bar_w("/") + 3.16;
        span = span
            .child(text(prov).key("subagent-provider").font(BAR).color(ink).single_line())
            // `Slash gap={4}` (`subagent-bar.tsx:89`): 4 px each side less glyph side bearings.
            .child(text("/").key("subagent-slash").font(BAR).color(icon_ink).ml(3.25).mr(3.16));
    }
    let model_min = bar_w(&m.name).min(MODEL_MIN_W);
    min_w += model_min;
    // Distinct from `Kind::Model.key()` ("model") so the composer's model picker anchors and
    // returns focus to its own toolbar button rather than this label above it.
    span = span.child(text(m.name).key("subagent-model-name").font(BAR).color(ink).truncate().shrink().min_w(model_min));
    // Like message metadata: variant follows the name, dimmer, with no separator (`subagent-bar.tsx:96-101`).
    if let Some(var) = m.variant.filter(|v| !v.trim().is_empty() && v != "default") {
        let label = model::effort_label(&var);
        min_w += 4.0 + bar_w(&label);
        span = span.child(text(label).key("subagent-variant").font(BAR).color(ink).opacity(0.66).ml(4.0).single_line());
    }
    (span, min_w)
}

fn build_status_line(host: &dyn SubagentsHost, p: &Pal, id: &str, back: El, glass: bool) -> Option<El> {
    let info = host.session_info(id).filter(|i| i.parent.is_some())?;
    let running = subtree_running(host, id);
    // A clean run stays as quiet as the rest of the bar; a failed one is red and an interrupted
    // one amber, its mark and word both, as the timeline marks them.
    let quiet = if glass { (p.muted, p.icon_muted) } else { (p.faint, p.icon_faint) };
    let ink = quiet.0;
    let (glyph, status, (tone, icon_tone)) = if running {
        (None, Some(opencode_i18n::t!("session.child.status.running")), quiet)
    } else {
        match info.outcome_str() {
            Some("succeeded") => (Some(&ic::CHECK), Some(opencode_i18n::t!("session.child.status.succeeded")), quiet),
            // Official `subagent-bar.tsx:53-55` uses `close` for both failed and interrupted runs.
            Some("failed") => (Some(&ic::OUTLINE_XMARK), Some(opencode_i18n::t!("session.child.status.failed")), (p.danger, p.danger)),
            Some("interrupted") => (Some(&ic::OUTLINE_XMARK), Some(opencode_i18n::t!("session.child.status.interrupted")), (p.warning, p.warning)),
            _ => (None, None, quiet),
        }
    };
    let words = |t: String| text(t).font(BAR).color(ink).single_line();
    let mut summary = row().key("summary").grow(1.0).shrink().min_w(0.0).h_full().gap(6.0).center_y();
    let dot_w = bar_w("\u{b7}");
    let mut min_w = 0.0f32;
    let mut count = 0usize;
    let sep = |s: El, n: &mut usize, min_w: &mut f32| -> El {
        let out = if *n > 0 {
            *min_w += 6.0 + dot_w + 6.0;
            s.child(with_u64_key("dot-", *n as u64, |k| text_static("\u{b7}").key(k)).font(BAR).color(ink).single_line())
        } else {
            s
        };
        *n += 1;
        out
    };
    if let Some(st) = status {
        let ms = run_ms(host, info, running);
        summary = sep(summary, &mut count, &mut min_w).child(text_static(st).font(BAR).color(tone).single_line().key("status"));
        min_w += bar_w(st);
        summary = sep(summary, &mut count, &mut min_w).child(with_prefixed_key("bar-time-", id, |k| run_time(k, ms, BAR, ink)));
        min_w += bar_w(&crate::elapsed(ms));
    }
    if let Some(name) = session_view::activity::events::agent_name(Some(&info.agent)) {
        min_w += bar_w(&name);
        // Distinct from `Kind::Agent.key()` ("agent") so the composer's agent picker anchors and
        // returns focus to its own toolbar button rather than this label above it.
        summary = sep(summary, &mut count, &mut min_w).child(words(name).key("subagent-agent"));
    }
    if let Some(m) = host.subagent_model(id) {
        let (model_el, model_min) = model_view(p, m, glass);
        min_w += model_min;
        summary = sep(summary, &mut count, &mut min_w).child(model_el);
    }
    // Official `packages/app/src/session/composer/subagent-bar.tsx:61` uses `flex min-w-0 flex-1`
    // without `overflow-hidden`, which lets non-shrinking metadata collide with `Main session`
    // in narrow panes. Clip `summary` to its flex box (with a trailing fade only on overflow) so
    // the left metadata never touches the 8 pt gap or the back button.
    let overflow = rune::memo::layout_in_with("subagent-bar", "summary", move |r| min_w > r[2] + 0.5);
    let fits = overflow == Some(false);
    let overflows = overflow == Some(true);
    let summary = if fits {
        summary
    } else {
        summary.clip_fade_x_linear(0.0, if overflows { SUMMARY_FADE } else { 0.0 })
    };
    let line = row()
        .key("subagent-bar")
        .w_full()
        .min_w(0.0)
        .max_w(session_view::style::dock_w())
        .h(32.0)
        .pl(12.0)
        .pr(6.0)
        .gap(8.0)
        .center_y();
    let mut line = if glass {
        opencode_ui::glass::apply(line.radius(10.0), opencode_ui::glass::GlassTier::Composer)
    } else {
        line.fill(p.bg_base)
    };
    if status.is_some() {
        let mark = el().key("status-icon").size(16.0, 16.0).center();
        line = line.child(match glyph {
            Some(g) => mark.child(icon(g, 14.0).color(icon_tone)),
            None => mark.child(if host.software_decorative_reduced() { activity_ring_static(p, 16.0) } else { activity_ring_sized(p, 16.0) }),
        });
    }
    Some(col().key("subagent-status").w_full().min_w(0.0).center().child(line.child(summary).child(back)))
}
