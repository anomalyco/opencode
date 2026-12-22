//! Serial write-lane execution: dispatches `Write` requests onto `Server`, hands off long-running
//! `/shell` and `/command` POSTs so subsequent writes are not starved, and boxes `handle_write`
//! so both the session write lane and disconnect fallback share one poll state machine.

#![forbid(unsafe_code)]

use std::ops::ControlFlow;
#[cfg(target_arch = "wasm32")]
use std::sync::OnceLock;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::channel;
use std::sync::mpsc::{Receiver, Sender};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use rune_core::Waker;

use super::super::{Incoming, Server, Ticket, Write};
use crate::async_task::{BoxFuture, spawn_async};
use crate::wire_error::WireError;

/// Official `SEQUENCE_HANDOFF_MS = 250` (`packages/client/src/solid/data.ts:329-348`): how long a
/// session's serial write lane waits for a blocking `/shell` or `/command` execution POST before
/// releasing the lane so subsequent writes are not starved while the command runs.
#[cfg(not(target_arch = "wasm32"))]
const SEQUENCE_HANDOFF_MS: u64 = 250;

/// Deferred `Incoming::SessionWrite` payload built once post-`.await` so [`handle_write`] never
/// allocates or holds a `serde_json::Value` / `Map` (or clones `session` / `title` up front)
/// across its suspension points.
enum SessionWriteTag {
    #[cfg(not(target_arch = "wasm32"))]
    Rename { session: String, title: String },
    #[cfg(not(target_arch = "wasm32"))]
    Delete(String),
    Archive(String),
    Unarchive(String),
    Mute { session: String, on: bool },
}

impl SessionWriteTag {
    fn into_json(self, ok: bool) -> serde_json::Value {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Rename { session, title } => {
                serde_json::json!({ "kind": "rename", "sessionID": session, "title": title, "ok": ok })
            }
            #[cfg(not(target_arch = "wasm32"))]
            Self::Delete(session) => serde_json::json!({ "kind": "delete", "sessionID": session, "ok": ok }),
            Self::Archive(session) => serde_json::json!({ "kind": "archive", "sessionID": session, "ok": ok }),
            Self::Unarchive(session) => serde_json::json!({ "kind": "unarchive", "sessionID": session, "ok": ok }),
            Self::Mute { session, on } => serde_json::json!({ "kind": "mute", "sessionID": session, "on": on, "ok": ok }),
        }
    }
}

/// Fail-open new-session prompt gate on the owning `Server`'s write thread (`<= 1 s` hard ceiling).
///
/// Invariant: no prompt is ever held longer than `PROMPT_GATE_TIMEOUT_MS` (1 s), dropped,
/// duplicated, reordered, or sent to another server regardless of window close, tab switch,
/// server switch, app quit, or panic. Dropping or sending on `release` wakes `recv_timeout`
/// immediately and posts the prompt straight onto this worker's own `Server`.
#[cfg(not(target_arch = "wasm32"))]
fn wait_after_create(inbox_tx: &Sender<Incoming>, wake: &Waker, info: &crate::model::SessionInfo) {
    let (tx, rx) = channel::<()>();
    if inbox_tx
        .send(Incoming::PromptGate {
            session: info.id.to_string(),
            directory: info.directory.clone(),
            release: tx,
        })
        .is_ok()
    {
        wake();
        rx.recv_timeout(Duration::from_millis(crate::browser_rpc::PROMPT_GATE_TIMEOUT_MS)).ok();
    }
}

#[cfg(target_arch = "wasm32")]
fn wait_after_create(_inbox_tx: &Sender<Incoming>, _wake: &Waker, _info: &crate::model::SessionInfo) {}

/// Whether a held write may go: its gate's answer (`false` when the gate is gone), or at once.
fn released(gate: &mut Option<Receiver<bool>>) -> bool {
    gate.take().is_none_or(|g| g.recv().unwrap_or(false))
}

fn fail_msg(prompt_id: Option<(String, String)>, error: WireError) -> Incoming {
    match prompt_id {
        Some((session, id)) => Incoming::SendFailed { session, id, error },
        None => Incoming::Failed(error),
    }
}

fn finish_msg(inbox_tx: &Sender<Incoming>, wake: &Waker, msg: Incoming) -> ControlFlow<()> {
    if inbox_tx.send(msg).is_err() {
        ControlFlow::Break(())
    } else {
        wake();
        ControlFlow::Continue(())
    }
}

