//! `/goal` overflow guard: an over-limit goal draft shows its char count, blocks a normal send,
//! offers a self-healing rewrite through the server's `opencode.goal/rewrite` RPC, and lets the
//! person send the objective without the `/goal` command after confirming.
//!
//! State lives in an explicit machine stored in `App::kernel.slots`. The server owns the limit and
//! rewrite loop; this module mirrors its `/goal` argument parsing and UTF-16 length so the guard
//! agrees with the command before asking the server.

mod view;

pub(crate) use view::{actions, notice, overlay, toolbar_width};
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) use view::confirm_stage;

use std::borrow::Cow;
use std::cell::Cell;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_i18n::t;
use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::wire_error::{WireError, WireKind};
use rune::{Tracked, Tx};
use session_view::composer::{ComposerHost, GoalPhase};

use crate::jobs::Apply;
use crate::pickers::PickerHost as _;
use crate::{App, Route, Source};

/// Mirrors `Goal.MAX_OBJECTIVE` in `packages/schema/src/goal.ts`; the server rejects longer goals.
pub(crate) const MAX_OBJECTIVE: usize = 4_000;
pub(crate) const OVERLAY_ID: &str = "dialog.goal_overflow";
/// How long a fixture run simulates the rewrite RPC before applying its demo result.
const FIXTURE_REWRITE_MS: u64 = 2_400;
/// Target size for a fixture run's demo rewrite; sentence boundaries keep it readable.
const FIXTURE_DEMO_LIMIT: usize = 700;

#[derive(Default)]
pub(crate) struct GoalGuard {
    pub state: State,
    issued: u64,
    /// The composer/route identity last reflected in `state`, so idle polls stay O(1).
    stamp: Cell<Option<u64>>,
}

/// Who completes a rewrite: the live server's RPC, a story held for inspection, or a fixture
/// run's scheduled demo result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Completion {
    Remote,
    Story,
    Fixture { due_ms: u64, objective: Box<str> },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    #[default]
    Idle,
    Overflow { count: usize },
    Confirming { count: usize },
    Rewriting {
        attempt: u64,
        original: String,
        target: String,
        count: usize,
        completion: Completion,
    },
}

pub(crate) enum Event {
    Checked { overflow: Option<usize> },
    Submit,
    ConfirmSend,
    ConfirmEdit,
    Rewrite {
        attempt: u64,
        original: String,
        objective: String,
        target: String,
        count: usize,
        completion: Completion,
    },
    RewriteFinished { attempt: u64, result: Result<String, String> },
    Cancel,
    Reset,
}

pub(crate) enum Effect {
    OpenConfirm,
    CloseConfirm,
    FocusPrompt,
    StartRewrite { attempt: u64, objective: String },
    ApplyRewrite { target: String, original: String, objective: String },
    SendWithoutGoal,
    RewriteFailed(String),
}

pub(crate) static GOAL_GUARD: Slot<GoalGuard> = Slot::new();

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Overflow {
    pub count: usize,
    pub objective: String,
}

/// Parses a composer draft as `/goal <objective>` with the same rules as the server's command:
/// `parse_slash` trims the arguments and the goal plugin unquotes one matching quote pair.
pub(crate) fn parse_overflow(text: &str) -> Option<Overflow> {
    let (name, args) = opencode_feature_composer_input::slash::parse_slash(text.trim())?;
    if name != "goal" {
        return None;
    }
    let objective = unquote(args.trim());
    let count = objective.encode_utf16().count();
    (count > MAX_OBJECTIVE).then(|| Overflow { count, objective: objective.to_owned() })
}

fn unquote(text: &str) -> &str {
    let mut chars = text.chars();
    let Some(first) = chars.next() else { return text };
    let Some(last) = chars.next_back() else { return text };
    let paired = matches!((first, last), ('"', '"') | ('\'', '\'') | ('“', '”') | ('‘', '’'));
    if !paired || text.len() < first.len_utf8() + last.len_utf8() {
        return text;
    }
    let inner = &text[first.len_utf8()..text.len() - last.len_utf8()];
    inner.trim()
}

