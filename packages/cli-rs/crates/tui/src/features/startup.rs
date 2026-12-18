//! Resolve the initial route, model, agent, and prompt. An unknown `--session` ID becomes the ID of the first session
//! created from home.

use indexmap::IndexMap;
use opencode_api::generated::{SessionForkInput, SessionInfo, SessionListInput, SessionListInputOrder};
use opencode_local::model_pref::Model;

use crate::prelude::*;

#[derive(Clone, Debug)]
pub struct Args {
    pub version: String,
    pub prompt: Option<String>,
    /// `--session` names a session the server does not know: the first new session takes this ID.
    pub new_session_id: Option<SessionID>,
    pub session: Option<SessionID>,
    pub fork: bool,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub local: bool,
    /// `--standalone`.
    pub standalone: bool,
    /// The directory the client started in; none when it is not UTF-8.
    pub cwd: Option<String>,
    pub managed: bool,
    pub server_executable: Option<std::path::PathBuf>,
    pub auto: bool,
    pub environment: Option<IndexMap<String, String>>,
    /// `--no-plugins`: no external plugin loads, of any carrier; the built-ins do.
    pub no_plugins: bool,
    /// `OPENCODE_FLAGS` when the client started, which decides feature flags above any setting.
    pub flags: Option<String>,
    /// An explicit `--server` other than the registered service: tabs and terminal selections are stored apart
    /// (`server.storageKey`).
    pub storage_key: Option<String>,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            version: "local".to_owned(),
            prompt: None,
            new_session_id: None,
            session: None,
            fork: false,
            agent: None,
            model: None,
            local: false,
            standalone: false,
            cwd: None,
            managed: false,
            server_executable: None,
            auto: false,
            environment: None,
            no_plugins: false,
            flags: None,
            storage_key: None,
        }
    }
}

pub struct Startup {
    pub args: Args,
    new_session_id: RefCell<Option<SessionID>>,
    prompt: RefCell<Option<Target>>,
    /// `resolving`: `--continue` or `--fork` has not found the session to open yet.
    resolving: Cell<bool>,
}

/// Destination for `--prompt`: home or the session selected at startup.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    Home,
    Session(SessionID),
    Pending,
    /// `--continue` or `--fork` found nothing to open: home shows the text unsent (`route.prompt`).
    Draft,
}

impl Startup {
    pub fn new(args: Args) -> Self {
        Self {
            new_session_id: RefCell::new(args.new_session_id.clone()),
            prompt: RefCell::new(None),
            resolving: Cell::new(false),
            args,
        }
    }

    /// Whether `--continue`, or `--fork` of a `--session`, waits for the session it opens before any route mounts.
    pub(crate) fn resolve(&self, continue_: bool) -> bool {
        let resolving = continue_ || (self.args.fork && self.args.session.is_some());
        self.resolving.set(resolving);
        resolving
    }

    /// No route mounts, and no tab shows, until `--continue` or `--fork` has found its session.
    pub fn resolving(&self) -> bool {
        self.resolving.get()
    }

    /// Picks the prompt `--prompt` goes to, before the first route mounts.
    pub fn aim(&self, route: &Route, continue_: bool) {
        if self.args.prompt.is_none() {
            return;
        }
        let forked = self.args.fork && self.args.session.is_some();
        *self.prompt.borrow_mut() = match route {
            _ if continue_ || forked => Some(Target::Pending),
            Route::Home => Some(Target::Home),
            Route::Session { id } => Some(Target::Session(id.clone())),
            Route::Plugin { .. } => None,
        };
    }

    /// The startup prompt, once, for the prompt of `session` (`None` on home), and whether to submit it.
    pub fn take_prompt(&self, session: Option<&SessionID>) -> Option<(String, bool)> {
        let mut target = self.prompt.borrow_mut();
        let submit = match (target.as_ref()?, session) {
            (Target::Home, None) => true,
            (Target::Draft, None) => false,
            (Target::Session(id), Some(session)) if id == session => true,
            _ => return None,
        };
        *target = None;
        Some((self.args.prompt.clone()?, submit))
    }

    /// `--continue` or `--fork` resolved to `route`, so the pending startup prompt goes there. Whether one was pending.
    fn arrive(&self, route: &Route) -> bool {
        let mut target = self.prompt.borrow_mut();
        if *target != Some(Target::Pending) {
            return false;
        }
        *target = Some(match route {
            Route::Session { id } => Target::Session(id.clone()),
            _ => Target::Draft,
        });
        true
    }

