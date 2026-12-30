//! Session-family permission requests and their prompt, denial, and auto-accept paths.

use std::collections::HashSet;

use opencode_api::generated::{
    PermissionID, PermissionReply, PermissionReplyInput, PermissionRequest, SessionMessageAssistantContentItem,
};
use opencode_local::cli_config::{DiffView as ConfigDiffView, Permissions};
use opencode_store::State;
pub use opencode_tui_ui::permission::{Presentation, always_lines, presentation};
use opentui::widget::{DiffView, Textarea};

use crate::prelude::*;

const FULLSCREEN: &str = "permission.prompt.fullscreen";

pub struct Permission(Rc<Inner>);

struct Inner {
    tui: Weak<Tui>,
    session: SessionID,
    region: View,
    overlay: View,
    prompt: RefCell<Prompt>,
    /// The family last read (`descendantSessionIDs`).
    family: RefCell<Vec<SessionID>>,
    /// Requests answered by `autoaccept`. It outlives the prompt, so a mode toggle while a reply is in flight
    /// does not send it again; a failed reply removes its ID.
    approved: RefCell<HashSet<PermissionID>>,
    /// Requests waiting in the subtree, the shown one included (`1 of N`).
    waiting: Cell<usize>,
    /// The region's width at the last layout, which decides whether the choices and hints share a row.
    width: Cell<u32>,
    /// The always-allow body's scroll area while that body is shown.
    always_scroll: RefCell<Option<ScrollBox>>,
    resize: Cell<Option<HandlerId>>,
    settings: RefCell<Option<Disposer>>,
}

/// What the prompt shows. A shown variant owns its request and its keys, so replacing it releases both.
#[derive(Default)]
enum Prompt {
    #[default]
    Hidden,
    /// `SessionQuestion` for the family's first request.
    Asking {
        request: PermissionRequest,
        selected: usize,
        expanded: bool,
        _layer: DeferredDisposer,
    },
    Rejecting {
        request: PermissionRequest,
        view: View,
        field: Textarea,
        paints: Paints,
        _layer: DeferredDisposer,
    },
}

impl Prompt {
    fn request(&self) -> Option<&PermissionRequest> {
        match self {
            Prompt::Hidden => None,
            Prompt::Asking { request, .. } | Prompt::Rejecting { request, .. } => Some(request),
        }
    }
}

/// A key layer that goes once the current event is done: the prompt changes inside its own layer's commands, and
/// the keymap must not lose a layer while it runs one.
struct DeferredDisposer(App, Option<Disposer>);

impl Drop for DeferredDisposer {
    fn drop(&mut self) {
        super::form::dispose_later(&self.0, self.1.take().into_iter().collect());
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Once,
    Always,
    Reject,
    /// Jump to the subagent that asked, leaving the request pending.
    View,
}

impl Choice {
    fn label(self) -> &'static str {
        match self {
            Choice::Once => "Allow once",
            Choice::Always => "Always allow",
            Choice::Reject => "Reject",
            Choice::View => "View",
        }
    }
}

impl Permission {
    pub fn new(tui: &Tui, session: &SessionID) -> Self {
        let overlay = View::new(&tui.app)
            .absolute()
            .position(Edge::Top, 0)
            .position(Edge::Left, 0)
            .position(Edge::Right, 0)
            .position(Edge::Bottom, 0)
            .z_index(2000)
            .visible(false);
        opencode_tui_ui::root::add(&tui.app, &overlay);
        let inner = Rc::new(Inner {
            tui: tui.weak(),
            session: session.clone(),
            region: View::new(&tui.app).column().shrink(0.0),
            overlay,
            prompt: RefCell::default(),
            family: RefCell::default(),
            approved: RefCell::default(),
            waiting: Cell::new(0),
            width: Cell::new(0),
            always_scroll: RefCell::default(),
            resize: Cell::new(None),
            settings: RefCell::default(),
        });
        let weak = Rc::downgrade(&inner);
        *inner.settings.borrow_mut() = Some(tui.settings.subscribe(move |tui| {
            if tui.config().permissions == Permissions::Autoaccept && weak.upgrade().is_some_and(|inner| inner.shown())
            {
                tui.app.defer(bind!(tui.weak(), |tui, _| tui.sync_view()));
            }
        }));
        inner.resize.set(Some(tui.app.on_resize(bind!(inner, |inner, _, _, _| {
            if matches!(*inner.prompt.borrow(), Prompt::Asking { .. }) {
                inner.render();
            }
        }))));
        // The session column narrows beside a docked sidebar: the band stacks by the width the region really has.
        inner.region.on_resize(bind!(inner, |inner, cx, rect: &Rect| {
            let width = rect.width as u32;
            if inner.width.replace(width) != width && matches!(*inner.prompt.borrow(), Prompt::Asking { .. }) {
                cx.app().defer(bind!(inner, |inner, _| inner.render()));
            }
        }));
        Self(inner)
    }