#[inline(never)]
fn finish_session_write(
    tag: SessionWriteTag,
    ticket: Option<Ticket>,
    result: Result<(), WireError>,
    inbox_tx: &Sender<Incoming>,
    wake: &Waker,
) -> ControlFlow<()> {
    if let Some(ticket) = ticket {
        return finish_msg(inbox_tx, wake, Incoming::Settled { ticket, result: result.map(|()| None) });
    }
    let data = tag.into_json(result.is_ok());
    finish_msg(inbox_tx, wake, Incoming::SessionWrite { data, error: result.err() })
}

#[cfg(target_arch = "wasm32")]
enum SessionMenuWrite {
    Rename { session: String, title: String },
    Delete(String),
}

#[cfg(target_arch = "wasm32")]
type SessionMenuWriteHook =
    fn(SessionMenuWrite, Option<Ticket>, Server, Sender<Incoming>, Waker) -> BoxFuture<'static, ControlFlow<()>>;

#[cfg(target_arch = "wasm32")]
static SESSION_MENU_WRITE_HOOK: OnceLock<SessionMenuWriteHook> = OnceLock::new();

#[cfg(target_arch = "wasm32")]
#[cold]
#[inline(never)]
fn run_session_menu_write(
    write: SessionMenuWrite,
    ticket: Option<Ticket>,
    server: Server,
    inbox_tx: Sender<Incoming>,
    wake: Waker,
) -> BoxFuture<'static, ControlFlow<()>> {
    Box::pin(async move {
        let (result, kind, session, title) = match write {
            SessionMenuWrite::Rename { session, title } => {
                let res = server.rename_session(&session, &title).await;
                (res, "rename", session, Some(title))
            }
            SessionMenuWrite::Delete(session) => {
                let res = server.delete_session(&session).await;
                (res, "delete", session, None)
            }
        };
        if let Some(ticket) = ticket {
            return finish_msg(&inbox_tx, &wake, Incoming::Settled { ticket, result: result.map(|()| None) });
        }
        let ok = result.is_ok();
        let data = match title {
            Some(title) => serde_json::json!({ "kind": kind, "sessionID": session, "title": title, "ok": ok }),
            None => serde_json::json!({ "kind": kind, "sessionID": session, "ok": ok }),
        };
        finish_msg(&inbox_tx, &wake, Incoming::SessionWrite { data, error: result.err() })
    })
}

/// Installs the `wasm32` write-lane handler for `Write::Rename` and `Write::Delete` (idempotent).
///
/// Gated strictly on `target_arch = "wasm32"` because `opencode-kit` has no `build.rs` check-cfg
/// for split web builds. `opencode-desktop` calls this inside the lazy `session_menu` chunk on
/// split builds, and eagerly during setup before Frame 0 on unsplit `wasm32` builds.
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
#[inline(never)]
pub fn install_session_menu_write_hook() {
    if SESSION_MENU_WRITE_HOOK.get().is_none() {
        SESSION_MENU_WRITE_HOOK.set(run_session_menu_write).ok();
    }
}

#[cfg(target_arch = "wasm32")]
enum RewindWrite {
    Stage { session: String, message: String, settle: bool },
    Clear(String),
}

#[cfg(target_arch = "wasm32")]
type RewindWriteHook = fn(RewindWrite, Server) -> BoxFuture<'static, Result<(), WireError>>;

#[cfg(target_arch = "wasm32")]
static REWIND_WRITE_HOOK: OnceLock<RewindWriteHook> = OnceLock::new();

#[cfg(target_arch = "wasm32")]
#[cold]
#[inline(never)]
fn run_rewind_write(write: RewindWrite, server: Server) -> BoxFuture<'static, Result<(), WireError>> {
    Box::pin(async move {
        match write {
            RewindWrite::Stage { session, message, settle } => {
                if settle {
                    server.revert_to(&session, &message).await
                } else {
                    server.revert_stage(&session, &message).await
                }
                .map(|_| ())
            }
            RewindWrite::Clear(session) => server.revert_clear(&session).await,
        }
    })
}