    /// `takeNewSessionID`: the first new session created from home takes this ID; later ones mint their own.
    pub fn take_new_session_id(&self) -> Option<SessionID> {
        self.new_session_id.borrow_mut().take()
    }

    /// `restoreNewSessionID`: gives the ID back when creating the session failed.
    pub fn restore_new_session_id(&self, id: SessionID) {
        self.new_session_id.borrow_mut().get_or_insert(id);
    }

    /// Parse `--model` as `provider/model`.
    pub fn model(&self) -> Option<(String, String)> {
        parse_model(self.args.model.as_deref()?)
    }
}

/// Decode the initial route from `OPENCODE_ROUTE`, ignoring invalid values.
pub fn env_route(value: &str) -> Option<Route> {
    let value: serde_json::Value =
        serde_json::from_str(value).inspect_err(|error| log::warn!("OPENCODE_ROUTE is not JSON: {error}")).ok()?;
    let text = |key: &str| value.get(key)?.as_str().map(str::to_owned);
    match value.get("type")?.as_str()? {
        "home" => Some(Route::Home),
        "session" => Some(Route::Session { id: SessionID(text("sessionID")?) }),
        "plugin" => Some(Route::Plugin { id: text("id")?, name: text("name")? }),
        _ => None,
    }
}

/// Apply startup arguments after the first route mounts.
pub fn run(tui: &Tui, continue_: bool) {
    if let Some(model) = tui.startup.args.model.as_deref()
        && parse_model(model).is_none()
    {
        tui.toasts.show(
            ToastOptions::new(Variant::Warning, format!("Invalid model format: {model}"))
                .duration(Duration::from_millis(3000)),
        );
    }
    crate::dialogs::model::startup(
        &tui.local,
        tui.startup.args.agent.clone(),
        tui.startup.model().map(|(provider, model)| Model::new(&provider, &model)),
    );
    if continue_ {
        continue_latest(tui, tui.startup.args.fork);
        return;
    }
    if let Some(id) = tui.startup.args.session.clone().filter(|_| tui.startup.args.fork) {
        fork(tui, id);
    }
}

fn continue_latest(tui: &Tui, fork_it: bool) {
    let client = tui.data.client().clone();
    let input = SessionListInput {
        limit: Some(1),
        order: Some(SessionListInputOrder::Desc),
        parent_id: Some(None),
        archived: Some(false),
        directory: Some(tui.directory.clone().into()),
        ..SessionListInput::default()
    };
    tui.app.spawn(
        async move { client.session_list(&input).await },
        bind!(tui, |tui, _, result| match result.map(|response| response.data.into_iter().next()) {
            Ok(Some(session)) if fork_it => fork(&tui, session.id),
            Ok(session) => finish(&tui, session),
            Err(error) => {
                tui.toasts.error(error.to_string());
                finish(&tui, None);
            }
        }),
    );
}

fn fork(tui: &Tui, id: SessionID) {
    let client = tui.data.client().clone();
    tui.app.spawn(
        async move { client.session_fork(&SessionForkInput { session_id: id, before: None }).await },
        bind!(tui, |tui, _, result| match result {
            Ok(session) => finish(&tui, Some(session)),
            Err(error) => {
                tui.toasts.error(error.to_string());
                finish(&tui, None);
            }
        }),
    );
}

/// `finishStartup`: mounts the session `--continue` or `--fork` resolved to, which sends the pending startup prompt;
/// without one, home, which shows it unsent. A route the reader opened meanwhile mounts again only to take that prompt.
fn finish(tui: &Tui, session: Option<SessionInfo>) {
    let route = session.map_or(Route::Home, |session| {
        let id = session.id.clone();
        tui.data.remember(session);
        Route::Session { id }
    });
    // Before the navigation, whose frame refresh shows the tabs as the route lays out.
    tui.startup.resolving.set(false);
    if tui.startup.arrive(&route) || !tui.mounted() || *tui.route() != route {
        return tui.navigate(route);
    }
    crate::frame::refresh(tui);
}

/// `Model.parse`: the provider before the first `/`, the model after it; both must be present.
fn parse_model(value: &str) -> Option<(String, String)> {
    let (provider, model) = value.split_once('/')?;
    (!provider.is_empty() && !model.is_empty()).then(|| (provider.to_owned(), model.to_owned()))
}
