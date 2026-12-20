//! Session details' recovery dialog (`WorkspaceMoveDialog`): the new worktree a move made is
//! ready, but the session didn't move into it. Keep it, delete it, or move the session again.
//! What it does follows Desktop's `workspace-move-machine.ts`: every move and delete carries an
//! attempt, so a late answer can't reach a dialog opened since.
//!
//! On split `wasm32` builds (`all(target_arch = "wasm32", rune_wasm_split)`), the recovery state
//! machine, wire actions, key handling, and modal UI sit behind `#[rune::split("shell_dialogs")]`
//! in [`split`] alongside `shell/navigation/layout_editor`.

// `deny` instead of `forbid`: `split` expands `#[rune::split]` with `#[allow(unsafe_code)]` under
// `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod split;

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use rune::machine::{Attempt, Seq};
use rune::{El, Key, KeyEvent, Spring, TextStyle, Transition, Tx, col, el, icon, row, text};
use rune_kit::{ButtonVariant, Loader};

use crate::App;
use crate::jobs::Apply;
use crate::palette::{Pal, kit};
use crate::servers::runtime::{active, with_server, with_server_no_snap};
use crate::widgets::{self, BODY, button};

/// Overlay identifier for [`opencode_kernel::OverlayStack`] and [`opencode_kernel::OverlayDispatcher`].
pub const OVERLAY_ID: &str = "dialog.move_recovery";

/// `dialog-title`: 15 on 20 at 530.
const TITLE: TextStyle = TextStyle::new(15.0, 530.0).lh(20.0).tracking(-0.13);
/// `error-details-text`: the code face at 12 on 18.
const ERROR: TextStyle = TextStyle::new(12.0, 400.0).mono().lh(18.0);

/// Why the session didn't move, or why deleting its worktree failed (`WorkspaceMoveFailure`).
#[derive(Clone, Debug, PartialEq)]
pub enum Reason {
    Failed(String),
    TimedOut,
    /// The session started running, so moving it would pull its checkout away mid-run.
    Running,
}

/// The dialog a retry or delete runs from (`RecoveryDialog`).
#[derive(Clone, Debug, PartialEq)]
enum Dialog {
    /// It keeps showing `reason` until the action settles.
    Open { attempt: Attempt, reason: Reason },
    /// Closed while the action kept running; a late failure toasts instead.
    Dismissed,
}

/// The new worktree's part of Desktop's `WorkspaceMoveState` (`workspace-move-machine.ts`): the
/// session moving into it, the dialog offering to retry or delete it, and the delete. Once
/// nothing is left to do, the app holds none (`idle`).
#[derive(Clone, Debug, PartialEq)]
enum State {
    /// `dialog` is the one a retry runs from; none for the first move.
    Moving { attempt: Attempt, dialog: Option<Dialog> },
    Recovering { dialog: Attempt, reason: Reason },
    Removing { attempt: Attempt, dialog: Dialog },
}

/// The worktree a move made, the session bound for it, and where that stands.
pub struct Recovery {
    generation: u64,
    pub(super) server: ServerKey,
    session: String,
    project: String,
    directory: String,
    /// The last attempt handed to a move, delete or dialog.
    issued: Seq,
    state: State,
}

impl Recovery {
    pub(super) fn is_open(&self) -> bool {
        dialog(self).is_some()
    }
}