/// Installs the `wasm32` write-lane handler for `Write::RevertStage` and `Write::RevertClear`
/// (idempotent).
///
/// Gated strictly on `target_arch = "wasm32"` because `opencode-kit` has no `build.rs` check-cfg
/// for split web builds. `opencode-desktop` calls this inside the lazy `history` chunk's
/// `RewindHost::send_write` on split builds, and eagerly during setup before Frame 0 on unsplit
/// `wasm32` builds.
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
#[inline(never)]
pub fn install_rewind_write_hook() {
    if REWIND_WRITE_HOOK.get().is_none() {
        REWIND_WRITE_HOOK.set(run_rewind_write).ok();
    }
}

/// Delivers the settlement of a handed-off `/shell` or `/command` execution POST to the inbox.
fn deliver_exec_result(result: Result<(), WireError>, prompt_id: Option<(String, String)>, inbox_tx: &Sender<Incoming>, wake: &Waker) {
    match result {
        Ok(()) => if let Some((session, id)) = prompt_id { inbox_tx.send(Incoming::PromptAccepted { session, id }).ok(); },
        Err(e) => { inbox_tx.send(fail_msg(prompt_id, e)).ok(); }
    }
    wake();
}

/// Runs a long-running execution POST (`POST /shell` or `POST /command`) on its own task and
/// releases the session write lane after `SEQUENCE_HANDOFF_MS` (250 ms) on native targets (or after
/// the spawned task's first poll on `wasm32`), matching `packages/client/src/solid/data.ts:329-348`.
///
/// Takes a type-erased `Pin<Box<dyn Future<Output = Result<(), WireError>>>>` (via [`BoxFuture`],
/// `+ Send + 'static` on native and `!Send`-compatible `+ 'static` on `wasm32`) so all 4 `/shell`
/// and `/command` handoff sites share one instantiation instead of 4 monomorphizations.
///
/// Returns `None` once handed off (the spawned task delivers `PromptAccepted` / `SendFailed` /
/// `Failed` + `wake()` when it settles), or `Some(result)` if spawning failed and the work ran
/// inline on the lane instead.
#[cfg(not(target_arch = "wasm32"))]
async fn handoff_exec(
    work: BoxFuture<'static, Result<(), WireError>>,
    prompt_id: Option<(String, String)>,
    inbox_tx: &Sender<Incoming>,
    wake: &Waker,
) -> Option<Result<(), WireError>> {
    let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(work)));
    let (task_slot, task_inbox, task_wake) = (slot.clone(), inbox_tx.clone(), wake.clone());
    let (done_tx, done_rx) = channel::<()>();
    let spawned = spawn_async("opencode-write-exec", async move {
        let fut = task_slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(fut) = fut else { return };
        deliver_exec_result(fut.await, prompt_id, &task_inbox, &task_wake);
        done_tx.send(()).ok();
    });
    if spawned.is_err() {
        let fut = slot.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        return Some(fut.await);
    }
    done_rx.recv_timeout(Duration::from_millis(SEQUENCE_HANDOFF_MS)).ok();
    None
}

#[cfg(target_arch = "wasm32")]
async fn handoff_exec(
    work: BoxFuture<'static, Result<(), WireError>>,
    prompt_id: Option<(String, String)>,
    inbox_tx: &Sender<Incoming>,
    wake: &Waker,
) -> Option<Result<(), WireError>> {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::task::Poll;

    type Started = Rc<RefCell<(bool, Option<std::task::Waker>)>>;
    struct StartedGuard(Started);
    impl StartedGuard {
        fn signal(&self) {
            let waiter = {
                let mut st = self.0.borrow_mut();
                if st.0 { return; }
                st.0 = true;
                st.1.take()
            };
            if let Some(w) = waiter { w.wake(); }
        }
    }
    impl Drop for StartedGuard {
        fn drop(&mut self) { self.signal(); }
    }

    let started: Started = Rc::new(RefCell::new((false, None)));
    let (task_inbox, task_wake, task_started) = (inbox_tx.clone(), wake.clone(), Rc::clone(&started));
    let spawned = spawn_async("opencode-write-exec", async move {
        let guard = StartedGuard(task_started);
        let mut fut = work;
        let res = std::future::poll_fn(|cx| {
            let poll = fut.as_mut().poll(cx);
            guard.signal();
            poll
        })
        .await;
        deliver_exec_result(res, prompt_id, &task_inbox, &task_wake);
    });
    if spawned.is_err() { return None; }
    std::future::poll_fn(|cx| {
        let mut st = started.borrow_mut();
        if st.0 { return Poll::Ready(()); }
        st.1 = Some(cx.waker().clone());
        Poll::Pending
    })
    .await;
    None
}

