//! Search and manage sessions in the current location or across projects.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::PathBuf;

use opencode_api::client::Client;
use opencode_api::generated::{
    LocationPublicInfo, Project, SessionGetInput, SessionInfo, SessionListInput, SessionListInputOrder,
    SessionRemoveInput,
};
use opencode_local::cli_config::TabsScope;
use opencode_store::state::State as Store;
use opencode_store::{Location, SessionStatus};
use opencode_tui_ui::dialog::DIALOG_LIST_INSET;
use opencode_tui_ui::motion::Spinner;
use opencode_tui_ui::path::{Flavor, relative};
use opencode_tui_ui::select::{FooterHint, Gutter, Select, SelectAction};
use opencode_util::time::{self, Zone};

use crate::prelude::*;

/// `limit` of every list read.
const LIMIT: i64 = 50;
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(150);

pub fn show(tui: &Tui) {
    let all_projects = load_all_projects(tui);
    let list = Rc::new(List {
        tui: tui.weak(),
        title: View::new(&tui.app).row(),
        select: RefCell::new(None),
        state: RefCell::new(State {
            filter: String::new(),
            search: String::new(),
            to_delete: None,
            all_projects,
            loading: true,
            results: None,
            request: 0,
        }),
        timer: Cell::new(None),
    });
    let current = match &*tui.route() {
        Route::Session { id } => Some(id.clone()),
        _ => None,
    };
    let built = list.clone();
    tui.dialogs.replace(
        move |cx| {
            let list = built.clone();
            let weak = Rc::downgrade(&list);
            let mut props = SelectProps::dynamic(
                "Sessions",
                Rc::new(bind!(weak, |list, filter: &str| {
                    list.state.borrow_mut().filter = filter.to_owned();
                    list.options()
                })),
            );
            props.title_view = Some(list.title.as_any());
            props.search_in_title = true;
            props.title_placeholder = Some(list.placeholder());
            props.skip_filter = true;
            props.current = current.clone();
            props.focus_current = false;
            props.preserve_selection = true;
            props.on_filter = Some(Rc::new(bind!(weak, |list, _: &str| list.debounce_search())));
            props.on_move = Some(Rc::new(bind!(weak, |list, _: &SelectOption<SessionID>| {
                if list.state.borrow_mut().to_delete.take().is_some() {
                    list.refresh_later();
                }
            })));
            props.on_select = Some(Rc::new(bind!(weak, |list, option: &SelectOption<SessionID>| {
                let Some(tui) = list.tui.upgrade() else { return };
                let id = option.value.clone();
                let location = list.session_location(&tui, &id);
                let app = tui.app.clone();
                app.defer(bind!(tui, |tui, _| {
                    // Closed first, so the new view takes the focus.
                    tui.dialogs.clear();
                    if let Some(location) = location {
                        crate::features::location::set(&tui, location);
                    }
                    tui.show_session(id);
                }));
            })));
            let tabs = list.tui.upgrade().is_some_and(|tui| tui.config().tabs.enabled);
            props.actions = vec![
                SelectAction {
                    hidden: tabs,
                    ..SelectAction::new(
                        "session.pin.toggle",
                        "pin/unpin",
                        bind!(weak, |list, option: &SelectOption<SessionID>| list.toggle_pin(&option.value)),
                    )
                },
                SelectAction::new(
                    "session.delete",
                    "delete",
                    bind!(weak, |list, option: &SelectOption<SessionID>| list.delete(&option.value)),
                ),
                SelectAction::new(
                    "session.rename",
                    "rename",
                    bind!(weak, |list, option: &SelectOption<SessionID>| {
                        let Some(tui) = list.tui.upgrade() else { return };
                        let id = option.value.clone();
                        // The row title may be the delete confirmation prompt, so prefill from the session itself.
                        let initial = list.session_title(&tui, &id);
                        let app = tui.app.clone();
                        app.defer(bind!(tui, |tui, _| crate::dialogs::rename::show(&tui, id, initial)));
                    }),
                ),
            ];
            props.bindings = vec![
                TuiCommand::inline("ctrl+a", bind!(weak, |list, _, _| list.toggle_all_projects()))
                    .title(if all_projects { "Show current directory sessions" } else { "Show all project sessions" })
                    .group("Dialog"),
            ];
            props.dynamic_hints = Some(Rc::new(bind!(weak, |list| list.hints())));
            let empty: Rc<dyn Fn() -> AnyWidget> = Rc::new({
                let weak = weak.clone();
                let app = cx.app.clone();
                let theme = cx.theme.clone();
                move || {
                    let (message, error) = weak.upgrade().map(|list| list.search_state()).unwrap_or_default();
                    View::new(&app)
                        .padding_x(DIALOG_LIST_INSET)
                        .child(&Text::new(&app, message).fg(if error {
                            theme.text.feedback.error.base
                        } else {
                            theme.text.muted
                        }))
                        .as_any()
                }
            });
            props.empty_view = Some(empty.clone());
            props.no_match_view = Some(empty);
            let (view, select) = select::select(cx, props);
            *list.select.borrow_mut() = Some(select);
            list.render_title(&cx.theme);
            if let Some(tui) = list.tui.upgrade() {
                cx.on_close(tui.follow(&list, |list, tui, changes| list.sync(tui, changes)));
                let id = tui.app.on_message(bind!(weak, |list, _, _: &pins::Reloaded| list.refresh()));
                let app = tui.app.clone();
                cx.on_close(Disposer::new(move || {
                    app.remove_handler(id);
                }));
            }
            // The dialog owns the list; handlers hold weak references.
            cx.on_dismiss(move || {
                if let Some(timer) = list.timer.take() {
                    list.app().map(|app| app.cancel_timer(timer));
                }
                list.select.borrow_mut().take();
            });

            view
        },
        None,
        DialogOptions::new(DialogSize::Large),
    );
    list.load();
}