#[cfg(feature = "perf-monitor")]
impl Recovery {
    pub(crate) fn estimated_bytes(&self) -> usize {
        let reason_bytes = |r: &Reason| match r {
            Reason::Failed(msg) => msg.capacity(),
            Reason::TimedOut | Reason::Running => 0,
        };
        let state_bytes = match &self.state {
            State::Moving { dialog: Some(Dialog::Open { reason, .. }), .. }
            | State::Removing { dialog: Dialog::Open { reason, .. }, .. }
            | State::Recovering { reason, .. } => reason_bytes(reason),
            State::Moving { .. } | State::Removing { .. } => 0,
        };
        self.session
            .capacity()
            .saturating_add(self.project.capacity())
            .saturating_add(self.directory.capacity())
            .saturating_add(state_bytes)
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Event {
    MoveSucceeded { attempt: Attempt },
    /// A failure, a timeout, or `move.blocked` (`Reason::Running`).
    MoveFailed { attempt: Attempt, reason: Reason },
    Retry { attempt: Attempt, running: bool },
    Remove { attempt: Attempt },
    RemoveSucceeded { attempt: Attempt },
    RemoveFailed { attempt: Attempt, reason: Reason },
    /// Keep worktree, Esc, the close cross or a press outside.
    Dismissed { attempt: Attempt },
}

#[derive(Clone, Debug, PartialEq)]
enum Effect {
    /// Moves the session into the worktree, unless it started running (`run-move`).
    Move { attempt: Attempt },
    /// Force-removes the worktree (`run-remove`).
    Remove { attempt: Attempt },
    /// Reports a failure no dialog shows.
    Toast { remove: bool, reason: Reason },
    /// The delete went through: the project's worktrees are listed again.
    Removed,
}

/// `transitionWorkspaceMove`, for the worktree it made. `None` is `idle`.
fn step(r: &mut Recovery, event: Event) -> (bool, Vec<Effect>) {
    let idle = |effects| (false, effects);
    match (&mut r.state, event) {
        (State::Moving { attempt, .. }, Event::MoveSucceeded { attempt: due }) if *attempt == due => idle(vec![]),
        (State::Moving { attempt, dialog }, Event::MoveFailed { attempt: due, reason }) if *attempt == due => match dialog.take() {
            Some(Dialog::Dismissed) => idle(vec![Effect::Toast { remove: false, reason }]),
            // A retry from the open dialog shows its failure in place.
            Some(Dialog::Open { attempt, .. }) => {
                r.state = State::Recovering { dialog: attempt, reason };
                (true, vec![])
            }
            None => {
                r.state = State::Recovering { dialog: r.issued.next(), reason };
                (true, vec![])
            }
        },
        (State::Moving { dialog: Some(dialog), .. } | State::Removing { dialog, .. }, Event::Dismissed { attempt: due }) if open_attempt(dialog) == Some(due) => {
            // The action keeps running; a late failure toasts instead of opening the dialog again.
            *dialog = Dialog::Dismissed;
            (true, vec![])
        }
        (State::Recovering { dialog, .. }, Event::Dismissed { attempt: due }) if *dialog == due => idle(vec![]),
        (State::Recovering { dialog, reason }, Event::Retry { attempt: due, running: false }) if *dialog == due => {
            let (attempt, dialog) = (r.issued.next(), Dialog::Open { attempt: *dialog, reason: reason.clone() });
            r.state = State::Moving { attempt, dialog: Some(dialog) };
            (true, vec![Effect::Move { attempt }])
        }
        (State::Recovering { dialog, reason }, Event::Remove { attempt: due }) if *dialog == due => {
            let (attempt, dialog) = (r.issued.next(), Dialog::Open { attempt: *dialog, reason: reason.clone() });
            r.state = State::Removing { attempt, dialog };
            (true, vec![Effect::Remove { attempt }])
        }
        (State::Removing { attempt, .. }, Event::RemoveSucceeded { attempt: due }) if *attempt == due => idle(vec![Effect::Removed]),
        (State::Removing { attempt, dialog }, Event::RemoveFailed { attempt: due, reason }) if *attempt == due => match dialog {
            Dialog::Dismissed => idle(vec![Effect::Toast { remove: true, reason }]),
            Dialog::Open { attempt, .. } => {
                r.state = State::Recovering { dialog: *attempt, reason };
                (true, vec![])
            }
        },
        _ => (true, vec![]),
    }
}

fn open_attempt(dialog: &Dialog) -> Option<Attempt> {
    match dialog {
        Dialog::Open { attempt, .. } => Some(*attempt),
        Dialog::Dismissed => None,
    }
}

fn session_busy_view(s: &App, server: &ServerKey, session: &str) -> bool {
    if *server == *active(s) { s.busy(session) } else { s.checkout.snap_busy(server, session) }
}

fn sync_overlay(s: &mut App, was_open: bool) {
    let now_open = s.location.recovery.as_ref().and_then(dialog).is_some();
    if !was_open && now_open {
        opencode_kernel::AppOverlays::on_overlay_opened(s, OVERLAY_ID, None);
    } else if was_open && !now_open {
        opencode_kernel::AppOverlays::on_overlay_closed(s, OVERLAY_ID);
    }
}

fn clear_for(s: &mut App, server: &ServerKey) {
    let Some(was_open) = rune::Tracked::untracked(&s.location)
        .recovery
        .as_ref()
        .filter(|r| r.server == *server)
        .map(Recovery::is_open)
    else {
        return;
    };
    s.location.recovery = None;
    if was_open {
        opencode_kernel::AppOverlays::on_overlay_closed(s, OVERLAY_ID);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    split::schedule_if_eligible(s);
}

/// Moves session `sid` on `server` into the new worktree `directory` of `project`, unless it
/// started running while the worktree was made (`worktree.created`); either failure opens the dialog.
pub(super) fn move_into(s: &mut App, server: ServerKey, sid: String, project: String, directory: String) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        move_into_impl(s, server, sid, project, directory);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if rune::Tracked::untracked(&s.location).recovery.is_none()
            && !split::has_pending_move_untracked(s)
            && let Some(m) = split::ready_module(s)
        {
            (m.move_into)(s, server, sid, project, directory);
            return;
        }
        split::request_move_into(s, server, sid, project, directory);
    }
}

fn move_into_impl(s: &mut App, server: ServerKey, sid: String, project: String, directory: String) {
    let Some(running) = with_server_no_snap(s, &server, |s| s.busy(&sid)) else {
        clear_for(s, &server);
        return;
    };
    let was_open = s.location.recovery.as_ref().and_then(dialog).is_some();
    let generation = s.location.next_recovery_gen();
    let mut issued = Seq::default();
    let attempt = issued.next();
    let state = if running { State::Recovering { dialog: attempt, reason: Reason::Running } } else { State::Moving { attempt, dialog: None } };
    s.location.recovery = Some(Recovery { generation, server, session: sid, project, directory, issued, state });
    sync_overlay(s, was_open);
    if !running {
        run(s, vec![Effect::Move { attempt }]);
    }
}

/// Feeds `event` to the open recovery, and runs what it asks for.
fn recovery_step(s: &mut App, event: Event) {
    let was_open = s.location.recovery.as_ref().and_then(dialog).is_some();
    let Some(r) = s.location.recovery.as_mut() else { return };
    let (live, effects) = step(r, event);
    let (server, project) = (r.server.clone(), r.project.clone());
    if !live {
        s.location.recovery = None;
    }
    sync_overlay(s, was_open);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if !live {
        split::schedule_if_eligible(s);
    }
    for effect in &effects {
        match effect {
            Effect::Toast { remove, reason } => {
                let title = if *remove { t!("plugin.details.move.removeFailed") } else { t!("plugin.details.move.failed") };
                crate::status_toast::fail(s, title, reason_text(reason));
            }
            Effect::Removed => {
                let _ = with_server(s, &server, |s| s.list_worktrees(&project));
            }
            _ => {}
        }
    }
    run(s, effects);
}

/// Starts the moves and deletes `effects` ask for; each answers with its attempt.
fn run(s: &mut App, effects: Vec<Effect>) {
    let Some(r) = s.location.recovery.as_ref() else { return };
    let (generation, server, session, project, dir) = (r.generation, r.server.clone(), r.session.clone(), r.project.clone(), r.directory.clone());
    for effect in effects {
        match effect {
            Effect::Move { attempt } => {
                let Some(busy) = with_server_no_snap(s, &server, |s| s.busy(&session)) else {
                    recovery_step(s, Event::MoveFailed { attempt, reason: Reason::Failed(t!("common.requestFailed").to_owned()) });
                    continue;
                };
                // The session started running before the move left (`move.blocked`).
                if busy {
                    recovery_step(s, Event::MoveFailed { attempt, reason: Reason::Running });
                    continue;
                }
                let (srv_key, session, dir) = (server.clone(), session.clone(), dir.clone());
                if with_server(s, &server, |s| {
                    s.job_async(move |srv| async move {
                        let moved = srv.move_session(&session, &dir).await;
                        Box::new(move |s: &mut App, tx: &mut Tx| {
                            if !rune::Tracked::untracked(&s.location)
                                .recovery
                                .as_ref()
                                .is_some_and(|r| r.generation == generation && r.server == srv_key)
                            {
                                return;
                            }
                            tx.instant();
                            let event = match moved {
                                Ok(()) => Event::MoveSucceeded { attempt },
                                Err(e) => Event::MoveFailed { attempt, reason: failure(e) },
                            };
                            recovery_step(s, event);
                        }) as Apply
                    });
                })
                .is_none()
                {
                    clear_for(s, &server);
                }
            }
            Effect::Remove { attempt } => {
                let (srv_key, project, dir) = (server.clone(), project.clone(), dir.clone());
                if with_server(s, &server, |s| {
                    s.job_async(move |srv| async move {
                        let removed = srv.remove_worktree(&project, &dir).await;
                        Box::new(move |s: &mut App, tx: &mut Tx| {
                            if !rune::Tracked::untracked(&s.location)
                                .recovery
                                .as_ref()
                                .is_some_and(|r| r.generation == generation && r.server == srv_key)
                            {
                                return;
                            }
                            tx.instant();
                            let event = match removed {
                                Ok(()) => Event::RemoveSucceeded { attempt },
                                Err(e) => Event::RemoveFailed { attempt, reason: failure(e) },
                            };
                            recovery_step(s, event);
                        }) as Apply
                    });
                })
                .is_none()
                {
                    clear_for(s, &server);
                }
            }
            Effect::Toast { .. } | Effect::Removed => {}
        }
    }
}

/// The server's error as a failure; the client's own timeout (30 s for a move, two minutes for
/// a delete, Desktop's `op.timed-out`) as one that took too long.
fn failure(e: opencode_kit::wire_error::WireError) -> Reason {
    use opencode_kit::wire_error::WireKind;
    match e.kind {
        WireKind::TimedOut => Reason::TimedOut,
        // The server's own words when it gave them, else what the client knows.
        WireKind::Status { message: Some(m), .. } => Reason::Failed(m),
        kind => Reason::Failed(kind.to_string()),
    }
}

fn reason_text(reason: &Reason) -> String {
    match reason {
        Reason::Failed(e) => e.clone(),
        Reason::TimedOut => t!("plugin.details.timedOut").to_owned(),
        Reason::Running => t!("plugin.details.move.running").to_owned(),
    }
}

/// The open dialog's attempt, while it shows.
fn dialog(r: &Recovery) -> Option<Attempt> {
    match &r.state {
        State::Recovering { dialog, .. } => Some(*dialog),
        State::Moving { dialog: Some(Dialog::Open { attempt, .. }), .. } | State::Removing { dialog: Dialog::Open { attempt, .. }, .. } => Some(*attempt),
        _ => None,
    }
}

/// Whether the move-recovery dialog is currently open (or awaiting `shell_dialogs` on split web).
pub(crate) fn is_open(s: &App) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if split::has_pending_move(s) {
        return true;
    }
    s.location.recovery.as_ref().and_then(dialog).is_some()
}