/// Boxes [`handle_write`] as a `Pin<Box<dyn Future>>` (via [`BoxFuture`], `+ Send + 'static` on
/// native and `!Send`-compatible `+ 'static` on `wasm32`) so both the `"opencode-write-session"`
/// lane and the `"opencode-write"` disconnect fallback share the single boxed `handle_write` poll
/// state machine without embedding its future frame.
#[inline(never)]
pub(super) fn handle_write_boxed(
    w: Write,
    server: Server,
    inbox_tx: Sender<Incoming>,
    wake: Waker,
) -> BoxFuture<'static, ControlFlow<()>> {
    Box::pin(handle_write(w, server, inbox_tx, wake))
}

async fn handle_write(w: Write, server: Server, inbox_tx: Sender<Incoming>, wake: Waker) -> ControlFlow<()> {
    #[cfg(not(target_arch = "wasm32"))]
    let (mut gate, w) = match w {
        Write::Gated { gate, write } => (Some(gate), *write),
        w => (None, w),
    };
    #[cfg(target_arch = "wasm32")]
    let mut gate: Option<Receiver<bool>> = None;
    // Every gated write but a plain send waits for its row first: they change the server
    // before they post the prompt (a session made, a revert committed).
    if !matches!(w, Write::Send { .. }) && !released(&mut gate) {
        return ControlFlow::Continue(());
    }
    let (ticket, w) = match w {
        Write::Tracked { ticket, write } => (Some(ticket), *write),
        w => (None, w),
    };
    let mut forked = None;
    let mut prompt_id = match &w {
        Write::Send { session, prompt }
        | Write::SendFromRevert { session, prompt }
        | Write::StartAs { session, prompt, .. }
        | Write::StartInNewWorktree { session, prompt, .. } => prompt.id.clone().map(|id| (session.clone(), id)),
        Write::Start { prompt, .. } => prompt.id.clone().map(|id| (String::new(), id)),
        Write::Shell { session, id, .. } => id.clone().map(|id| (session.clone(), id)),
        _ => None,
    };
    let request_id = match &w {
        Write::Permission { request, .. } => Some(request.clone()),
        Write::Form { form, .. } | Write::CancelForm { form, .. } => Some(form.clone()),
        _ => None,
    };
    let result = match w {
        Write::Prompt { session, text } => server.send_prompt(&session, &text).await,
        Write::Permission { session, request, decision } => server.reply_permission(&session, &request, &decision).await,
        Write::Form { session, form, answer, directory } => server.reply_form_in(&session, &form, answer, directory.as_deref()).await,
        Write::CancelForm { session, form, directory } => server.cancel_form_in(&session, &form, directory.as_deref()).await,
        Write::Interrupt(session) => server.stop(&session).await.map(|interrupted| {
            if let (Some(interrupted), Some(ticket)) = (interrupted, &ticket) {
                inbox_tx.send(Incoming::InterruptAcknowledged { session, attempt: ticket.attempt, interrupted }).ok();
            }
        }),
        Write::Create { directory, text } => match server.create_session(&directory).await {
            Ok(info) => {
                wait_after_create(&inbox_tx, &wake, &info);
                server.send_prompt(&info.id, &text).await.map(|()| { inbox_tx.send(Incoming::Created(info, None)).ok(); })
            }
            Err(e) => Err(e),
        },
        Write::Send { session, prompt } => {
            // A send makes its request while its row commits, and posts it once it has.
            let request = server.prepare(&session, &prompt).await;
            if !released(&mut gate) {
                return ControlFlow::Continue(());
            }
            if prompt.command.is_some() && ticket.is_none() {
                match server.apply_choice(&session, &prompt).await {
                    Err(e) => Err(e),
                    Ok(()) => {
                        let srv = server.clone();
                        match handoff_exec(Box::pin(async move { srv.post_prepared(&session, &prompt, request).await.map(|_| ()) }), prompt_id.clone(), &inbox_tx, &wake).await {
                            Some(res) => res,
                            None => return ControlFlow::Continue(()),
                        }
                    }
                }
            } else {
                server.send_prepared(&session, &prompt, request).await.map(|_| ())
            }
        }
        Write::Start { directory, prompt } => match server.create_session(&directory).await {
            Err(e) => Err(e),
            Ok(mut info) => {
                wait_after_create(&inbox_tx, &wake, &info);
                if let Some(agent) = &prompt.agent { info.agent = crate::model::intern_agent_opt(agent); }
                if let Some(m) = &prompt.model { info.model = crate::model::intern_model_opt(m.clone()); }
                prompt_id = prompt.id.clone().map(|id| (info.id.to_string(), id));
                inbox_tx.send(Incoming::Created(info.clone(), prompt.id.clone())).ok();
                wake();
                if prompt.command.is_some() && ticket.is_none() {
                    let request = server.prepare(&info.id, &prompt).await;
                    match server.apply_choice(&info.id, &prompt).await {
                        Err(e) => Err(e),
                        Ok(()) => {
                            let (srv, sid) = (server.clone(), info.id);
                            match handoff_exec(Box::pin(async move { srv.post_prepared(&sid, &prompt, request).await.map(|_| ()) }), prompt_id.clone(), &inbox_tx, &wake).await {
                                Some(res) => res,
                                None => return ControlFlow::Continue(()),
                            }
                        }
                    }
                } else {
                    server.send(&info.id, &prompt).await.map(|_| ())
                }
            }
        },
        Write::StartAs { session, directory, prompt } => server
            .start_as(&session, &directory, &prompt, |info| wait_after_create(&inbox_tx, &wake, info))
            .await
            .map(|info| { inbox_tx.send(Incoming::Created(info, None)).ok(); }),
        Write::StartInNewWorktree { session, project, from, branch, prompt } => {
            let made = || { inbox_tx.send(Incoming::WorktreeCreated { project: project.clone() }).ok(); };
            server.start_in_new_worktree(&session, &project, &from, branch.as_deref(), &prompt, made, |info| wait_after_create(&inbox_tx, &wake, info))
                .await
                .map(|info| { inbox_tx.send(Incoming::Created(info, None)).ok(); })
        }
        Write::Cancel { session, item } => server.cancel_inbox(&session, &item).await,
        Write::Deliver { session, item, delivery } => server.set_delivery(&session, &item, delivery).await,
        Write::Shell { session, id, command } if ticket.is_none() => {
            let srv = server.clone();
            match handoff_exec(Box::pin(async move { srv.shell(&session, id.as_deref(), &command).await }), prompt_id.clone(), &inbox_tx, &wake).await {
                Some(res) => res,
                None => return ControlFlow::Continue(()),
            }
        }
        Write::Shell { session, id, command } => server.shell(&session, id.as_deref(), &command).await,
        #[cfg(not(target_arch = "wasm32"))]
        Write::Rename { session, title } => {
            let res = server.rename_session(&session, &title).await;
            return finish_session_write(SessionWriteTag::Rename { session, title }, ticket, res, &inbox_tx, &wake);
        }
        #[cfg(not(target_arch = "wasm32"))]
        Write::Delete(session) => {
            let res = server.delete_session(&session).await;
            return finish_session_write(SessionWriteTag::Delete(session), ticket, res, &inbox_tx, &wake);
        }
        #[cfg(target_arch = "wasm32")]
        Write::Rename { session, title } => match SESSION_MENU_WRITE_HOOK.get().copied() {
            Some(run) => return run(SessionMenuWrite::Rename { session, title }, ticket, server, inbox_tx, wake).await,
            None => Err("session_menu write handler is not loaded".into()),
        },
        #[cfg(target_arch = "wasm32")]
        Write::Delete(session) => match SESSION_MENU_WRITE_HOOK.get().copied() {
            Some(run) => return run(SessionMenuWrite::Delete(session), ticket, server, inbox_tx, wake).await,
            None => Err("session_menu write handler is not loaded".into()),
        },
        Write::Archive(session) => {
            let res = server.archive(&session).await;
            return finish_session_write(SessionWriteTag::Archive(session), ticket, res, &inbox_tx, &wake);
        }
        Write::Unarchive(session) => {
            let res = server.unarchive(&session).await;
            return finish_session_write(SessionWriteTag::Unarchive(session), ticket, res, &inbox_tx, &wake);
        }
        Write::View { session, idle } => server.view(&session, idle).await,
        Write::Mute { session, on } => {
            let res = server.set_muted(&session, on).await;
            return finish_session_write(SessionWriteTag::Mute { session, on }, ticket, res, &inbox_tx, &wake);
        }
        Write::MarkUnread { session, on } => server.set_unread(&session, on).await.or(Ok(())),
        // Says only whether it worked: one that failed goes again with the server's next list.
        Write::ShareMarks { muted, unread } => {
            let ok = server.share_marks(&muted, &unread).await.is_ok();
            let data = serde_json::json!({ "kind": "share-marks", "ok": ok });
            return finish_msg(&inbox_tx, &wake, Incoming::SessionWrite { data, error: None });
        }
        Write::Metadata { session, metadata } => server.set_metadata(&session, metadata).await,
        Write::Background { session, quiet } => server.background(&session).await.or_else(|e| if quiet { Ok(()) } else { Err(e) }),
        Write::Compact { session, id, model } => server.compact(&session, &id, model.as_ref()).await,
        Write::Reload => server.write("POST", "/api/location/reload", None).await
            .map(|_| { inbox_tx.send(Incoming::Status("Configuration reloaded".into())).ok(); }),
        Write::OpenProject { directory, start_session } => {
            let requested = directory.clone();
            let opened = match server.open_project(&directory).await {
                Ok((location, projects)) if start_session => server.create_session(&location.directory).await.map(|s| (location, projects, Some(s))),
                Ok((location, projects)) => Ok((location, projects, None)),
                Err(e) => Err(e),
            };
            match opened {
                Ok((location, projects, session)) => { inbox_tx.send(Incoming::ProjectOpened { requested, location, projects, session }).ok(); }
                Err(error) => { inbox_tx.send(Incoming::ProjectOpenFailed { directory: requested, error }).ok(); }
            }
            Ok(())
        }
        #[cfg(not(target_arch = "wasm32"))]
        Write::RevertStage { session, message, settle } => {
            if settle { server.revert_to(&session, &message).await } else { server.revert_stage(&session, &message).await }.map(|_| ())
        }
        #[cfg(not(target_arch = "wasm32"))]
        Write::RevertClear(session) => server.revert_clear(&session).await,
        #[cfg(target_arch = "wasm32")]
        Write::RevertStage { session, message, settle } => match REWIND_WRITE_HOOK.get().copied() {
            Some(run) => run(RewindWrite::Stage { session, message, settle }, server).await,
            None => Err("rewind write handler is not loaded".into()),
        },
        #[cfg(target_arch = "wasm32")]
        Write::RevertClear(session) => match REWIND_WRITE_HOOK.get().copied() {
            Some(run) => run(RewindWrite::Clear(session), server).await,
            None => Err("rewind write handler is not loaded".into()),
        },
        Write::RevertCommit(session) => server.revert_commit(&session).await,
        Write::SendFromRevert { session, prompt } if prompt.command.is_some() && ticket.is_none() => match server.prepare_from_revert(&session, &prompt).await {
            Err(e) => Err(e),
            Ok(request) => {
                let srv = server.clone();
                match handoff_exec(Box::pin(async move { srv.post_prepared(&session, &prompt, request).await.map(|_| ()) }), prompt_id.clone(), &inbox_tx, &wake).await {
                    Some(res) => res,
                    None => return ControlFlow::Continue(()),
                }
            }
        },
        Write::SendFromRevert { session, prompt } => server.send_from_revert(&session, &prompt).await.map(|_| ()),
        Write::Fork { session, before } => server.fork_session(&session, before.as_deref()).await.map(|session| forked = Some(session)),
        Write::Tracked { .. } => Err("a tracked write can't track another".into()),
        #[cfg(not(target_arch = "wasm32"))]
        Write::Gated { .. } => Err("a gated write can't hold another".into()),
    };
    if let Some(ticket) = ticket {
        return finish_msg(&inbox_tx, &wake, Incoming::Settled { ticket, result: result.map(|()| forked) });
    }
    if result.is_ok() {
        if let Some(id) = &request_id { inbox_tx.send(Incoming::RequestReplied(id.clone())).ok(); }
        if let Some((session, id)) = &prompt_id { inbox_tx.send(Incoming::PromptAccepted { session: session.clone(), id: id.clone() }).ok(); }
    }
    if let Err(e) = result {
        return finish_msg(&inbox_tx, &wake, fail_msg(prompt_id, e));
    }
    wake();
    ControlFlow::Continue(())
}