struct List {
    tui: Weak<Tui>,
    /// `titleView`: "Sessions", then " for <project>" while scoped to one project.
    title: View,
    select: RefCell<Option<Select<SessionID>>>,
    state: RefCell<State>,
    timer: Cell<Option<TimerId>>,
}

struct State {
    filter: String,
    search: String,
    /// The session the first delete press marked.
    to_delete: Option<SessionID>,
    all_projects: bool,
    loading: bool,
    /// The newest finished read (`searchResults.latest`).
    results: Option<Results>,
    /// Numbers reads, so only the newest one lands.
    request: u64,
}

#[derive(Clone)]
struct Results {
    query: String,
    all_projects: bool,
    sessions: Vec<SessionInfo>,
    error: bool,
}

impl List {
    fn app(&self) -> Option<App> {
        self.tui.upgrade().map(|tui| tui.app.clone())
    }

    /// The picker location's info and the projects into the store, then the first read. The list follows the
    /// store's projects and location info while it is open.
    fn load(self: &Rc<Self>) {
        let Some(tui) = self.tui.upgrade() else { return };
        let reads = futures_util::future::join(
            tui.data.location_sync_info(Some(&picker_location(&tui))),
            tui.data.project_sync(),
        );
        tui.app.spawn(reads, bind!(self, |list, _, _| list.fetch()));
    }

    /// Repaints after each store flush that touched the projects or the picker location.
    fn sync(&self, tui: &Tui, changes: &Changes) {
        // A pin read or side-thread lookup meanwhile updates the list, as `sessionMap` follows the store.
        let pin = !tui.config().tabs.enabled && pins::list(tui).iter().any(|id| changes.has(id, Touched::INFO));
        let side = changes.sessions()
            && tui.data.read(|store| {
                store
                    .sessions()
                    .into_iter()
                    .any(|session| store.side_parent(&session.id).is_some() && changes.has(&session.id, Touched::INFO))
            });
        if pin || side || changes.projects() || changes.location(&picker_location(tui)) {
            self.refresh();
        }
    }