/// Byte length of `/goal` and its surrounding leading whitespace in a draft, for "Send without
/// /goal"; removing only that range keeps mention pills and their marks intact.
fn goal_prefix_len(text: &str) -> Option<usize> {
    let trimmed = text.trim_start();
    let leading = text.len() - trimmed.len();
    let rest = trimmed.strip_prefix("/goal")?;
    if rest.is_empty() {
        return Some(text.len());
    }
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some(leading + "/goal".len() + rest.len() - rest.trim_start().len())
}

/// One transition of the goal guard. Effects are run by [`dispatch`], never inside `step`.
pub(crate) fn step(state: &mut State, event: Event) -> Vec<Effect> {
    use Effect as F;
    use Event as E;
    match event {
        E::Checked { overflow } => match (state.clone(), overflow) {
            (State::Rewriting { .. }, _) => Vec::new(),
            (State::Overflow { count }, Some(next)) if count == next => Vec::new(),
            (State::Overflow { .. }, Some(count)) => {
                *state = State::Overflow { count };
                Vec::new()
            }
            (State::Confirming { count }, Some(next)) if count == next => Vec::new(),
            (State::Confirming { .. }, Some(count)) => {
                *state = State::Overflow { count };
                vec![F::CloseConfirm]
            }
            (State::Confirming { .. }, None) => {
                *state = State::Idle;
                vec![F::CloseConfirm]
            }
            (_, Some(count)) => {
                *state = State::Overflow { count };
                Vec::new()
            }
            (_, None) => {
                *state = State::Idle;
                Vec::new()
            }
        },
        E::Submit => match *state {
            State::Overflow { count } => {
                *state = State::Confirming { count };
                vec![F::OpenConfirm]
            }
            _ => Vec::new(),
        },
        E::ConfirmSend => match *state {
            State::Confirming { .. } => {
                *state = State::Idle;
                vec![F::CloseConfirm, F::SendWithoutGoal]
            }
            _ => Vec::new(),
        },
        E::ConfirmEdit => match *state {
            State::Confirming { count } => {
                *state = State::Overflow { count };
                vec![F::CloseConfirm, F::FocusPrompt]
            }
            _ => Vec::new(),
        },
        E::Cancel => match *state {
            State::Confirming { count } => {
                *state = State::Overflow { count };
                vec![F::CloseConfirm, F::FocusPrompt]
            }
            State::Rewriting { count, .. } => {
                *state = State::Overflow { count };
                vec![F::FocusPrompt]
            }
            _ => Vec::new(),
        },
        E::Rewrite { attempt, original, objective, target, count, completion } => match *state {
            State::Overflow { .. } => {
                *state = State::Rewriting { attempt, original, target, count, completion };
                vec![F::StartRewrite { attempt, objective }]
            }
            _ => Vec::new(),
        },
        E::RewriteFinished { attempt, result } => match state.clone() {
            State::Rewriting { attempt: current, original, target, count, .. } if current == attempt => match result {
                Ok(objective) => {
                    *state = State::Idle;
                    vec![F::ApplyRewrite { target, original, objective }]
                }
                Err(message) => {
                    *state = State::Overflow { count };
                    vec![F::RewriteFailed(message), F::FocusPrompt]
                }
            },
            _ => Vec::new(),
        },
        E::Reset => match std::mem::take(state) {
            State::Confirming { .. } => vec![F::CloseConfirm],
            _ => Vec::new(),
        },
    }
}

fn dispatch(s: &mut App, event: Event, tx: &mut Tx) -> bool {
    let before = s.kernel.slots.untracked(&GOAL_GUARD).state.clone();
    let mut next = before.clone();
    let effects = step(&mut next, event);
    let changed = next != before;
    if changed {
        s.kernel.slots.get_mut(&GOAL_GUARD).state = next;
    }
    for effect in effects {
        run_effect(s, effect, tx);
    }
    changed
}

fn run_effect(s: &mut App, effect: Effect, tx: &mut Tx) {
    match effect {
        Effect::OpenConfirm => {
            tx.instant();
            let return_focus = tx.focused().map(str::to_owned);
            opencode_kernel::AppOverlays::on_overlay_opened(s, OVERLAY_ID, return_focus);
        }
        Effect::CloseConfirm => {
            tx.instant();
            opencode_kernel::AppOverlays::on_overlay_closed(s, OVERLAY_ID);
        }
        Effect::FocusPrompt => {
            s.composer.focused = true;
            tx.focus("prompt", false);
        }
        Effect::StartRewrite { attempt, objective } => launch_rewrite(s, attempt, objective, tx),
        Effect::ApplyRewrite { target, original, objective } => {
            apply_rewrite(s, &target, &original, objective, tx);
        }
        Effect::SendWithoutGoal => perform_send_without_goal(s, tx),
        Effect::RewriteFailed(message) => {
            let description = if message.trim().is_empty() {
                t!("rune.goal.rewriteFailedDetail")
            } else {
                message.as_str()
            };
            crate::status_toast::fail(s, t!("rune.goal.rewriteFailed"), description);
            s.composer.focused = true;
            tx.focus("prompt", false);
        }
    }
}