/// Keep worktree, Esc, the close cross or a press outside: the worktree stays, and so does the
/// session. A retry or delete still running toasts if it fails.
pub(crate) fn keep(s: &mut App, tx: &mut Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        keep_impl(s, tx);
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if rune::Tracked::untracked(&s.location).recovery.as_ref().and_then(dialog).is_some()
            && let Some(m) = split::ready_module(s)
        {
            (m.move_keep)(s, tx);
            split::schedule_if_eligible(s);
            return;
        }
        let _dismissed = split::dismiss_pending_move(s, tx);
    }
}

fn keep_impl(s: &mut App, tx: &mut Tx) {
    let Some(attempt) = s.location.recovery.as_ref().and_then(dialog) else { return };
    tx.instant();
    recovery_step(s, Event::Dismissed { attempt });
}

/// Retry: moves the session into the worktree again, unless it's running or busy.
fn retry(s: &mut App, tx: &mut Tx) {
    let Some((server, session, dialog)) = s.location.recovery.as_ref().and_then(|r| match r.state {
        State::Recovering { dialog, .. } => Some((r.server.clone(), r.session.clone(), dialog)),
        _ => None,
    }) else {
        return;
    };
    let Some(running) = with_server_no_snap(s, &server, |s| s.busy(&session)) else {
        tx.instant();
        clear_for(s, &server);
        return;
    };
    tx.instant();
    recovery_step(s, Event::Retry { attempt: dialog, running });
}

