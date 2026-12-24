//! Getting models for a local runtime, opened from Settings › Models: search its registries with
//! each download's memory fit, pick a variant, and pull it with progress.

mod view;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use opencode_feature_settings::SettingsHost as _;
use opencode_feature_settings::pages::Page as SettingsPage;
use opencode_i18n::t;
use opencode_kernel::{AppFeedback as _, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::client::{LocalModelEntry, LocalRuntime, PullEvent};
use opencode_kit::servers::ServerKey;
use rune::{TextEdit, Tx, WakeKey};

use crate::App;
use crate::jobs::Apply;

pub(crate) const OVERLAY_ID: &str = "dialog.local-models";
static LOCAL_MODELS: Slot<LocalModels> = Slot::new();

/// How long typed text rests before it is searched.
const DEBOUNCE: f64 = 0.4;
/// How long Settings › Models waits before asking again for a runtime that has not answered.
const RETRY: f64 = 5.0;
const DEBOUNCE_KEY: WakeKey = WakeKey::new(0x6c6d_6465_626f_0000);
const RETRY_KEY: WakeKey = WakeKey::new(0x6c6d_7265_7472_0000);
pub(crate) const REGISTRIES: [&str; 2] = ["docker.io/", "hf.co/"];

#[derive(Default)]
pub(crate) struct LocalModels {
    runtimes: Runtimes,
    dialog: Dialog,
    attempt: u64,
}

#[derive(Default)]
enum Runtimes {
    #[default]
    Unknown,
    Asking(ServerKey),
    /// `again` is when to ask once more, while there are runtimes but none has answered.
    Known { server: ServerKey, list: Vec<LocalRuntime>, again: Option<f64> },
}

#[derive(Default)]
enum Dialog {
    #[default]
    Closed,
    Open(Box<Open>),
}

pub(crate) struct Open {
    server: ServerKey,
    dir: Option<String>,
    /// The runtimes that answered.
    pub(crate) runtimes: Vec<LocalRuntime>,
    pub(crate) search: TextEdit,
    pub(crate) page: Page,
}

pub(crate) enum Page {
    Results { query: String, list: List, typing: Typing },
    Variants { provider: String, repo: String, list: List },
    Pull(Pull),
}

pub(crate) enum Typing {
    Settled,
    Waiting { due: f64 },
}

pub(crate) enum List {
    Loading(u64),
    Ready(Vec<LocalModelEntry>),
    Failed(String),
}

pub(crate) struct Pull {
    pub(crate) runtime: LocalRuntime,
    pub(crate) model: String,
    attempt: u64,
    cancel: Arc<AtomicBool>,
    pub(crate) phase: Phase,
}

pub(crate) enum Phase {
    Running { status: String, completed: u64, total: u64 },
    Failed(String),
    Done { listed: bool },
}

pub(crate) enum Event {
    Typed(String),
    Elapsed,
    Listed { attempt: u64, result: Result<Vec<LocalModelEntry>, String> },
    /// A search result, to list its variants.
    Repo(String),
    Pull { provider: String, model: String },
    Pulled { attempt: u64, event: PullEvent },
}

enum Effect {
    Wake,
    Search { provider: String, query: String, attempt: u64 },
    Variants { provider: String, repo: String, attempt: u64 },
    Pull { provider: String, model: String, attempt: u64, cancel: Arc<AtomicBool> },
    Refresh,
}

impl Open {
    pub(crate) fn searcher(&self) -> Option<&LocalRuntime> {
        self.runtimes.iter().find(|r| r.search)
    }

    fn step(&mut self, event: Event, attempt: &mut u64, clock: f64) -> Option<Effect> {
        let mut next = || {
            *attempt += 1;
            *attempt
        };
        match event {
            Event::Typed(text) => {
                let provider = self.searcher().map(|r| r.provider_id.clone());
                let Page::Results { query, typing, .. } = &mut self.page else { return None };
                if provider.is_none() || *query == text.trim() {
                    *typing = Typing::Settled;
                    return None;
                }
                *typing = Typing::Waiting { due: clock + DEBOUNCE };
                Some(Effect::Wake)
            }
            Event::Elapsed => {
                let provider = self.searcher()?.provider_id.clone();
                let text = self.search.text.trim().to_owned();
                let Page::Results { query, list, typing } = &mut self.page else { return None };
                if !matches!(typing, Typing::Waiting { due } if *due <= clock) {
                    return None;
                }
                let attempt = next();
                (*query, *list, *typing) = (text.clone(), List::Loading(attempt), Typing::Settled);
                Some(Effect::Search { provider, query: text, attempt })
            }
            Event::Listed { attempt, result } => {
                if let Page::Results { list, .. } | Page::Variants { list, .. } = &mut self.page
                    && matches!(list, List::Loading(current) if *current == attempt)
                {
                    *list = match result {
                        Ok(items) => List::Ready(items),
                        Err(message) => List::Failed(message),
                    };
                }
                None
            }
            Event::Repo(repo) => {
                let provider = self.searcher()?.provider_id.clone();
                let attempt = next();
                self.page = Page::Variants { provider: provider.clone(), repo: repo.clone(), list: List::Loading(attempt) };
                Some(Effect::Variants { provider, repo, attempt })
            }
            Event::Pull { provider, model } => {
                let runtime = self.runtimes.iter().find(|r| r.provider_id == provider)?.clone();
                let attempt = next();
                let cancel = Arc::new(AtomicBool::new(false));
                let phase = Phase::Running { status: String::new(), completed: 0, total: 0 };
                self.page = Page::Pull(Pull { runtime, model: model.clone(), attempt, cancel: Arc::clone(&cancel), phase });
                Some(Effect::Pull { provider, model, attempt, cancel })
            }
            Event::Pulled { attempt, event } => {
                let Page::Pull(pull) = &mut self.page else { return None };
                if pull.attempt != attempt || !matches!(pull.phase, Phase::Running { .. }) {
                    return None;
                }
                match event {
                    PullEvent::Progress { status, completed, total } => {
                        pull.phase = Phase::Running { status, completed, total };
                        None
                    }
                    PullEvent::Failed(message) => {
                        pull.phase = Phase::Failed(message);
                        None
                    }
                    PullEvent::Success { listed } => {
                        pull.phase = Phase::Done { listed };
                        Some(Effect::Refresh)
                    }
                }
            }
        }
    }
}

impl App {
    pub(crate) fn local_models_open(&self) -> Option<&Open> {
        match &self.kernel.slots.get(&LOCAL_MODELS).dialog {
            Dialog::Open(open) => Some(open),
            Dialog::Closed => None,
        }
    }

    pub(crate) fn local_models_search_mut(&mut self) -> Option<&mut TextEdit> {
        match &mut self.kernel.slots.get_mut(&LOCAL_MODELS).dialog {
            Dialog::Open(open) => Some(&mut open.search),
            Dialog::Closed => None,
        }
    }

    /// Whether the server shown in Settings has a local runtime that can pull models.
    pub(crate) fn has_local_runtime(&self) -> bool {
        let shown = &self.settings_pages().server.key;
        matches!(&self.kernel.slots.get(&LOCAL_MODELS).runtimes,
            Runtimes::Known { server, list, .. } if server == shown && list.iter().any(|r| r.available))
    }

    pub(crate) fn show_local_models(&mut self, tx: &mut Tx) {
        let shown = self.settings_pages().server.key.clone();
        let Runtimes::Known { server, list, .. } = &self.kernel.slots.get(&LOCAL_MODELS).runtimes else { return };
        if *server != shown {
            return;
        }
        let runtimes: Vec<LocalRuntime> = list.iter().filter(|r| r.available).cloned().collect();
        let dir = directory(self, &shown);
        let slot = self.kernel.slots.get_mut(&LOCAL_MODELS);
        slot.attempt += 1;
        let attempt = slot.attempt;
        let provider = runtimes.iter().find(|r| r.search).map(|r| r.provider_id.clone());
        let list = if provider.is_some() { List::Loading(attempt) } else { List::Ready(Vec::new()) };
        slot.dialog = Dialog::Open(Box::new(Open {
            server: shown,
            dir,
            runtimes,
            search: TextEdit::new(""),
            page: Page::Results { query: String::new(), list, typing: Typing::Settled },
        }));
        if let Some(provider) = provider {
            run(self, Effect::Search { provider, query: String::new(), attempt }, tx);
        }
    }

    /// Back to the search from a variant list or a finished pull.
    pub(crate) fn local_models_back(&mut self, tx: &mut Tx) {
        let Dialog::Open(open) = &mut self.kernel.slots.get_mut(&LOCAL_MODELS).dialog else { return };
        // Due at once, unless nothing can search, where it would never be taken up.
        let typing = if open.searcher().is_some() { Typing::Waiting { due: 0.0 } } else { Typing::Settled };
        open.page = Page::Results { query: String::new(), list: List::Ready(Vec::new()), typing };
        self.local_models_event(Event::Elapsed, tx);
    }

    pub(crate) fn close_local_models(&mut self) {
        let slot = self.kernel.slots.get_mut(&LOCAL_MODELS);
        let Dialog::Open(open) = std::mem::take(&mut slot.dialog) else { return };
        let Page::Pull(pull) = open.page else { return };
        if !matches!(pull.phase, Phase::Running { .. }) {
            return;
        }
        pull.cancel.store(true, Ordering::Relaxed);
        let body = if pull.runtime.cancel_stops {
            t!("rune.localModels.cancelled", model = pull.model)
        } else {
            t!("rune.localModels.continuing", runtime = pull.runtime.name, model = pull.model)
        };
        self.toast_say(t!("rune.localModels.title").to_string(), body.to_string());
    }

    pub(crate) fn local_models_event(&mut self, event: Event, tx: &mut Tx) {
        let slot = self.kernel.slots.get_mut(&LOCAL_MODELS);
        let Dialog::Open(open) = &mut slot.dialog else { return };
        if let Some(effect) = open.step(event, &mut slot.attempt, tx.clock()) {
            run(self, effect, tx);
        }
    }
}

fn run(s: &mut App, effect: Effect, tx: &mut Tx) {
    let Some(open) = s.local_models_open() else { return };
    let (server, dir) = (open.server.clone(), open.dir.clone());
    match effect {
        Effect::Wake => {
            if let Page::Results { typing: Typing::Waiting { due }, .. } = open.page {
                tx.wake_at_key(DEBOUNCE_KEY, due);
            }
        }
        Effect::Search { provider, query, attempt } => {
            crate::servers::runtime::with_server(s, &server, |s| {
                s.job_async(move |srv| async move {
                    let result = srv.local_search(dir.as_deref(), &provider, &query).await;
                    listed(attempt, result.map_err(|e| e.to_string()))
                });
            });
        }
        Effect::Variants { provider, repo, attempt } => {
            crate::servers::runtime::with_server(s, &server, |s| {
                s.job_async(move |srv| async move {
                    let result = srv.local_variants(dir.as_deref(), &provider, &repo).await;
                    listed(attempt, result.map_err(|e| e.to_string()))
                });
            });
        }
        Effect::Pull { provider, model, attempt, cancel } => {
            let deliver = s.deliverer();
            crate::servers::runtime::with_server(s, &server, |s| {
                let Some(live) = s.live_server_cloned() else { return };
                live.pull_local_model(dir.as_deref(), &provider, &model, cancel, move |event| {
                    deliver(Box::new(move |s: &mut App, tx: &mut Tx| s.local_models_event(Event::Pulled { attempt, event }, tx)));
                });
            });
        }
        Effect::Refresh => {
            crate::servers::runtime::with_server(s, &server, |s| s.sync_catalogs(dir));
        }
    }
}

/// The app's directory, which only the server it is on knows.
fn directory(s: &App, server: &ServerKey) -> Option<String> {
    crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(s))
        .then(|| s.server_directory().map(str::to_owned))
        .flatten()
}