    pub fn root(&self) -> &View {
        &self.0.region
    }

    pub fn restyle(&self, tui: &Tui) {
        let inner = &self.0;
        if let Prompt::Rejecting { paints, .. } = &*inner.prompt.borrow() {
            paints.restyle(&tui.page());
            return;
        }
        inner.render();
    }

    pub fn active(&self) -> bool {
        self.0.shown()
    }

    pub fn sync(&self, tui: &Tui, changes: &Changes) {
        let inner = &self.0;
        // The family's info and requests, the asked request's messages, and a request no prompt shows yet.
        let autoaccept = tui.config().permissions == Permissions::Autoaccept;
        let content = Touched::SHAPE | Touched::CONTENT;
        let asked = inner.prompt.borrow().request().map(|request| changes.has(&request.session_id, content));
        let waiting = || {
            let family = inner.family.borrow();
            tui.data.read(|state| family.iter().any(|id| !state.permissions(id).is_empty()))
        };
        // A member's info or requests, any new request (it may be a new grandchild's), or a new member of the family
        // (registering touches the root's info).
        let members = inner.family.borrow().iter().any(|id| changes.has(id, Touched::INFO | Touched::PERMISSIONS))
            || changes.any(Touched::PERMISSIONS)
            || tui.data.read(|state| changes.has(state.root(&inner.session), Touched::INFO));
        if !(autoaccept || members || changes.all() || asked.unwrap_or_else(waiting)) {
            return;
        }
        let (requests, family) = tui.data.read(|state| {
            let family = family(state, &inner.session);
            let requests: Vec<PermissionRequest> =
                family.iter().flat_map(|id| state.permissions(id)).cloned().collect();
            (requests, family)
        });
        if changes.all() || family.iter().any(|id| changes.has(id, Touched::INFO)) || *inner.family.borrow() != family {
            for location in tui.data.read(|state| state.session_locations(&family)) {
                super::form::quiet(tui, tui.data.permission_sync(&location));
            }
            *inner.family.borrow_mut() = family;
        }
        let mut requests = requests;
        if autoaccept {
            inner.auto_approve(tui, &requests);
            requests.retain(is_required);
        }
        let counted = inner.waiting.replace(requests.len()) != requests.len();
        // The shown request stays until it is answered, so a newer one can't take its place under the cursor.
        let current = inner.prompt.borrow().request().map(|request| request.id.clone());
        let head = current
            .as_ref()
            .and_then(|id| requests.iter().position(|request| &request.id == id))
            .map(|index| requests.remove(index))
            .or_else(|| requests.into_iter().next());
        if head.as_ref().map(|request| &request.id) != current.as_ref() {
            inner.ask(tui, head);
            return;
        }
        let refreshed = match (head, &mut *inner.prompt.borrow_mut()) {
            (Some(head), Prompt::Asking { request, .. }) if changes.has(&head.session_id, content) => {
                *request = head;
                true
            }
            _ => false,
        };
        // A new count redraws the question; a rejection being typed keeps its field and focus.
        if refreshed || (counted && matches!(*inner.prompt.borrow(), Prompt::Asking { .. })) {
            inner.render();
        }
    }
}

impl Drop for Permission {
    fn drop(&mut self) {
        let inner = &self.0;
        inner.overlay.detach();
        inner.prompt.take();
        let Some(tui) = inner.tui.upgrade() else { return };
        if let Some(id) = inner.resize.take() {
            tui.app.remove_handler(id);
        }
    }
}

fn is_required(request: &PermissionRequest) -> bool {
    request.metadata.as_ref().and_then(|meta| meta.get("required")).is_some_and(|value| value == true)
}

