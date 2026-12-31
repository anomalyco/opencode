//! Manage integration accounts and connect using a key, browser, external link, or command.

mod form;

use opencode_api::error::Error;
use opencode_api::generated::{
    ConnectionCredentialInfo, ConnectionInfo, ConnectionStatus, CredentialActivateInput, CredentialID,
    CredentialRemoveInput, CredentialUpdateInput, FormAnswer, FormValue, IntegrationAttempt, IntegrationAttemptMode,
    IntegrationAttemptStatus, IntegrationAttemptTime, IntegrationCommandAttempt, IntegrationCommandAttemptStatus,
    IntegrationCommandCancelInput, IntegrationCommandConnectInput, IntegrationCommandMethod,
    IntegrationCommandStatusInput, IntegrationConnectExternalInput, IntegrationConnectKeyInput,
    IntegrationExternalMethod, IntegrationID, IntegrationInfo, IntegrationKeyMethod, IntegrationMethod,
    IntegrationNotFoundError, IntegrationOAuthMethod, IntegrationOauthCancelInput, IntegrationOauthCompleteInput,
    IntegrationOauthConnectInput, IntegrationOauthStatusInput, LocationQueryInput, ModelInfoStatus,
};
use opencode_api::js::locale_compare;
use opencode_store::Catalog;
use opencode_tui_ui::dialog::{
    DIALOG_INSET, DIALOG_LIST_INSET, DialogCx, DialogSize, FooterAction, FooterProps, footer, layout_view,
};
use opencode_tui_ui::keymap::Slash;
use opencode_tui_ui::motion::Spinner;
use opencode_tui_ui::prompt::{PromptAction, PromptProps, prompt};
use opencode_tui_ui::select::{Gutter, SelectAction, truncate};

use crate::local::Local;
use crate::prelude::*;

/// `INTEGRATION_PRIORITY`: these come first, as "Popular".
const PRIORITY: [&str; 8] =
    ["opencode", "opencode-go", "google-ai-plan", "openai", "anthropic", "claude-agent", "github-copilot", "google"];
const CLAUDE_AGENT: &str = "claude-agent";
const CLAUDE_LOGIN_COMMAND: &str = "claude auth login";
// The server allows 30 seconds for `claude` to start and 30 more to read each model's context size.
const CLAUDE_CHECK_TIMEOUT: Duration = Duration::from_millis(65_000);
/// `LISTED_UNDER`: Claude Agent is its own integration and provider. Anthropic's row offers its sign-in and lists its
/// account, since that is where people look for a Claude subscription.
const LISTED_UNDER: [(&str, &str); 1] = [(CLAUDE_AGENT, "anthropic")];
/// `SEARCH_TERMS`: extra search terms for integrations people look up by a related product name, without changing the
/// displayed label.
const SEARCH_TERMS: [(&str, &[&str]); 2] =
    [("opencode", &["console", "go", "zen", "plus", "account"]), ("google-ai-plan", &["antigravity", "agy", "gemini"])];
const OPENCODE_CONSOLE_URL: &str = "https://opencode.ai/console";
const SIGN_IN: &str = "Sign in required →";
const POLL: Duration = Duration::from_millis(500);

/// What runs after a connect, with the integration whose providers' models to show (`onConnected`).
pub type OnConnected = Rc<dyn Fn(&Rc<Local>, Option<String>)>;

pub fn install(tui: &Rc<Tui>) {
    let local = tui.local.clone();
    let command = TuiCommand::new("provider.connect", bind!(local, |local, _, _| show(&local, Some(show_models()))))
        .bind(Bind::Off)
        .title("Connect an integration")
        .group("Integration")
        .palette()
        .suggested(Condition::when(bind!(local, |local| !local.connected())))
        .slash(Slash::new("connect").aliases(["login", "auth"]));
    tui.keymap.install(
        "integration",
        [KeymapLayer::global(vec![command]), KeymapLayer::global(Vec::new()).bindings(["provider.connect"])],
    );
}

pub fn show_models() -> OnConnected {
    Rc::new(crate::dialogs::model::show_after_sign_in)
}

/// Opens `DialogIntegration`. Without `on_connected`, a connect closes the dialog.
pub fn show(local: &Rc<Local>, on_connected: Option<OnConnected>) {
    open_list(Flow { local: local.clone(), on_connected, label: None }, None);
}

/// Open the named integration's sign-in method directly from the MCP dialog.
pub fn show_auto_connect(tui: &Tui, integration: &IntegrationID, on_connected: Option<OnConnected>) {
    open_list(Flow { local: tui.local.clone(), on_connected, label: None }, Some(integration.clone()));
}

#[derive(Clone)]
struct Flow {
    local: Rc<Local>,
    on_connected: Option<OnConnected>,
    /// What an OAuth sign-in names its account, when it replaces one.
    label: Option<String>,
}

impl Flow {
    fn location(&self) -> Option<LocationQueryInput> {
        self.local.location()
    }

    fn latest(&self, id: &IntegrationID) -> Option<IntegrationInfo> {
        self.local.integration(&id.0)
    }

    fn latest_all(&self, members: &[IntegrationInfo]) -> Vec<IntegrationInfo> {
        members.iter().map(|member| self.latest(&member.id).unwrap_or_else(|| member.clone())).collect()
    }

    fn fail(&self, message: String) {
        self.local.toasts.show(ToastOptions::new(Variant::Error, message));
        self.local.dialogs.clear();
    }

    fn open(&self, url: &str) -> bool {
        let open = self.local.open_url.borrow().clone();
        open(url).is_ok()
    }

    fn spawn<T: Send + 'static>(
        &self,
        future: impl Future<Output = Result<T, Error>> + Send + 'static,
        done: impl FnOnce(Result<T, Error>) + 'static,
    ) {
        self.local.app.spawn(future, move |_, result| done(result));
    }

    /// Shows an attempt's dialog while it starts. Returns `(closed, handed_off)`: `closed` turns true when the dialog
    /// is dismissed before the caller sets `handed_off`.
    fn starting(
        &self,
        options: DialogOptions,
        view: impl Fn(&Rc<DialogCx>) -> View + 'static,
    ) -> (Rc<Cell<bool>>, Rc<Cell<bool>>) {
        let closed = Rc::new(Cell::new(false));
        let handed_off = Rc::new(Cell::new(false));
        let (dismissed, kept) = (closed.clone(), handed_off.clone());
        self.local.dialogs.replace(
            move |cx| {
                let (dismissed, kept) = (dismissed.clone(), kept.clone());
                cx.on_dismiss(move || {
                    if !kept.get() {
                        dismissed.set(true);
                    }
                });
                view(cx)
            },
            None,
            options,
        );
        (closed, handed_off)
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Method {
    Oauth(IntegrationOAuthMethod),
    Command(IntegrationCommandMethod),
    Key(IntegrationKeyMethod),
    External(IntegrationExternalMethod),
}

impl Method {
    fn label(&self) -> String {
        match self {
            Self::Key(method) => method.label.clone().unwrap_or_else(|| "API key".into()),
            Self::Oauth(method) => method.label.clone(),
            Self::Command(method) => method.label.clone(),
            Self::External(method) => method.label.clone(),
        }
    }
}

/// A sign-in method and the integration it connects.
#[derive(Clone)]
struct Choice {
    integration: IntegrationInfo,
    method: Method,
}

fn listed_under(integration: &IntegrationInfo) -> Option<&'static str> {
    LISTED_UNDER.iter().find(|(id, _)| *id == integration.id.0).map(|(_, under)| *under)
}

/// `integrationOptions`: popular first, then by name and ID. OpenCode Go connects through OpenCode, so it's only
/// listed for people who already saved a Go key.
fn sorted(mut list: Vec<IntegrationInfo>) -> Vec<IntegrationInfo> {
    list.retain(|integration| integration.id.0 != "opencode-go" || !credentials(integration).is_empty());
    let ids: Vec<String> = list.iter().map(|integration| integration.id.0.clone()).collect();
    list.retain(|integration| listed_under(integration).is_none_or(|under| !ids.iter().any(|id| id == under)));
    let priority = |id: &IntegrationID| PRIORITY.iter().position(|name| *name == id.0).unwrap_or(99);
    list.sort_by(|a, b| {
        priority(&a.id)
            .cmp(&priority(&b.id))
            .then_with(|| locale_compare(&a.name, &b.name))
            .then_with(|| locale_compare(&a.id.0, &b.id.0))
    });
    list
}

/// `integrationMembers`: the integration and the ones listed under it, whose sign-ins and accounts its row offers.
fn members(integration: &IntegrationInfo, list: &[IntegrationInfo]) -> Vec<IntegrationInfo> {
    let under = list.iter().filter(|item| listed_under(item) == Some(integration.id.0.as_str())).cloned();
    std::iter::once(integration.clone()).chain(under).collect()
}

/// `connectChoices`: every member's methods, API keys last.
fn connect_choices(members: &[IntegrationInfo]) -> Vec<Choice> {
    let mut choices: Vec<Choice> = members
        .iter()
        .flat_map(|integration| {
            connect_methods(integration).into_iter().map(|method| Choice { integration: integration.clone(), method })
        })
        .collect();
    choices.sort_by_key(|choice| matches!(choice.method, Method::Key(_)));
    choices
}