fn listed(attempt: u64, result: Result<Vec<LocalModelEntry>, String>) -> Apply {
    Box::new(move |s: &mut App, tx: &mut Tx| s.local_models_event(Event::Listed { attempt, result }, tx))
}

fn ask(s: &mut App, server: ServerKey) {
    s.kernel.slots.get_mut(&LOCAL_MODELS).runtimes = Runtimes::Asking(server.clone());
    let dir = directory(s, &server);
    let asked = server.clone();
    crate::servers::runtime::with_server(s, &server, |s| {
        s.job_async(move |srv| async move {
            // A server without the route, or with the feature off, offers nothing.
            let list = srv.local_runtimes(dir.as_deref()).await.unwrap_or_default();
            Box::new(move |s: &mut App, tx: &mut Tx| {
                if !matches!(&s.kernel.slots.get(&LOCAL_MODELS).runtimes, Runtimes::Asking(server) if *server == asked) {
                    return;
                }
                // An empty list is the feature being off, or plugins still loading: see `on_plugin_updated`.
                let again = (!list.is_empty() && !list.iter().any(|r| r.available)).then(|| tx.clock() + RETRY);
                if let Some(due) = again {
                    tx.wake_at_key(RETRY_KEY, due);
                }
                s.kernel.slots.get_mut(&LOCAL_MODELS).runtimes = Runtimes::Known { server: asked, list, again };
            }) as Apply
        });
    });
}

