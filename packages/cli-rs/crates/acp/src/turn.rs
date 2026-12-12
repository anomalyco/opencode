//! Each prompt runs in its own task so it can settle and respond after cancellation. A background follower tracks
//! unfinished children and the parent turns their reports start. The next prompt inherits those children.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use opencode_api::client::Client;
use opencode_api::events::CONNECTED;
use opencode_api::generated::{
    PromptInputFileAttachment, SessionCommandInput, SessionCompactInput, SessionGetInput, SessionID,
    SessionInboxDelivery, SessionInterruptInput, SessionListInput, SessionMessageID, SessionPromptInput,
    SessionSyntheticInput, SessionsCursor,
};
use opencode_util::lock;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::capabilities::Capabilities;
use crate::catalog::{Catalogs, find_model};
use crate::child;
use crate::client::{check, classify, decode_session_id, subscribe};
use crate::config_option::current_model;
use crate::connection::{Connection, Responded};
use crate::elicitation;
use crate::error::Failure;
use crate::permission;
use crate::prompt::{self, Prepared};
use crate::sessions::{Attached, Sessions};
use crate::translate::{self, Output, StartKind, Terminal, TurnContext, TurnState};

/// Core acknowledges an interrupt before its cleanup settles, and its shell tool waits 3 s before SIGKILL.
pub const CANCEL_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

type Event = Result<translate::Event, opencode_api::error::Error>;
type Job = BoxFuture<'static, ()>;

struct Subscription {
    /// Closing it ends the event stream and the ask worker.
    scope: CancellationToken,
    events: tokio::sync::Mutex<mpsc::UnboundedReceiver<Event>>,
    asks: mpsc::UnboundedSender<Job>,
    settled: Mutex<HashMap<String, oneshot::Sender<()>>>,
}

#[derive(Clone)]
struct Turn {
    ctx: Arc<TurnContext>,
    state: Arc<Mutex<TurnState>>,
    subscription: Arc<Subscription>,
    /// Cancelled when the turn winds down; queued asks then answer with their fallback.
    cancelled: CancellationToken,
}

/// The state a session's next turn inherits its children from, and the follower that still folds into it.
struct Background {
    attached: Weak<Attached>,
    state: Arc<Mutex<TurnState>>,
    /// The follower's stop token, and the token cancelled once it has ended.
    follower: Option<(CancellationToken, CancellationToken)>,
}

/// How `execute` ended.
enum Exit {
    Done(Terminal),
    Interrupted,
    Failed(Failure),
}

struct Handle {
    serial: u64,
    cancel: CancellationToken,
    done: watch::Receiver<bool>,
}

pub struct Turns {
    client: Client,
    connection: Connection,
    sessions: Arc<Sessions>,
    catalogs: Arc<Catalogs>,
    capabilities: Arc<Mutex<Capabilities>>,
    turns: Mutex<HashMap<String, Handle>>,
    backgrounds: Mutex<HashMap<String, Background>>,
    serial: AtomicU64,
    drain_timeout: Duration,
    scope: CancellationToken,
}

fn subagent_cost<'a>(client: &'a Client, session_id: &'a str) -> BoxFuture<'a, Result<f64, Failure>> {
    Box::pin(async move {
        let mut total = 0.0;
        let mut cursor: Option<SessionsCursor> = None;
        loop {
            let input = match cursor.take() {
                Some(cursor) => {
                    SessionListInput { cursor: Some(cursor), limit: Some(100), ..SessionListInput::default() }
                }
                None => SessionListInput {
                    parent_id: Some(Some(SessionID(session_id.to_owned()))),
                    limit: Some(100),
                    ..SessionListInput::default()
                },
            };
            let page = check(client.session_list(&input).await)?;
            for child in &page.data {
                total += child.cost + subagent_cost(client, &child.id.0).await?;
            }
            match page.cursor.next.flatten().filter(|next| !next.0.is_empty()) {
                Some(next) => cursor = Some(next),
                None => return Ok(total),
            }
        }
    })
}