    fn fetch(self: &Rc<Self>) {
        let Some(tui) = self.tui.upgrade() else { return };
        let (query, all_projects, request) = {
            let mut state = self.state.borrow_mut();
            state.request += 1;
            state.loading = true;
            (state.search.trim().to_owned(), state.all_projects, state.request)
        };
        self.refresh();
        let client = tui.data.client().clone();
        let picker = picker_location(&tui);
        let input = tui.data.read(|store| {
            let location = store.location(Some(&picker))?.info.as_ref()?;
            Some(list_input(location, &query, all_projects))
        });
        let read_query = query.clone();
        tui.app.spawn(
            async move { read(&client, &input?, &read_query).await },
            bind!(self, |list, _, sessions| {
                {
                    let mut state = list.state.borrow_mut();
                    if state.request != request {
                        return;
                    }
                    state.loading = false;
                    state.results = Some(Results {
                        query,
                        all_projects,
                        error: sessions.is_none(),
                        sessions: sessions.unwrap_or_default(),
                    });
                }
                list.refresh();
            }),
        );
    }

    fn debounce_search(self: &Rc<Self>) {
        let Some(app) = self.app() else { return };
        if let Some(timer) = self.timer.take() {
            app.cancel_timer(timer);
        }
        self.timer.set(Some(app.set_timeout(
            SEARCH_DEBOUNCE,
            bind!(self, |list, _| {
                list.timer.set(None);
                let changed = {
                    let mut state = list.state.borrow_mut();
                    let next = state.filter.clone();
                    let changed = next.trim() != state.search.trim();
                    state.search = next;
                    changed
                };
                // A resource refetches only when its source changes; the trimmed query is the source.
                if changed {
                    list.fetch();
                    return;
                }
                list.refresh();
            }),
        )));
    }

    fn toggle_all_projects(self: &Rc<Self>) {
        let all_projects = {
            let mut state = self.state.borrow_mut();
            state.all_projects = !state.all_projects;
            state.all_projects
        };
        if let Some(tui) = self.tui.upgrade()
            && let Some(storage) = tui.storage()
        {
            let initial = json!({ "allProjects": tui.config().tabs.scope != TabsScope::Cwd });
            tui.app.runtime().spawn_blocking(move || {
                let result = storage.update("session-list", &initial, |draft| {
                    if let Value::Object(map) = draft {
                        map.insert("allProjects".into(), Value::Bool(all_projects));
                    }
                });
                if let Err(error) = result {
                    log::warn!("failed to save session-list: {error}");
                }
            });
        }
        self.fetch();
    }

    fn toggle_pin(self: &Rc<Self>, id: &SessionID) {
        let Some(tui) = self.tui.upgrade() else { return };
        pins::toggle(&tui, id);
        self.refresh();
    }

    fn delete(self: &Rc<Self>, id: &SessionID) {
        let Some(tui) = self.tui.upgrade() else { return };
        if self.state.borrow().to_delete.as_ref() != Some(id) {
            self.state.borrow_mut().to_delete = Some(id.clone());
            self.refresh_later();
            return;
        }
        let client = tui.data.client().clone();
        let input = SessionRemoveInput { session_id: id.clone() };
        let toasts = tui.weak();
        let id = id.clone();
        tui.app.spawn(
            async move { client.session_remove(&input).await },
            bind!(self, |list, _, result| {
                match result {
                    Ok(()) => {
                        if let Some(results) = &mut list.state.borrow_mut().results {
                            results.sessions.retain(|session| session.id != id);
                        }
                    }
                    Err(error) => {
                        list.state.borrow_mut().to_delete = None;
                        if let Some(tui) = toasts.upgrade() {
                            tui.toasts.show(
                                ToastOptions::new(Variant::Error, format!("Failed to delete session: {error}"))
                                    .duration(Duration::from_millis(5000)),
                            );
                        }
                    }
                }
                list.refresh();
            }),
        );
    }