fn sync_stamp(s: &App) -> u64 {
    let guarded = !matches!(s.kernel.slots.untracked(&GOAL_GUARD).state, State::Idle);
    let child = guarded
        && match Tracked::untracked(&s.route) {
            Route::Session { id, .. } => s.session_untracked(id).is_some_and(|i| i.parent.is_some()),
            _ => false,
        };
    let mut h = DefaultHasher::new();
    (
        Tracked::id(&s.composer),
        Tracked::version(&s.composer),
        Tracked::id(&s.route),
        Tracked::version(&s.route),
        s.checkout.version(),
        s.live(),
        s.settings_open(),
        shell_mode(s),
        child,
    )
        .hash(&mut h);
    h.finish()
}

fn current_target(s: &App) -> String {
    match Tracked::untracked(&s.route) {
        Route::Session { server, id } => format!("{}:{id}", server.as_str()),
        Route::Draft(id) => format!("draft:{id}"),
        Route::Home | Route::Automations => String::new(),
    }
}

fn active(s: &App) -> bool {
    if s.settings_open() {
        return false;
    }
    match Tracked::untracked(&s.route) {
        Route::Draft(_) => true,
        Route::Session { server, id } => {
            (!s.live() || crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s)))
                && s.session_untracked(id).is_none_or(|i| i.parent.is_none())
        }
        Route::Home | Route::Automations => false,
    }
}

fn shell_mode(s: &App) -> bool {
    s.kernel.slots.untracked(&crate::add_menu::ADD_MENU).shell()
}

fn wire_text(s: &App) -> Cow<'_, str> {
    let composer = Tracked::untracked(&s.composer);
    if composer.pills().any(|(_, id)| id.starts_with("session:")) {
        Cow::Owned(s.mention_wire().text)
    } else {
        Cow::Borrowed(composer.text.as_str())
    }
}

fn overflow_count(s: &App) -> Option<usize> {
    if !active(s) || shell_mode(s) {
        return None;
    }
    parse_overflow(&wire_text(s)).map(|overflow| overflow.count)
}

/// Reconciles the guard with the composer's current text and route. Idle typing stays in the
/// unchanged state without bumping the tracked slot.
pub(crate) fn refresh(s: &mut App, tx: &mut Tx) -> bool {
    let current = s.kernel.slots.untracked(&GOAL_GUARD).state.clone();
    s.kernel.slots.untracked(&GOAL_GUARD).stamp.set(Some(sync_stamp(s)));
    let mut changed = false;
    if let State::Rewriting { original, target, .. } = &current {
        let composer = Tracked::untracked(&s.composer);
        if !active(s) || composer.text != *original || current_target(s) != *target {
            changed = dispatch(s, Event::Reset, tx);
        } else {
            return false;
        }
    }
    changed | dispatch(s, Event::Checked { overflow: overflow_count(s) }, tx)
}

fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let stamp = sync_stamp(s);
    if s.kernel.slots.untracked(&GOAL_GUARD).stamp.get() == Some(stamp) {
        let state = s.kernel.slots.untracked(&GOAL_GUARD).state.clone();
        if let State::Rewriting {
            attempt,
            completion: Completion::Fixture { due_ms, objective },
            ..
        } = state
        {
            let due = due_ms as f64 / 1000.0;
            if now + 1e-9 >= due {
                let result = validate_rewrite(objective.into_string());
                return dispatch(s, Event::RewriteFinished { attempt, result }, tx);
            }
            tx.wake_at(due);
        }
        return false;
    }
    refresh(s, tx)
}