/// Delete worktree: removes it on the server, forced, as the project's start command may have
/// left untracked files in the new checkout.
fn remove(s: &mut App, tx: &mut Tx) {
    let Some(State::Recovering { dialog, .. }) = s.location.recovery.as_ref().map(|r| &r.state) else { return };
    let attempt = *dialog;
    tx.instant();
    recovery_step(s, Event::Remove { attempt });
}

/// Esc keeps the worktree; Enter retries.
pub fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        key_impl(s, ev, tx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if rune::Tracked::untracked(&s.location).recovery.as_ref().and_then(dialog).is_some()
            && let Some(m) = split::ready_module(s)
        {
            return (m.move_key)(s, ev, tx);
        }
        if split::has_pending_move_modal_untracked(s) {
            return split::move_pending_key(s, ev, tx);
        }
        false
    }
}

fn key_impl(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.location.recovery.as_ref().and_then(dialog).is_none() {
        return false;
    }
    match ev.key {
        Key::Escape => keep(s, tx),
        Key::Enter => retry(s, tx),
        _ => {}
    }
    true
}

/// The dialog over the scrim (`Dialog fit`): its title and what happened, then Keep worktree,
/// Delete worktree and Retry, below the server's error when it gave one.
pub fn view(s: &App, p: &Pal, cx: &rune::Cx<App>) -> Vec<El> {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        view_impl(s, p, cx)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        if s.location.recovery.as_ref().and_then(dialog).is_some()
            && let Some(m) = split::ready_tracked(s)
        {
            return (m.move_view)(s, p, cx);
        }
        if split::has_pending_move(s) {
            return split::render_move_recovery(s, p, cx);
        }
        Vec::new()
    }
}