/// A cold location lists no runtimes until its plugins have loaded, so ask again when they change.
pub(crate) fn on_plugin_updated(s: &mut App) {
    if let Runtimes::Known { list, again, .. } = &mut s.kernel.slots.get_mut(&LOCAL_MODELS).runtimes
        && list.is_empty()
    {
        *again = Some(0.0);
    }
}

/// Asks for runtimes while Settings › Models is up, and searches text that has rested.
fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let shown = (s.settings_open() && matches!(s.settings_pages().page, SettingsPage::Models | SettingsPage::Roles))
        .then(|| s.settings_pages().server.key.clone());
    let clock = tx.clock();
    let state = s.kernel.slots.untracked(&LOCAL_MODELS);
    let due = matches!(&state.dialog, Dialog::Open(open)
        if matches!(open.page, Page::Results { typing: Typing::Waiting { due }, .. } if due <= clock));
    let stale = shown.filter(|shown| match &state.runtimes {
        Runtimes::Unknown => true,
        Runtimes::Asking(server) => server != shown,
        Runtimes::Known { server, again, .. } => server != shown || again.is_some_and(|again| again <= clock),
    });
    if !s.settings_open() && !matches!(state.runtimes, Runtimes::Unknown) {
        s.close_local_models();
        s.kernel.slots.get_mut(&LOCAL_MODELS).runtimes = Runtimes::Unknown;
        return true;
    }
    if let Some(server) = stale {
        ask(s, server);
        return true;
    }
    if due {
        s.local_models_event(Event::Elapsed, tx);
    }
    due
}

/// Kernel feature registration for the local models dialog.
pub struct LocalModelsFeature;

impl Feature<App> for LocalModelsFeature {
    fn id(&self) -> &'static str {
        "feature.local_models"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&LOCAL_MODELS);
        builder.register_overlay(
            OverlayRegistration::<App>::new(OVERLAY_ID)
                .with_is_open(|s| s.local_models_open().is_some())
                .with_render(crate::overlays::layer::DIALOG, |s, cx| view::layer(s, &crate::palette::pal(s.dark(cx)), cx))
                .with_dismiss(|s, tx| {
                    tx.instant();
                    s.close_local_models();
                }),
        );
        builder.schedule(crate::tick::stage::INGEST_LOCAL, "local_models.poll", |s, _, tx| poll(s, tx));
    }
}