    /// Refreshes after the current select handler returns.
    fn refresh_later(self: &Rc<Self>) {
        let Some(app) = self.app() else { return };
        app.defer(bind!(self, |list, _| list.refresh()));
    }

    fn refresh(&self) {
        let select = self.select.borrow().clone();
        if let Some(select) = select {
            select.set_options(self.options());
        }
        if let Some(tui) = self.tui.upgrade() {
            self.render_title(&dialog_theme(&tui));
        }
    }

    fn render_title(&self, theme: &Theme) {
        let Some(app) = self.app() else { return };
        self.title.clear();
        self.title.add(&Text::new(&app, "Sessions").fg(theme.text.base).bold());
        let name = self.project_name();
        if !self.state.borrow().all_projects && !name.is_empty() {
            self.title.add(&Text::new(&app, format!(" for {name}")).fg(theme.text.muted));
        }
        let select = self.select.borrow().clone();
        if let Some(select) = select {
            select.set_placeholder(&self.placeholder());
        }
    }

    fn placeholder(&self) -> String {
        let name = self.project_name();
        if !self.state.borrow().all_projects && !name.is_empty() {
            return format!("Search sessions in {name}");
        }
        "Search sessions".to_owned()
    }

    fn project_name(&self) -> String {
        let Some(tui) = self.tui.upgrade() else { return String::new() };
        let picker = picker_location(&tui);
        let name = tui.data.read(|store| {
            let current = store.location(Some(&picker))?.info.as_ref()?;
            project_name(store.project(&current.project.id))
        });
        name.unwrap_or_default()
    }

    fn session_title(&self, tui: &Tui, id: &SessionID) -> Option<String> {
        let picker = picker_location(tui);
        tui.data.read(|store| {
            let location = store.location(Some(&picker)).and_then(|data| data.info.as_ref());
            self.sessions(store, location).iter().find(|session| &session.id == id).or(store.session(id)).map(title)
        })
    }

    fn session_location(&self, tui: &Tui, id: &SessionID) -> Option<Location> {
        let picker = picker_location(tui);
        tui.data.read(|store| {
            let location = store.location(Some(&picker)).and_then(|data| data.info.as_ref());
            // A pin the list left out is a row too.
            self.sessions(store, location)
                .iter()
                .find(|session| &session.id == id)
                .or(store.session(id))
                .map(|session| Location::from(&session.location))
        })
    }

    /// `sessions()`: the read's results, or the loaded sessions while a read is pending or failed.
    fn sessions(&self, store: &Store, location: Option<&LocationPublicInfo>) -> Vec<SessionInfo> {
        let state = self.state.borrow();
        let query = state.filter.trim();
        let local = || local_sessions(store, &state, location, query);
        if query != state.search.trim() {
            return state.results.as_ref().map_or_else(local, |results| results.sessions.clone());
        }
        if state.loading {
            return state.results.as_ref().map(|results| results.sessions.clone()).unwrap_or_default();
        }
        match &state.results {
            Some(results) if results.query == query && results.all_projects == state.all_projects && !results.error => {
                results.sessions.clone()
            }
            _ => local(),
        }
    }

    fn search_state(&self) -> (String, bool) {
        let state = self.state.borrow();
        let query = state.filter.trim();
        if query != state.search.trim() || state.loading {
            let message = if query.is_empty() { "Loading sessions…" } else { "Searching sessions…" };
            return (message.into(), false);
        }
        if let Some(results) = &state.results
            && results.query == query
            && results.error
        {
            let message = if query.is_empty() {
                "Could not load sessions."
            } else {
                "Could not search sessions. Change the search to try again."
            };
            return (message.into(), true);
        }
        let message = if query.is_empty() { "No sessions available" } else { "No sessions found" };
        (message.into(), false)
    }