fn view_impl(s: &App, p: &Pal, cx: &rune::Cx<App>) -> Vec<El> {
    let Some(r) = &s.location.recovery else { return vec![] };
    // `workspaceDialogView`: the latest failure, kept while a retry or delete runs.
    let (reason, retrying, removing) = match &r.state {
        State::Recovering { reason, .. } => (reason, false, false),
        State::Moving { dialog: Some(Dialog::Open { reason, .. }), .. } => (reason, true, false),
        State::Removing { dialog: Dialog::Open { reason, .. }, .. } => (reason, false, true),
        _ => return vec![],
    };
    let pending = retrying || removing;
    let running = session_busy_view(s, &r.server, &r.session);
    let name = opencode_kit::path::basename(r.directory.trim_end_matches(['/', '\\'])).to_owned();
    let error = match reason {
        Reason::Failed(e) => Some(e.clone()),
        _ => None,
    };
    let mut description = t!("plugin.details.move.recovery.description", name = name);
    if error.is_none() {
        description.push(' ');
        description.push_str(&reason_text(reason));
    }
    let close = el().key("move-recovery-close").role("button").label_static(t!("common.close")).size(20.0, 20.0).mt(-2.0).mr(-2.0).radius(4.0).center()
        .hover(p.hover).press(p.pressed)
        .on_press(keep)
        .child(icon(&widgets::DIALOG_CLOSE, 16.0).color(p.icon_muted));
    let header = row().key("move-recovery-header").w_full().padding(16.0)
        .child(col().grow(1.0).shrink().min_w(0.0).gap(4.0)
            .child(text(t!("plugin.details.move.recovery.title")).font(TITLE).color(p.text))
            .child(text(description).font(BODY).color(p.muted).wrap_anywhere()))
        .child(close);
    let spinning = |label: &str, ink_of: Option<rune::Color>| {
        let label = label.to_owned();
        let loader = Loader::new().size(16.0).build(&kit(p));
        move |style: TextStyle, ink: rune::Color| row().gap(4.0).center_y().child(loader).child(text(label).font(style).color(ink_of.unwrap_or(ink)))
    };
    let danger = p.danger;
    let remove_label = t!("plugin.details.move.recovery.remove");
    let mut delete = button(remove_label, ButtonVariant::Ghost).disabled(pending).on_press(remove);
    delete = if removing {
        delete.label_with(spinning(remove_label, Some(danger)))
    } else {
        delete.label_with(move |style, _| text(remove_label).font(style).color(danger))
    };
    let mut again = button(t!("plugin.details.retry"), ButtonVariant::Contrast).disabled(pending || running).on_press(retry);
    if retrying {
        again = again.label_with(spinning(t!("plugin.details.retry"), None));
    }
    let actions = row().key("move-recovery-actions").w_full().gap(8.0).justify_end()
        .child(button(t!("plugin.details.move.recovery.keep"), ButtonVariant::Ghost).on_press(keep).build(&kit(p)).key("move-recovery-keep"))
        .child(delete.build(&kit(p)).key("move-recovery-delete"))
        .child(again.build(&kit(p)).key("move-recovery-retry"));
    let body = match error {
        // `ErrorDetails`: the error in a selectable block above the actions.
        Some(e) => col().key("move-recovery-error").w_full().gap(12.0).px(16.0).pb(16.0)
            // `error-details-text`: a plain `overflow: auto` box's bar (`error-details.css:12-14`).
            .child(session_view::scroller::scroller("move-recovery-error-text").build::<App>(
                p,
                col().w_full().max_h(240.0).py(8.0).px(12.0).radius(6.0).fill(p.layer3),
                text(e).font(ERROR).color(p.text).wrap_anywhere().selectable(true).selection_style(p.field_selection),
            ))
            .child(actions),
        None => actions.padding(16.0),
    };
    let dialog = widgets::overlay(p, col())
        .key("move-recovery")
        .role("dialog")
        .label_static(t!("plugin.details.move.recovery.title"))
        .radius(6.0)
        .fill(p.layer1)
        .clip_soft(0.0)
        .transition(Transition::none())
        .motion(Spring::NONE)
        .modal_tx(true, keep)
        .child(header)
        .child(body);
    widgets::sized_modal("move-recovery", p, widgets::DialogSize::Normal, widgets::Fit::Content, widgets::dialog_window(cx, s.effective_zoom()), dialog)
}
