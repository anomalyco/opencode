//! Lazy WebAssembly code-splitting boundary (`#[rune::split("devtools")]`) for the Rewind
//! [`Scrub`] overlay UI and clip export/send helpers.
//!
//! Live frame recording (`Rewind::new()` + `tx.record_rewind(Some(&rewind))`) and immediate freeze
//! (`Rewind::freeze()`) stay in `main.wasm` so zero glitch frames are lost while the chunk
//! downloads. On native desktop and unsplit `-Dev` web builds, [`SplitSlot::load`] resolves
//! synchronously in zero frames.

use std::any::Any;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::sync::Arc;

use opencode_i18n::t;
use opencode_kernel::Slot;
use opencode_kit::model::{Message, Transcript};
#[cfg(target_arch = "wasm32")]
use opencode_kit::prompt::Prompt;
use rune::lazy::{LazyError, LazyView};
use rune::rewind::{Clip, Keyed, Scrub, Sent};
use rune::split::{SplitError, SplitSlot, slot};
use rune::{Color, El, Key, KeyEvent, Tx, Waker, col, el, row, text};
use rune_kit::ButtonVariant;
use session_view::palette::Pal;

use crate::palette::kit;
use crate::{App, Source, widgets};

/// Per-window split loader slot for the `devtools` Wasm chunk (`0` new `App` fields).
pub(crate) static DEVTOOLS_SPLIT: Slot<DevtoolsSplit> = Slot::new_untracked_mut();

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum LoadPhase {
    #[default]
    Idle,
    Requested,
    Ready,
}

/// `Copy` vtable of plain function pointers returned across the `#[rune::split("devtools")]` boundary.
#[derive(Clone, Copy)]
pub(crate) struct DevtoolsModule {
    open_scrub: fn(Arc<Clip>) -> Box<dyn Any>,
    view_scrub: fn(&dyn Any) -> El,
    key_scrub: fn(&mut App, &KeyEvent, &mut Tx),
}

pub(crate) struct DevtoolsSplit {
    slot: SplitSlot<DevtoolsModule>,
    phase: LoadPhase,
}

impl Default for DevtoolsSplit {
    fn default() -> Self {
        Self { slot: slot(load_devtools_module), phase: LoadPhase::Idle }
    }
}

impl DevtoolsSplit {
    pub(super) fn set_waker(&mut self, waker: Waker) {
        self.slot.set_waker(waker);
    }

    fn needs_poll(&self) -> bool {
        self.slot.is_loading() || self.phase == LoadPhase::Requested
    }
}

#[rune::split("devtools")]
pub(crate) async fn load_devtools_module() -> DevtoolsModule {
    DevtoolsModule {
        open_scrub: |clip| {
            let mut scrub = Scrub::default();
            scrub.show(clip);
            Box::new(scrub)
        },
        view_scrub: |any| any.downcast_ref::<Scrub>().map_or_else(el, |scrub| scrub.view(scrub_lens, send)),
        key_scrub: key_scrub_impl,
    }
}

fn scrub_lens(s: &mut App) -> &mut Scrub {
    let (active, closed) = s.diag.glitch.scrub_parts_mut();
    if let Some(scrub) = active.and_then(|a| a.downcast_mut::<Scrub>()) {
        return scrub;
    }
    if !closed.as_deref().is_some_and(|a| a.is::<Scrub>()) {
        debug_assert!(closed.is_none(), "closed_scrub stored unexpected type");
        *closed = Some(Box::<Scrub>::default());
    }
    if let Some(scrub) = closed.as_deref_mut().and_then(|a| a.downcast_mut::<Scrub>()) {
        return scrub;
    }
    debug_assert!(false, "closed_scrub downcast failed");
    Box::leak(Box::<Scrub>::default())
}

