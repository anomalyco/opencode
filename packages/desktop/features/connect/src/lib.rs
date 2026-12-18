//! Connect an integration (Desktop's `DialogConnectProvider`, `providers/connect/*`): the
//! searchable list of providers and services, then the picked one's sign-in (an API key, a
//! browser sign-in, a device code, a command or an external login, with the method's form), its
//! accounts once connected, and the models to start with. `+` beside the model search, `/connect`
//! and Settings › Providers open it. The steps are [`dialog`] and [`machine`]; [`run`] executes
//! their effects against the server through [`ConnectHost`].

#![forbid(unsafe_code)]

pub mod catalog;
pub mod custom;
pub mod dialog;
pub mod form;
mod list_intern;
pub mod machine;
pub mod picker_reads;
pub mod run;
pub mod steps;
mod ui;
pub mod unpaid;
pub mod usage_limit;
pub mod view;
pub mod welcome;

use rune::machine::Effects;
use rune::{Key, KeyEvent, TextEdit, Tx};
use serde_json::Value;
use opencode_kit::model::Model;
use opencode_kit::servers::ServerKey;

pub use catalog::{
    CatalogRead, Catalogs, ProviderInfo, ProviderModelsRead, SyncAfter, apply_provider_models,
    dialog_integration_of, dialog_integrations, dialog_provider_infos, fetch_provider_models,
    integration_of, integrations, invalidate_catalogs, on_credential_or_integration_updated,
    provider_infos, seed_catalogs, sync_catalogs,
};
pub use picker_reads::{PickerList, PickerRead, PickerReads, SyncActiveStamp};
pub use run::{ConnectJob, ConnectReply, ConnectRequest, apply_reply, apply_reply_on, execute_request};

use dialog::{Accounts, Dialog, Event, Mode, Provider, Step};

/// Overlay stack identifier for the Connect provider dialog (`opencode_kernel::OverlayStack`).
pub const OVERLAY_ID: &str = "dialog.connect";
/// Overlay stack identifier for the ChatGPT plan welcome dialog (`opencode_kernel::OverlayStack`).
pub const WELCOME_OVERLAY_ID: &str = "dialog.connect.welcome";
/// Overlay stack identifier for the ChatGPT usage limit dialog (`opencode_kernel::OverlayStack`).
pub const USAGE_LIMIT_OVERLAY_ID: &str = "dialog.connect.usage-limit";
/// Overlay stack identifier for the unpaid free-model picker (`opencode_kernel::OverlayStack`).
pub const UNPAID_OVERLAY_ID: &str = "dialog.connect.unpaid";

/// `providers/connect/remote.tsx::authServerName`. An HTTP connection on *any* loopback
/// port counts as local here. A plugin's SSH tunnel remains remote even when it listens on
/// loopback. Do not use this UI distinction to grant access to local files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AuthHost {
    #[default]
    Local,
    Remote(String),
}

/// Open account options menu (`⋯`) on the accounts step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountMenu {
    /// Account credential id whose options menu is open.
    pub id: String,
    /// Highlighted item index in the open options menu.
    pub active: Option<usize>,
    /// Whether the menu was opened via keyboard (controls focus ring on restore).
    pub by_keys: bool,
}

/// The open dialog and what its inputs hold.
pub struct Open {
    /// Server this dialog was opened against; parked-server updates ignore it.
    pub server: ServerKey,
    pub dialog: Dialog,
    /// Where the credential is stored, not whether this endpoint shares a filesystem.
    pub auth_host: AuthHost,
    /// The folder the sign-in belongs to; none for the server's default location.
    pub dir: Option<String>,
    /// The composer whose model Continue sets; none starts a new session with it.
    pub scope: Option<String>,
    pub search: TextEdit,
    /// The list's lit row, by integration id.
    pub active: Option<String>,
    /// The API key or the pasted code; a new step starts it empty.
    pub entry: TextEdit,
    /// A form step's text, or its own answer; a new step starts it on its default.
    pub field: TextEdit,
    /// The account whose options are open.
    pub menu: Option<AccountMenu>,
    pub rename: TextEdit,
    /// Transient inputs while on the Custom provider step; dropped when leaving the step.
    pub custom: Option<Box<custom::Form>>,
}

/// Copy-request status inside the ChatGPT Business workspace usage limit dialog (`#64926`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CopyStatus {
    #[default]
    Idle,
    Copied,
    Failed,
}