/// Intercepts a normal submit while the goal overflows: Enter opens the confirmation instead of
/// sending, while a rewrite or open confirmation keeps the composer from sending.
pub(crate) fn intercept_submit(s: &mut App, tx: &mut Tx) -> bool {
    refresh(s, tx);
    let state = s.kernel.slots.untracked(&GOAL_GUARD).state.clone();
    match state {
        State::Idle => false,
        State::Overflow { .. } => {
            dispatch(s, Event::Submit, tx);
            true
        }
        State::Confirming { .. } | State::Rewriting { .. } => true,
    }
}

pub(crate) fn start_rewrite(s: &mut App, tx: &mut Tx) {
    refresh(s, tx);
    if !matches!(s.kernel.slots.untracked(&GOAL_GUARD).state, State::Overflow { .. }) {
        return;
    }
    let text = wire_text(s);
    let Some(overflow) = parse_overflow(&text) else { return };
    let original = Tracked::untracked(&s.composer).text.clone();
    let target = current_target(s);
    let attempt = {
        let slot = s.kernel.slots.get_mut(&GOAL_GUARD);
        slot.issued = slot.issued.wrapping_add(1).max(1);
        slot.issued
    };
    let objective = overflow.objective;
    let completion = if matches!(*s.source, Source::Live { .. }) {
        Completion::Remote
    } else if s.fixture_run.stage.is_some() {
        Completion::Story
    } else {
        let due_ms = (*s.clock * 1000.0).round() as u64 + FIXTURE_REWRITE_MS;
        Completion::Fixture { due_ms, objective: demo_rewrite(&objective).into_boxed_str() }
    };
    dispatch(
        s,
        Event::Rewrite {
            attempt,
            original,
            objective,
            target,
            count: overflow.count,
            completion,
        },
        tx,
    );
}

pub(crate) fn cancel_rewrite(s: &mut App, tx: &mut Tx) {
    if matches!(s.kernel.slots.untracked(&GOAL_GUARD).state, State::Rewriting { .. }) {
        dispatch(s, Event::Cancel, tx);
        tx.instant();
    }
}

pub(crate) fn confirming(s: &App) -> bool {
    matches!(s.kernel.slots.untracked(&GOAL_GUARD).state, State::Confirming { .. })
}

pub(crate) fn rewriting(s: &App) -> bool {
    matches!(s.kernel.slots.untracked(&GOAL_GUARD).state, State::Rewriting { .. })
}

pub(crate) fn phase(s: &App) -> Option<GoalPhase> {
    match s.kernel.slots.get(&GOAL_GUARD).state {
        State::Idle => None,
        State::Overflow { .. } => Some(GoalPhase::Overflow),
        State::Confirming { .. } => Some(GoalPhase::Confirming),
        State::Rewriting { .. } => Some(GoalPhase::Rewriting),
    }
}

/// A compact stamp included in composer cache hashes so guard changes invalidate the outer card.
pub(crate) fn stamp(s: &App) -> u64 {
    let mut h = DefaultHasher::new();
    (s.kernel.slots.cell_id(&GOAL_GUARD), s.kernel.slots.version(&GOAL_GUARD)).hash(&mut h);
    h.finish()
}

pub(crate) fn confirm_edit(s: &mut App, tx: &mut Tx) {
    dispatch(s, Event::ConfirmEdit, tx);
}

pub(crate) fn confirm_send(s: &mut App, tx: &mut Tx) {
    dispatch(s, Event::ConfirmSend, tx);
}

pub(crate) fn dismiss_confirm(s: &mut App, tx: &mut Tx) {
    dispatch(s, Event::ConfirmEdit, tx);
}

pub(crate) fn send_without_goal(s: &mut App, tx: &mut Tx) {
    let state = s.kernel.slots.untracked(&GOAL_GUARD).state.clone();
    if matches!(state, State::Rewriting { .. }) {
        return;
    }
    if matches!(state, State::Confirming { .. }) {
        dispatch(s, Event::ConfirmSend, tx);
        return;
    }
    if !matches!(state, State::Idle) {
        dispatch(s, Event::Reset, tx);
    }
    perform_send_without_goal(s, tx);
}

fn perform_send_without_goal(s: &mut App, tx: &mut Tx) {
    let Some(prefix) = goal_prefix_len(&Tracked::untracked(&s.composer).text) else { return };
    let focused = s.composer.focused;
    s.composer.set_selection(0, prefix);
    s.composer.insert("");
    s.composer.focused = focused;
    s.composer_on_change(tx);
    s.send(tx);
}

