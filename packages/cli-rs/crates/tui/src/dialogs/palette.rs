//! Command palette: reachable commands, settings while filtering, and direct session ID navigation.

use opencode_api::generated::{SessionGetInput, SessionInfo};
use opencode_store::Location;
use opencode_tui_ui::dialog::Dialogs;
use opencode_tui_ui::palette::{self, Lookup, Run};
use opencode_tui_ui::select::Select;

use super::session_list::{session_label, title};
use crate::features::session_links;
use crate::prelude::*;

pub fn show(tui: &Tui) {
    // A slash command waits for the session's pending interrupts, as a typed one does.
    let run: Run = Rc::new(bind!(tui, |tui, id: &str| {
        let slash = tui.keymap.commands().into_iter().any(|command| command.id == id && command.slash.is_some());
        let session = match &*tui.route() {
            Route::Session { id } if slash => Some(id.clone()),
            _ => None,
        };
        let id = id.to_owned();
        tui.prompt.after_interrupts(&tui, session.as_ref(), move |tui| {
            tui.keymap.dispatch(&id, None);
        });
    }));
    let palette = Rc::new(Palette {
        tui: tui.weak(),
        select: RefCell::new(None),
        settings: crate::dialogs::settings::palette_options(tui),
        state: RefCell::new(State::default()),
    });
    tui.dialogs.replace(
        move |cx| {
            let (view, select) =
                palette::palette(cx, palette.settings.clone(), Some(&run), Some(palette.clone() as Rc<dyn Lookup>));
            *palette.select.borrow_mut() = Some(select);
            if let Some(tui) = palette.tui.upgrade() {
                cx.on_close(tui.follow(&palette, |palette, _, changes| {
                    if (changes.projects() || changes.sessions()) && !palette.state.borrow().filter.is_empty() {
                        palette.refresh();
                    }
                }));
            }
            let owner = palette.clone();
            cx.on_close(Disposer::new(move || {
                owner.select.borrow_mut().take();
            }));
            view
        },
        None,
        DialogOptions::default(),
    );
}

struct Palette {
    tui: Weak<Tui>,
    select: RefCell<Option<Select<String>>>,
    settings: Vec<SelectOption<String>>,
    state: RefCell<State>,
}

#[derive(Default)]
struct State {
    filter: String,
    requested: Option<SessionID>,
    loading: bool,
    matched: Option<SessionInfo>,
    request: u64,
}

impl Lookup for Palette {
    fn options(&self, filter: &str) -> Vec<SelectOption<String>> {
        self.session_option(filter).into_iter().collect()
    }

    fn on_filter(self: Rc<Self>, filter: &str) {
        let Some(tui) = self.tui.upgrade() else { return };
        let next = session_id(&tui, filter);
        let fetch_id = next.filter(|id| tui.data.read(|store| store.session(id).is_none()));
        let request = {
            let mut state = self.state.borrow_mut();
            state.filter = filter.to_owned();
            if fetch_id == state.requested {
                return;
            }
            state.requested = fetch_id.clone();
            state.request += 1;
            state.matched = None;
            state.loading = fetch_id.is_some();
            fetch_id.is_some().then_some(state.request)
        };
        let (Some(id), Some(request)) = (fetch_id, request) else { return };
        let client = tui.data.client().clone();
        tui.app.spawn(
            async move {
                client
                    .session_get(&SessionGetInput { session_id: id.clone() })
                    .await
                    .ok()
                    .filter(|session| session.id == id)
            },
            bind!(self, |palette, _, session| {
                {
                    let mut state = palette.state.borrow_mut();
                    if state.request != request {
                        return;
                    }
                    state.loading = false;
                    state.matched = session;
                }
                palette.refresh();
            }),
        );
    }

    fn no_match(&self) -> &'static str {
        let searching = self.tui.upgrade().is_some_and(|tui| {
            let state = self.state.borrow();
            state.loading && session_id(&tui, &state.filter).is_some()
        });
        if searching { "Searching session…" } else { "No results found" }
    }
}

impl Palette {
    fn matched_session(&self, tui: &Tui, filter: &str) -> Option<SessionInfo> {
        let id = session_id(tui, filter)?;
        if let Some(local) = tui.data.read(|store| store.session(&id).cloned()) {
            return Some(local);
        }
        self.state.borrow().matched.as_ref().filter(|session| session.id == id).cloned()
    }

    fn session_option(&self, filter: &str) -> Option<SelectOption<String>> {
        let tui = self.tui.upgrade()?;
        let session = self.matched_session(&tui, filter)?;
        let label = tui.data.read(|store| session_label(&session, store.project(&session.project_id)));
        let kind = if session.time.archived.is_some() { "Archived session" } else { "Session" };
        let search_footer =
            if label.is_empty() { kind.to_owned() } else { format!("{kind} · {}", select::truncate(&label, 30)) };
        let id = session.id.clone();
        let location = Location::from(&session.location);
        let weak = tui.weak();
        let mut option = SelectOption::new(title(&session), format!("session:{}", session.id.0))
            .category("Session")
            .search_text(filter.trim())
            .on_select(move |_: &Dialogs| {
                let Some(tui) = weak.upgrade() else { return };
                let id = id.clone();
                let location = location.clone();
                tui.app.defer(bind!(tui, |tui, _| {
                    tui.dialogs.clear();
                    crate::features::location::set(&tui, location);
                    tui.show_session(id);
                }));
            });
        option.search_footer = Some(search_footer);
        Some(option)
    }

    fn refresh(&self) {
        let select = self.select.borrow().clone();
        if let Some(select) = select {
            select.reload();
        }
    }
}

fn session_id(tui: &Tui, filter: &str) -> Option<SessionID> {
    let trimmed = filter.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(id) = session_links::parse_id(trimmed) {
        return Some(SessionID(id.to_owned()));
    }
    let id = SessionID(trimmed.to_owned());
    tui.data.read(|store| store.session(&id).is_some()).then_some(id)
}