    fn hints(&self) -> Vec<FooterHint> {
        let all = self.state.borrow().all_projects;
        vec![FooterHint {
            title: if all { "current directory" } else { "all projects" }.into(),
            label: "ctrl+a".into(),
            group: None,
        }]
    }

    fn options(&self) -> Vec<SelectOption<SessionID>> {
        let Some(tui) = self.tui.upgrade() else { return Vec::new() };
        let theme = dialog_theme(&tui);
        let tabs = tui.config().tabs.enabled;
        let pinned_ids = if tabs { Vec::new() } else { pins::list(&tui) };
        let slots: HashMap<SessionID, usize> = if tabs {
            HashMap::new()
        } else {
            pins::slots(&tui).into_iter().enumerate().map(|(index, id)| (id, index + 1)).collect()
        };
        let delete_key = tui.keymap.shortcut("session.delete").unwrap_or_default();
        let to_delete = self.state.borrow().to_delete.clone();
        let exact_id = crate::features::session_links::parse_id(&self.state.borrow().filter).map(str::to_owned);
        let picker = picker_location(&tui);
        tui.data.read(|store| {
            let location = store.location(Some(&picker)).and_then(|data| data.info.as_ref());
            let mut sessions: Vec<SessionInfo> = self
                .sessions(store, location)
                .into_iter()
                .filter(|session| {
                    (session.parent_id.is_none() && store.side_parent(&session.id).is_none())
                        || exact_id.as_deref() == Some(session.id.as_str())
                })
                .collect();
            // Pins are global, even when the current directory or page excludes them.
            let search = self.state.borrow().filter.trim().to_lowercase();
            for id in &pinned_ids {
                let Some(pin) = store.session(id) else { continue };
                if sessions.iter().any(|session| &session.id == id)
                    || pin.parent_id.is_some()
                    || store.side_parent(id).is_some()
                    || pin.time.archived.is_some()
                    || !(search.is_empty() || matches(pin, &search))
                {
                    continue;
                }
                sessions.push(pin.clone());
            }
            let by_id: HashMap<&SessionID, &SessionInfo> =
                sessions.iter().map(|session| (&session.id, session)).collect();
            let pinned: Vec<&SessionID> = pinned_ids.iter().filter(|id| by_id.contains_key(id)).collect();
            let pinned_set: HashSet<&SessionID> = pinned.iter().copied().collect();
            let today = date_string(now_ms());
            let option = |session: &SessionInfo, category: String| {
                let project = store.project(&session.project_id);
                let deleting = to_delete.as_ref() == Some(&session.id);
                let mut option = SelectOption::new(
                    if deleting { format!("Press {delete_key} again to confirm") } else { title(session) },
                    session.id.clone(),
                )
                .category(category);
                option.footer = footer(session, project);
                if deleting {
                    option.bg = Some(theme.background.action.destructive.focused);
                    option.fg = Some(theme.text.action.destructive.focused);
                }
                let attention = attention(store, &session.id);
                let slot = slots.get(&session.id).copied();
                option.gutter = status_gutter(
                    &theme,
                    attention,
                    attention.is_none() && running(store, &session.id),
                    slot.map(|slot| {
                        let color = theme.accent().step(200);
                        Rc::new(move |app: &App, _: Color| Text::new(app, slot.to_string()).fg(color).as_any())
                            as Gutter
                    }),
                );
                option
            };
            let mut options: Vec<SelectOption<SessionID>> =
                pinned.iter().map(|id| option(by_id[id], "Pinned".into())).collect();
            options.extend(sessions.iter().filter(|session| !pinned_set.contains(&session.id)).map(|session| {
                let date = date_string(session.time.updated);
                option(session, if date == today { "Today".into() } else { date })
            }));
            options
        })
    }
}