/// `connectMethods`: the methods a user can pick, API keys last. Methods this client does not know are left out.
fn connect_methods(integration: &IntegrationInfo) -> Vec<Method> {
    let mut methods: Vec<Method> = integration
        .methods
        .iter()
        .filter_map(|method| match method {
            IntegrationMethod::Oauth(method) => Some(Method::Oauth(method.clone())),
            IntegrationMethod::Command(method) => Some(Method::Command(method.clone())),
            IntegrationMethod::Key(method) => Some(Method::Key(method.clone())),
            IntegrationMethod::External(method) => Some(Method::External(method.clone())),
            IntegrationMethod::Env(_) | IntegrationMethod::Unknown(_) => None,
        })
        .collect();
    methods.sort_by_key(|method| matches!(method, Method::Key(_)));
    methods
}

fn credentials(integration: &IntegrationInfo) -> Vec<ConnectionCredentialInfo> {
    integration
        .connections
        .iter()
        .filter_map(|connection| match connection {
            ConnectionInfo::Credential(credential) => Some(credential.clone()),
            _ => None,
        })
        .collect()
}

fn all_credentials(members: &[IntegrationInfo]) -> Vec<ConnectionCredentialInfo> {
    members.iter().flat_map(credentials).collect()
}

/// Each member has its own active account: an API key and a Claude Agent login are both in use.
fn active_accounts(members: &[IntegrationInfo]) -> Vec<CredentialID> {
    members.iter().filter_map(|member| credentials(member).first().map(|item| item.id.clone())).collect()
}

fn summary(connections: &[ConnectionInfo]) -> String {
    if connections.len() > 1 {
        return format!("{} connections", connections.len());
    }
    match connections.first() {
        Some(ConnectionInfo::Credential(credential)) => credential.label.clone(),
        Some(ConnectionInfo::Env(env)) => format!("${}", env.name),
        _ => String::new(),
    }
}

pub(crate) fn signed_out(connection: &ConnectionInfo) -> bool {
    match connection {
        ConnectionInfo::Credential(credential) => credential.status.is_some(),
        ConnectionInfo::Env(env) => env.status.is_some(),
        ConnectionInfo::Unknown(value) => value.get("status").is_some_and(|status| !status.is_null()),
    }
}

pub(crate) fn is_mcp(integration: &IntegrationInfo) -> bool {
    integration.metadata.as_ref().and_then(|metadata| metadata.get("source")).and_then(|source| source.as_str())
        == Some("mcp")
}

fn listed(local: &Local, only: Option<&IntegrationID>) -> Vec<IntegrationInfo> {
    sorted(local.integrations().as_deref().map_or_else(Vec::new, <[_]>::to_vec))
        .into_iter()
        .filter(|integration| match only {
            Some(id) => integration.id == *id,
            None => !is_mcp(integration),
        })
        .collect()
}

fn open_list(flow: Flow, only: Option<IntegrationID>) {
    let local = flow.local.clone();
    // Refresh the catalog in case it predates the requested integration.
    if local.integrations().is_none() || only.as_ref().is_some_and(|id| flow.latest(id).is_none()) {
        local.load_integrations();
    }
    local.dialogs.replace(move |cx| build_list(cx, flow.clone(), only.clone()), None, DialogOptions::default());
}

fn build_list(cx: &Rc<DialogCx>, flow: Flow, only: Option<IntegrationID>) -> View {
    let theme = cx.theme.clone();
    let options: select::Options<IntegrationID> = {
        let only = only.clone();
        Rc::new(bind!(flow.local, |local, _| list_options(&local, only.as_ref(), &theme)))
    };
    let mut props = SelectProps::dynamic("Connect an integration", options.clone());
    let message = |text: &'static str| -> Rc<dyn Fn() -> AnyWidget> {
        let app = cx.app.clone();
        let muted = cx.theme.text.muted;
        Rc::new(move || {
            View::new(&app)
                .padding_edge(Edge::Left, DIALOG_LIST_INSET)
                .padding_edge(Edge::Right, DIALOG_LIST_INSET)
                .child(&Text::new(&app, text).fg(muted))
                .as_any()
        })
    };
    props.empty_view = Some(message("No integrations available"));
    props.no_match_view = Some(message("No integrations found"));
    props.on_select = Some({
        let flow = flow.clone();
        Rc::new(move |option: &SelectOption<IntegrationID>| {
            if let Some(integration) = flow.latest(&option.value) {
                pick(&flow, integration);
            }
        })
    });
    let (view, handle) = select::select(cx, props);
    let closed = Rc::new(Cell::new(false));
    {
        let closed = closed.clone();
        cx.on_close(Disposer::new(move || closed.set(true)));
    }
    // An auto-connect goes on once, as soon as the integration is in the catalog.
    let auto = Rc::new({
        let flow = flow.clone();
        let started = Cell::new(false);
        move || {
            let Some(only) = &only else { return };
            if started.get() || closed.get() {
                return;
            }
            let Some(integration) = flow.latest(only) else { return };
            started.set(true);
            let flow = flow.clone();
            let closed = closed.clone();
            flow.local.app.clone().defer(move |_| {
                if !closed.get() {
                    pick(&flow, integration);
                }
            });
        }
    });
    auto();
    cx.on_close(flow.local.subscribe(move || {
        handle.set_options(options(&handle.filter()));
        auto();
    }));
    view
}

fn list_options(
    local: &Local,
    only: Option<&IntegrationID>,
    theme: &opencode_tui_ui::theme::Theme,
) -> Vec<SelectOption<IntegrationID>> {
    let success = theme.text.feedback.success.base;
    let warning = theme.text.feedback.warning.base;
    let list = local.integrations();
    listed(local, only)
        .into_iter()
        .map(|integration| {
            let members = members(&integration, list.as_deref().unwrap_or_default());
            let choices = connect_choices(&members);
            let connections: Vec<ConnectionInfo> =
                members.iter().flat_map(|member| member.connections.clone()).collect();
            // The integration's own status covers a sign-in nobody has made yet, which has no connection to carry one.
            let status = members.iter().any(|member| {
                member.connections.first().is_some_and(signed_out)
                    || member.experimental.as_ref().is_some_and(|experimental| experimental.status.is_some())
            });
            // Matches the ID too, so "google" finds the Google integration that shows as "Gemini API key", and what
            // is listed under the row, so "claude" finds Anthropic.
            let search = std::iter::once(integration.id.0.as_str())
                .chain(members.iter().skip(1).flat_map(|member| [member.id.0.as_str(), member.name.as_str()]))
                .chain(members.iter().flat_map(|member| {
                    SEARCH_TERMS
                        .iter()
                        .find(|(id, _)| *id == member.id.0.as_str())
                        .map_or(&[][..], |(_, terms)| *terms)
                        .iter()
                        .copied()
                }))
                .collect::<Vec<_>>()
                .join(" ");
            let mut option = SelectOption::new(integration.name.clone(), integration.id.clone())
                .category(if PRIORITY.contains(&integration.id.0.as_str()) { "Popular" } else { "Services" })
                .search_text(search);
            if choices.is_empty() {
                option.description = Some("Environment only".into());
            }
            let summary = summary(&connections);
            if status {
                option.footer = Some(SIGN_IN.into());
                option.footer_color = Some(warning);
            } else if !summary.is_empty() {
                option.footer = Some(summary);
            }
            option.disabled = choices.is_empty() && all_credentials(&members).is_empty();
            if !connections.is_empty() && !status {
                option.gutter = Some(Rc::new(move |app: &App, _| Text::new(app, "✓").fg(success).as_any()) as Gutter);
            }
            option
        })
        .collect()
}

fn pick(flow: &Flow, integration: IntegrationInfo) {
    let members = members(&integration, flow.local.integrations().as_deref().unwrap_or_default());
    let choices = connect_choices(&members);
    if !all_credentials(&members).is_empty() {
        manage(flow, members, choices);
        return;
    }
    select_method(flow, integration, choices);
}

#[derive(Clone, Debug, PartialEq)]
enum Account {
    Add,
    Credential(CredentialID),
}

struct Manage {
    flow: Flow,
    members: Vec<IntegrationInfo>,
    choices: Vec<Choice>,
    deleting: RefCell<Option<CredentialID>>,
    select: RefCell<Option<select::Select<Account>>>,
    built: (bool, Vec<CredentialID>),
    reopened: Cell<bool>,
    theme: opencode_tui_ui::theme::Theme,
}

fn manage(flow: &Flow, members: Vec<IntegrationInfo>, choices: Vec<Choice>) {
    let focus = adding(&flow.latest_all(&members), &choices).then_some(Account::Add);
    open_manage(flow.clone(), members, choices, focus, String::new());
}

/// The identity a sign-in belongs to, shared by every provider and MCP server that uses it.
fn identity(connection: &ConnectionCredentialInfo) -> Option<&str> {
    connection.experimental.as_ref()?.identity.as_deref()
}

/// Whether "Add account" shows: an identity has one sign-in, which another account would only repeat.
fn adding(members: &[IntegrationInfo], choices: &[Choice]) -> bool {
    !choices.is_empty() && all_credentials(members).iter().all(|connection| identity(connection).is_none())
}