fn launch_rewrite(s: &mut App, attempt: u64, objective: String, tx: &mut Tx) {
    let directory = s.composer_directory();
    let model = s.picked_choice().1.or_else(|| {
        let selected = s.selection().model;
        (!selected.id.is_empty() && !selected.provider.is_empty()).then_some(selected)
    });
    tx.instant();
    // Keep focus in the prompt so Enter stays blocked and one Escape cancels immediately.
    s.composer.focused = true;
    tx.focus("prompt", false);
    if !matches!(*s.source, Source::Live { .. }) {
        // A fixture run completes via `poll` at its scheduled time; a story holds the animation.
        if let State::Rewriting { completion: Completion::Fixture { due_ms, .. }, .. } =
            s.kernel.slots.untracked(&GOAL_GUARD).state
        {
            tx.wake_at(due_ms as f64 / 1000.0);
        }
        return;
    }
    s.job_async(move |srv| async move {
        let raw = srv
            .goal_rewrite((!directory.is_empty()).then_some(directory.as_str()), &objective, model.as_ref())
            .await;
        let result = match raw {
            Ok(objective) => Ok(objective),
            Err(error) => Err(wire_message(&error)),
        };
        Box::new(move |s: &mut App, tx: &mut Tx| {
            let result = result.and_then(validate_rewrite);
            dispatch(s, Event::RewriteFinished { attempt, result }, tx);
        }) as Apply
    });
}

fn apply_rewrite(s: &mut App, target: &str, original: &str, objective: String, tx: &mut Tx) {
    if current_target(s) != target || Tracked::untracked(&s.composer).text != original {
        return;
    }
    let focused = s.composer.focused;
    s.composer.clear();
    s.composer.insert(&format!("/goal {objective}"));
    s.composer.focused = focused;
    let end = s.composer.text.len();
    s.composer.set_selection(end, end);
    s.composer.focused = true;
    tx.animated();
    tx.focus("prompt", false);
    s.composer_on_change(tx);
}

fn validate_rewrite(objective: String) -> Result<String, String> {
    let objective = objective.trim().to_owned();
    if objective.is_empty() || objective.encode_utf16().count() > MAX_OBJECTIVE {
        return Err(t!("rune.goal.rewriteInvalid").to_owned());
    }
    Ok(objective)
}

fn wire_message(error: &WireError) -> String {
    match &error.kind {
        WireKind::Status { message: Some(message), .. } | WireKind::Other(message) => message.trim().to_owned(),
        _ => String::new(),
    }
}

/// A fixture run has no model to ask, so its demo rewrite keeps the opening sentences that fit a
/// concise size; unsplittable prose falls back to what fits the server limit.
fn demo_rewrite(text: &str) -> String {
    let mut out = String::new();
    let mut used = 0;
    for sentence in text.split_inclusive(". ") {
        let width = sentence.encode_utf16().count();
        if used > 0 && used + width > FIXTURE_DEMO_LIMIT {
            break;
        }
        if used == 0 && width > FIXTURE_DEMO_LIMIT {
            return trim_to_limit(text);
        }
        out.push_str(sentence);
        used += width;
    }
    out.trim_end().to_owned()
}

/// A fixture run has no model to ask, so its demo rewrite keeps what fits the limit.
fn trim_to_limit(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_OBJECTIVE));
    let mut used = 0;
    for ch in text.chars() {
        let width = ch.len_utf16();
        if used + width > MAX_OBJECTIVE {
            break;
        }
        out.push(ch);
        used += width;
    }
    out.trim_end().to_owned()
}

/// Kernel feature registration for the goal guard, its confirmation, and its composer poll.
pub(crate) struct GoalGuardFeature;

impl Feature<App> for GoalGuardFeature {
    fn id(&self) -> &'static str {
        "feature.goal_guard"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&GOAL_GUARD);
        builder.register_overlay(
            opencode_kernel::OverlayRegistration::<App>::new(OVERLAY_ID)
                .with_render(crate::overlays::layer::ACTION_DIALOG, |s, cx| {
                    let p = crate::palette::pal(s.dark(cx));
                    view::confirm(s, &p, cx)
                })
                .with_dismiss(dismiss_confirm),
        );
        builder.schedule(crate::tick::stage::DERIVE_COMPOSER, "goal_guard.poll", poll);
    }
}