fn key_scrub_impl(s: &mut App, ev: &KeyEvent, tx: &mut Tx) {
    let Some(outcome) = s.diag.glitch.active_scrub_any_mut().and_then(|a| a.downcast_mut::<Scrub>()).map(|scrub| scrub.key(ev)) else {
        return;
    };
    match outcome {
        Keyed::Closed => super::close_scrubber_app(s),
        Keyed::Send(sent) => send(s, sent, tx),
        _ => {}
    }
}

#[inline]
fn ready_module(s: &App) -> Option<DevtoolsModule> {
    s.kernel.slots.try_untracked(&DEVTOOLS_SPLIT)?.slot.value().copied()
}

pub(super) fn split_needs_poll(s: &App) -> bool {
    s.kernel.slots.try_untracked(&DEVTOOLS_SPLIT).is_some_and(DevtoolsSplit::needs_poll)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn wake_app(s: &App) {
    if let Some(waker) = rune::Tracked::untracked(&s.waker).as_ref() { waker(); }
}

pub(super) fn is_failed(s: &App) -> bool {
    s.kernel.slots.try_untracked(&DEVTOOLS_SPLIT).is_some_and(|st| st.slot.is_failed())
}

fn is_stale(s: &App) -> bool {
    s.kernel
        .slots
        .try_untracked(&DEVTOOLS_SPLIT)
        .and_then(|st| st.slot.error())
        .is_some_and(|err| matches!(err, LazyError::Load(SplitError::Stale { .. })))
}

pub(super) fn handle_failed_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) {
    if ev.mods.ctrl || ev.mods.alt || ev.mods.cmd {
        return;
    }
    let primary = if is_stale(s) { "rewind-split-reload" } else { "rewind-split-retry" };
    if ev.key == Key::Tab {
        let next = if tx.focused() == Some(primary) { "rewind-split-close" } else { primary };
        tx.focus(next, true);
        return;
    }
    let activate = ev.key == Key::Enter || matches!(&ev.key, Key::Text(t) if t == " ");
    if !activate {
        return;
    }
    match tx.focused() {
        Some("rewind-split-reload") => {
            tx.instant();
            if !crate::surfaces::split::reload_browser_page() { retry_load(s, tx); }
        }
        Some("rewind-split-retry") => {
            tx.instant();
            retry_load(s, tx);
        }
        Some("rewind-split-close") => {
            tx.instant();
            super::close_scrubber_app(s);
        }
        _ => {}
    }
}

pub(super) fn on_cancelled(s: &mut App) {
    let Some(st) = s.kernel.slots.try_get_mut_untracked(&DEVTOOLS_SPLIT) else { return };
    if st.phase == LoadPhase::Requested {
        st.phase = LoadPhase::Idle;
        s.kernel.slots.touch(&DEVTOOLS_SPLIT);
    }
}

pub(super) fn ensure_loaded(s: &mut App, mut tx: Option<&mut Tx>) {
    if let Some(m) = ready_module(s) {
        s.diag.glitch.attach_scrub(m.open_scrub);
        return;
    }
    let changed = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&DEVTOOLS_SPLIT);
        let prev_phase = st.phase;
        if st.phase == LoadPhase::Idle { st.phase = LoadPhase::Requested; }
        let started = match tx.as_deref_mut() {
            Some(tx) if st.slot.is_idle() => st.slot.load(tx),
            Some(tx) if st.slot.is_failed() => st.slot.retry(tx),
            _ => false,
        };
        started || st.phase != prev_phase
    };
    if changed { s.kernel.slots.touch(&DEVTOOLS_SPLIT); }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    drain_with_opt_tx(s, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if ready_module(s).is_some() { drain_with_opt_tx(s, tx); } else if changed { wake_app(s); }
}

fn drain_with_opt_tx(s: &mut App, tx: Option<&mut Tx>) {
    match tx {
        Some(tx) => { poll(s, tx); }
        None => { poll(s, &mut Tx::default()); }
    }
}

pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let freezing = rune::Tracked::untracked(&s.diag.glitch).is_freezing();
    if !freezing && !split_needs_poll(s) {
        return false;
    }
    let (changed, became_ready, module) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&DEVTOOLS_SPLIT);
        let mut changed = false;
        if (freezing || st.phase == LoadPhase::Requested) && st.slot.is_idle() {
            changed |= st.slot.load(tx);
        }
        changed |= st.slot.poll(tx);
        let module = st.slot.value().copied();
        let became_ready = module.is_some() && st.phase != LoadPhase::Ready;
        if became_ready { st.phase = LoadPhase::Ready; }
        (changed, became_ready, module)
    };
    if changed || became_ready { s.kernel.slots.touch(&DEVTOOLS_SPLIT); }
    let attached = if freezing && let Some(m) = module {
        s.diag.glitch.attach_scrub(m.open_scrub)
    } else {
        false
    };
    changed || became_ready || attached
}

pub(super) fn view_scrub(s: &App, scrub: &dyn Any) -> El {
    ready_module(s).map_or_else(el, |m| (m.view_scrub)(scrub))
}

pub(super) fn key_scrub(s: &mut App, ev: &KeyEvent, tx: &mut Tx) {
    if let Some(m) = ready_module(s) {
        (m.key_scrub)(s, ev, tx);
    }
}

pub(super) fn render_loading_overlay(s: &App) -> El {
    let split = s.kernel.slots.get(&DEVTOOLS_SPLIT);
    let p = &crate::palette::pal(true);
    let bar = LazyView::new(&split.slot)
        .region("rewind-split-region", "Rewind")
        .placeholder(|| loading_bar(p))
        .failed(|err| failed_bar(p, err))
        .ready(|_| el())
        .finish()
        .w_full();
    let dim = el()
        .key("rewind-dim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(Color::BLACK.alpha(0.55));
    let dock = el()
        .key("rewind-split-bar")
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .px(16.0)
        .py(14.0)
        .fill(p.bg_base.alpha(0.96))
        .border(0.5, p.border_muted)
        .child(bar);
    el().key("rewind").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).child(dim).child(dock)
}

fn skeleton_bar(p: &Pal, w: f32, h: f32, alpha: f32) -> El {
    el().w(w).h(h).radius(4.0).fill(p.border_muted.alpha(alpha))
}

fn loading_bar(p: &Pal) -> El {
    col().key("rewind-split-loading").w_full().gap(10.0)
        .child(el().w_full().h(34.0).radius(6.0).fill(p.border_muted.alpha(0.45)))
        .child(row().w_full().center_y().gap(12.0)
            .child(skeleton_bar(p, 160.0, 12.0, 0.8))
            .child(skeleton_bar(p, 220.0, 12.0, 0.5))
            .child(text("Loading Rewind…").font(widgets::BODY).color(p.muted)))
}

fn failed_bar(p: &Pal, err: &LazyError<SplitError>) -> El {
    let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
    let title = if stale { "A new version is available" } else { "Couldn't load Rewind" };
    let detail = if stale {
        "Reload the page to open Rewind with the latest build."
    } else if matches!(err, LazyError::TimedOut) {
        "Loading Rewind timed out. Check your connection and try again."
    } else {
        "Check your connection and try again."
    };
    let k = &kit(p);
    let primary = if stale {
        widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); if !crate::surfaces::split::reload_browser_page() { retry_load(s, tx); } })
            .build(k)
            .key("rewind-split-reload")
    } else {
        widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); retry_load(s, tx); })
            .build(k)
            .key("rewind-split-retry")
    };
    let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
        .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); super::close_scrubber_app(s); })
        .build(k)
        .key("rewind-split-close");
    col().key("rewind-split-failed").w_full().gap(8.0)
        .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
        .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
        .child(row().gap(8.0).child(primary).child(close))
}