/// Is this call waiting on the session's first prompted permission request? Read from the supplied state so the
/// transcript can check inside its store read.
pub fn tool_pending(tui: &Tui, state: &State, session: &SessionID, part: &str) -> bool {
    let autoaccept = tui.config().permissions == Permissions::Autoaccept;
    state
        .permissions(session)
        .into_iter()
        .find(|request| !autoaccept || is_required(request))
        .and_then(|request| request.source.as_ref())
        .is_some_and(|source| source.r#type == "tool" && source.id == part)
}

/// The viewed session and every session below it, at any depth, so a grandchild's request shows
/// while you view its parent. The root's subtree is its whole family, as before.
fn family(state: &State, session: &SessionID) -> Vec<SessionID> {
    crate::subagents::subtree(state, session)
}

impl Inner {
    fn auto_approve(self: &Rc<Self>, tui: &Tui, requests: &[PermissionRequest]) {
        for request in requests {
            if is_required(request) {
                continue;
            }
            if !self.approved.borrow_mut().insert(request.id.clone()) {
                continue;
            }
            let id = request.id.clone();
            reply(
                tui,
                request,
                PermissionReply::Once,
                None,
                Box::new(bind!(self, |inner| {
                    inner.approved.borrow_mut().remove(&id);
                })),
            );
        }
    }

    fn shown(&self) -> bool {
        !matches!(*self.prompt.borrow(), Prompt::Hidden)
    }

    fn ask(self: &Rc<Self>, tui: &Tui, request: Option<PermissionRequest>) {
        // The asking tool call shows the command or task; a reopened tab or a startup read has not loaded it yet.
        let source =
            request.as_ref().and_then(|request| Some((&request.session_id, &request.source.as_ref()?.message_id)));
        if let Some((session, message)) = source
            && tui.data.read(|state| state.message(session, message).is_none())
        {
            super::form::quiet(tui, tui.data.message_sync(session));
        }
        let next = match request {
            Some(request) => Prompt::Asking {
                _layer: self.layer(tui, self.question_layer(&request)),
                request,
                selected: 0,
                expanded: false,
            },
            None => Prompt::Hidden,
        };
        self.show(tui, next);
    }

    fn reject(self: &Rc<Self>, tui: &Tui, request: PermissionRequest) {
        let paints = Paints::default();
        let (view, field) = self.reject_view(tui, &tui.page(), tui.app.size().0 < 80, &paints);
        let _layer = self.layer(tui, self.reject_layer());
        self.show(tui, Prompt::Rejecting { request, view, field, paints, _layer });
    }

    fn layer(&self, tui: &Tui, layer: KeymapLayer<u32>) -> DeferredDisposer {
        let disposer = tui.keymap.layer(layer).inspect_err(|error| log::error!("permission keymap layer: {error}"));
        DeferredDisposer(tui.app.clone(), disposer.ok())
    }

    /// Replaces the prompt, which drops the keys of the one before, and draws it.
    fn show(self: &Rc<Self>, tui: &Tui, next: Prompt) {
        let prompting = !matches!(next, Prompt::Hidden);
        drop(self.prompt.replace(next));
        // The session prompt hides; it must not keep the keys. An open dialog keeps its own.
        if prompting && !tui.dialogs.is_open() {
            tui.app.blur();
        }
        self.render();
        if let Prompt::Rejecting { field, .. } = &*self.prompt.borrow() {
            field.focus();
        }
    }

    fn question_layer(self: &Rc<Self>, request: &PermissionRequest) -> KeymapLayer<u32> {
        let run = |action: fn(&Rc<Inner>)| bind!(self, |inner, _: Option<&str>, _: Option<&KeyEvent>| action(&inner));
        let mut commands = vec![
            TuiCommand::new("app.exit", run(Inner::dismiss))
                .title("Reject permission")
                .group("Permission")
                .bind(Bind::Off),
            TuiCommand::new(FULLSCREEN, run(Inner::toggle_fullscreen))
                .title("Toggle permission fullscreen")
                .group("Permission")
                .bind(Bind::Off),
        ];
        if self.choices(request).len() > 1 {
            commands.push(
                TuiCommand::inline("left,h", run(|inner| inner.move_selection(-1)))
                    .title("Previous option")
                    .group("Permission"),
            );
            commands.push(
                TuiCommand::inline("right,l", run(|inner| inner.move_selection(1)))
                    .title("Next option")
                    .group("Permission"),
            );
        }
        let scroll = |action: ScrollAction| {
            bind!(self, |inner, _: Option<&str>, _: Option<&KeyEvent>| {
                if let Some(scroll) = inner.always_scroll.borrow().as_ref() {
                    scroll.perform(action);
                }
            })
        };
        let scrollable = || Condition::when(bind!(self, |inner| inner.always_scroll.borrow().is_some()));
        commands.push(
            TuiCommand::inline("pageup", scroll(ScrollAction::PageUp))
                .title("Previous always-allow page")
                .group("Permission")
                .enabled(scrollable()),
        );
        commands.push(
            TuiCommand::inline("pagedown", scroll(ScrollAction::PageDown))
                .title("Next always-allow page")
                .group("Permission")
                .enabled(scrollable()),
        );
        commands.push(
            TuiCommand::inline(
                "return",
                run(|inner| {
                    let choice = match &*inner.prompt.borrow() {
                        Prompt::Asking { request, selected, .. } => inner.choices(request)[*selected],
                        _ => return,
                    };
                    inner.select(choice);
                }),
            )
            .title("Select option")
            .group("Permission"),
        );
        commands.push(TuiCommand::inline("escape", run(Inner::dismiss)).title("Reject permission").group("Permission"));
        KeymapLayer::new(commands).bindings(vec!["app.exit".to_owned(), FULLSCREEN.to_owned()])
    }

    fn reject_layer(self: &Rc<Self>) -> KeymapLayer<u32> {
        KeymapLayer::new(vec![
            TuiCommand::new(
                "app.exit",
                bind!(self, |inner, _, event: Option<&KeyEvent>| {
                    let ctrl_c = event.is_some_and(|event| event.matches("ctrl+c"));
                    let field = match &*inner.prompt.borrow() {
                        Prompt::Rejecting { field, .. } => Some(field.clone()),
                        _ => None,
                    };
                    if let Some(field) = field.filter(|field| ctrl_c && !field.text().is_empty()) {
                        field.set_text("");
                        return;
                    }
                    inner.cancel_reject();
                }),
            )
            .title("Cancel permission rejection")
            .group("Permission"),
            TuiCommand::inline("escape", bind!(self, |inner, _, _| inner.cancel_reject()))
                .title("Cancel permission rejection")
                .group("Permission"),
            TuiCommand::inline("return", bind!(self, |inner, _, _| inner.confirm_reject()))
                .title("Confirm permission rejection")
                .group("Permission"),
        ])
    }

    fn dismiss(self: &Rc<Self>) {
        let minimized = match &mut *self.prompt.borrow_mut() {
            Prompt::Asking { expanded, .. } if *expanded => {
                *expanded = false;
                true
            }
            _ => false,
        };
        if minimized {
            self.render();
            return;
        }
        self.select(Choice::Reject);
    }

    fn toggle_fullscreen(self: &Rc<Self>) {
        if let Prompt::Asking { expanded, .. } = &mut *self.prompt.borrow_mut() {
            *expanded = !*expanded;
        }
        self.render();
    }

    fn move_selection(self: &Rc<Self>, by: isize) {
        let count = match &*self.prompt.borrow() {
            Prompt::Asking { request, .. } => self.choices(request).len() as isize,
            _ => return,
        };
        if let Prompt::Asking { selected, .. } = &mut *self.prompt.borrow_mut() {
            *selected = (*selected as isize + by).rem_euclid(count) as usize;
        }
        self.render();
    }

    fn select(self: &Rc<Self>, choice: Choice) {
        let Some(tui) = self.tui.upgrade() else { return };
        let Some(request) = self.prompt.borrow().request().cloned() else { return };
        let decision = match choice {
            Choice::View => {
                let id = request.session_id.clone();
                tui.app.defer(bind!(tui, |tui, _| tui.navigate(Route::Session { id: id.clone() })));
                return;
            }
            Choice::Once => PermissionReply::Once,
            Choice::Always => PermissionReply::Always,
            Choice::Reject => {
                let child = tui
                    .data
                    .read(|state| state.session(&request.session_id).is_some_and(|info| info.parent_id.is_some()));
                if child {
                    self.reject(&tui, request);
                    return;
                }
                PermissionReply::Reject
            }
        };
        reply(&tui, &request, decision, None, Box::new(|| {}));
    }

    fn cancel_reject(self: &Rc<Self>) {
        let Some(tui) = self.tui.upgrade() else { return };
        let request = self.prompt.borrow().request().cloned();
        self.ask(&tui, request);
    }

    fn confirm_reject(self: &Rc<Self>) {
        let Some(tui) = self.tui.upgrade() else { return };
        let (request, message) = match &*self.prompt.borrow() {
            Prompt::Rejecting { request, field, .. } => {
                (request.clone(), Some(field.text()).filter(|text| !text.is_empty()))
            }
            _ => return,
        };
        reply(&tui, &request, PermissionReply::Reject, message, Box::new(|| {}));
    }

    fn render(self: &Rc<Self>) {
        self.region.clear();
        self.overlay.clear();
        self.overlay.visible(false);
        self.always_scroll.replace(None);
        let Some(tui) = self.tui.upgrade() else { return };
        let (request, selected, expanded) = match &*self.prompt.borrow() {
            Prompt::Hidden => return,
            Prompt::Rejecting { view, .. } => {
                self.region.add(view);
                tui.app.request_redraw();
                return;
            }
            Prompt::Asking { request, selected, expanded, .. } => (request.clone(), *selected, *expanded),
        };
        let view = self.question_view(&tui, &request, selected, expanded);
        if expanded {
            // Leave the first screen row visible above the fullscreen prompt.
            view.absolute()
                .position(Edge::Top, 1)
                .position(Edge::Bottom, 1)
                .position(Edge::Left, 2)
                .position(Edge::Right, 2);
            self.overlay.add(&view);
            self.overlay.visible(true);
        } else {
            self.region.add(&view.max_height(15));
        }
        tui.app.request_redraw();
    }

    fn question_view(self: &Rc<Self>, tui: &Tui, request: &PermissionRequest, selected: usize, expanded: bool) -> View {
        let app = &tui.app;
        let theme = &tui.page();
        let narrow = tui.app.size().0 < 80;
        let choices = self.choices(request);
        let selected = choices[selected.min(choices.len() - 1)];
        let current = tui.data.read(|state| {
            let (input, metadata) = source(state, request);
            let directory = state.session(&request.session_id).map(|info| info.location.directory.0.clone());
            let cwd = std::env::current_dir().unwrap_or_default();
            let home = std::env::home_dir();
            presentation(&request.action, &request.resources, request.metadata.as_ref(), &input, &metadata, &|path| {
                opencode_tui_ui::path::format(path, directory.as_deref(), &cwd, home.as_deref())
            })
        });

        let title_row = View::new(app)
            .row()
            .gap(1)
            .shrink(0.0)
            .child(&Text::new(app, "△").fg(theme.text.feedback.warning.base))
            .child(&Text::new(app, "Permission required").fg(theme.text.base).grow(1.0));
        let waiting = self.waiting.get();
        if waiting > 1 {
            title_row.add(&Text::new(app, format!("1 of {waiting}")).fg(theme.text.muted).shrink(0.0));
        }
        let header = View::new(app).column().child(&title_row);
        if let Some(origin) = self.origin(tui, request) {
            header.add(
                &View::new(app)
                    .padding_edge(Edge::Left, 2)
                    .shrink(0.0)
                    .child(&Text::new(app, origin).fg(theme.text.muted).wrap(WrapMode::None).truncate(true)),
            );
        }
        if request.action != "shell" && !current.title.is_empty() {
            header.add(
                &View::new(app)
                    .row()
                    .gap(1)
                    .padding_edge(Edge::Left, 2)
                    .shrink(0.0)
                    .child(&Text::new(app, current.icon).fg(theme.text.muted).shrink(0.0))
                    .child(&Text::new(app, current.title.clone()).fg(theme.text.base)),
            );
        }
        let body = if selected == Choice::Always {
            let scroll = ScrollBox::new(app).height(Length::percent(100.0));
            scroll.content_view().add(&always_view(
                app,
                &always_lines(&request.action, request.save.as_deref().unwrap_or_default()),
                |index| if index == 0 { theme.text.muted } else { theme.text.base },
            ));
            self.always_scroll.replace(Some(scroll.clone()));
            View::new(app).column().grow(1.0).basis(Length::Auto).min_height(0).child(&scroll)
        } else {
            presentation_body(tui, theme, request, &current)
        };
        let content = View::new(app)
            .column()
            .gap(1)
            .padding_edge(Edge::Left, 1)
            .padding_edge(Edge::Right, 3)
            .padding_edge(Edge::Top, 1)
            .padding_edge(Edge::Bottom, 1)
            .grow(1.0)
            .basis(Length::Auto)
            .min_height(0)
            .child(&View::new(app).padding_edge(Edge::Left, 1).shrink(0.0).child(&header))
            .child(&body);

        let actions = View::new(app).row().gap(1).shrink(0.0);
        for (index, choice) in choices.iter().copied().enumerate() {
            let focused = choice == selected;
            let option = View::new(app)
                .padding_x(1)
                .bg(if focused {
                    theme.background.action.primary.focused
                } else {
                    theme.background.action.primary.base
                })
                .child(&Text::new(app, choice.label()).fg(if focused {
                    theme.text.action.primary.focused
                } else {
                    theme.text.action.primary.base
                }));
            option.on_hover(bind!(self, |inner, _, over| {
                let moved = match &mut *inner.prompt.borrow_mut() {
                    Prompt::Asking { selected, .. } if over && *selected != index => {
                        *selected = index;
                        true
                    }
                    _ => false,
                };
                if moved {
                    inner.render();
                }
            }));
            option.mouse_pointer(MousePointer::POINTER).on_click(bind!(self, |inner, _, _| {
                if let Prompt::Asking { selected, .. } = &mut *inner.prompt.borrow_mut() {
                    *selected = index;
                }
                inner.select(choice);
            }));
            actions.add(&option);
        }
        let hints = View::new(app).row().gap(2).shrink(0.0);
        let fullscreen = tui.keymap.shortcut(FULLSCREEN);
        let mut said: Vec<(&str, &str)> = Vec::new();
        if let Some(key) = &fullscreen {
            said.push((key, if expanded { "minimize" } else { "fullscreen" }));
        }
        if choices.len() > 1 {
            said.push(("⇆", "select"));
        }
        said.push(("enter", "confirm"));
        for (key, label) in &said {
            hints.add(&hint(app, theme, key, label));
        }
        // The band stacks once the choices and the hints no longer fit side by side in the session column (its
        // padding, the dock's spine and the band's own padding taken off), so `View` never clips `enter confirm`.
        let choices_width: usize = choices.iter().map(|choice| choice.label().chars().count() + 2).sum::<usize>()
            + choices.len().saturating_sub(1);
        let hints_width: usize =
            said.iter().map(|(key, label)| key.chars().count() + 1 + label.chars().count()).sum::<usize>()
                + 2 * (said.len() - 1);
        let column = match self.width.get() {
            0 => usize::from(tui.app.size().0).saturating_sub(4 + usize::from(tui.frame.rail_width(tui))),
            laid => laid as usize,
        };
        let room = column.saturating_sub(1 + 2 + 3);
        let narrow = narrow || choices_width + hints_width + 1 > room;

        View::new(app)
            .column()
            .bg(theme.background.raised.base)
            .border(BorderStyle::Heavy)
            .border_sides(Sides::LEFT)
            .border_color(theme.background.action.primary.focused)
            .child(&content)
            .child(&footer(app, theme, narrow).child(&actions).child(&hints))
    }

    fn reject_view(self: &Rc<Self>, tui: &Tui, theme: &Theme, narrow: bool, paints: &Paints) -> (View, Textarea) {
        let app = &tui.app;
        let (mark, title, subtitle) = (
            Text::new(app, "△"),
            Text::new(app, "Reject permission"),
            Text::new(app, "Tell OpenCode what to do differently"),
        );
        let heading = View::new(app)
            .column()
            .gap(1)
            .padding_edge(Edge::Left, 1)
            .padding_edge(Edge::Right, 3)
            .padding_edge(Edge::Top, 1)
            .padding_edge(Edge::Bottom, 1)
            .child(&View::new(app).row().gap(1).padding_edge(Edge::Left, 1).child(&mark).child(&title))
            .child(&View::new(app).padding_edge(Edge::Left, 1).child(&subtitle));
        let field = Textarea::new(app).mouse_pointer(MousePointer::DEFAULT).grow(1.0).basis(Length::Auto).min_width(1);
        let confirm = hint(app, theme, "enter", "confirm");
        confirm.mouse_pointer(MousePointer::POINTER).on_click(bind!(self, |inner, _, _| inner.confirm_reject()));
        let cancel = hint(app, theme, "esc", "cancel");
        cancel.mouse_pointer(MousePointer::POINTER).on_click(bind!(self, |inner, _, _| inner.cancel_reject()));
        let actions = View::new(app).row().gap(2).shrink(0.0).child(&confirm).child(&cancel);
        let bottom = footer(app, theme, narrow);
        let view = View::new(app)
            .column()
            .border(BorderStyle::Heavy)
            .border_sides(Sides::LEFT)
            .child(&heading)
            .child(&bottom.clone().child(&field).child(&actions));
        let (painted, area) = (view.clone(), field.clone());
        paints.add(theme, move |theme| {
            mark.fg(theme.text.feedback.error.base);
            title.fg(theme.text.base);
            subtitle.fg(theme.text.muted);
            area.colors(theme.text.base, Color::TRANSPARENT)
                .focused_colors(theme.text.base, Color::TRANSPARENT)
                .cursor_color(theme.text.base);
            paint_hint(&confirm, theme, "enter", "confirm");
            paint_hint(&cancel, theme, "esc", "cancel");
            paint_footer(&bottom, theme);
            painted.bg(theme.background.raised.base).border_color(theme.text.feedback.error.base);
        });
        (view, field)
    }
}

fn choices(request: &PermissionRequest) -> Vec<Choice> {
    if request.save.as_ref().is_some_and(|save| !save.is_empty()) {
        return vec![Choice::Once, Choice::Always, Choice::Reject];
    }
    vec![Choice::Once, Choice::Reject]
}

impl Inner {
    /// The request's choices, and `view` when a session below the viewed one asked.
    fn choices(&self, request: &PermissionRequest) -> Vec<Choice> {
        let mut out = choices(request);
        if request.session_id != self.session {
            out.push(Choice::View);
        }
        out
    }

    /// Where a request from below came from, relative to the viewed session: `Explore · Parent… › Title`.
    fn origin(&self, tui: &Tui, request: &PermissionRequest) -> Option<String> {
        tui.data.read(|state| crate::subagents::origin(state, &self.session, &request.session_id))
    }
}

/// Sends the reply; the store drops the request once the server took it. A failure shows as a toast.
fn reply(
    tui: &Tui,
    request: &PermissionRequest,
    decision: PermissionReply,
    message: Option<String>,
    failed: Box<dyn FnOnce()>,
) {
    let input = PermissionReplyInput {
        session_id: request.session_id.clone(),
        request_id: request.id.clone(),
        decision,
        message,
    };
    let weak = tui.weak();
    tui.app.spawn(tui.data.permission_reply(input), move |_, result| {
        let Err(error) = result else { return };
        failed();
        if let Some(tui) = weak.upgrade() {
            tui.toasts.error(error.to_string());
        }
    });
}

/// The footer band of an inline prompt panel: a column when narrow, else a row.
pub(crate) fn footer(app: &App, theme: &Theme, narrow: bool) -> View {
    View::new(app)
        .direction(if narrow { FlexDirection::Column } else { FlexDirection::Row })
        .shrink(0.0)
        .gap(1)
        .padding_edge(Edge::Top, 1)
        .padding_edge(Edge::Left, 2)
        .padding_edge(Edge::Right, 3)
        .padding_edge(Edge::Bottom, 1)
        .bg(theme.decrease(&theme.background.raised.base, 1))
        .justify(if narrow { Justify::Start } else { Justify::SpaceBetween })
        .align_items(if narrow { Align::Start } else { Align::Center })
}

fn paint_footer(footer: &View, theme: &Theme) {
    footer.bg(theme.decrease(&theme.background.raised.base, 1));
}

/// `key` in the text color, then `label` muted.
/// `{key} <span muted>{label}</span>` in one text, so the space takes the key's color.
fn hint(app: &App, theme: &Theme, key: &str, label: &str) -> Text {
    let hint = Text::new(app, "").shrink(0.0);
    paint_hint(&hint, theme, key, label);
    hint
}

fn paint_hint(hint: &Text, theme: &Theme, key: &str, label: &str) {
    hint.set_text(vec![format!("{key} ").fg(theme.text.base), label.to_owned().fg(theme.text.muted)]);
}

/// The always-allow body: the intro, then the saved patterns without gaps, so more of them fit before scrolling.
fn always_view(app: &App, lines: &[String], color: impl Fn(usize) -> Color) -> View {
    let view = View::new(app).column().gap(1).padding_edge(Edge::Left, 1);
    let Some((intro, patterns)) = lines.split_first() else { return view };
    view.add(&Text::new(app, intro.clone()).fg(color(0)).shrink(0.0).wrap(WrapMode::Word));
    if patterns.is_empty() {
        return view;
    }
    let list = View::new(app).column();
    for (index, line) in patterns.iter().enumerate() {
        list.add(&Text::new(app, line.clone()).fg(color(index + 1)).shrink(0.0).wrap(WrapMode::Word));
    }
    view.child(&list)
}

fn presentation_body(tui: &Tui, theme: &Theme, request: &PermissionRequest, current: &Presentation) -> View {
    let app = &tui.app;
    if request.action == "edit" {
        return edit_body(tui, theme, current);
    }
    if request.action == "external_directory" {
        let view = View::new(app).column().gap(1).padding_edge(Edge::Left, 1);
        if current.lines.is_empty() {
            return view;
        }
        let patterns = View::new(app).column();
        for line in &current.lines {
            patterns.add(&Text::new(app, line.clone()).fg(theme.text.base));
        }
        return view.child(&Text::new(app, "Patterns").fg(theme.text.muted)).child(&patterns);
    }
    let color = if matches!(request.action.as_str(), "shell" | "subagent" | "task" | "handoff") {
        theme.text.base
    } else {
        theme.text.muted
    };
    let view = View::new(app).column().padding_edge(Edge::Left, 1);
    for line in &current.lines {
        view.add(&Text::new(app, line.clone()).fg(color));
    }
    view
}

fn edit_body(tui: &Tui, theme: &Theme, current: &Presentation) -> View {
    let app = &tui.app;
    let syntax = opencode_tui_ui::code::syntax_theme(theme);
    let config = crate::dialogs::scroll_config(&tui.settings.info());
    let scroll = || {
        let scroll = ScrollBox::new(app).height(Length::percent(100.0));
        opencode_tui_ui::scroll::apply(&scroll, config);
        scroll
    };
    let column = View::new(app).column().gap(1).grow(1.0).basis(Length::Auto).min_height(0);
    if let Some(diff) = &current.diff {
        let view = match tui.config().info.diffs.as_ref().and_then(|diffs| diffs.view) {
            Some(ConfigDiffView::Unified) => DiffView::Unified,
            Some(ConfigDiffView::Split) => DiffView::Split,
            _ if tui.app.size().0 > 120 => DiffView::Split,
            _ => DiffView::Unified,
        };
        let file = current.file.as_deref().unwrap_or_default();
        let filetype = opentui::syntax::filetype_for_path(file);
        let diff = opencode_tui_ui::diff::view(app, theme, &syntax, diff, view, filetype, WrapMode::Word, 0);
        return column.child(&scroll().child(&diff));
    }
    if let Some(patch) = &current.patch {
        let code = opencode_tui_ui::code::view(app, theme, &syntax, Some("diff"), patch).fg(theme.text.muted);
        return column.child(&scroll().child(&code));
    }
    column.child(
        &View::new(app).padding_edge(Edge::Left, 1).child(&Text::new(app, "No diff provided").fg(theme.text.muted)),
    )
}

/// The tool call's input and metadata once it stopped streaming (`PermissionPrompt`'s `source`).
fn source(state: &State, request: &PermissionRequest) -> (Value, Value) {
    let found = request.source.as_ref().and_then(|source| {
        let Some(SessionMessageInfo::Assistant(message)) = state.message(&request.session_id, &source.message_id)
        else {
            return None;
        };
        message.content.iter().find_map(|item| match item {
            SessionMessageAssistantContentItem::Tool(part) if part.id == source.id => {
                serde_json::to_value(&part.state).ok()
            }
            _ => None,
        })
    });
    match found {
        Some(state) if state.get("status").and_then(Value::as_str) != Some("streaming") => {
            (state.get("input").cloned().unwrap_or(Value::Null), state.get("metadata").cloned().unwrap_or(Value::Null))
        }
        _ => (Value::Null, Value::Null),
    }
}