fn files(prepared: &Prepared) -> Vec<PromptInputFileAttachment> {
    prepared
        .files
        .iter()
        .map(|file| PromptInputFileAttachment {
            uri: file.uri.clone(),
            name: file.name.clone(),
            ..PromptInputFileAttachment::default()
        })
        .collect()
}

impl Turns {
    pub fn new(
        client: Client,
        connection: Connection,
        sessions: Arc<Sessions>,
        catalogs: Arc<Catalogs>,
        capabilities: Arc<Mutex<Capabilities>>,
        drain_timeout: Duration,
        scope: CancellationToken,
    ) -> Arc<Self> {
        Arc::new(Self {
            client,
            connection,
            sessions,
            catalogs,
            capabilities,
            turns: Mutex::default(),
            backgrounds: Mutex::default(),
            serial: AtomicU64::new(0),
            drain_timeout,
            scope,
        })
    }

    /// Registers and starts a turn. Runs before any other message is read, so concurrent prompts cannot
    /// both register and a cancel that follows always finds the turn. Cancelling `request` (a
    /// `$/cancel_request` for the prompt) cancels the turn like `session/cancel`.
    pub fn start(
        self: &Arc<Self>,
        session_id: String,
        content: Vec<Value>,
        request: &CancellationToken,
        responded: Responded,
    ) -> Result<oneshot::Receiver<Result<Value, Failure>>, Failure> {
        let mut turns = lock(&self.turns);
        if turns.contains_key(&session_id) {
            return Err(Failure::ServiceFailure {
                safe_message: format!("Session already has an active ACP prompt: {session_id}"),
                service: Some("session".to_owned()),
                error_name: None,
                status: None,
                retry_after_ms: None,
            });
        }
        let serial = self.serial.fetch_add(1, Ordering::Relaxed);
        let cancel = request.child_token();
        let (done_sender, done) = watch::channel(false);
        let responded_watch = done.clone();
        turns.insert(session_id.clone(), Handle { serial, cancel: cancel.clone(), done });
        drop(turns);
        let (result_sender, result) = oneshot::channel();
        let this = self.clone();
        tokio::spawn(async move {
            let response = this.run(&session_id, &content, &cancel, responded_watch).await;
            {
                let mut turns = lock(&this.turns);
                if turns.get(&session_id).is_some_and(|handle| handle.serial == serial) {
                    turns.remove(&session_id);
                }
            }
            let _ = result_sender.send(response);
            // A cancel returns once the prompt's response is on the wire, so it reaches the client first.
            responded.wait().await;
            done_sender.send_replace(true);
        });
        Ok(result)
    }