fn retry_load(s: &mut App, tx: &mut Tx) {
    let changed = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&DEVTOOLS_SPLIT);
        if st.phase != LoadPhase::Ready { st.phase = LoadPhase::Requested; }
        st.slot.retry(tx)
    };
    if changed { s.kernel.slots.touch(&DEVTOOLS_SPLIT); }
    if ready_module(s).is_some() { poll(s, tx); }
}

/// Where a bundle goes: `<data dir>/rune-opencode/glitches/<ms>`, or the temp folder in tests
/// and headless runs.
#[cfg(not(target_arch = "wasm32"))]
fn bundle_dir(s: &App) -> PathBuf {
    let base = if s.persists() { crate::dirs::data() } else { None };
    base.unwrap_or_else(|| std::env::temp_dir().join("rune-opencode")).join("glitches").join(crate::wall_ms().to_string())
}

/// On the web there is no local filesystem for path attachments: build the rewind summary in
/// memory from the clip's recorded stretch, jumps and moved elements and send it as the prompt.
#[cfg(target_arch = "wasm32")]
fn web_prompt(sent: &Sent) -> Prompt {
    use std::fmt::Write as _;
    let clip = sent.clip();
    let end = sent.frames().end.min(clip.len());
    let range = sent.frames().start.min(end.saturating_sub(1))..end.max(1).min(clip.len());
    let (vw, vh) = clip.viewport();
    let dt = if range.end > range.start { (clip.time(range.end - 1) - clip.time(range.start)).max(0.0) } else { 0.0 };
    let mut out = String::new();
    let note = sent.note().trim();
    if !note.is_empty() {
        let _ = writeln!(out, "{note}\n");
    }
    let _ = writeln!(out, "## Rewind ({:.0}×{:.0} pt, frames {}..{}, {:.2}s)", vw, vh, range.start, range.end, dt);
    let jumps: Vec<usize> = range.clone().filter(|&k| clip.has_jump(k)).collect();
    if !jumps.is_empty() {
        let list: Vec<String> = jumps.iter().take(12).map(usize::to_string).collect();
        let _ = writeln!(out, "- Jumps at frames: {}", list.join(", "));
    }
    let mut moved: Vec<(f32, usize, String)> = range
        .flat_map(|k| clip.changes(k).into_iter().map(move |c| (c.distance(), k, c.label())))
        .collect();
    moved.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (_, k, label) in moved.into_iter().take(12) {
        let _ = writeln!(out, "- frame {k}: {label}");
    }
    let summary = out.trim_end().to_owned();
    Prompt {
        id: Some(opencode_kit::client::message_id()),
        text: summary.clone(),
        display_text: Some(summary),
        ..Default::default()
    }
}

fn send(s: &mut App, sent: Sent, _: &mut Tx) {
    let Some(session) = super::target(s) else {
        crate::status_toast::say(s, "Open a session to send to", "The rewind stays open until you send it.");
        return;
    };
    #[cfg(not(target_arch = "wasm32"))]
    let prompt = {
        let bundle = match sent.write(&bundle_dir(s)) {
            Ok(b) => b,
            Err(e) => return crate::status_toast::fail(s, "Couldn't save the rewind", e.to_string()),
        };
        super::prompt(&bundle)
    };
    #[cfg(target_arch = "wasm32")]
    let prompt = web_prompt(&sent);
    let local = prompt.id.clone().unwrap_or_default();
    let display = prompt.display_text.clone().unwrap_or_default();
    if matches!(*s.source, Source::Live { .. }) {
        let busy = s.busy(&session);
        let w = s.send_write(&session, prompt);
        if !s.write(w) {
            return;
        }
        if busy {
            // The server's inbox echo shows it where it waits.
            return super::close(s, &session);
        }
    }
    let t = s.transcripts.entry(session.clone()).or_insert_with(|| Transcript::new(session.clone(), vec![]));
    t.messages.push(Message::User { id: local, text: display.into() });
    super::close(s, &session);
}