pub fn dialog_theme(tui: &Tui) -> Theme {
    tui.page().surface(opencode_tui_ui::theme::Surface::Dialog)
}

fn local_sessions(
    store: &Store,
    state: &State,
    location: Option<&LocationPublicInfo>,
    query: &str,
) -> Vec<SessionInfo> {
    let raw = query.trim();
    if let Some(exact) =
        crate::features::session_links::parse_id(raw).and_then(|id| store.session(&SessionID(id.to_owned())))
    {
        return vec![exact.clone()];
    }
    let query = raw.to_lowercase();
    store
        .sessions()
        .into_iter()
        .filter(|session| {
            session.time.archived.is_none()
                && (state.all_projects
                    || location.is_some_and(|current| {
                        session.project_id == current.project.id && session.location.directory == current.directory
                    }))
        })
        .filter(|session| {
            query.is_empty()
                || (session.parent_id.is_none() && store.side_parent(&session.id).is_none() && matches(session, &query))
        })
        .cloned()
        .collect()
}

fn matches(session: &SessionInfo, query: &str) -> bool {
    title(session).to_lowercase().contains(query) || session.id.0.to_lowercase().contains(query)
}

fn list_input(location: &LocationPublicInfo, query: &str, all_projects: bool) -> SessionListInput {
    let mut input = SessionListInput {
        search: (!query.is_empty()).then(|| query.to_owned()),
        limit: Some(LIMIT),
        order: Some(SessionListInputOrder::Desc),
        parent_id: Some(None),
        archived: Some(false),
        ..SessionListInput::default()
    };
    if all_projects {
        return input;
    }
    if location.project.id.0 == "global" {
        input.directory = Some(location.directory.clone());
        return input;
    }
    input.project = Some(location.project.id.clone());
    input.subpath =
        Some(relative(location.project.directory.as_str(), location.directory.as_str()).replace('\\', "/").into());
    input
}

async fn read(client: &Client, input: &SessionListInput, query: &str) -> Option<Vec<SessionInfo>> {
    let exact_id = crate::features::session_links::parse_id(query).map(|id| SessionID(id.to_owned()));
    let exact = async {
        let id = exact_id?;
        client.session_get(&SessionGetInput { session_id: id.clone() }).await.ok().filter(|session| session.id == id)
    };
    let (listed, exact) = futures_util::future::join(client.session_list(input), exact).await;
    let listed = listed.ok()?.data;
    Some(match exact {
        Some(exact) => {
            std::iter::once(exact.clone()).chain(listed.into_iter().filter(|session| session.id != exact.id)).collect()
        }
        None => listed,
    })
}

fn picker_location(tui: &Tui) -> Location {
    let session = match &*tui.route() {
        Route::Session { id } => {
            tui.data.read(|state| state.session(&id).map(|session| Location::from(&session.location)))
        }
        _ => None,
    };
    session.unwrap_or_else(|| crate::features::location::active(tui))
}

fn load_all_projects(tui: &Tui) -> bool {
    let initial = tui.config().tabs.scope != TabsScope::Cwd;
    tui.storage()
        .and_then(|storage| storage.load("session-list", &json!({})).ok())
        .and_then(|value| value.get("allProjects").and_then(Value::as_bool))
        .unwrap_or(initial)
}

fn footer(session: &SessionInfo, project: Option<&Project>) -> Option<String> {
    let directory = session.location.directory.as_str();
    let root = match &session.subpath {
        Some(subpath) => {
            let ups = subpath.as_str().split('/').count();
            Cow::Owned(resolve_up(Flavor::NATIVE, directory, ups))
        }
        None => Cow::Borrowed(directory),
    };
    let from = project.map_or(&*root, |project| project.canonical.as_str());
    let relative = relative(from, &root);
    (relative.starts_with("..") || Flavor::NATIVE.is_absolute(&relative))
        .then(|| select::truncate(basename(&relative), 25))
}

