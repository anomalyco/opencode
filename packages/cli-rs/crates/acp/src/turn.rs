//! Each prompt runs in its own task so it can settle and respond after cancellation. A background follower tracks
//! unfinished children and the parent turns their reports start. The next prompt inherits those children.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use opencode_api::client::Client;
use opencode_api::events::CONNECTED;
use opencode_api::generated::{
    PromptInputFileAttachment, SessionCommandInput, SessionCompactInput, SessionGetInput, SessionID,
    SessionInboxDelivery, SessionInterruptInput, SessionListInput, SessionMessageID, SessionPromptInput,
    SessionSyntheticInput, SessionsCursor, V2Event,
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

/// Bounded dedup history for ask events shared across concurrent listener streams.
const SEEN_LIMIT: usize = 4096;

type Job = BoxFuture<'static, ()>;

struct Ask {
    session_id: String,
    tool: Option<String>,
    prompt_id: Option<String>,
    settled: oneshot::Sender<()>,
}

enum Item {
    Event(Box<Result<translate::Event, opencode_api::error::Error>>),
    Prompt,
    Replied,
    Closed,
}

enum Signal {
    Event(Box<translate::Event>),
    Prompt,
    Replied,
}

struct Listener {
    depths: HashMap<String, u64>,
    scope: CancellationToken,
    /// The attached session's scope while parked in background; cancelled synchronously on detach or shutdown.
    parked: Option<CancellationToken>,
}

impl Listener {
    fn alive(&self) -> bool {
        !self.scope.is_cancelled() && self.parked.as_ref().is_none_or(|scope| !scope.is_cancelled())
    }
}

#[derive(Default)]
struct Seen {
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl Seen {
    fn insert(&mut self, key: &str) -> bool {
        if key.is_empty() {
            return true;
        }
        if !self.set.insert(key.to_owned()) {
            return false;
        }
        self.order.push_back(key.to_owned());
        if self.order.len() > SEEN_LIMIT
            && let Some(oldest) = self.order.pop_front()
        {
            self.set.remove(&oldest);
        }
        true
    }
}

#[derive(Default)]
struct Routing {
    listeners: HashMap<u64, Listener>,
    seen: Seen,
}

struct Subscription {
    id: u64,
    /// Closing it ends the event stream and the ask worker.
    scope: CancellationToken,
    sender: mpsc::UnboundedSender<Item>,
    events: tokio::sync::Mutex<mpsc::UnboundedReceiver<Item>>,
    /// Set once the stream yields an error or EOF so subsequent reads fail immediately while `sender` remains alive.
    closed: AtomicBool,
    ask_queue: mpsc::UnboundedSender<Job>,
    asks: Mutex<HashMap<String, Ask>>,
    routing: Arc<Mutex<Routing>>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        lock(&self.routing).listeners.remove(&self.id);
    }
}

#[derive(Clone)]
struct Turn {
    ctx: Arc<TurnContext>,
    state: Arc<Mutex<TurnState>>,
    subscription: Arc<Subscription>,
    /// Cancelled when the turn winds down; foreground prompt asks then answer with their fallback.
    cancelled: CancellationToken,
}

#[derive(Clone)]
struct Prompt {
    turn: Turn,
    /// Before delivery and after the terminal event the subscription belongs to the background.
    background: Arc<Mutex<Option<Turn>>>,
}

struct Active {
    turn: Turn,
    ended: CancellationToken,
}

/// The state a session's next turn inherits from, and the active follower that still reads its subscription.
struct Background {
    attached: Weak<Attached>,
    state: Arc<Mutex<TurnState>>,
    active: Option<Active>,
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
    routing: Arc<Mutex<Routing>>,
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
            routing: Arc::default(),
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

    /// Stops any parked background listener synchronously once its session detaches.
    pub fn detach(&self, session_id: &str) {
        if let Some(background) = lock(&self.backgrounds).remove(session_id)
            && let Some(active) = background.active
        {
            self.close_subscription(&active.turn.subscription);
        }
    }

    fn close_subscription(&self, subscription: &Subscription) {
        subscription.scope.cancel();
        lock(&self.routing).listeners.remove(&subscription.id);
    }

    async fn interrupt(&self, session_id: &str) {
        if let Err(error) = self
            .client
            .session_interrupt(&SessionInterruptInput { session_id: SessionID(session_id.to_owned()), resume: None })
            .await
        {
            log::warn!(cause = error.to_string().as_str(); "ACP server interrupt failed");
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
        let has_active = lock(&self.backgrounds)
            .get(&attached.id)
            .is_some_and(|bg| Weak::ptr_eq(&bg.attached, &Arc::downgrade(&attached)) && bg.active.is_some());
        // Commands don't have a matching inbox delivery. Leave the existing consumer running.
        if prepared.command.is_some() && has_active {
            let exit = if cancel.is_cancelled() {
                Exit::Interrupted
            } else {
                tokio::select! {
                    result = self.submit(&attached, &prepared) => match result {
                        Ok(()) => Exit::Done(Terminal::Succeeded),
                        Err(failure) => Exit::Failed(failure),
                    },
                    () = cancel.cancelled() => {
                        self.interrupt(&attached.id).await;
                        Exit::Interrupted
                    }
                }
            };
            return self.settle(&attached, &TurnState::default(), exit, cancel).await;
        }
        let capabilities = *lock(&self.capabilities);
        let prompt = self
            .open(
                &attached,
                TurnContext {
                    session_id: attached.id.clone(),
                    cwd: attached.cwd.clone(),
                    start: Some(prepared.start.clone()),
                    child_updates: capabilities.child_session_updates,
                    compaction: capabilities.compaction,
                },
            )
            .await;
        let exit = if cancel.is_cancelled() {
            Exit::Interrupted
        } else {
            self.execute(&attached, &prepared, &prompt, cancel).await
        };
        self.handoff(&attached, &prompt, &exit, responded);
        let current = lock(&prompt.turn.state).clone();
        self.settle(&attached, &current, exit, cancel).await
    }

    // Parented to the agent scope; the session scope may already be closed.
    async fn open(self: &Arc<Self>, attached: &Arc<Attached>, ctx: TurnContext) -> Prompt {
        let mut state = TurnState::default();
        let previous = lock(&self.backgrounds).remove(&attached.id);
        if let Some(previous) = previous.filter(|previous| Weak::ptr_eq(&previous.attached, &Arc::downgrade(attached)))
        {
            // Let the background consumer finish its current update and drain to the marker.
            // The subscription, its queued events and its ask worker stay alive across prompts.
            if let Some(active) = previous.active {
                let _ = active.turn.subscription.sender.send(Item::Prompt);
                active.ended.cancelled().await;
                if !active.turn.subscription.scope.is_cancelled() {
                    if let Some(listener) = lock(&self.routing).listeners.get_mut(&active.turn.subscription.id) {
                        listener.parked = None;
                    }
                    return Prompt {
                        turn: Turn {
                            ctx: Arc::new(ctx),
                            state: Arc::new(Mutex::new(state)),
                            subscription: active.turn.subscription.clone(),
                            cancelled: CancellationToken::new(),
                        },
                        background: Arc::new(Mutex::new(Some(active.turn))),
                    };
                }
            }
            state = inherit(&lock(&previous.state));
        }
        let scope = self.scope.child_token();
        let id = self.serial.fetch_add(1, Ordering::Relaxed);
        let mut depths = HashMap::from([(attached.id.clone(), 0u64)]);
        for child in state.children.values() {
            depths.insert(child.id.clone(), child.depth);
        }
        lock(&self.routing).listeners.insert(id, Listener { depths, scope: scope.clone(), parked: None });
        let (sender, events) = mpsc::unbounded_channel();
        let event_sender = sender.clone();
        let client = self.client.clone();
        let stream_scope = scope.clone();
        let routing = self.routing.clone();
        tokio::spawn(async move {
            let mut stream = subscribe::<translate::Event>(&client);
            loop {
                let event = tokio::select! {
                    event = stream.next() => event,
                    () = stream_scope.cancelled() => return,
                };
                let Some(event) = event else {
                    let _ = event_sender.send(Item::Closed);
                    return;
                };
                // Index each newly created child across every active listener before any consumer can handle a
                // descendant ask, even if the closer listener is still sending tool updates.
                if let Ok(incoming) = &event
                    && let V2Event::SessionCreated(created) = &incoming.event
                    && let Some(parent_id) =
                        created.data.parent_id.as_ref().map(SessionID::as_str).filter(|id| !id.is_empty())
                {
                    let mut routing = lock(&routing);
                    for listener in routing.listeners.values_mut() {
                        if let Some(&depth) = listener.depths.get(parent_id) {
                            listener.depths.entry(created.data.session_id.0.clone()).or_insert(depth + 1);
                        }
                    }
                }
                let failed = event.is_err();
                if event_sender.send(Item::Event(Box::new(event))).is_err() || failed {
                    return;
                }
            }
        });
        let (ask_queue, mut jobs) = mpsc::unbounded_channel::<Job>();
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
        Prompt {
            turn: Turn {
                ctx: Arc::new(ctx),
                state: Arc::new(Mutex::new(state)),
                subscription: Arc::new(Subscription {
                    id,
                    scope,
                    sender,
                    events: tokio::sync::Mutex::new(events),
                    closed: AtomicBool::new(false),
                    ask_queue,
                    asks: Mutex::default(),
                    routing: self.routing.clone(),
                }),
                cancelled: CancellationToken::new(),
            },
            background: Arc::new(Mutex::new(None)),
        }
    }

    async fn execute(
        self: &Arc<Self>,
        attached: &Attached,
        prepared: &Prepared,
        prompt: &Prompt,
        cancel: &CancellationToken,
    ) -> Exit {
        // The feed opens with `server.connected`, so every event the submission causes comes after it.
        if lock(&prompt.background).is_none() {
            let first = tokio::select! {
                event = take(&prompt.turn.subscription) => event,
                () = cancel.cancelled() => return Exit::Interrupted,
            };
            match first {
                Err(failure) => return Exit::Failed(failure),
                Ok(Signal::Event(event)) if event.event.tag() == CONNECTED => {}
                Ok(_) => {
                    return Exit::Failed(Failure::Defect {
                        name: Some("Error".to_owned()),
                        detail: "expected server.connected".to_owned(),
                    });
                }
            }
        }
        let (result_sender, mut result) = watch::channel::<Option<Result<Terminal, Failure>>>(None);
        let this = self.clone();
        let consumer = prompt.clone();
        let events = tokio::spawn(async move {
            let terminal = this.consume(&consumer).await;
            result_sender.send_replace(Some(terminal));
        });
        let abort = events.abort_handle();
        let _abort = AbortOnDrop(abort.clone());
        let mut joined = result.clone();
        let work = async {
            self.submit(attached, prepared).await?;
            if prepared.command.is_some() {
                return Ok(Terminal::Succeeded);
            }
            join(&mut joined).await
        };
        tokio::select! {
            outcome = work => match outcome {
                Ok(terminal) => Exit::Done(terminal),
                Err(failure) => Exit::Failed(failure),
            },
            () = cancel.cancelled() => {
                self.wind_down(&prompt.turn, &mut result, &abort).await;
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
        self.interrupt(&turn.ctx.session_id).await;
        if !lock(&turn.state).started {
            return;
        }
        if let Ok(Ok(())) = tokio::time::timeout(self.drain_timeout, async { join(result).await.map(|_| ()) }).await {
            return;
        }
        events.abort();
        let abandoned = translate::abandon(&mut lock(&turn.state), &turn.ctx);
        for output in abandoned.outputs {
            let _ = self.interpret(turn, output, "").await;
        }
    }

    fn handoff(
        self: &Arc<Self>,
        attached: &Arc<Attached>,
        prompt: &Prompt,
        exit: &Exit,
        mut responded: watch::Receiver<bool>,
    ) {
        let existing = lock(&prompt.background).take();
        if existing.is_none() && matches!(exit, Exit::Failed(_)) {
            self.close_subscription(&prompt.turn.subscription);
            return;
        }
        let state = lock(&prompt.turn.state).clone();
        // A cancelled prompt may already have scheduled work that will wake this session.
        if existing.is_none()
            && matches!(exit, Exit::Failed(_) | Exit::Interrupted)
            && !state.started
            && !translate::pending(&state)
        {
            if !state.children.is_empty() {
                lock(&self.backgrounds).insert(
                    attached.id.clone(),
                    Background { attached: Arc::downgrade(attached), state: prompt.turn.state.clone(), active: None },
                );
            }
            self.close_subscription(&prompt.turn.subscription);
            return;
        }
        let next = existing.unwrap_or_else(|| background_turn(&prompt.turn));
        let Some(session_scope) = self.sessions.scope(attached) else {
            self.close_subscription(&next.subscription);
            return;
        };
        if let Some(listener) = lock(&self.routing).listeners.get_mut(&next.subscription.id) {
            listener.parked = Some(session_scope.clone());
        }
        let ended = CancellationToken::new();
        lock(&self.backgrounds).insert(
            attached.id.clone(),
            Background {
                attached: Arc::downgrade(attached),
                state: next.state.clone(),
                active: Some(Active { turn: next.clone(), ended: ended.clone() }),
            },
        );
        // MCP events and job completions can wake an idle session repeatedly without a known child or shell.
        // Returning normally transfers the subscription to open(); errors and session teardown close it.
        let cleanup = Cleanup {
            turns: self.clone(),
            session_id: attached.id.clone(),
            subscription: next.subscription.clone(),
            transferred: false,
            ended,
        };
        let this = self.clone();
        let work = async move {
            let mut cleanup = cleanup;
            // The prompt's response goes first.
            let _ = responded.wait_for(|done| *done).await;
            if this.follow_background(&next, &session_scope).await.is_ok() {
                cleanup.transferred = true;
            }
        };
        let _ = self.sessions.fork(attached, work);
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

    fn claim_ask(&self, subscription: &Subscription, child: Option<&child::Session>, key: &str) -> bool {
        let mut routing = lock(&self.routing);
        if !routing.listeners.get(&subscription.id).is_some_and(Listener::alive) {
            return false;
        }
        // The closest listener projects the tool call. A direct listener has depth zero.
        if let Some(child) = child
            && routing.listeners.iter().any(|(&id, listener)| {
                id != subscription.id
                    && listener.alive()
                    && listener.depths.get(&child.id).is_some_and(|&depth| depth < child.depth)
            })
        {
            return false;
        }
        routing.seen.insert(key)
    }

    async fn advance(self: &Arc<Self>, turn: &Turn, event: &translate::Event) -> Result<Option<Terminal>, Failure> {
        // A script can move to the background while one of its permissions is still pending.
        if let V2Event::SessionToolSuccess(success) = &event.event
            && success.data.metadata.as_ref().and_then(|meta| meta.get("jobID")).and_then(Value::as_str).is_some()
        {
            for ask in lock(&turn.subscription.asks).values_mut() {
                if ask.session_id == success.data.session_id.as_str()
                    && ask.tool.as_deref() == Some(success.data.id.as_str())
                {
                    ask.tool = None;
                    ask.prompt_id = None;
                }
            }
        }
        // Permission.assert silently removes interrupted tool requests. Other sessions can still be running.
        if let V2Event::SessionExecutionInterrupted(interrupted) = &event.event {
            let ids: Vec<String> = lock(&turn.subscription.asks)
                .iter()
                .filter(|(_, ask)| ask.tool.is_some() && ask.session_id == interrupted.data.session_id.as_str())
                .map(|(id, _)| id.clone())
                .collect();
            if !ids.is_empty() {
                let mut state = lock(&turn.state);
                for id in ids {
                    withdraw(&turn.subscription, &id);
                    state.asks.remove(&id);
                }
            }
        }
        let folded = {
            let mut state = lock(&turn.state);
            translate::fold(&mut state, event, &turn.ctx)
        };
        let event_id = ask_event_id(&event.event);
        for output in folded.outputs {
            self.interpret(turn, output, event_id).await?;
        }
        Ok(folded.terminal)
    }

    async fn consume(self: &Arc<Self>, prompt: &Prompt) -> Result<Terminal, Failure> {
        let start_id = prompt.turn.ctx.start.as_ref().map(|start| start.id.as_str());
        loop {
            let Signal::Event(event) = take(&prompt.turn.subscription).await? else { continue };
            // An idle session can wake even after we submit a prompt, up to its matching delivery.
            let background = lock(&prompt.background).clone();
            if let Some(bg) = background {
                let delivered = matches!(
                    &event.event,
                    V2Event::SessionInboxDelivered(delivered)
                        if delivered.data.session_id.as_str() == prompt.turn.ctx.session_id
                            && Some(delivered.data.inbox_id.as_str()) == start_id
                );
                if !delivered {
                    self.advance(&bg, &event).await?;
                    continue;
                }
                *lock(&prompt.turn.state) = inherit(&lock(&bg.state));
                *lock(&prompt.background) = None;
            }
            let Some(terminal) = self.advance(&prompt.turn, &event).await? else { continue };
            // Keep reading settlements even when a foreground reply is queued behind a child's dialog.
            let bg = background_turn(&prompt.turn);
            *lock(&prompt.background) = Some(bg.clone());
            while start_id.is_some_and(|id| {
                lock(&prompt.turn.subscription.asks).values().any(|ask| ask.prompt_id.as_deref() == Some(id))
            }) {
                if let Signal::Event(next) = take(&prompt.turn.subscription).await? {
                    self.advance(&bg, &next).await?;
                }
            }
            return Ok(terminal);
        }
    }

    /// Keep consuming replies that settle outstanding child asks, even when the parent goes idle.
    async fn follow_background(
        self: &Arc<Self>,
        turn: &Turn,
        session_scope: &CancellationToken,
    ) -> Result<(), Failure> {
        loop {
            let signal = tokio::select! {
                biased;
                () = session_scope.cancelled() => return Err(Failure::ServerUnavailable),
                signal = take(&turn.subscription) => signal?,
            };
            match signal {
                Signal::Prompt => return Ok(()),
                Signal::Replied => {}
                Signal::Event(event) => {
                    self.advance(turn, &event).await?;
                }
            }
        }
    }

    async fn interpret(self: &Arc<Self>, turn: &Turn, output: Output<'_>, event_id: &str) -> Result<(), Failure> {
        match &output {
            Output::PermissionAsk { ask, child, .. } => {
                let key = if event_id.is_empty() { ask.id.as_str() } else { event_id };
                if !self.claim_ask(&turn.subscription, child.as_deref(), key) {
                    return Ok(());
                }
            }
            Output::FormAsk { form, child } => {
                let key = if event_id.is_empty() { form.id.as_str() } else { event_id };
                if !self.claim_ask(&turn.subscription, child.as_deref(), key) {
                    return Ok(());
                }
            }
            _ => {}
        }
        match output {
            Output::SessionUpdate { mut update, diff } => {
                permission::add_completed_diffs(&mut update, diff.as_ref(), &turn.ctx.cwd).await;
                self.connection.session_update(&turn.ctx.session_id, &update)
            }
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
                let session_id = ask.session_id.0.clone();
                let has_source = ask.source.is_some();
                let tool_id = tool.is_some().then(|| ask.source.as_ref().map(|source| source.id.clone())).flatten();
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
                    session_id,
                    has_source,
                    tool_id,
                    Box::pin(async move { permission::ask(&asking).await }),
                    "reject".to_owned(),
                    move |decision| Box::pin(async move { permission::respond(&input, &decision).await }),
                );
                Ok(())
            }
            Output::FormAsk { form, child } => {
                let id = form.id.0.clone();
                let session_id = form.session_id.clone();
                // The form becomes a JSON Schema, which elicitation builds from its JSON.
                let form = serde_json::to_value(&form).unwrap_or_default();
                let capabilities = *lock(&self.capabilities);
                let Some(requested_schema) = elicitation::requested_schema(&form, &capabilities) else {
                    elicitation::cancel_unshown(&self.client, &form).await;
                    return Ok(());
                };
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
                    session_id,
                    false,
                    None,
                    Box::pin(async move { elicitation::ask(&asking).await }),
                    elicitation::Outcome::Cancel,
                    move |outcome| Box::pin(async move { elicitation::respond(&input, outcome).await }),
                );
                Ok(())
            }
            Output::AskSettled { id } => {
                withdraw(&turn.subscription, id);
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

struct Cleanup {
    turns: Arc<Turns>,
    session_id: String,
    subscription: Arc<Subscription>,
    transferred: bool,
    ended: CancellationToken,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if !self.transferred {
            self.turns.close_subscription(&self.subscription);
            let mut backgrounds = lock(&self.turns.backgrounds);
            if backgrounds
                .get(&self.session_id)
                .and_then(|bg| bg.active.as_ref())
                .is_some_and(|active| active.turn.subscription.id == self.subscription.id)
            {
                backgrounds.remove(&self.session_id);
            }
        }
        self.ended.cancel();
    }
}

struct FinishAsk {
    subscription: Arc<Subscription>,
    id: String,
}

impl Drop for FinishAsk {
    fn drop(&mut self) {
        if let Some(ask) = lock(&self.subscription.asks).remove(&self.id)
            && ask.prompt_id.is_some()
        {
            let _ = self.subscription.sender.send(Item::Replied);
        }
    }
}

fn inherit(state: &TurnState) -> TurnState {
    TurnState {
        children: state.children.clone(),
        open_children: state.open_children.clone(),
        shells: state.shells.clone(),
        asks: state.asks.clone(),
        tools: state.tools.clone(),
        ..TurnState::default()
    }
}

fn background_turn(turn: &Turn) -> Turn {
    let state = TurnState { started: false, ..lock(&turn.state).clone() };
    Turn {
        ctx: Arc::new(TurnContext { start: None, ..(*turn.ctx).clone() }),
        state: Arc::new(Mutex::new(state)),
        subscription: turn.subscription.clone(),
        cancelled: CancellationToken::new(),
    }
}

fn ask_event_id(event: &V2Event) -> &str {
    match event {
        V2Event::PermissionAsked(asked) => asked.id.as_str(),
        V2Event::FormCreated(created) => created.id.as_str(),
        _ => "",
    }
}

fn withdraw(subscription: &Subscription, id: &str) {
    if let Some(ask) = lock(&subscription.asks).remove(id) {
        let _ = ask.settled.send(());
    }
}

async fn join(result: &mut watch::Receiver<Option<Result<Terminal, Failure>>>) -> Result<Terminal, Failure> {
    match result.wait_for(Option::is_some).await {
        Ok(value) => value.clone().unwrap_or(Err(Failure::ServerUnavailable)),
        Err(_) => Err(Failure::ServerUnavailable),
    }
}

async fn take(subscription: &Subscription) -> Result<Signal, Failure> {
    if subscription.closed.load(Ordering::Acquire) {
        return Err(Failure::ServerUnavailable);
    }
    match subscription.events.lock().await.recv().await {
        Some(Item::Event(event)) => match *event {
            Ok(event) => Ok(Signal::Event(Box::new(event))),
            Err(error) => {
                subscription.closed.store(true, Ordering::Release);
                Err(classify(&error))
            }
        },

        Some(Item::Prompt) => Ok(Signal::Prompt),
        Some(Item::Replied) => Ok(Signal::Replied),
        Some(Item::Closed) | None => {
            subscription.closed.store(true, Ordering::Release);
            Err(Failure::ServerUnavailable)
        }
    }
}

#[allow(clippy::too_many_arguments, reason = "matches TS queueAsk parameters without introducing a one-off wrapper")]
fn queue_ask<A: Send + 'static>(
    turn: &Turn,
    id: String,
    session_id: String,
    has_source: bool,
    tool: Option<String>,
    ask: BoxFuture<'static, Result<A, Failure>>,
    fallback: A,
    respond: impl FnOnce(A) -> BoxFuture<'static, Result<(), Failure>> + Send + 'static,
) {
    let (settled_sender, settled) = oneshot::channel();
    // A completed call can still ask from its background job, even during another prompt.
    let root = session_id == turn.ctx.session_id && (!has_source || tool.is_some());
    let prompt_id = root.then(|| turn.ctx.start.as_ref().map(|start| start.id.clone())).flatten();
    let subscription = turn.subscription.clone();
    lock(&subscription.asks).insert(id.clone(), Ask { session_id, tool, prompt_id, settled: settled_sender });
    let cancelled = turn.cancelled.clone();
    let job = async move {
        let finish = FinishAsk { subscription, id };
        let cancel_ask = async {
            cancelled.cancelled().await;
            if lock(&finish.subscription.asks).get(&finish.id).is_some_and(|ask| ask.prompt_id.is_some()) {
                return;
            }
            std::future::pending::<()>().await;
        };
        // Checked in order, so a settlement or an earlier cancel never starts the ask.
        let outcome = tokio::select! {
            biased;
            _ = settled => None,
            () = cancel_ask => Some(fallback),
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
    let _ = turn.subscription.ask_queue.send(Box::pin(job));
}