    /// `session/cancel`: cancels the session's turn at once; the future resolves when its prompt has
    /// responded.
    pub fn cancel(&self, session_id: &str) -> BoxFuture<'static, ()> {
        let handle = lock(&self.turns).remove(session_id);
        let Some(handle) = handle else { return Box::pin(async {}) };
        handle.cancel.cancel();
        let mut done = handle.done;
        Box::pin(async move {
            let _ = done.wait_for(|done| *done).await;
        })
    }

    /// Unlike `cancel`, interrupts an idle session too, since server work can outlive its turn.
    pub async fn close(&self, session_id: &str) -> Result<(), Failure> {
        if lock(&self.turns).contains_key(session_id) {
            self.cancel(session_id).await;
            return Ok(());
        }
        let Ok(id) = decode_session_id(session_id) else { return Ok(()) };
        let result =
            self.client.session_interrupt(&SessionInterruptInput { session_id: SessionID(id), resume: None }).await;
        match result {
            Err(error) if crate::client::is_declared(&error, "SessionNotFoundError") => Ok(()),
            result => check(result).map(|_| ()),
        }
    }

    async fn run(
        self: &Arc<Self>,
        session_id: &str,
        content: &[Value],
        cancel: &CancellationToken,
        responded: watch::Receiver<bool>,
    ) -> Result<Value, Failure> {
        let attached = self.sessions.require(session_id)?;
        self.sessions.restore_mcp(&attached).await?;
        let prepared = prompt::prepare(&self.catalogs.get(&attached.cwd).await?, content).await?;
        let capabilities = *lock(&self.capabilities);
        // `session_command` cannot carry the client's inbox id, so a command turn cannot match its
        // delivery by id; a `None` start lets any delivery start it instead.
        let start = match (prepared.command.as_ref(), prepared.start.kind) {
            (Some(_), StartKind::Input) => None,
            _ => Some(prepared.start.clone()),
        };
        let turn = self
            .open(
                &attached,
                TurnContext {
                    session_id: attached.id.clone(),
                    cwd: attached.cwd.clone(),
                    start,
                    child_updates: capabilities.child_session_updates,
                    subagents: capabilities.subagents,
                    compaction: capabilities.compaction,
                    terminal_output: capabilities.terminal_output,
                },
            )
            .await;
        let exit = if cancel.is_cancelled() {
            Exit::Interrupted
        } else {
            self.execute(&attached, &prepared, &turn, cancel).await
        };
        self.handoff(&attached, &turn, &exit, responded);
        let current = lock(&turn.state).clone();
        self.settle(&attached, &current, exit, cancel).await
    }

    // Parented to the agent scope; the session scope may already be closed.
    async fn open(self: &Arc<Self>, attached: &Arc<Attached>, ctx: TurnContext) -> Turn {
        let mut state = TurnState::default();
        let previous = lock(&self.backgrounds).remove(&attached.id);
        if let Some(previous) = previous.filter(|previous| Weak::ptr_eq(&previous.attached, &Arc::downgrade(attached)))
        {
            // Inherit only once the follower has ended, so an event it is folding is not lost (TS: `Fiber.interrupt`).
            if let Some((stop, ended)) = previous.follower {
                stop.cancel();
                ended.cancelled().await;
            }
            let inherited = lock(&previous.state);
            state.children = inherited.children.clone();
            state.open_children = inherited.open_children.clone();
            state.shells = inherited.shells.clone();
            state.reports = inherited.reports.clone();
            state.subagent_tools = inherited.subagent_tools.clone();
            // A held backgrounded shell settles from whichever turn its notice reaches, so its held
            // call, tool and notices travel to the next turn like the delegation state above.
            state.tools = inherited.tools.clone();
            state.shell_tools = inherited.shell_tools.clone();
            state.shell_notices = inherited.shell_notices.clone();
        }
        let scope = self.scope.child_token();
        let (event_sender, events) = mpsc::unbounded_channel();
        let client = self.client.clone();
        let stream_scope = scope.clone();
        tokio::spawn(async move {
            let mut stream = subscribe(&client);
            loop {
                let event = tokio::select! {
                    event = stream.next() => event,
                    () = stream_scope.cancelled() => return,
                };
                let Some(event) = event else { return };
                let failed = event.is_err();
                if event_sender.send(event).is_err() || failed {
                    return;
                }
            }
        });
        let (asks, mut jobs) = mpsc::unbounded_channel::<Job>();
        let worker_scope = scope.clone();
        tokio::spawn(async move {
            loop {
                let job = tokio::select! {
                    job = jobs.recv() => job,
                    () = worker_scope.cancelled() => return,
                };
                let Some(job) = job else { return };
                tokio::select! {
                    () = job => {}
                    () = worker_scope.cancelled() => return,
                }
            }
        });
        Turn {
            ctx: Arc::new(ctx),
            state: Arc::new(Mutex::new(state)),
            subscription: Arc::new(Subscription {
                scope,
                events: tokio::sync::Mutex::new(events),
                asks,
                settled: Mutex::default(),
            }),
            cancelled: CancellationToken::new(),
        }
    }

    async fn execute(
        self: &Arc<Self>,
        attached: &Attached,
        prepared: &Prepared,
        turn: &Turn,
        cancel: &CancellationToken,
    ) -> Exit {
        // The feed opens with `server.connected`, so every event the submission causes comes after it.
        let first = tokio::select! {
            event = take(&turn.subscription) => event,
            () = cancel.cancelled() => return Exit::Interrupted,
        };
        match first {
            Err(failure) => return Exit::Failed(failure),
            Ok(event) if event.event.tag() != CONNECTED => {
                return Exit::Failed(Failure::Defect {
                    name: Some("Error".to_owned()),
                    detail: format!("expected server.connected, got {}", event.event.tag()),
                });
            }
            Ok(_) => {}
        }
        let (result_sender, mut result) = watch::channel::<Option<Result<Terminal, Failure>>>(None);
        let this = self.clone();
        let consumer = turn.clone();
        let events = tokio::spawn(async move {
            let terminal = this.consume(&consumer).await;
            result_sender.send_replace(Some(terminal));
        });
        let abort = events.abort_handle();
        let _abort = AbortOnDrop(abort.clone());
        let mut joined = result.clone();
        let work = async {
            self.submit(attached, prepared).await?;
            join(&mut joined).await
        };
        tokio::select! {
            outcome = work => match outcome {
                Ok(terminal) => Exit::Done(terminal),
                Err(failure) => Exit::Failed(failure),
            },
            () = cancel.cancelled() => {
                self.wind_down(turn, &mut result, &abort).await;
                Exit::Interrupted
            }
        }
    }

    /// `_session/steering`: redirects a running turn; an idle session is left alone so a steer never starts a turn.
    pub async fn steer(&self, session_id: &str, content: &[Value]) -> Result<Value, Failure> {
        let attached = self.sessions.require(session_id)?;
        let active = check(self.client.session_active().await)?;
        if !active.contains_key(&attached.id) {
            return Ok(json!({ "outcome": "promptRequired", "reason": "noRunningTurn" }));
        }
        let prepared = prompt::prepare(&self.catalogs.get(&attached.cwd).await?, content).await?;
        self.submit_synthetic(&attached, &prepared).await?;
        // Without resume, a session that went idle after the check keeps the steer queued instead of starting a turn.
        check(
            self.client
                .session_prompt(&SessionPromptInput {
                    session_id: SessionID(attached.id.clone()),
                    id: Some(Some(SessionMessageID(prepared.start.id.clone()))),
                    text: prepared.text.clone(),
                    files: Some(files(&prepared)),
                    skills: (!prepared.skills.is_empty()).then(|| prepared.skills.clone()),
                    delivery: Some(Some(SessionInboxDelivery::Steer)),
                    resume: Some(Some(false)),
                    ..SessionPromptInput::default()
                })
                .await,
        )?;
        Ok(json!({ "outcome": "injected" }))
    }

    async fn submit_synthetic(&self, attached: &Attached, prepared: &Prepared) -> Result<(), Failure> {
        if prepared.synthetic.is_empty() {
            return Ok(());
        }
        check(
            self.client
                .session_synthetic(&SessionSyntheticInput {
                    session_id: SessionID(attached.id.clone()),
                    text: prepared.synthetic.join("\n\n"),
                    description: Some(Some("ACP embedded context".to_owned())),
                    delivery: Some(Some(SessionInboxDelivery::Steer)),
                    resume: Some(Some(false)),
                    ..SessionSyntheticInput::default()
                })
                .await,
        )
        .map(|_| ())
    }

    async fn submit(&self, attached: &Attached, prepared: &Prepared) -> Result<(), Failure> {
        let session_id = || SessionID(attached.id.clone());
        self.submit_synthetic(attached, prepared).await?;
        if prepared.start.kind == StartKind::Compaction {
            check(
                self.client
                    .session_compact(&SessionCompactInput {
                        session_id: session_id(),
                        id: Some(SessionMessageID(prepared.start.id.clone())),
                        delivery: None,
                    })
                    .await,
            )?;
            return Ok(());
        }
        let files = Some(files(prepared));
        if let Some(command) = &prepared.command {
            return check(
                self.client
                    .session_command(&SessionCommandInput {
                        session_id: session_id(),
                        name: command.name.clone(),
                        text: prepared.slash.as_ref().map(|slash| slash.args.clone()).unwrap_or_default(),
                        files,
                        delivery: Some(Some(SessionInboxDelivery::Steer)),
                        ..SessionCommandInput::default()
                    })
                    .await,
            );
        }
        check(
            self.client
                .session_prompt(&SessionPromptInput {
                    session_id: session_id(),
                    id: Some(Some(SessionMessageID(prepared.start.id.clone()))),
                    text: prepared.text.clone(),
                    files,
                    skills: (!prepared.skills.is_empty()).then(|| prepared.skills.clone()),
                    delivery: Some(Some(SessionInboxDelivery::Steer)),
                    ..SessionPromptInput::default()
                })
                .await,
        )
        .map(|_| ())
    }

    async fn wind_down(
        self: &Arc<Self>,
        turn: &Turn,
        result: &mut watch::Receiver<Option<Result<Terminal, Failure>>>,
        events: &tokio::task::AbortHandle,
    ) {
        turn.cancelled.cancel();
        if let Err(error) = self
            .client
            .session_interrupt(&SessionInterruptInput {
                session_id: SessionID(turn.ctx.session_id.clone()),
                resume: None,
            })
            .await
        {
            log::warn!(cause = error.to_string().as_str(); "ACP server interrupt failed");
        }
        if !lock(&turn.state).started {
            return;
        }
        if let Ok(Ok(())) = tokio::time::timeout(self.drain_timeout, async { join(result).await.map(|_| ()) }).await {
            return;
        }
        events.abort();
        let abandoned = translate::abandon(&mut lock(&turn.state), &turn.ctx);
        for output in abandoned.outputs {
            let _ = self.interpret(turn, output).await;
        }
    }

    fn handoff(
        self: &Arc<Self>,
        attached: &Arc<Attached>,
        turn: &Turn,
        exit: &Exit,
        mut responded: watch::Receiver<bool>,
    ) {
        let close = turn.subscription.scope.clone();
        if matches!(exit, Exit::Failed(_)) {
            close.cancel();
            return;
        }
        let state = lock(&turn.state).clone();
        let mut backgrounds = lock(&self.backgrounds);
        if !translate::pending(&state) {
            if !state.children.is_empty() {
                let background =
                    Background { attached: Arc::downgrade(attached), state: turn.state.clone(), follower: None };
                backgrounds.insert(attached.id.clone(), background);
            }
            close.cancel();
            return;
        }
        // Children and background shells outlive a cancelled turn, so their asks and the turns they wake still
        // reach the client.
        let next = Arc::new(Mutex::new(TurnState { started: false, report_turn: false, ..state }));
        let (stop, ended) = (CancellationToken::new(), CancellationToken::new());
        let follower = Some((stop.clone(), ended.clone()));
        let background = Background { attached: Arc::downgrade(attached), state: next.clone(), follower };
        backgrounds.insert(attached.id.clone(), background);
        drop(backgrounds);
        let background = Turn {
            ctx: Arc::new(TurnContext { start: None, ..(*turn.ctx).clone() }),
            state: next,
            subscription: turn.subscription.clone(),
            cancelled: CancellationToken::new(),
        };
        let this = self.clone();
        let guard = close.clone().drop_guard();
        // Dropped with the work, however it ends: stopped, its session closed, or never forked.
        let ended = ended.drop_guard();
        let work = async move {
            let _guard = guard;
            let _ended = ended;
            let follow = async {
                // The prompt's response goes first.
                let _ = responded.wait_for(|done| *done).await;
                let _ = this.follow_background(&background).await;
            };
            tokio::select! {
                () = follow => {}
                () = stop.cancelled() => {}
            }
        };
        if self.sessions.fork(attached, work).is_err() {
            close.cancel();
        }
    }

    async fn settle(
        &self,
        attached: &Attached,
        current: &TurnState,
        exit: Exit,
        cancel: &CancellationToken,
    ) -> Result<Value, Failure> {
        let terminal = match exit {
            Exit::Failed(failure) => return Err(failure),
            Exit::Done(terminal) => terminal,
            Exit::Interrupted => Terminal::Interrupted,
        };
        if terminal != Terminal::Interrupted
            && let Some(failure) = translate::failure(current)
        {
            return Err(failure);
        }
        if let Err(failure) = self.send_usage_update(attached, current).await {
            log::warn!(cause = failure.tag(); "ACP usage update failed");
        }
        let terminal = if cancel.is_cancelled() { Terminal::Interrupted } else { terminal };
        Ok(translate::response(current, &attached.id, terminal))
    }

    async fn send_usage_update(&self, attached: &Attached, state: &TurnState) -> Result<(), Failure> {
        let used = state.usage.map_or(0.0, |usage| usage.last.total());
        if used == 0.0 {
            return Ok(());
        }
        let catalog = self.catalogs.get(&attached.cwd).await?;
        let model = find_model(&catalog.models, &current_model(&catalog, &attached.selection()));
        let Some(size) = model.map(|model| model.limit.context).filter(|size| *size != 0) else { return Ok(()) };
        let session_input = SessionGetInput { session_id: SessionID(attached.id.clone()) };
        let (info, subagents) =
            tokio::join!(self.client.session_get(&session_input), subagent_cost(&self.client, &attached.id),);
        let info = check(info)?;
        let subagents = subagents?;
        self.connection.session_update(
            &attached.id,
            &json!({
                "sessionUpdate": "usage_update",
                "used": translate::number(used),
                "size": size,
                // Subagents record their spend on their own sessions; the session's cost includes them, as the TUI's does.
                "cost": { "amount": translate::number(info.cost + subagents), "currency": "USD" },
            }),
        )
    }

    /// Folds the next event and interprets its outputs. Returns the terminal and whether background work can still
    /// wake the session.
    async fn advance(self: &Arc<Self>, turn: &Turn) -> Result<(Option<Terminal>, bool), Failure> {
        let event = take(&turn.subscription).await?;
        let (folded, pending) = {
            let mut state = lock(&turn.state);
            let folded = translate::fold(&mut state, &event, &turn.ctx);
            (folded, translate::pending(&state))
        };
        for output in folded.outputs {
            self.interpret(turn, output).await?;
        }
        Ok((folded.terminal, pending))
    }

    async fn consume(self: &Arc<Self>, turn: &Turn) -> Result<Terminal, Failure> {
        loop {
            let (terminal, _) = self.advance(turn).await?;
            if let Some(terminal) = terminal {
                // A report's parent turn closes its own fold; the command still queued behind it owns this
                // turn's response, so wait for its delivery instead of resolving on the report.
                if lock(&turn.state).report_turn {
                    let mut state = lock(&turn.state);
                    state.started = false;
                    state.report_turn = false;
                    state.step_error = None;
                    state.execution_error = None;
                    continue;
                }
                asks_settled(&turn.subscription).await;
                return Ok(terminal);
            }
        }
    }

    /// Until a parent turn ends with no child open and no background shell left to wake it.
    async fn follow_background(self: &Arc<Self>, turn: &Turn) -> Result<(), Failure> {
        loop {
            let (terminal, pending) = self.advance(turn).await?;
            if terminal.is_some() && !pending {
                asks_settled(&turn.subscription).await;
                return Ok(());
            }
        }
    }

    async fn interpret(self: &Arc<Self>, turn: &Turn, output: Output<'_>) -> Result<(), Failure> {
        match output {
            Output::SessionUpdate { mut update, diff } => {
                permission::add_completed_diffs(&mut update, diff.as_ref(), &turn.ctx.cwd).await;
                self.connection.session_update(&turn.ctx.session_id, &update)
            }
            Output::SessionUpdateTo { session, mut update, diff } => {
                permission::add_completed_diffs(&mut update, diff.as_ref(), &turn.ctx.cwd).await;
                self.connection.session_update(&session, &update)
            }
            Output::SubagentUpdate { session, update } => self.connection.session_update(&session, &update),
            Output::ChildUpdate { mut update, diff } => {
                if let child::Event::Update(update) = &mut update.event {
                    permission::add_completed_diffs(update, diff.as_ref(), &turn.ctx.cwd).await;
                }
                if let Err(failure) = self.connection.notify(child::UPDATE_METHOD, &update) {
                    log::warn!(cause = failure.tag(); "ACP child session update failed");
                }
                Ok(())
            }
            Output::PermissionAsk { ask, tool, child } => {
                let id = ask.id.0.clone();
                let input = Arc::new(permission::Input {
                    client: self.client.clone(),
                    connection: self.connection.clone(),
                    ask,
                    client_session_id: turn.ctx.session_id.clone(),
                    cwd: turn.ctx.cwd.clone(),
                    tool,
                    child,
                });
                let asking = input.clone();
                queue_ask(
                    turn,
                    id,
                    Box::pin(async move { permission::ask(&asking).await }),
                    "reject".to_owned(),
                    move |decision| Box::pin(async move { permission::respond(&input, &decision).await }),
                );
                Ok(())
            }
            Output::FormAsk { form, child } => {
                // The form becomes a JSON Schema, which elicitation builds from its JSON.
                let form = serde_json::to_value(&form).unwrap_or_default();
                let capabilities = *lock(&self.capabilities);
                let Some(requested_schema) = elicitation::requested_schema(&form, &capabilities) else {
                    elicitation::cancel_unshown(&self.client, &form).await;
                    return Ok(());
                };
                let id = form.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
                let tool_call_sent = child.as_deref().is_none_or(|child| translate::project_child(&turn.ctx, child));
                let input = Arc::new(elicitation::Input {
                    client: self.client.clone(),
                    connection: self.connection.clone(),
                    form,
                    requested_schema,
                    client_session_id: turn.ctx.session_id.clone(),
                    child,
                    tool_call_sent,
                });
                let asking = input.clone();
                queue_ask(
                    turn,
                    id,
                    Box::pin(async move { elicitation::ask(&asking).await }),
                    elicitation::Outcome::Cancel,
                    move |outcome| Box::pin(async move { elicitation::respond(&input, outcome).await }),
                );
                Ok(())
            }
            Output::AskSettled { id } => {
                if let Some(settled) = lock(&turn.subscription.settled).remove(id) {
                    let _ = settled.send(());
                }
                Ok(())
            }
        }
    }
}

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn join(result: &mut watch::Receiver<Option<Result<Terminal, Failure>>>) -> Result<Terminal, Failure> {
    match result.wait_for(Option::is_some).await {
        Ok(value) => value.clone().unwrap_or(Err(Failure::ServerUnavailable)),
        Err(_) => Err(Failure::ServerUnavailable),
    }
}