pub fn title(session: &SessionInfo) -> String {
    if let Some(title) = &session.title {
        return title.clone();
    }
    let kind = if session.parent_id.is_some() { "Child" } else { "New" };
    let created = time::iso(session.time.created as i64).or_else(|| time::iso(0)).unwrap_or_default();
    format!("{kind} session - {created}")
}

pub fn project_name(project: Option<&Project>) -> Option<String> {
    let canonical = project.map_or("", |project| project.canonical.as_str());
    if canonical == "/" {
        return None;
    }
    project
        .and_then(|project| project.name.clone())
        .filter(|name| !name.is_empty())
        .or_else(|| Some(basename(canonical).to_owned()))
}

pub fn session_label(session: &SessionInfo, project: Option<&Project>) -> String {
    let name = project_name(project).unwrap_or_default();
    let base = basename(session.location.directory.as_str());
    if !name.is_empty()
        && Some(session.location.directory.as_str()) != project.map(|project| project.canonical.as_str())
        && name.to_lowercase() != base.to_lowercase()
    {
        format!("{name} · {base}")
    } else if name.is_empty() {
        base.to_owned()
    } else {
        name
    }
}

/// `sessionTabs.status(id).attention` as `sessionStatusGutter` marks it: `!` while a family member waits on a
/// permission, else `?` while one waits on a form.
pub fn attention(store: &Store, id: &SessionID) -> Option<char> {
    crate::tabs::status(store, id, 0).attention.map(|attention| match attention {
        crate::tabs::Attention::Permission => '!',
        crate::tabs::Attention::Question => '?',
    })
}

pub fn running(store: &Store, id: &SessionID) -> bool {
    store.status(id) == SessionStatus::Running
        || store.family(id).iter().any(|member| store.status(member) == SessionStatus::Running)
}

pub fn status_gutter(
    theme: &Theme,
    attention: Option<char>,
    running: bool,
    fallback: Option<Gutter>,
) -> Option<Gutter> {
    if let Some(mark) = attention {
        let (focused, warning) = (theme.text.action.primary.focused, theme.text.feedback.warning.base);
        return Some(Rc::new(move |app: &App, color: Color| {
            Text::new(app, mark.to_string()).fg(if color == focused { color } else { warning }).bold().as_any()
        }));
    }
    if running {
        return Some(Rc::new(|app: &App, color: Color| Spinner::new(app).color(color).as_any()));
    }
    fallback
}

pub fn date_string(ms: f64) -> String {
    Zone::Local.at(ms as i64).or_else(|| Zone::Local.at(0)).unwrap_or_default().date_string()
}

pub fn now_ms() -> f64 {
    time::now_ms() as f64
}

pub fn basename(path: &str) -> &str {
    Flavor::NATIVE.basename(path)
}

fn resolve_up(flavor: Flavor, directory: &str, ups: usize) -> String {
    let root = if flavor == Flavor::Windows { "\\" } else { "/" };
    let paths: Vec<&str> = [root, directory].into_iter().chain(std::iter::repeat_n("..", ups)).collect();
    flavor.resolve(&paths)
}

/// Pinned sessions in `<state>/session.json`, shared across clients. Keep writes ordered for each state directory.
pub mod pins {
    use std::sync::OnceLock;

    use opencode_local::serial::Serial;
    use opencode_local::watch;

    use super::*;

    thread_local! {
        static PINS: RefCell<HashMap<Option<PathBuf>, Vec<SessionID>>> = RefCell::default();
        /// Counts this client's changes, so a read from before one never replaces it.
        static EDITS: Cell<u64> = const { Cell::new(0) };
    }

    /// The watch saw `session.json` change.
    struct FileChanged;

    /// Another client's change replaced the list.
    pub(super) struct Reloaded;