fn open_manage(
    flow: Flow,
    members: Vec<IntegrationInfo>,
    choices: Vec<Choice>,
    focus: Option<Account>,
    filter: String,
) {
    let dialogs = flow.local.dialogs.clone();
    dialogs.replace(
        move |cx| build_manage(cx, flow.clone(), members.clone(), choices.clone(), focus.clone(), &filter),
        None,
        DialogOptions::default(),
    );
}

fn build_manage(
    cx: &Rc<DialogCx>,
    flow: Flow,
    members: Vec<IntegrationInfo>,
    choices: Vec<Choice>,
    focus: Option<Account>,
    filter: &str,
) -> View {
    let current = flow.latest_all(&members);
    let active = active_accounts(&current);
    let selected = focus.clone().or_else(|| {
        if adding(&current, &choices) {
            Some(Account::Add)
        } else {
            sorted_credentials(&current).first().map(|item| Account::Credential(item.id.clone()))
        }
    });
    let state = Rc::new(Manage {
        flow,
        members,
        choices,
        deleting: RefCell::new(None),
        select: RefCell::new(None),
        built: (selected == Some(Account::Add), active.clone()),
        reopened: Cell::new(false),
        theme: cx.theme.clone(),
    });
    *state.deleting.borrow_mut() = cx.keep(bind!(state, |state| state.deleting.borrow().clone())).flatten();
    let options: select::Options<Account> = {
        let theme = cx.theme.clone();
        Rc::new(bind!(state, |state, _| state.options(&theme)))
    };
    let mut props = SelectProps::dynamic(state.members[0].name.clone(), options);
    props.focus_current = focus.is_some();
    props.focus_target = focus;
    props.preserve_selection = true;
    props.on_move = Some(Rc::new(bind!(state, |state, option: &SelectOption<Account>| {
        let had = state.deleting.borrow_mut().take().is_some();
        if (option.value == Account::Add) != state.built.0 {
            state.reopen(Some(option.value.clone()));
            return;
        }
        if had {
            state.refresh();
        }
    })));
    props.on_select = Some(Rc::new(bind!(state, |state, option: &SelectOption<Account>| state.choose(&option.value))));
    let account_only: select::ActionDisabled<Account> =
        Rc::new(|option| option.is_none_or(|option| option.value == Account::Add));
    // An identity's label belongs to everything that uses the identity.
    let shared: select::ActionDisabled<Account> = {
        let state = Rc::downgrade(&state);
        Rc::new(move |option| {
            let Some(Account::Credential(id)) = option.map(|option| &option.value) else { return false };
            let current = state.upgrade().map(|state| state.current());
            current.is_some_and(|current| {
                all_credentials(&current).iter().any(|item| item.id == *id && identity(item).is_some())
            })
        })
    };
    let hidden = state.built.0;
    props.actions = vec![
        SelectAction {
            hidden,
            hidden_when: Some(shared),
            disabled: Some(account_only.clone()),
            ..SelectAction::new(
                "dialog.integration.rename",
                "rename",
                bind!(state, |state, option| if let Account::Credential(id) = &option.value {
                    state.rename(id);
                }),
            )
        },
        SelectAction {
            hidden,
            disabled: Some(account_only),
            ..SelectAction::new(
                "dialog.integration.delete",
                "remove account",
                bind!(state, |state, option| if let Account::Credential(id) = &option.value {
                    state.remove(id);
                }),
            )
        },
    ];
    let (view, handle) = select::select(cx, props);
    if !filter.is_empty() && !cx.rebuilt() {
        handle.set_filter(filter);
    }
    *state.select.borrow_mut() = Some(handle);
    cx.on_close(state.flow.local.subscribe(bind!(state, |state| {
        if active_accounts(&state.current()) != state.built.1 {
            let focus = state.selected();
            state.reopen(focus);
            return;
        }
        state.refresh();
    })));
    let owner = state.clone();
    cx.on_close(Disposer::new(move || drop(owner)));
    view
}

fn sorted_credentials(members: &[IntegrationInfo]) -> Vec<ConnectionCredentialInfo> {
    let mut list = all_credentials(members);
    list.sort_by(|a, b| locale_compare(&a.label, &b.label).then_with(|| a.id.0.cmp(&b.id.0)));
    list
}

impl Manage {
    fn current(&self) -> Vec<IntegrationInfo> {
        self.flow.latest_all(&self.members)
    }

    fn selected(&self) -> Option<Account> {
        let select = self.select.borrow().clone();
        select.and_then(|select| select.selected()).map(|option| option.value)
    }

    /// An MCP server reports a refused sign-in on itself, not on the account it used, which is the active one.
    fn refused(&self, active: &[CredentialID], id: &CredentialID) -> bool {
        active.contains(id) && self.flow.local.mcp_needs_auth(&self.members[0].id)
    }

    fn options(&self, theme: &opencode_tui_ui::theme::Theme) -> Vec<SelectOption<Account>> {
        let delete_key = self.flow.local.dialogs.keymap().shortcut("dialog.integration.delete").unwrap_or_default();
        let deleting = self.deleting.borrow().clone();
        let current = self.current();
        let active = active_accounts(&current);
        let add = adding(&current, &self.choices).then(|| SelectOption::new("Add account", Account::Add));
        add.into_iter()
            .chain(sorted_credentials(&current).into_iter().map(|connection| {
                let confirming = deleting.as_ref() == Some(&connection.id);
                let title = match (confirming, identity(&connection)) {
                    (false, _) => connection.label.clone(),
                    (true, Some(identity)) => format!("Press {delete_key} again to sign out of {identity}"),
                    (true, None) => format!("Press {delete_key} again to confirm"),
                };
                let mut option =
                    SelectOption::new(title, Account::Credential(connection.id.clone())).category("Connected accounts");
                option.current = active.contains(&connection.id);
                if connection.status.is_some() || self.refused(&active, &connection.id) {
                    option.footer = Some(SIGN_IN.into());
                    option.footer_color = Some(theme.text.feedback.warning.base);
                }
                if confirming {
                    option.bg = Some(theme.background.action.destructive.focused);
                    option.fg = Some(theme.text.action.destructive.focused);
                }
                option
            }))
            .collect()
    }

    fn refresh(&self) {
        let select = self.select.borrow().clone();
        if let Some(select) = select {
            select.set_options(self.options(&self.theme));
            select.refresh_footer();
        }
    }

    fn reopen(self: &Rc<Self>, focus: Option<Account>) {
        if self.reopened.replace(true) {
            return;
        }
        let filter = self.select.borrow().as_ref().map(|select| select.filter()).unwrap_or_default();
        let flow = self.flow.clone();
        let members = self.members.clone();
        let choices = self.choices.clone();
        self.flow.local.app.defer(move |_| {
            open_manage(flow, members, choices, focus, filter);
        });
    }

    fn choose(&self, account: &Account) {
        let current = self.current();
        let Account::Credential(id) = account else {
            select_method(&self.flow, self.members[0].clone(), self.choices.clone());
            return;
        };
        let owned = current
            .iter()
            .find_map(|member| credentials(member).into_iter().find(|item| item.id == *id).map(|item| (member, item)));
        let Some((member, connection)) = owned else { return };
        if let Some(status) = &connection.status {
            if let Some(url) = &status.url
                && member.id.0 != CLAUDE_AGENT
            {
                if !self.flow.open(url) {
                    self.flow.local.toasts.error("Could not open the browser");
                }
                return;
            }
            let choices = self.choices.iter().filter(|choice| choice.integration.id == member.id).cloned().collect();
            select_method(&self.flow, self.members[0].clone(), choices);
            return;
        }
        let active = active_accounts(&current);
        if self.refused(&active, id) {
            let done = self.flow.on_connected.clone();
            let id = id.clone();
            let flow = Flow {
                local: self.flow.local.clone(),
                on_connected: Some(Rc::new(move |local, integration| {
                    // Signing in again replaces this account, which stays until the new sign-in is stored.
                    let client = local.client.clone();
                    let input = CredentialRemoveInput { credential_id: id.clone() };
                    local.app.spawn(
                        async move { client.credential_remove(&input).await },
                        bind!(local, |local, _, result| {
                            match result {
                                Ok(()) => local.load_integrations(),
                                Err(error) => local.toasts.error(error.tui_message()),
                            }
                        }),
                    );
                    match &done {
                        Some(done) => done(local, integration),
                        None => local.dialogs.clear(),
                    }
                })),
                // A shared identity names its account after whoever signs in.
                label: identity(&connection).is_none().then(|| connection.label.clone()),
            };
            select_method(&flow, self.members[0].clone(), self.choices.clone());
            return;
        }
        if active.contains(id) {
            return;
        }
        let client = self.flow.local.client.clone();
        let input = CredentialActivateInput { credential_id: id.clone() };
        self.flow.spawn(
            async move { client.credential_activate(&input).await },
            bind!(self.flow.local, |local, result| {
                match result {
                    // The active account comes first; the marker follows the reloaded list.
                    Ok(()) => local.load_integrations(),
                    Err(error) => local.toasts.error(error.tui_message()),
                }
            }),
        );
    }