async fn take(subscription: &Subscription) -> Result<translate::Event, Failure> {
    match subscription.events.lock().await.recv().await {
        Some(Ok(event)) => Ok(event),
        Some(Err(error)) => Err(classify(&error)),
        None => Err(Failure::ServerUnavailable),
    }
}

async fn asks_settled(subscription: &Subscription) {
    let (sender, receiver) = oneshot::channel();
    if subscription
        .asks
        .send(Box::pin(async move {
            let _ = sender.send(());
        }))
        .is_err()
    {
        return;
    }
    let _ = receiver.await;
}

fn queue_ask<A: Send + 'static>(
    turn: &Turn,
    id: String,
    ask: BoxFuture<'static, Result<A, Failure>>,
    fallback: A,
    respond: impl FnOnce(A) -> BoxFuture<'static, Result<(), Failure>> + Send + 'static,
) {
    let (settled_sender, settled) = oneshot::channel();
    lock(&turn.subscription.settled).insert(id, settled_sender);
    let cancelled = turn.cancelled.clone();
    let job = async move {
        // Checked in order, so an earlier cancel never starts the ask.
        let outcome = tokio::select! {
            biased;
            () = cancelled.cancelled() => Some(fallback),
            _ = settled => None,
            asked = ask => match asked {
                Ok(outcome) => Some(outcome),
                Err(failure) => {
                    if matches!(failure, Failure::Defect { .. }) {
                        log::warn!(cause = failure.tag(); "ACP ask failed");
                    }
                    Some(fallback)
                }
            },
        };
        let Some(outcome) = outcome else { return };
        // The reply finishes even when the subscription closes (TS: uninterruptible).
        let reply = tokio::spawn(respond(outcome));
        if let Ok(Err(failure)) = reply.await {
            log::warn!(cause = failure.tag(); "ACP ask reply failed");
        }
    };
    let _ = turn.subscription.asks.send(Box::pin(job));
}