/// Active modal owned by [`Connect`]: mutually exclusive across Connect, ChatGPT welcome,
/// ChatGPT usage limit, and unpaid free-model picker.
#[derive(Default)]
pub enum Modal {
    #[default]
    Closed,
    Dialog(Box<Open>),
    Welcome,
    UsageLimit { workspace: bool, copy: CopyStatus },
    Unpaid { active: Option<usize> },
}

pub enum ModalEvent {
    /// Open (or reopen) the Connect provider dialog, replacing any active modal.
    OpenDialog(Box<Open>),
    /// Close the Connect provider dialog; shows the ChatGPT plan welcome when `show_welcome` is true.
    CloseDialog { show_welcome: bool },
    /// Open the ChatGPT plan welcome modal directly when no modal is open.
    OpenWelcome,
    /// Close the ChatGPT plan welcome modal.
    CloseWelcome,
    /// Open the ChatGPT usage limit modal (personal or Business workspace) when closed.
    OpenUsageLimit { workspace: bool, seen_at: i64 },
    /// Record copy-request feedback inside an open workspace usage limit modal.
    UsageLimitCopy(CopyStatus),
    /// Close the ChatGPT usage limit modal.
    CloseUsageLimit,
    /// Open the unpaid free-model picker modal, replacing any active modal.
    OpenUnpaid,
    /// Close the unpaid free-model picker modal.
    CloseUnpaid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModalEffect {
    OpenOverlay(&'static str),
    CloseOverlay(&'static str),
    MarkWelcomeSeen,
    MarkUsageLimitSeen(i64),
    FocusComposer,
}

impl Modal {
    fn overlay_id(&self) -> Option<&'static str> {
        match self {
            Self::Closed => None,
            Self::Dialog(_) => Some(OVERLAY_ID),
            Self::Welcome => Some(WELCOME_OVERLAY_ID),
            Self::UsageLimit { .. } => Some(USAGE_LIMIT_OVERLAY_ID),
            Self::Unpaid { .. } => Some(UNPAID_OVERLAY_ID),
        }
    }

    pub fn step(&mut self, event: ModalEvent) -> Effects<ModalEffect> {
        let prev = self.overlay_id();
        match (self, event) {
            (m, ModalEvent::OpenDialog(open)) => {
                *m = Self::Dialog(open);
                match prev {
                    Some(id) if id != OVERLAY_ID => Effects::two(ModalEffect::CloseOverlay(id), ModalEffect::OpenOverlay(OVERLAY_ID)),
                    _ => Effects::one(ModalEffect::OpenOverlay(OVERLAY_ID)),
                }
            }
            (m @ Self::Dialog(_), ModalEvent::CloseDialog { show_welcome: true }) => {
                *m = Self::Welcome;
                let mut effects = Effects::two(ModalEffect::CloseOverlay(OVERLAY_ID), ModalEffect::MarkWelcomeSeen);
                effects.push(ModalEffect::OpenOverlay(WELCOME_OVERLAY_ID));
                effects
            }
            (m @ Self::Dialog(_), ModalEvent::CloseDialog { show_welcome: false }) => {
                *m = Self::Closed;
                Effects::two(ModalEffect::CloseOverlay(OVERLAY_ID), ModalEffect::FocusComposer)
            }
            (m @ Self::Closed, ModalEvent::OpenWelcome) => {
                *m = Self::Welcome;
                Effects::two(ModalEffect::MarkWelcomeSeen, ModalEffect::OpenOverlay(WELCOME_OVERLAY_ID))
            }
            (m @ Self::Welcome, ModalEvent::CloseWelcome) => {
                *m = Self::Closed;
                Effects::two(ModalEffect::CloseOverlay(WELCOME_OVERLAY_ID), ModalEffect::FocusComposer)
            }
            (m @ Self::Closed, ModalEvent::OpenUsageLimit { workspace, seen_at }) => {
                *m = Self::UsageLimit { workspace, copy: CopyStatus::Idle };
                Effects::two(ModalEffect::MarkUsageLimitSeen(seen_at), ModalEffect::OpenOverlay(USAGE_LIMIT_OVERLAY_ID))
            }
            (Self::UsageLimit { copy, .. }, ModalEvent::UsageLimitCopy(next)) => {
                *copy = next;
                Effects::none()
            }
            (m @ Self::UsageLimit { .. }, ModalEvent::CloseUsageLimit) => {
                *m = Self::Closed;
                Effects::two(ModalEffect::CloseOverlay(USAGE_LIMIT_OVERLAY_ID), ModalEffect::FocusComposer)
            }
            (m, ModalEvent::OpenUnpaid) => {
                *m = Self::Unpaid { active: None };
                match prev {
                    Some(id) if id != UNPAID_OVERLAY_ID => Effects::two(ModalEffect::CloseOverlay(id), ModalEffect::OpenOverlay(UNPAID_OVERLAY_ID)),
                    _ => Effects::one(ModalEffect::OpenOverlay(UNPAID_OVERLAY_ID)),
                }
            }
            (m @ Self::Unpaid { .. }, ModalEvent::CloseUnpaid) => {
                *m = Self::Closed;
                Effects::two(ModalEffect::CloseOverlay(UNPAID_OVERLAY_ID), ModalEffect::FocusComposer)
            }
            _ => Effects::none(),
        }
    }
}

#[derive(Default)]
pub struct Connect {
    pub modal: Modal,
}

impl Connect {
    /// Whether the Connect provider dialog is open.
    pub fn is_open(&self) -> bool {
        matches!(self.modal, Modal::Dialog(_))
    }

    /// Whether the ChatGPT plan welcome modal is open.
    pub fn is_welcome_open(&self) -> bool {
        matches!(self.modal, Modal::Welcome)
    }

    /// Whether the ChatGPT usage limit modal is open.
    pub fn is_usage_limit_open(&self) -> bool {
        matches!(self.modal, Modal::UsageLimit { .. })
    }

    /// Current `(workspace, copy_status)` when the ChatGPT usage limit modal is open.
    pub fn usage_limit(&self) -> Option<(bool, CopyStatus)> {
        match self.modal {
            Modal::UsageLimit { workspace, copy } => Some((workspace, copy)),
            _ => None,
        }
    }

    /// Whether the unpaid free-model picker modal is open.
    pub fn is_unpaid_open(&self) -> bool {
        matches!(self.modal, Modal::Unpaid { .. })
    }

    /// Active keyboard index when the unpaid free-model picker is open.
    pub fn unpaid_active(&self) -> Option<Option<usize>> {
        match self.modal {
            Modal::Unpaid { active } => Some(active),
            _ => None,
        }
    }

    /// Whether any Connect modal (provider dialog, ChatGPT welcome/usage limit, or unpaid picker)
    /// is open.
    pub fn is_modal_open(&self) -> bool {
        !matches!(self.modal, Modal::Closed)
    }

    pub fn dialog(&self) -> Option<&Open> {
        match &self.modal {
            Modal::Dialog(open) => Some(open),
            _ => None,
        }
    }

    pub fn dialog_mut(&mut self) -> Option<&mut Open> {
        match &mut self.modal {
            Modal::Dialog(open) => Some(open),
            _ => None,
        }
    }

    pub(crate) fn search_mut(&mut self) -> Option<&mut TextEdit> {
        self.dialog_mut().map(|o| &mut o.search)
    }

    pub(crate) fn entry_mut(&mut self) -> Option<&mut TextEdit> {
        self.dialog_mut().map(|o| &mut o.entry)
    }

    pub(crate) fn field_mut(&mut self) -> Option<&mut TextEdit> {
        self.dialog_mut().map(|o| &mut o.field)
    }

    pub(crate) fn rename_mut(&mut self) -> Option<&mut TextEdit> {
        self.dialog_mut().map(|o| &mut o.rename)
    }
}

/// Object-safe host boundary for the Connect provider dialog, ChatGPT plan welcome, integration
/// catalogs, and server-wide picker catalog reads.
pub trait ConnectHost: opencode_kernel::AppEnv + opencode_kernel::AppFeedback + opencode_kernel::AppOverlays {
    fn connect(&self) -> &Connect;
    fn connect_mut(&mut self) -> &mut Connect;
    fn catalogs(&self) -> &Catalogs;
    fn catalogs_mut(&mut self) -> &mut Catalogs;

    /// Active server key that catalog caches belong to.
    fn server_key(&self) -> ServerKey {
        ServerKey::sidecar()
    }

    /// Whether `a` and `b` identify the same live server peer (hosts with aliased peer keys may
    /// override this to compare canonical peers).
    fn same_peer_key(&self, a: &ServerKey, b: &ServerKey) -> bool {
        a == b
    }

    /// Folder for a composer-launched sign-in (the active session's or draft's directory).
    fn active_directory(&self) -> String;
    /// Active composer directory for per-location `/api/agent` reads (`None` off a composer page,
    /// before the open session's directory is known, or when checked out on another server).
    fn agent_directory(&self) -> Option<String> {
        let dir = self.active_directory();
        (!dir.is_empty()).then_some(dir)
    }
    /// Borrowed variant of [`Self::agent_directory`] avoiding per-frame `String` allocations on
    /// hosts that can borrow directly from state.
    fn agent_directory_ref(&self) -> Option<std::borrow::Cow<'_, str>> {
        self.agent_directory().map(std::borrow::Cow::Owned)
    }
    /// Whether the active live server has finished initial connect so location-scoped reads may run.
    fn server_connected(&self) -> bool {
        self.is_live()
    }
    /// Picker scope key for the composer that opened the dialog (e.g. session ID or `"draft"`).
    fn picker_scope(&self) -> String {
        "draft".into()
    }
    /// Whether the active server stores credentials locally or on a named remote server.
    fn auth_host(&self) -> AuthHost {
        AuthHost::Local
    }
    /// Stable window identifier passed as Console OAuth `return_window`, or empty if none.
    fn window_id(&self) -> &str {
        ""
    }
    /// Whether this build handles the production `opencode://` URL scheme so Console OAuth may
    /// append `client_id=opencode-desktop&return_window=<id>`. False on dev/beta/local/wasm32.
    fn console_desktop_return(&self) -> bool {
        false
    }

    /// Whether this window may mutate server state (defaults to [`opencode_kernel::AppEnv::is_live`]).
    fn can_write(&self) -> bool {
        self.is_live()
    }

    /// Whether the ChatGPT plan welcome card has already been shown.
    fn chatgpt_welcome_seen(&self) -> bool {
        false
    }
    /// Persists that the ChatGPT plan welcome card has been shown.
    fn mark_chatgpt_welcome_seen(&mut self) {}
    /// Epoch ms when the ChatGPT usage limit dialog was last shown (24 h throttle).
    fn chatgpt_usage_limit_seen_at(&self) -> Option<i64> {
        None
    }
    /// Persists when the ChatGPT usage limit dialog was last shown.
    fn mark_chatgpt_usage_limit_seen(&mut self, _at_ms: i64) {}
    /// Currently selected `provider:id` key for marking the active row in the unpaid picker.
    fn current_model_key(&self) -> Option<String> {
        None
    }
    /// Selects a free model from the unpaid free-model picker.
    fn select_free_model(&mut self, _provider: &str, _id: &str, _tx: &mut Tx) {}

    /// Models currently known to the composer's pickers.
    fn models(&self) -> &[Model];
    /// Models currently known for `server` (defaults to [`Self::models`]).
    fn models_for(&self, server: &ServerKey) -> &[Model] {
        let _ = server;
        self.models()
    }
    /// Updates the host's picker providers list from `/api/provider`.
    fn load_providers(&mut self, list: &Value);
    /// Updates the host's picker config from `/api/config`.
    fn load_config(&mut self, list: &Value);
    /// Updates the host's picker models list from `/api/model`.
    fn load_models(&mut self, list: &Value);
    /// Updates the host's picker agents list from `/api/agent`.
    fn load_agents(&mut self, list: &Value);
    /// Attempts to swap `list`'s pre-parsed slice for `content_id` from cache without
    /// materializing its compact JSON payload. Returns `false` on a cache miss or when the host
    /// always inspects the raw JSON (e.g. `Config`).
    fn try_apply_cached_picker_list(&mut self, _list: PickerList, _content_id: u64) -> bool {
        false
    }
    /// Applies `list`'s payload keyed by its globally unique non-zero `content_id`, letting hosts
    /// swap pre-parsed slices from an LRU cache without re-parsing JSON.
    fn apply_picker_list(&mut self, list: PickerList, content_id: u64, value: &Value) {
        let _ = content_id;
        match list {
            PickerList::Providers => self.load_providers(value),
            PickerList::Config => self.load_config(value),
            PickerList::Models => self.load_models(value),
            PickerList::Agents => self.load_agents(value),
            PickerList::Integrations => {}
        }
    }
    /// Applies `list`'s compact UTF-8 JSON payload keyed by its globally unique non-zero
    /// `content_id`, letting hosts stream directly from `&str` without materializing a
    /// `serde_json::Value` DOM on cache miss.
    fn apply_picker_list_str(&mut self, list: PickerList, content_id: u64, raw: &str) {
        let value = serde_json::from_str(raw).unwrap_or_else(|_| Value::Array(Vec::new()));
        self.apply_picker_list(list, content_id, &value);
    }
    /// Whether process-global `/api/config` side effects (such as plugin options) already reflect
    /// `content_id`. Hosts without cross-server global config state may return `true`.
    fn has_config_content_id(&self, _content_id: u64) -> bool {
        true
    }
    /// Refreshes process-global `/api/config` side effects from `raw` without re-projecting the
    /// host's per-server picker list when `content_id` is already active on this server.
    fn sync_config_options_str(&mut self, _content_id: u64, _raw: &str) {}
    /// Finalizes a batch of [`Self::apply_picker_list`] calls (e.g. syncing `Model::group` once
    /// after `Providers` and `Models` swap together).
    fn finish_picker_batch(&mut self) {}
    /// Marks newly unlocked model keys visible in model preferences.
    fn reveal_models(&mut self, keys: &[String]);
    /// Applies the model picked on the final Models step (into `scope`, or starts a new session
    /// when `scope` is `None`).
    fn apply_connected_model(&mut self, key: &str, variant: Option<&str>, scope: Option<&str>, tx: &mut Tx);
    /// Like [`Self::apply_connected_model`], pinned to `server`.
    fn apply_connected_model_on(
        &mut self,
        server: &ServerKey,
        key: &str,
        variant: Option<&str>,
        scope: Option<&str>,
        tx: &mut Tx,
    ) {
        let _ = server;
        self.apply_connected_model(key, variant, scope, tx);
    }
    /// Notified when cached integration/provider/model catalogs changed on `server`.
    /// Split hosts override this to keep dialog transition code out of the entry bundle until loaded.
    fn on_catalogs_changed(&mut self, server: &ServerKey, tx: &mut Tx);
    /// Notified after catalog/model data changes (optional hook for host picker/UI refreshes).
    fn on_models_changed(&mut self, tx: &mut Tx) {
        let _ = tx;
    }

    /// Server-scoped generation & debounce state for [`picker_reads`].
    fn picker_reads(&self) -> &PickerReads;
    /// Mutable server-scoped generation & debounce state for [`picker_reads`].
    fn picker_reads_mut(&mut self) -> &mut PickerReads;

    /// Prepares the shell before opening the Connect dialog (e.g. closes pickers/manage models
    /// and blurs composer).
    fn before_dialog_open(&mut self) {}
    /// Restores composer focus after closing the Connect or Welcome dialog when appropriate.
    fn auto_focus_composer(&mut self, tx: &mut Tx) {
        let _ = tx;
    }
    /// Opens `url` in the system browser; returns `true` when launch succeeded.
    fn open_external(&mut self, url: &str, tx: &mut Tx) -> bool {
        harness_log::open_url(tx, url)
    }
    /// Schedules an off-thread server request, timer, or next-poll deferred reply.
    fn spawn_job(&mut self, job: ConnectJob);
    /// Schedules an off-thread server request, timer, or deferred reply pinned to `server`.
    fn spawn_job_on(&mut self, server: &ServerKey, job: ConnectJob) {
        let _ = server;
        self.spawn_job(job);
    }
}

fn focused(text: &str) -> TextEdit {
    let mut t = TextEdit::new(text);
    t.focused = true;
    t
}

pub(crate) fn apply_modal(host: &mut dyn ConnectHost, event: ModalEvent, tx: &mut Tx) {
    let effects = host.connect_mut().modal.step(event);
    for effect in effects {
        match effect {
            ModalEffect::OpenOverlay(id) => {
                let return_focus = tx.focused().map(str::to_owned);
                host.on_overlay_opened(id, return_focus);
            }
            ModalEffect::CloseOverlay(id) => host.on_overlay_closed(id),
            ModalEffect::MarkWelcomeSeen => host.mark_chatgpt_welcome_seen(),
            ModalEffect::MarkUsageLimitSeen(at_ms) => host.mark_chatgpt_usage_limit_seen(at_ms),
            ModalEffect::FocusComposer => host.auto_focus_composer(tx),
        }
    }
}

/// Opens the dialog on its list, or on `provider`'s sign-in. From Settings it signs in at the
/// server's default location; from the composer, in the composer's folder.
pub fn open(host: &mut dyn ConnectHost, provider: Option<&str>, from_settings: bool, tx: &mut Tx) {
    open_with(host, provider, from_settings, false, tx);
}

/// Opens the dialog directly on `provider`'s accounts step when it has any, as picking it from
/// the provider list does (`DialogConnectProvider` `accounts: true`, `opencode#66848`).
pub fn open_accounts(host: &mut dyn ConnectHost, provider: &str, from_settings: bool, tx: &mut Tx) {
    open_with(host, Some(provider), from_settings, true, tx);
}

fn open_with(host: &mut dyn ConnectHost, provider: Option<&str>, from_settings: bool, accounts_step: bool, tx: &mut Tx) {
    tx.instant();
    host.before_dialog_open();
    let server = host.server_key();
    let dir = if from_settings { None } else { host.agent_directory().filter(|d| !d.is_empty()) };
    let scope = (!from_settings).then(|| host.picker_scope());
    let auth_host = host.auth_host();
    apply_modal(
        host,
        ModalEvent::OpenDialog(Box::new(Open {
            server: server.clone(),
            dialog: Dialog::default(),
            auth_host,
            dir: dir.clone(),
            scope,
            search: focused(""),
            active: None,
            entry: TextEdit::new(""),
            field: TextEdit::new(""),
            menu: None,
            rename: TextEdit::new(""),
            custom: None,
        })),
        tx,
    );
    fresh_inputs(host);
    catalog::sync_catalogs_on(host, &server, dir);
    if let Some(id) = provider {
        let accounts = accounts_of(host, id);
        // A provider that isn't connected yet opens at its group, as picking it from the list does
        // (`controller.ts` `initial`, `opencode#70138`).
        if accounts.count == 0 && grouped(host, id) {
            return connect_event(host, Event::GroupSelected(id.to_owned()), tx);
        }
        connect_event(host, Event::Selected { provider: id.to_owned(), from_picker: accounts_step, accounts }, tx);
    }
}

/// A provider with others listed under it shows them, beside its own sign-in, before it connects
/// (`controller.ts` `grouped`, `opencode#70138`).
fn grouped(host: &dyn ConnectHost, id: &str) -> bool {
    let standalone = host.connect().dialog().is_some_and(|o| o.dialog.standalone);
    let list = catalog::dialog_integrations(host).unwrap_or_default();
    !standalone && list.iter().any(|i| view::listed_under(&i.id) == Some(id))
}

/// Picks `id` from the list: a grouped provider opens its group first (`controller.ts` `select`).
pub(crate) fn select(host: &mut dyn ConnectHost, id: &str, tx: &mut Tx) {
    if id == custom::ROW_ID {
        return connect_event(host, Event::CustomOpened, tx);
    }
    let in_group = host.connect().dialog().is_some_and(|o| o.dialog.group.as_deref() == Some(id));
    if !in_group && grouped(host, id) {
        return connect_event(host, Event::GroupSelected(id.to_owned()), tx);
    }
    let accounts = accounts_of(host, id);
    connect_event(host, Event::Selected { provider: id.to_owned(), from_picker: true, accounts }, tx);
}

/// Activates a stored credential directly from outside the Connect dialog (for example, the
/// model picker's OpenCode account menu, `opencode#66848`), showing the switched toast and
/// refreshing catalogs and models for the active composer directory.
pub fn activate_account(host: &mut dyn ConnectHost, provider_name: &str, account_id: &str, account_label: &str) {
    run::activate_account(host, provider_name, account_id, account_label);
}

/// Closes the Connect dialog, notifies `OverlayStack`, and opens the ChatGPT plan welcome when
/// earned or restores composer focus.
pub fn close(host: &mut dyn ConnectHost, tx: &mut Tx) {
    if !host.connect().is_open() {
        return;
    }
    tx.instant();
    let show_welcome = host.connect().dialog().is_some_and(|o| o.dialog.chatgpt_welcome) && !host.chatgpt_welcome_seen();
    connect_event(host, Event::Disposed, tx);
    apply_modal(host, ModalEvent::CloseDialog { show_welcome }, tx);
}

/// Closes the Connect dialog UI without dispatching `Event::Disposed` (so no remote sign-in
/// cancellation is sent), for callers tearing down a dialog whose server was removed or replaced.
pub fn close_detached(host: &mut dyn ConnectHost, tx: &mut Tx) {
    if !host.connect().is_open() {
        return;
    }
    tx.instant();
    apply_modal(host, ModalEvent::CloseDialog { show_welcome: false }, tx);
}

/// Opens the Connect dialog directly onto a synthetic `provider` + `step` (for scene previews).
pub fn preview_step(host: &mut dyn ConnectHost, provider: &str, step: Step) {
    open(host, None, false, &mut Tx::default());
    if let Some(open) = host.connect_mut().dialog_mut() {
        open.dialog = Dialog {
            session: 1,
            mode: Mode::Provider(Box::new(Provider { id: provider.into(), accounts: Accounts::default(), step, closed: false })),
            ..Dialog::default()
        };
        let in_models = matches!(open.dialog.provider().map(|p| &p.step), Some(Step::Models));
        open.search = if in_models { focused("") } else { TextEdit::new("") };
        open.active = None;
    }
}

/// Opens the Connect dialog directly onto the custom provider form (for scene previews).
pub fn preview_custom(host: &mut dyn ConnectHost) {
    let mut tx = Tx::default();
    open(host, None, false, &mut tx);
    connect_event(host, Event::CustomOpened, &mut tx);
}

/// Opens the Connect dialog directly onto Step 2 (Models) with seeded catalog suggestions (for scene previews).
pub fn preview_custom_models(host: &mut dyn ConnectHost, suggestions: Vec<opencode_kit::integration::CatalogModel>) {
    let mut tx = Tx::default();
    open(host, None, false, &mut tx);
    connect_event(host, Event::CustomOpened, &mut tx);
    if let Some(form) = host.connect_mut().dialog_mut().and_then(|o| o.custom.as_deref_mut()) {
        form.name = TextEdit::new("Acme AI");
        form.id = TextEdit::new("acme-ai");
        form.base_url = TextEdit::new("https://api.acme.example/v1");
        let active = (!suggestions.is_empty()).then_some(0);
        form.suggestions = custom::Suggestions::Ready { generation: 1, items: suggestions.into_boxed_slice(), active };
        form.next_search = 1;
    }
    connect_event(host, Event::CustomStep(custom::Step::Models), &mut tx);
}

/// Target location of the currently open Connect dialog on the active server: `None` when
/// closed (or targeting another server), `Some(None)` for the server's default location (`""`),
/// or `Some(Some(dir))` for a specific folder.
pub(crate) fn connect_target_dir(host: &dyn ConnectHost) -> Option<Option<&str>> {
    let server = host.server_key();
    host.connect().dialog().filter(|o| host.same_peer_key(&o.server, &server)).map(|o| o.dir.as_deref())
}

/// The folder the currently open Connect dialog targets on the active server, if any.
pub fn connect_dir(host: &dyn ConnectHost) -> Option<&str> {
    connect_target_dir(host).flatten()
}

/// The integration's accounts as the server lists them, the active one first.
pub fn accounts_of(host: &dyn ConnectHost, id: &str) -> Accounts {
    let Some(i) = catalog::dialog_integration_of(host, id) else { return Accounts::default() };
    let list = i.accounts();
    let identity = i.identity_account().and_then(|a| a.identity.clone());
    Accounts {
        count: list.len(),
        active: list.first().map(|a| a.id.clone()),
        problem: list.first().is_some_and(|a| a.status.is_some()),
        identity,
    }
}

/// Runs one event through the dialog and its effects.
pub fn connect_event(host: &mut dyn ConnectHost, event: Event, tx: &mut Tx) {
    let (effects, moved, custom_step_changed, server, dir, scope) = {
        let Some(open) = host.connect_mut().dialog_mut() else { return };
        let (server, dir, scope) = (open.server.clone(), open.dir.clone(), open.scope.clone());
        let prev_step = open.dialog.custom_step();
        let (next, effects) = dialog::transition(&open.dialog, event);
        let moved = steps::inputs_id(&open.dialog) != steps::inputs_id(&next);
        let custom_step_changed = prev_step != next.custom_step();
        open.dialog = next;
        (effects, moved, custom_step_changed, server, dir, scope)
    };
    if moved {
        fresh_inputs(host);
        view::enter_group(host);
    }
    if moved || custom_step_changed {
        let target = host.connect().dialog().map(|o| (o.dialog.custom_step(), o.dialog.provider().is_some_and(|p| matches!(p.step, Step::Models)), !o.dialog.is_picker() || o.dialog.group.is_some()));
        match target {
            Some((Some(custom::Step::Endpoint), ..)) => tx.focus("connect-custom-name", false),
            Some((Some(custom::Step::Models), ..)) => {
                tx.focus("connect-custom-model-search", false);
                steps::custom::ensure_initial_search(host, true);
            }
            Some((_, true, _)) if moved => tx.focus("connect-models-search", false),
            Some((_, _, true)) if moved => tx.focus("connect-focus-host", false),
            _ => {}
        }
    }
    for effect in effects {
        run::run_effect(host, &server, dir.as_deref(), effect, scope.as_deref(), tx);
    }
}

/// A new step's inputs start empty, its first one taking the keys.
fn fresh_inputs(host: &mut dyn ConnectHost) {
    let Some(open) = host.connect_mut().dialog_mut() else { return };
    let value = steps::field_default(&open.dialog);
    let in_models = open.dialog.provider().is_some_and(|p| matches!(p.step, Step::Models));
    open.field = focused(&value);
    open.entry = focused("");
    if open.dialog.custom().is_some() {
        open.custom = Some(Box::default());
        open.search.focused = false;
    } else {
        open.custom = None;
        if in_models {
            open.search = focused("");
            open.active = None;
        } else {
            open.search.focused = open.dialog.is_picker() && open.dialog.group.is_none();
        }
    }
    open.menu = None;
}

/// The catalogs changed: the dialog follows the accounts and Claude Agent's login.
pub fn catalogs_changed(host: &mut dyn ConnectHost, tx: &mut Tx) {
    let server = host.server_key();
    catalogs_changed_on(host, &server, tx);
}

/// The catalogs changed on `server`: updates the open dialog when it targets `server`.
pub fn catalogs_changed_on(host: &mut dyn ConnectHost, server: &ServerKey, tx: &mut Tx) {
    let h: &dyn ConnectHost = &*host;
    let Some(open) = h.connect().dialog().filter(|o| h.same_peer_key(&o.server, server)) else { return };
    if let Some((attempt, id)) = open.dialog.custom().and_then(custom::Submit::loading_provider) {
        let (session, id) = (open.dialog.session, id.to_owned());
        if has_models(host, &id) {
            connect_event(host, Event::CustomModelsLoaded { session, attempt }, tx);
        }
        return;
    }
    let Some((id, claude)) = open.dialog.provider().map(|p| (p.id.clone(), matches!(p.step, Step::Claude { .. }))) else { return };
    let accounts = accounts_of(host, &id);
    connect_event(host, Event::AccountsSynced(accounts.clone()), tx);
    if claude {
        let models = !connection_models(host, &id).is_empty();
        connect_event(host, Event::ClaudeStatus { problem: accounts.problem, models }, tx);
    }
}

/// The models a connection to `id` offers: its providers' (`id` or integrating as `id`).
pub fn connection_models(host: &dyn ConnectHost, id: &str) -> Vec<Model> {
    let infos = catalog::dialog_provider_infos(host).unwrap_or_default();
    let of = |provider: &str| provider == id || infos.iter().any(|p| p.id == provider && p.integration.as_deref() == Some(id));
    let models = match host.connect().dialog() {
        Some(open) => host.models_for(&open.server),
        None => host.models(),
    };
    models.iter().filter(|m| of(m.provider())).cloned().collect()
}

/// Whether the connection offers any models to pick from (`controller.ts:hasModels`).
pub fn has_models(host: &dyn ConnectHost, provider: &str) -> bool {
    !steps::connection_groups(host, provider).is_empty()
}

/// Display name for integration/provider `id` in the open dialog's location.
pub fn provider_name(host: &dyn ConnectHost, id: &str) -> String {
    catalog::dialog_integration_of(host, id)
        .map(|i| i.name.clone())
        .or_else(|| catalog::dialog_provider_infos(host).and_then(|ps| ps.iter().find(|p| p.id == id).map(|p| p.name.clone())))
        .unwrap_or_else(|| id.to_owned())
}

/// The dialog's keys: Escape closes it (or its open account menu), and the list's arrows and
/// Enter pick a provider.
pub fn key(host: &mut dyn ConnectHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if welcome::key(host, ev, tx) || usage_limit::key(host, ev, tx) || unpaid::key(host, ev, tx) {
        return true;
    }
    let (menu_open, in_picker, in_models) = match host.connect().dialog() {
        Some(open) => (
            open.menu.is_some(),
            open.dialog.is_picker(),
            open.dialog.provider().is_some_and(|p| matches!(p.step, Step::Models)),
        ),
        None => return false,
    };
    if menu_open && steps::accounts::menu_key(host, ev, tx) {
        return true;
    }
    if ev.key == Key::Escape {
        if steps::custom::dismiss_suggestions(host, tx) { return true; }
        close(host, tx);
        return true;
    }
    if in_picker {
        return view::picker_key(host, ev, tx);
    }
    if in_models {
        return steps::models::models_key(host, ev, tx);
    }
    false
}