    fn rename(&self, id: &CredentialID) {
        let label = all_credentials(&self.current()).into_iter().find(|item| item.id == *id).map(|item| item.label);
        let flow = self.flow.clone();
        let members = self.members.clone();
        let choices = self.choices.clone();
        let id = id.clone();
        self.flow.local.dialogs.replace(
            move |cx| {
                let (flow, members, choices, id) = (flow.clone(), members.clone(), choices.clone(), id.clone());
                let on_confirm = Rc::new(move |value: &str| {
                    let label = value.trim().to_owned();
                    if label.is_empty() {
                        return;
                    }
                    let client = flow.local.client.clone();
                    let input = CredentialUpdateInput { credential_id: id.clone(), label };
                    let (flow, members, choices) = (flow.clone(), members.clone(), choices.clone());
                    flow.clone().spawn(
                        async move { client.credential_update(&input).await },
                        move |result| match result {
                            Ok(()) => {
                                // The renamed label shows once the catalog is read again.
                                flow.local.load_integrations();
                                manage(&flow, members, choices);
                            }
                            Err(error) => flow.local.toasts.error(error.tui_message()),
                        },
                    );
                });
                prompt(
                    cx,
                    PromptProps {
                        title: "Rename account".into(),
                        placeholder: Some("Account name".into()),
                        value: label.clone(),
                        on_confirm: Some(on_confirm),
                        ..PromptProps::default()
                    },
                )
                .0
            },
            None,
            DialogOptions::default(),
        );
    }

    fn remove(self: &Rc<Self>, id: &CredentialID) {
        if self.deleting.borrow().as_ref() != Some(id) {
            *self.deleting.borrow_mut() = Some(id.clone());
            self.refresh();
            return;
        }
        let list = all_credentials(&self.current());
        let last = list.len() == 1;
        let done = match list.iter().find(|item| item.id == *id).and_then(identity) {
            Some(identity) => format!("Signed out of {identity} everywhere"),
            None => format!("Disconnected {}", self.members[0].name),
        };
        let client = self.flow.local.client.clone();
        let input = CredentialRemoveInput { credential_id: id.clone() };
        let local = Rc::downgrade(&self.flow.local);
        let state: Weak<Manage> = Rc::downgrade(self);
        self.flow.spawn(
            async move { client.credential_remove(&input).await },
            bind!(local, |local, result| {
                if let Some(state) = state.upgrade()
                    && state.deleting.borrow_mut().take().is_some()
                {
                    state.refresh();
                }
                match result {
                    Ok(()) => {
                        local.load_integrations();
                        if !last {
                            return;
                        }
                        local.toasts.show(ToastOptions::new(Variant::Success, done));
                        local.dialogs.clear();
                    }
                    Err(error) => local.toasts.error(error.tui_message()),
                }
            }),
        );
    }
}

/// `selectMethod`: the only method at once, else a picker.
fn select_method(flow: &Flow, integration: IntegrationInfo, choices: Vec<Choice>) {
    if choices.len() == 1 {
        open_method(flow, choices[0].integration.clone(), choices[0].method.clone());
        return;
    }
    let flow = flow.clone();
    let dialogs = flow.local.dialogs.clone();
    dialogs.replace(
        move |cx| {
            let options = choices
                .iter()
                .enumerate()
                .map(|(index, choice)| {
                    let mut option = SelectOption::new(choice.method.label(), index);
                    if choice.integration.id.0 == "opencode" && matches!(choice.method, Method::Oauth(_)) {
                        option.footer = Some("Recommended".into());
                    }
                    option
                })
                .collect();
            let mut props = SelectProps::new(format!("Connect {}", integration.name), options);
            props.render_filter = false;
            let (flow, choices) = (flow.clone(), choices.clone());
            props.on_select = Some(Rc::new(move |option: &SelectOption<usize>| {
                let choice = &choices[option.value];
                open_method(&flow, choice.integration.clone(), choice.method.clone());
            }));
            select::select(cx, props).0
        },
        None,
        DialogOptions::default(),
    );
}

fn open_method(flow: &Flow, integration: IntegrationInfo, method: Method) {
    match method {
        Method::Key(method) => {
            let title = method.label.clone().unwrap_or_else(|| format!("Connect {}", integration.name));
            let flow = flow.clone();
            with_form(&flow.clone(), title.clone(), method.form, move |answer| {
                key_prompt(&flow, integration, title, answer);
            });
        }
        Method::Command(method) => command_starting(flow, integration, method),
        Method::External(method) => {
            if integration.id.0 == CLAUDE_AGENT {
                claude_setup(flow, integration, method);
                return;
            }
            let flow = flow.clone();
            with_form(&flow.clone(), method.label.clone(), method.form.clone(), move |answer| {
                external_starting(&flow, integration, method, answer)
            });
        }
        Method::Oauth(method) => {
            let flow = flow.clone();
            with_form(&flow.clone(), method.label.clone(), method.form.clone(), move |answer| {
                oauth_starting(&flow, integration, method, answer)
            });
        }
    }
}

/// Asks the method's form first, if it has one; a cancelled form ends the connect.
fn with_form(
    flow: &Flow,
    title: String,
    fields: Option<Vec<opencode_api::generated::FormField>>,
    then: impl FnOnce(Option<FormAnswer>) + 'static,
) {
    match fields {
        None => then(None),
        Some(fields) => form::answer(&flow.local, title, fields, move |answer| {
            if let Some(answer) = answer {
                then(Some(answer));
            }
        }),
    }
}

fn key_prompt(flow: &Flow, integration: IntegrationInfo, title: String, answer: Option<FormAnswer>) {
    let flow = flow.clone();
    let dialogs = flow.local.dialogs.clone();
    dialogs.replace(
        move |cx| {
            let (slot, set_error) = error_slot(cx, false);
            let description = if integration.id.0 == "opencode" {
                let opener = flow.clone();
                let link = link_row(
                    cx,
                    OPENCODE_CONSOLE_URL,
                    OPENCODE_CONSOLE_URL,
                    Some(Rc::new(move || {
                        opener.open(OPENCODE_CONSOLE_URL);
                    })),
                );
                let hint = View::new(&cx.app)
                    .row()
                    .flex_wrap(Wrap::Wrap)
                    .child(&Text::new(&cx.app, "Create a key at ").fg(cx.theme.text.muted))
                    .child(&link);
                View::new(&cx.app).gap(1).child(&hint).child(&slot)
            } else {
                slot
            };
            let (flow, integration, answer) = (flow.clone(), integration.clone(), answer.clone());
            let on_confirm = Rc::new(move |key: &str| {
                if key.is_empty() {
                    return;
                }
                let client = flow.local.client.clone();
                let input = IntegrationConnectKeyInput {
                    integration_id: integration.id.clone(),
                    location: flow.location(),
                    key: key.to_owned(),
                    answer: answer.clone(),
                    label: None,
                };
                let (flow, integration, set_error) = (flow.clone(), integration.clone(), set_error.clone());
                flow.clone().spawn(async move { client.integration_connect_key(&input).await }, move |result| {
                    match result {
                        Ok(()) => connected(&flow, &integration),
                        Err(error) => set_error(error.tui_message()),
                    }
                });
            });
            prompt(
                cx,
                PromptProps {
                    title: title.clone(),
                    placeholder: Some("API key".into()),
                    description: Some(Rc::new(move |_| description.as_any())),
                    on_confirm: Some(on_confirm),
                    ..PromptProps::default()
                },
            )
            .0
        },
        None,
        DialogOptions::default(),
    );
}

/// Error message and its setter. A boxed line reserves spacing even when empty.
fn error_slot(cx: &Rc<DialogCx>, boxed: bool) -> (View, Rc<dyn Fn(String)>) {
    let line = Text::new(&cx.app, "").fg(cx.theme.text.feedback.error.base).visible(false);
    let slot = View::new(&cx.app).gap(1).child(&line);
    if !boxed {
        slot.visible(false);
    }
    let shown = slot.clone();
    let app = cx.app.clone();
    let kept = line.clone();
    let message = cx.keep(move || kept.is_visible().then(|| kept.text())).flatten();
    let set: Rc<dyn Fn(String)> = Rc::new(move |message: String| {
        line.set_text(message);
        line.visible(true);
        shown.visible(true);
        app.request_redraw();
    });
    if let Some(message) = message {
        set(message);
    }
    (slot, set)
}