    fn writer() -> &'static Serial {
        static WRITER: OnceLock<Serial> = OnceLock::new();
        WRITER.get_or_init(|| Serial::new("session.json"))
    }

    /// Follows the pins other clients save.
    pub(crate) fn install(tui: &Rc<Tui>) {
        let Some(state) = tui.state_dir() else { return };
        tui.app.on_message(bind!(tui, |tui, _, _: &FileChanged| reload(&tui)));
        let proxy = tui.app.proxy();
        *tui.pins_watch.borrow_mut() = watch::watch(
            &state,
            |name| name == "session.json",
            watch::DEBOUNCE,
            move || {
                let _ = proxy.send(FileChanged);
            },
        );
    }

    /// Reads the file after this client's queued writes, and again when a pin changed here meanwhile.
    fn reload(tui: &Tui) {
        let Some(state) = tui.state_dir() else { return };
        let edits = EDITS.get();
        let (send, read) = tokio::sync::oneshot::channel();
        writer().run({
            let state = state.clone();
            move || {
                let _ = send.send(opencode_local::pins::load(&state));
            }
        });
        let weak = tui.weak();
        tui.app.spawn(
            read,
            bind!(weak, |tui, _, read| {
                let Ok(read) = read else { return };
                if EDITS.get() != edits {
                    return reload(&tui);
                }
                let read: Vec<SessionID> = read.into_iter().map(SessionID).collect();
                if list(&tui) == read {
                    return;
                }
                PINS.with(|pins| pins.borrow_mut().insert(Some(state), read));
                crate::features::quick_switch::read_pins(&tui);
                let _ = tui.app.proxy().send(Reloaded);
            }),
        );
    }

    /// The pinned session IDs, oldest pin first.
    pub fn list(tui: &Tui) -> Vec<SessionID> {
        let key = tui.state_dir();
        PINS.with(|pins| {
            pins.borrow_mut()
                .entry(key.clone())
                .or_insert_with(|| {
                    key.as_deref()
                        .map(opencode_local::pins::load)
                        .unwrap_or_default()
                        .into_iter()
                        .map(SessionID)
                        .collect()
                })
                .clone()
        })
    }

    pub fn slots(tui: &Tui) -> Vec<SessionID> {
        let pinned = list(tui);
        tui.data.read(|state| {
            pinned
                .into_iter()
                .filter(|id| {
                    state.session(id).is_some_and(|session| {
                        session.parent_id.is_none()
                            && state.side_parent(id).is_none()
                            && session.time.archived.is_none()
                    })
                })
                .take(9)
                .collect()
        })
    }

    pub fn toggle(tui: &Tui, id: &SessionID) {
        let pinned = !list(tui).contains(id);
        set(tui, id, pinned);
    }

    /// `prune` on `session.deleted`: the file loses the pin even when only another client had it.
    pub fn prune(tui: &Tui, id: &SessionID) {
        set(tui, id, false);
    }

    fn set(tui: &Tui, id: &SessionID, pinned: bool) {
        let mut list = list(tui);
        list.retain(|pin| pin != id);
        if pinned {
            list.push(id.clone());
        }
        let key = tui.state_dir();
        PINS.with(|pins| pins.borrow_mut().insert(key.clone(), list));
        EDITS.set(EDITS.get() + 1);
        // A pin from a search result is not in the store yet.
        crate::features::quick_switch::read_pins(tui);
        let Some(state) = key else { return };
        let id = id.0.clone();
        writer().run(move || {
            if let Err(error) = opencode_local::pins::set(&state, &id, pinned) {
                log::warn!("failed to save session.json: {error}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Windows roots, which no test on another system reaches.
    #[test]
    fn windows_paths_resolve_up_to_the_drive() {
        assert_eq!(resolve_up(Flavor::Windows, "C:\\a\\b/c", 2), "C:\\a");
        assert_eq!(resolve_up(Flavor::Windows, "C:\\a", 3), "C:\\");
    }
}