fn external_starting(
    flow: &Flow,
    integration: IntegrationInfo,
    method: IntegrationExternalMethod,
    answer: Option<FormAnswer>,
) {
    let title = method.label.clone();
    flow.local.dialogs.replace(
        move |cx| oauth_view(cx, &title, None, "Connecting…", None),
        None,
        DialogOptions::default(),
    );
    let client = flow.local.client.clone();
    let input = IntegrationConnectExternalInput {
        integration_id: integration.id.clone(),
        location: flow.location(),
        method_id: method.id,
        answer,
        label: None,
    };
    let flow = flow.clone();
    flow.clone().spawn(async move { client.integration_connect_external(&input).await }, move |result| match result {
        Ok(()) => connected(&flow, &integration),
        Err(error) => flow.fail(error.tui_message()),
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClaudePhase {
    Idle,
    Starting,
    Checking,
    Confirming,
    Timeout,
}

struct ClaudeUi {
    cx: Weak<DialogCx>,
    error: Text,
    spinner: View,
    footer: View,
    footer_state: Cell<Option<(bool, bool)>>,
    spinning: Cell<bool>,
}

/// `ClaudeAgentSetup`: shows the sign-in command before connecting, then waits for the server's check of `claude`.
struct ClaudeSetup {
    flow: Flow,
    integration: IntegrationInfo,
    method: IntegrationExternalMethod,
    phase: Cell<ClaudePhase>,
    error: RefCell<Option<String>>,
    replaced: RefCell<Vec<CredentialID>>,
    attempt: Cell<u64>,
    disposed: Cell<bool>,
    timer: Cell<Option<TimerId>>,
    ui: RefCell<Option<ClaudeUi>>,
}

fn claude_setup(flow: &Flow, integration: IntegrationInfo, method: IntegrationExternalMethod) {
    let state = Rc::new(ClaudeSetup {
        flow: flow.clone(),
        integration,
        method,
        phase: Cell::new(ClaudePhase::Idle),
        error: RefCell::new(None),
        replaced: RefCell::new(Vec::new()),
        attempt: Cell::new(0),
        disposed: Cell::new(false),
        timer: Cell::new(None),
        ui: RefCell::new(None),
    });
    flow.local.dialogs.replace(move |cx| state.build(cx), None, DialogOptions::default());
}

impl ClaudeSetup {
    fn current(&self) -> IntegrationInfo {
        self.flow.latest(&self.integration.id).unwrap_or_else(|| self.integration.clone())
    }

    fn credentials(&self) -> Vec<ConnectionCredentialInfo> {
        credentials(&self.current())
    }

    // The server lists the active account first, and its status carries the latest check of `claude`.
    fn active(&self) -> Option<ConnectionCredentialInfo> {
        self.credentials().into_iter().next()
    }

    fn problem(&self) -> Option<ConnectionStatus> {
        self.active().and_then(|account| account.status)
    }

    fn has_models(&self) -> bool {
        self.flow.local.models(|models| {
            models.iter().any(|model| {
                model.provider_id.0 == self.integration.id.0 && !matches!(model.status, ModelInfoStatus::Deprecated)
            })
        })
    }

    fn checking(&self) -> bool {
        matches!(self.phase.get(), ClaudePhase::Starting | ClaudePhase::Checking | ClaudePhase::Confirming)
    }

    fn again(&self) -> bool {
        !self.credentials().is_empty() || self.phase.get() == ClaudePhase::Timeout || self.error.borrow().is_some()
    }

    fn message(&self) -> Option<String> {
        if self.checking() {
            return None;
        }
        if let Some(error) = self.error.borrow().as_ref().filter(|error| !error.is_empty()) {
            return Some(error.clone());
        }
        if let Some(problem) = self.problem() {
            return Some(problem.message);
        }
        if self.phase.get() == ClaudePhase::Timeout {
            return Some(
                "Couldn't confirm that Claude Code is ready. Make sure it's installed and signed in, then check again."
                    .into(),
            );
        }
        None
    }

    fn copy(&self) {
        copy_text(&self.flow.local, CLAUDE_LOGIN_COMMAND, "Failed to copy to clipboard");
    }

    fn set_phase(self: &Rc<Self>, next: ClaudePhase) {
        if self.phase.get() == next {
            return;
        }
        if let Some(timer) = self.timer.take() {
            self.flow.local.app.cancel_timer(timer);
        }
        self.phase.set(next);
        if next == ClaudePhase::Checking && !self.disposed.get() {
            let id = self.attempt.get();
            self.timer.set(Some(self.flow.local.app.set_timeout(
                CLAUDE_CHECK_TIMEOUT,
                bind!(self, |me, _| {
                    me.timer.set(None);
                    if me.disposed.get() || me.attempt.get() != id || me.phase.get() != ClaudePhase::Checking {
                        return;
                    }
                    me.set_phase(ClaudePhase::Timeout);
                    me.evaluate();
                    me.render();
                }),
            )));
        }
    }

    // Connecting again is what makes the server check `claude` again.
    fn check(self: &Rc<Self>) {
        if self.checking() || self.disposed.get() {
            return;
        }
        let id = self.attempt.get() + 1;
        self.attempt.set(id);
        let previous = self.credentials();
        let label = previous.first().map(|connection| connection.label.clone());
        let remove: Vec<CredentialID> = previous.into_iter().map(|connection| connection.id).collect();
        *self.error.borrow_mut() = None;
        *self.replaced.borrow_mut() = remove.clone();
        self.set_phase(ClaudePhase::Starting);
        self.render();
        let client = self.flow.local.client.clone();
        let input = IntegrationConnectExternalInput {
            integration_id: self.integration.id.clone(),
            location: self.flow.location(),
            method_id: self.method.id.clone(),
            answer: None,
            // Preserve the replaced credential's label instead of naming the new one "Claude Agent 2".
            label,
        };
        let reload = sync_catalog(&self.flow.local);
        self.flow.local.app.spawn(
            async move {
                client.integration_connect_external(&input).await.map_err(|error| error.tui_message())?;
                // Each connect stores a new active credential, so drop the ones it replaces after saving it.
                futures_util::future::join_all(remove.into_iter().map(|credential_id| {
                    let client = client.clone();
                    async move {
                        let _ = client.credential_remove(&CredentialRemoveInput { credential_id }).await;
                    }
                }))
                .await;
                reload.await.map_err(|error| error.tui_message())
            },
            bind!(self, |me, _, result| {
                if me.disposed.get() || me.attempt.get() != id {
                    return;
                }
                match result {
                    Ok(()) => {
                        me.set_phase(ClaudePhase::Checking);
                        me.evaluate();
                    }
                    Err(message) => {
                        *me.error.borrow_mut() = Some(message);
                        me.set_phase(ClaudePhase::Idle);
                    }
                }
                me.render();
            }),
        );
    }

    // A check that outlives the timeout can still finish, so a late result replaces the timeout message.
    fn evaluate(self: &Rc<Self>) {
        if self.disposed.get() {
            return;
        }
        let state = self.phase.get();
        if !matches!(state, ClaudePhase::Checking | ClaudePhase::Timeout | ClaudePhase::Confirming) {
            return;
        }
        let Some(account) = self.active() else { return };
        if self.replaced.borrow().contains(&account.id) {
            return;
        }
        if account.status.is_some() {
            self.set_phase(ClaudePhase::Idle);
            return;
        }
        if state == ClaudePhase::Confirming || !self.has_models() {
            return;
        }
        let id = self.attempt.get();
        self.set_phase(ClaudePhase::Confirming);
        // Re-read the integration before treating models as a working login, since a status problem
        // arrives on a separate event from the model catalog.
        let reload = sync_catalog(&self.flow.local);
        self.flow.local.app.spawn(
            reload,
            bind!(self, |me, _, result| {
                if me.disposed.get() || me.attempt.get() != id || me.phase.get() != ClaudePhase::Confirming {
                    return;
                }
                match result {
                    Ok(()) => {
                        if me.problem().is_some() {
                            me.set_phase(ClaudePhase::Idle);
                        } else if !me.has_models() {
                            me.set_phase(ClaudePhase::Checking);
                        } else {
                            me.set_phase(ClaudePhase::Idle);
                            notify_connected(&me.flow, &me.integration);
                        }
                    }
                    Err(error) => {
                        *me.error.borrow_mut() = Some(error.tui_message());
                        me.set_phase(ClaudePhase::Idle);
                    }
                }
                me.render();
            }),
        );
    }

    fn build(self: &Rc<Self>, cx: &Rc<DialogCx>) -> View {
        cx.dialogs.set_fit(true);
        let app = &cx.app;
        let theme = &cx.theme;
        let head = header(cx, HeaderProps::new(format!("Connect {}", self.integration.name)));
        let intro =
            Text::new(app, "Use your Claude plan or another Claude Code login. Install Claude Code and sign in first.")
                .fg(theme.text.muted)
                .wrap(WrapMode::Word);
        let error = Text::new(app, "").fg(theme.text.feedback.error.base).wrap(WrapMode::Word).visible(false);
        let command_box = View::new(app)
            .bg(theme.background.raised.high)
            .padding_x(2)
            .padding_y(1)
            .mouse_pointer(MousePointer::POINTER)
            .child(&Text::new(app, CLAUDE_LOGIN_COMMAND).fg(theme.text.base));
        command_box.on_mouse(bind!(self, |me, _, event| {
            if matches!(event.kind, MouseEventKind::Up(_)) {
                me.copy();
            }
        }));
        let command = View::new(app).child(&Text::new(app, "Sign-in command").fg(theme.text.muted)).child(&command_box);
        let spinner = View::new(app).visible(false);
        let body = View::new(app).gap(1).child(&intro).child(&error).child(&command).child(&spinner);
        let footer_slot = View::new(app);
        *self.ui.borrow_mut() = Some(ClaudeUi {
            cx: Rc::downgrade(cx),
            error,
            spinner,
            footer: footer_slot.clone(),
            footer_state: Cell::new(None),
            spinning: Cell::new(false),
        });
        let submit = |title: &str, when: Condition| {
            KeymapLayer::new(vec![
                TuiCommand::inline("return", bind!(self, |me, _, _| me.check())).title(title).group("Dialog"),
            ])
            .enabled(when)
        };
        cx.layer(submit("Connect Claude Agent", Condition::when(bind!(self, |me| !me.again()))));
        cx.layer(submit("Check Claude Code again", Condition::when(bind!(self, |me| me.again()))));
        cx.layer(KeymapLayer::new(vec![
            TuiCommand::inline("c", bind!(self, |me, _, _| me.copy())).title("Copy sign-in command").group("Dialog"),
        ]));
        cx.on_close(self.flow.local.subscribe(bind!(self, |me| {
            me.evaluate();
            me.render();
        })));
        let closing = self.clone();
        cx.on_dismiss(move || closing.close());
        self.render();
        layout_view(cx, &head, &body, Some(&footer_slot), DIALOG_INSET, 1)
    }

    fn render(self: &Rc<Self>) {
        if self.disposed.get() {
            return;
        }
        let ui = self.ui.borrow();
        let Some(ui) = ui.as_ref() else { return };
        let Some(cx) = ui.cx.upgrade() else { return };
        match self.message().filter(|message| !message.is_empty()) {
            Some(message) => {
                ui.error.set_text(message);
                ui.error.visible(true);
            }
            None => {
                ui.error.visible(false);
            }
        }
        let checking = self.checking();
        if ui.spinning.replace(checking) != checking {
            ui.spinner.clear();
            if checking {
                ui.spinner.add(&Spinner::new(&cx.app).color(cx.theme.text.muted).label("Checking Claude Code…"));
            }
            ui.spinner.visible(checking);
        }
        let again = self.again();
        if ui.footer_state.replace(Some((again, checking))) != Some((again, checking)) {
            let primary = vec![
                FooterAction::new("copy command").key("c").on_trigger(bind!(self, |me| me.copy())),
                FooterAction::new(if again { "check again" } else { "connect" })
                    .key("enter")
                    .disabled(checking)
                    .on_trigger(bind!(self, |me| me.check())),
            ];
            ui.footer.clear();
            ui.footer.add(&footer(&cx, FooterProps { primary, ..FooterProps::default() }));
        }
        cx.app.request_redraw();
    }

    fn close(&self) {
        if let Some(timer) = self.timer.take() {
            self.flow.local.app.cancel_timer(timer);
        }
        self.disposed.set(true);
        self.attempt.set(self.attempt.get() + 1);
        self.ui.borrow_mut().take();
    }
}

fn oauth_starting(
    flow: &Flow,
    integration: IntegrationInfo,
    method: IntegrationOAuthMethod,
    mut answer: Option<FormAnswer>,
) {
    if integration.id.0 == "opencode"
        && method.id.0 == "device"
        && method
            .form
            .as_deref()
            .is_some_and(|fields| fields.iter().any(|field| crate::routes::session::form::key(field) == "client_id"))
    {
        answer.get_or_insert_default().insert("client_id".to_owned(), FormValue::String("opencode-tui".to_owned()));
    }
    let title = method.label.clone();
    let (closed, handed_off) = flow
        .starting(DialogOptions::default(), move |cx| oauth_view(cx, &title, None, "Starting authorization…", None));
    let client = flow.local.client.clone();
    let input = IntegrationOauthConnectInput {
        integration_id: integration.id.clone(),
        location: flow.location(),
        method_id: method.id.clone(),
        answer,
        label: flow.label.clone(),
    };
    let flow = flow.clone();
    flow.clone().spawn(async move { client.integration_oauth_connect(&input).await }, move |result| {
        let attempt = match result {
            Ok(output) => output.data,
            Err(_) if closed.get() => return,
            Err(error) => return flow.fail(error.tui_message()),
        };
        let oauth = Rc::new(Oauth {
            flow: flow.clone(),
            integration,
            title: method.label,
            attempt,
            settled: Cell::new(false),
            timer: Cell::new(None),
        });
        // Closed while starting: the attempt is not wanted.
        if closed.get() {
            oauth.cancel();
            return;
        }
        handed_off.set(true);
        match oauth.attempt.mode {
            IntegrationAttemptMode::Code => oauth.code(),
            _ => oauth.auto(),
        }
    });
}

struct Oauth {
    flow: Flow,
    integration: IntegrationInfo,
    title: String,
    attempt: IntegrationAttempt,
    settled: Cell<bool>,
    timer: Cell<Option<TimerId>>,
}

/// Whether a status check failed only because the integration is not loaded: an attempt outlives its integration's
/// registration, which is missing while plugins load or reload. Nothing waits past the attempt's expiry.
fn unloaded(error: &Error, time: &IntegrationAttemptTime) -> bool {
    error.declared().is_some_and(|error| error.is::<IntegrationNotFoundError>())
        && (opencode_util::time::now_ms() as f64) < time.expires
}

/// A pending device flow keeps polling; an unrecognized status expires it.
pub(super) fn oauth_complete(status: IntegrationAttemptStatus) -> Result<bool, String> {
    match status {
        IntegrationAttemptStatus::Pending(_) => Ok(false),
        IntegrationAttemptStatus::Complete(_) => Ok(true),
        IntegrationAttemptStatus::Failed(failed) => Err(failed.message),
        _ => Err("Authorization expired".into()),
    }
}

pub(super) fn copy_oauth(local: &Local, attempt: &IntegrationAttempt, failure: &str) {
    let value = oauth_code(&attempt.instructions).unwrap_or_else(|| attempt.url.clone());
    copy_text(local, &value, failure);
}

fn copy_text(local: &Local, value: &str, failure: &str) {
    if crate::features::selection::put(&local.app, value) {
        local.toasts.show(ToastOptions::new(Variant::Info, "Copied to clipboard"));
    } else {
        local.toasts.error(failure);
    }
}

impl Oauth {
    fn status_input(&self) -> IntegrationOauthStatusInput {
        IntegrationOauthStatusInput {
            integration_id: self.integration.id.clone(),
            attempt_id: self.attempt.attempt_id.clone(),
            location: self.flow.location(),
        }
    }

    /// `OAuthAuto`: the URL to open, polled until the browser finishes.
    fn auto(self: &Rc<Self>) {
        if self.attempt.paste == Some(true) {
            self.paste();
            self.start();
            return;
        }
        let me = self.clone();
        self.flow.local.dialogs.replace(
            move |cx| {
                cx.dialogs.set_fit(true);
                let open: Rc<dyn Fn()> = Rc::new(bind!(me, |me| me.open()));
                let copy: Rc<dyn Fn()> = Rc::new(bind!(me, |me| me.copy()));
                cx.layer(KeymapLayer::new(vec![
                    TuiCommand::inline("return", {
                        let open = open.clone();
                        move |_, _| open()
                    })
                    .title("Open authorization URL")
                    .group("Dialog"),
                    TuiCommand::inline("c", {
                        let copy = copy.clone();
                        move |_, _| copy()
                    })
                    .title("Copy authorization details")
                    .group("Dialog"),
                ]));
                let closing = me.clone();
                cx.on_dismiss(move || closing.close());
                oauth_view(cx, &me.title, Some(&me.attempt), "Waiting for authorization…", Some((copy, open)))
            },
            None,
            DialogOptions::default(),
        );
        self.start();
    }

    fn start(self: &Rc<Self>) {
        if self.flow.local.auto_open_browser.get() {
            self.open();
        }
        self.poll();
    }

    fn poll(self: &Rc<Self>) {
        let client = self.flow.local.client.clone();
        let input = self.status_input();
        self.flow.local.app.spawn(
            async move { client.integration_oauth_status(&input).await },
            bind!(self, |me, cx, result| {
                if me.settled.get() {
                    return;
                }
                let result = match result {
                    Ok(output) => oauth_complete(output.data),
                    Err(error) if unloaded(&error, &me.attempt.time) => Ok(false),
                    // A failed status check doesn't end the attempt, so closing still cancels it.
                    Err(error) => return me.flow.fail(error.tui_message()),
                };
                if matches!(result, Ok(false)) {
                    me.timer.set(Some(cx.set_timeout(
                        POLL,
                        bind!(me, |me, _| {
                            me.timer.set(None);
                            me.poll();
                        }),
                    )));
                    return;
                }
                me.settled.set(true);
                match result {
                    Ok(_) => connected(&me.flow, &me.integration),
                    Err(error) => me.flow.fail(error),
                }
            }),
        );
    }

    /// Accept the redirect URL from another machine. An empty submission opens the link; polling still detects
    /// completion.
    fn paste(self: &Rc<Self>) {
        let me = self.clone();
        self.flow.local.dialogs.replace(
            move |cx| {
                cx.dialogs.set_fit(true);
                let closing = me.clone();
                cx.on_dismiss(move || closing.close());
                let app = &cx.app;
                let link = link_rows(cx, &me.attempt.url, Some(Rc::new(bind!(me, |me| me.open()))));
                let waiting = Text::new(
                    app,
                    "Waiting for authorization… Press enter to open the link. If the browser can't reach this \
                     machine, paste the URL it was redirected to.",
                )
                .fg(cx.theme.text.muted);
                let error = Text::new(app, "").fg(cx.theme.text.feedback.error.base).visible(false);
                let kept = error.clone();
                if let Some(message) = cx.keep(move || kept.is_visible().then(|| kept.text())).flatten() {
                    error.set_text(message).visible(true);
                }
                let instructions = Text::new(app, me.attempt.instructions.clone()).fg(cx.theme.text.muted);
                let description = View::new(app).gap(1).child(&instructions);
                if let Some(notice) = &me.attempt.notice {
                    description.add(&Text::new(app, notice.clone()).fg(cx.theme.text.muted));
                }
                description.add(&link).add(&waiting).add(&error);
                let on_confirm = Rc::new(bind!(me, |me, value: &str| {
                    if value.trim().is_empty() {
                        me.open();
                        return;
                    }
                    error.visible(false);
                    let client = me.flow.local.client.clone();
                    let input = IntegrationOauthCompleteInput {
                        integration_id: me.integration.id.clone(),
                        attempt_id: me.attempt.attempt_id.clone(),
                        location: me.flow.location(),
                        code: Some(value.to_owned()),
                    };
                    let (error, app) = (error.clone(), me.flow.local.app.clone());
                    me.flow.spawn(async move { client.integration_oauth_complete(&input).await }, move |result| {
                        if let Err(cause) = result {
                            error.set_text(cause.tui_message());
                            error.visible(true);
                            app.request_redraw();
                        }
                    });
                }));
                prompt(
                    cx,
                    PromptProps {
                        title: me.title.clone(),
                        placeholder: Some("Redirect URL".into()),
                        description: Some(Rc::new(move |_| description.as_any())),
                        on_confirm: Some(on_confirm),
                        actions: vec![PromptAction {
                            title: "copy link".into(),
                            command: "dialog.integration.copy".into(),
                            command_title: Some("Copy authorization link".into()),
                            run: Rc::new(bind!(me, |me, _| me.copy())),
                        }],
                        ..PromptProps::default()
                    },
                )
                .0
            },
            None,
            DialogOptions::default(),
        );
    }

    fn code(self: &Rc<Self>) {
        let me = self.clone();
        self.flow.local.dialogs.replace(
            move |cx| {
                cx.dialogs.set_fit(true);
                let closing = me.clone();
                cx.on_dismiss(move || closing.close());
                let (errors, set_error) = error_slot(cx, false);
                let link = link_rows(cx, &me.attempt.url, Some(Rc::new(bind!(me, |me| me.open()))));
                let instructions = Text::new(&cx.app, me.attempt.instructions.clone()).fg(cx.theme.text.muted);
                let description = View::new(&cx.app).gap(1).child(&instructions);
                if let Some(notice) = &me.attempt.notice {
                    description.add(&Text::new(&cx.app, notice.clone()).fg(cx.theme.text.muted));
                }
                description.add(&link).add(&errors);
                let on_confirm = Rc::new(bind!(me, |me, code: &str| {
                    if code.is_empty() {
                        return;
                    }
                    let client = me.flow.local.client.clone();
                    let input = IntegrationOauthCompleteInput {
                        integration_id: me.integration.id.clone(),
                        attempt_id: me.attempt.attempt_id.clone(),
                        location: me.flow.location(),
                        code: Some(code.to_owned()),
                    };
                    let set_error = set_error.clone();
                    me.flow.clone().spawn(
                        async move { client.integration_oauth_complete(&input).await },
                        move |result| match result {
                            Ok(()) => {
                                me.settled.set(true);
                                connected(&me.flow, &me.integration);
                            }
                            Err(error) => set_error(error.tui_message()),
                        },
                    );
                }));
                prompt(
                    cx,
                    PromptProps {
                        title: me.title.clone(),
                        placeholder: Some("Authorization code".into()),
                        description: Some(Rc::new(move |_| description.as_any())),
                        on_confirm: Some(on_confirm),
                        ..PromptProps::default()
                    },
                )
                .0
            },
            None,
            DialogOptions::default(),
        );
    }

    fn close(&self) {
        if let Some(timer) = self.timer.take() {
            self.flow.local.app.cancel_timer(timer);
        }
        if self.settled.replace(true) {
            return;
        }
        self.cancel();
    }

    fn cancel(&self) {
        let client = self.flow.local.client.clone();
        let input = IntegrationOauthCancelInput {
            integration_id: self.integration.id.clone(),
            attempt_id: self.attempt.attempt_id.clone(),
            location: self.flow.location(),
        };
        self.flow.spawn(async move { client.integration_oauth_cancel(&input).await }, |_| {});
    }

    fn open(&self) {
        if !self.flow.open(&self.attempt.url) && !self.settled.get() {
            self.flow.local.toasts.show(ToastOptions::new(
                Variant::Error,
                "Could not open the browser. Copy the URL and continue manually.",
            ));
        }
    }

    fn copy(&self) {
        copy_oauth(&self.flow.local, &self.attempt, "Failed to copy to clipboard");
    }
}

/// `canAutoOpenBrowser`: skips SSH sessions and headless Linux displays without WSL.
pub(crate) fn can_auto_open_browser() -> bool {
    can_auto_open_browser_in(cfg!(target_os = "linux"), |name| {
        std::env::var_os(name).is_some_and(|value| !value.is_empty())
    })
}

fn can_auto_open_browser_in(linux: bool, set: impl Fn(&str) -> bool) -> bool {
    if ["SSH_CONNECTION", "SSH_TTY", "SSH_CLIENT"].into_iter().any(&set) {
        return false;
    }
    !linux || ["DISPLAY", "WAYLAND_DISPLAY", "WSL_DISTRO_NAME"].into_iter().any(set)
}

/// At most two rows for the authorize link, broken where a URL would wrap, with the second truncated when the URL
/// is longer. Both rows open the full URL.
fn link_rows(cx: &DialogCx, url: &str, open: Option<Rc<dyn Fn()>>) -> View {
    let width =
        DialogSize::Medium.width().min(u32::from(cx.app.size().0.saturating_sub(2))).saturating_sub(2 * DIALOG_INSET)
            as usize;
    let rows = View::new(&cx.app);
    let [first, rest] = link_text(url, width);
    rows.add(&link_row(cx, &first, url, open.clone()));
    if !rest.is_empty() {
        rows.add(&link_row(cx, &rest, url, open));
    }
    rows
}

/// The first row ends at a URL separator when one is in reach; the second keeps its start and an ellipsis.
fn link_text(url: &str, width: usize) -> [String; 2] {
    if url.chars().count() <= width {
        return [url.to_owned(), String::new()];
    }
    let head: Vec<char> = url.chars().take(width).collect();
    let cut = ["/", "?", "&"]
        .iter()
        .filter_map(|separator| head.iter().rposition(|c| c.to_string() == *separator))
        .max()
        .filter(|cut| *cut > 0 && *cut + 1 < width)
        .map(|cut| cut + 1)
        .unwrap_or(width);
    let first: String = head[..cut].iter().collect();
    let rest: String = url.chars().skip(cut).collect();
    [first, truncate(&rest, width)]
}

fn link_row(cx: &DialogCx, text: &str, url: &str, open: Option<Rc<dyn Fn()>>) -> Text {
    let text = Text::new(&cx.app, vec![text.fg(cx.theme.markdown.link).link(url.to_owned())]).wrap(WrapMode::None);
    if let Some(open) = open {
        crate::features::links::on_click(&cx.app, &text, move || open());
    }
    text
}

type CopyOpen = (Rc<dyn Fn()>, Rc<dyn Fn()>);

/// `OAuthView`: the title, the attempt's URL, instructions and notice once there is one, a status line, and the
/// copy and open actions.
fn oauth_view(
    cx: &Rc<DialogCx>,
    title: &str,
    attempt: Option<&IntegrationAttempt>,
    message: &str,
    actions: Option<CopyOpen>,
) -> View {
    let app = &cx.app;
    let head = header(cx, HeaderProps::new(title));
    let body = View::new(app).gap(1);
    if let Some(attempt) = attempt {
        let open = actions.as_ref().map(|(_, open)| open.clone());
        let details = View::new(app).gap(1).child(&link_rows(cx, &attempt.url, open));
        if !attempt.instructions.is_empty() {
            details.add(&Text::new(app, attempt.instructions.as_str()).fg(cx.theme.text.muted));
        }
        if let Some(notice) = &attempt.notice {
            details.add(&Text::new(app, notice.as_str()).fg(cx.theme.text.muted));
        }
        body.add(&details);
    }
    body.add(&Text::new(app, message).fg(cx.theme.text.muted));
    let primary = match (attempt, actions) {
        (Some(attempt), Some((copy, open))) => vec![
            FooterAction::new(if oauth_code(&attempt.instructions).is_some() { "copy code" } else { "copy link" })
                .key("c")
                .on_trigger(move || copy()),
            FooterAction::new("open link").key("enter").on_trigger(move || open()),
        ],
        _ => Vec::new(),
    };
    let foot = footer(cx, FooterProps { primary, ..FooterProps::default() });
    layout_view(cx, &head, &body, Some(&foot), DIALOG_INSET, 1)
}

/// `OAUTH_CODE`, `/[A-Z0-9]{4}-[A-Z0-9]{4,5}/`: a device-flow code such as `R283-GOUEO`, copied instead of the URL.
pub(super) fn oauth_code(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let code = |c: &char| c.is_ascii_uppercase() || c.is_ascii_digit();
    (0..chars.len()).find_map(|start| {
        let head = chars.get(start..start + 4)?;
        if !head.iter().all(code) || chars.get(start + 4) != Some(&'-') {
            return None;
        }
        let tail = chars[start + 5..].iter().take(5).take_while(|c| code(c)).count();
        (tail >= 4).then(|| chars[start..start + 5 + tail].iter().collect())
    })
}

fn command_starting(flow: &Flow, integration: IntegrationInfo, method: IntegrationCommandMethod) {
    let title = method.label.clone();
    let (closed, handed_off) =
        flow.starting(DialogOptions::new(DialogSize::Large), move |cx| command_view(cx, &title, "Starting command…").0);
    let client = flow.local.client.clone();
    let input = IntegrationCommandConnectInput {
        integration_id: integration.id.clone(),
        location: flow.location(),
        method_id: method.id.clone(),
        label: None,
    };
    let flow = flow.clone();
    flow.clone().spawn(async move { client.integration_command_connect(&input).await }, move |result| {
        let attempt = match result {
            Ok(output) => output.data,
            Err(_) if closed.get() => return,
            Err(error) => return flow.fail(error.tui_message()),
        };
        let command = Rc::new(Command {
            flow: flow.clone(),
            integration,
            attempt,
            output: RefCell::new(None),
            settled: Cell::new(false),
            timer: Cell::new(None),
        });
        if closed.get() {
            command.cancel();
            return;
        }
        handed_off.set(true);
        command.pending(method.label);
    });
}

struct Command {
    flow: Flow,
    integration: IntegrationInfo,
    attempt: IntegrationCommandAttempt,
    output: RefCell<Option<Text>>,
    settled: Cell<bool>,
    timer: Cell<Option<TimerId>>,
}

impl Command {
    fn pending(self: &Rc<Self>, title: String) {
        let me = self.clone();
        self.flow.local.dialogs.replace(
            move |cx| {
                let (view, output) = command_view(cx, &title, "Waiting for command to finish…");
                if let Some(shown) = me.output.borrow().as_ref() {
                    output.set_text(shown.text());
                }
                *me.output.borrow_mut() = Some(output);
                let closing = me.clone();
                cx.on_dismiss(move || closing.close());
                view
            },
            None,
            DialogOptions::new(DialogSize::Large),
        );
        self.poll();
    }

    fn poll(self: &Rc<Self>) {
        let client = self.flow.local.client.clone();
        let input = IntegrationCommandStatusInput {
            integration_id: self.integration.id.clone(),
            attempt_id: self.attempt.attempt_id.clone(),
            location: self.flow.location(),
        };
        self.flow.local.app.spawn(
            async move { client.integration_command_status(&input).await },
            bind!(self, |me, _, result| {
                if me.settled.get() {
                    return;
                }
                let status = match result {
                    Ok(output) => output.data,
                    Err(error) if unloaded(&error, &me.attempt.time) => return me.poll_later(),
                    // As in `Oauth::poll`, closing cancels the attempt.
                    Err(error) => return me.flow.fail(error.tui_message()),
                };
                match status {
                    IntegrationCommandAttemptStatus::Pending(pending) => {
                        if let Some(output) = me.output.borrow().as_ref() {
                            output.set_text(pending.message.unwrap_or_default().trim().to_owned());
                        }
                        me.flow.local.app.request_redraw();
                        me.poll_later();
                    }
                    IntegrationCommandAttemptStatus::Complete(_) => {
                        me.settled.set(true);
                        connected(&me.flow, &me.integration);
                    }
                    IntegrationCommandAttemptStatus::Failed(failed) => {
                        me.settled.set(true);
                        me.flow.fail(failed.message);
                    }
                    _ => {
                        me.settled.set(true);
                        me.flow.fail("Authentication expired".into());
                    }
                }
            }),
        );
    }

    fn poll_later(self: &Rc<Self>) {
        self.timer.set(Some(self.flow.local.app.set_timeout(
            POLL,
            bind!(self, |me, _| {
                me.timer.set(None);
                me.poll();
            }),
        )));
    }

    fn close(&self) {
        if let Some(timer) = self.timer.take() {
            self.flow.local.app.cancel_timer(timer);
        }
        if self.settled.replace(true) {
            return;
        }
        self.cancel();
    }

    fn cancel(&self) {
        let client = self.flow.local.client.clone();
        let input = IntegrationCommandCancelInput {
            integration_id: self.integration.id.clone(),
            attempt_id: self.attempt.attempt_id.clone(),
            location: self.flow.location(),
        };
        self.flow.spawn(async move { client.integration_command_cancel(&input).await }, |_| {});
    }
}

fn command_view(cx: &Rc<DialogCx>, title: &str, message: &str) -> (View, Text) {
    let app = &cx.app;
    let page = cx.theme.page();
    let head = header(
        cx,
        HeaderProps { title: title.to_owned(), close_label: Some("esc close".into()), ..HeaderProps::default() },
    );
    let output = Text::new(app, "").fg(page.text.base);
    let band = View::new(app).margin_x(-(DIALOG_INSET as i32)).child(
        &View::new(app)
            .bg(page.background.raised.high)
            .padding_x(DIALOG_INSET)
            .padding_edge(Edge::Top, 1)
            .padding_edge(Edge::Bottom, 1)
            .child(&output),
    );
    let body = View::new(app).gap(1).child(&band).child(&Text::new(app, message).fg(cx.theme.text.muted));
    (layout_view(cx, &head, &body, None, DIALOG_INSET, 1), output)
}

fn sync_catalog(local: &Local) -> impl Future<Output = Result<(), opencode_store::Error>> + Send + use<> {
    let usage = local.reload(Catalog::UsageLimits);
    let reload = futures_util::future::try_join3(
        local.reload(Catalog::Integration),
        local.reload(Catalog::Model),
        local.reload(Catalog::Provider),
    );
    async move {
        // Start the usage refresh only when the caller awaits the reload (after sign-in completes), without blocking it.
        tokio::spawn(async move {
            let _ = usage.await;
        });
        reload.await.map(|_| ())
    }
}

fn notify_connected(flow: &Flow, integration: &IntegrationInfo) {
    let local = &flow.local;
    // Says who signed in. A connection nothing named is labeled after the integration, which the message already says.
    let before: Vec<_> = credentials(integration).into_iter().map(|item| item.id).collect();
    let added = flow
        .latest(&integration.id)
        .and_then(|updated| credentials(&updated).into_iter().find(|connection| !before.contains(&connection.id)));
    let message = match added.filter(|added| !added.label.starts_with(&integration.name)) {
        Some(added) => format!("Connected {} as {}", integration.name, added.label),
        None => format!("Connected {}", integration.name),
    };
    local.toasts.show(ToastOptions::new(Variant::Success, message));
    match &flow.on_connected {
        // One integration can serve several providers, such as OpenCode's workspace models and OpenCode Go, so the
        // model picker that follows lists all of them rather than the first. A gateway such as LiteLLM has no provider
        // until it discovers its models, so the picker decides once they have had time to arrive.
        Some(on_connected) => on_connected(local, Some(integration.id.0.clone())),
        None => local.dialogs.clear(),
    }
}

fn connected(flow: &Flow, integration: &IntegrationInfo) {
    let reload = sync_catalog(&flow.local);
    let flow = flow.clone();
    let integration = integration.clone();
    flow.local.app.clone().spawn(reload, move |_, result| {
        if let Err(error) = result {
            log::warn!("integration catalog: {error}");
            flow.local.toasts.error(error.tui_message());
            return;
        }
        notify_connected(&flow, &integration);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn integration(id: &str, name: &str, connection: &str) -> IntegrationInfo {
        serde_json::from_str(&format!(r#"{{"id":"{id}","name":"{name}","methods":[],"connections":[{connection}]}}"#))
            .unwrap()
    }

    fn ids(list: Vec<IntegrationInfo>) -> Vec<String> {
        sorted(list).into_iter().map(|item| item.id.0).collect()
    }

    #[test]
    fn integration_options_put_popular_first_then_sort_by_name() {
        let go = r#"{"type":"credential","id":"go","label":"Go","method":"key"}"#;
        assert_eq!(
            ids(vec![
                integration("mistral", "Mistral", ""),
                integration("github-copilot", "GitHub Copilot", ""),
                integration("openai", "OpenAI", ""),
                integration("custom-z", "Zebra", ""),
                integration("claude-agent", "Claude Agent", ""),
                integration("anthropic", "Anthropic", ""),
                integration("google", "Google", ""),
                integration("google-ai-plan", "Google AI Ultra plan", ""),
                integration("opencode", "OpenCode Zen", ""),
                integration("opencode-go", "OpenCode Go", go),
            ]),
            [
                "opencode",
                "opencode-go",
                "google-ai-plan",
                "openai",
                "anthropic",
                "github-copilot",
                "google",
                "mistral",
                "custom-z",
            ]
        );
    }

    #[test]
    fn integration_options_hide_opencode_go_until_a_go_key_is_saved() {
        assert_eq!(
            ids(vec![
                integration("opencode", "OpenCode Zen", ""),
                integration("opencode-go", "OpenCode Go", r#"{"type":"env","name":"OPENCODE_API_KEY"}"#),
            ]),
            ["opencode"]
        );
    }

    #[test]
    fn auto_open_browser_skips_ssh_and_headless_linux() {
        assert!(!can_auto_open_browser_in(true, |_| false) && can_auto_open_browser_in(false, |_| false));
        for var in ["DISPLAY", "WAYLAND_DISPLAY", "WSL_DISTRO_NAME"] {
            assert!(can_auto_open_browser_in(true, |n| n == var), "{var}");
        }
        for var in ["SSH_CONNECTION", "SSH_TTY", "SSH_CLIENT"] {
            assert!(!can_auto_open_browser_in(false, |n| n == var), "{var}");
            assert!(!can_auto_open_browser_in(true, |n| n == var || n == "DISPLAY"), "{var}");
        }
    }
}
