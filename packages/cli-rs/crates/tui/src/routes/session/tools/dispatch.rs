//! Dispatch tool calls by canonical name to their inline or block views.

use opencode_api::generated::{
    SessionMessageAssistant, SessionMessageAssistantTool, SessionMessageAssistantToolState, ToolContent,
};
use opencode_plugin::claim;
use opencode_tui_ui::motion::Spinner;
use std::borrow::Cow;

use indexmap::IndexMap;
use opencode_tui_ui::tool_info::{ToolInput, ToolKind, tool_display_content, tool_metadata};
use unicode_width::UnicodeWidthStr;

use super::{edit, execute, generic, inline, patch, question, read, shell, subagent, todo, write};
use crate::dialogs::open::truncate_file_path;
use crate::prelude::*;
use crate::routes::session::grouping;
use crate::routes::session::messages::images::{Images, tool_images};
use crate::routes::session::messages::list::{Context, RowEvent, Switch};
use crate::routes::session::permission;
use opentui::input::strip_ansi_sequences;

/// `INLINE_TOOL_ICON_WIDTH`.
pub const ICON_WIDTH: u16 = 2;

/// A tool call's row: created once per call, updated whenever its message changes.
pub struct Tool {
    root: View,
    body: View,
    view: RefCell<Option<(ToolKind, Box<dyn ToolView>)>>,
    /// Claim mount and whether its tree replaces the normal tool view.
    claim: Rc<RefCell<Option<(claim::Mount, bool)>>>,
    /// `ToolImages`: the call's image results under its row.
    images: Images,
}

/// A tool view: what [`Tool`] mounts and updates for the call's display name.
pub(super) trait ToolView {
    fn root(&self) -> &View;
    fn update(&self, cx: &Context<'_>, props: &Props<'_>);
    /// Takes the theme of `cx` in place; the update that follows paints what the view left to it.
    fn restyle(&self, cx: &Context<'_>);
}

macro_rules! tool_views {
    ($($view:ty),*) => {$(
        impl ToolView for $view {
            fn root(&self) -> &View {
                <$view>::root(self)
            }

            fn update(&self, cx: &Context<'_>, props: &Props<'_>) {
                <$view>::update(self, cx, props)
            }

            fn restyle(&self, cx: &Context<'_>) {
                <$view>::restyle(self, cx)
            }
        }
    )*};
}

tool_views!(
    shell::Shell,
    read::Read,
    write::Write,
    edit::Edit,
    subagent::Subagent,
    execute::Execute,
    patch::Patch,
    todo::Todo,
    question::Question,
    generic::Generic
);

impl Tool {
    pub fn new(cx: &Context<'_>) -> Self {
        let body = View::new(cx.app).column().shrink(0.0);
        let images = Images::new(cx, 3);
        let root = View::new(cx.app).column().shrink(0.0).child(&body).child(images.root());
        let claim: Rc<RefCell<Option<(claim::Mount, bool)>>> = Rc::default();
        // A claimed call changes height when its claim draws more or less, or falls back: the reader stays put.
        let (claimed, events, laid) = (Rc::downgrade(&claim), cx.events.clone(), Cell::new(None));
        root.on_resize(move |_, rect| {
            if let (Some(before), Some(claim)) = (laid.replace(Some(rect.height)), claimed.upgrade())
                && rect.height != before
                && claim.borrow().is_some()
            {
                events.send(RowEvent::Reflowed { top: rect.screen_y, grown: rect.height - before });
            }
        });
        Self { root, body, view: RefCell::default(), claim, images }
    }

    pub fn root(&self) -> &View {
        &self.root
    }

    /// Takes the theme of `cx` in place: the view keeps its widgets and their state. The update that follows swaps
    /// the rows if the claim's answer changed.
    pub fn restyle(&self, cx: &Context<'_>) {
        if let Some((mount, _)) = &*self.claim.borrow() {
            mount.restyle();
        }
        if let Some((_, view)) = &*self.view.borrow() {
            view.restyle(cx);
        }
        self.images.restyle(cx.theme);
    }

    pub fn update(&self, cx: &Context<'_>, message: &SessionMessageAssistant, part: &SessionMessageAssistantTool) {
        if self.claimed(cx, message, part) {
            self.update_images(cx, message, part);
            return;
        }
        // `toolDisplay`: every tool without a view of its own shares the generic one.
        let display = match ToolKind::of(&part.name) {
            ToolKind::Invalid | ToolKind::Batch | ToolKind::List | ToolKind::Lsp => ToolKind::Other,
            ToolKind::Context | ToolKind::ExternalDirectory | ToolKind::DoomLoop => ToolKind::Other,
            kind => kind,
        };
        let mut view = self.view.borrow_mut();
        if view.as_ref().is_none_or(|(current, _)| *current != display) {
            self.body.clear();
            let body: Box<dyn ToolView> = match display {
                ToolKind::Shell => Box::new(shell::Shell::new(cx)),
                ToolKind::Glob => inline::row(cx, inline::glob),
                ToolKind::Read => Box::new(read::Read::new(cx)),
                ToolKind::Grep => inline::row(cx, inline::grep),
                ToolKind::Write => Box::new(write::Write::new(cx)),
                ToolKind::Edit => Box::new(edit::Edit::new(cx)),
                ToolKind::WebFetch => inline::row(cx, inline::webfetch),
                ToolKind::WebSearch => inline::row(cx, inline::websearch),
                ToolKind::Subagent => Box::new(subagent::Subagent::new(cx)),
                ToolKind::Execute => Box::new(execute::Execute::new(cx)),
                ToolKind::Patch => Box::new(patch::Patch::new(cx)),
                ToolKind::Todo => Box::new(todo::Todo::new(cx)),
                ToolKind::Question => Box::new(question::Question::new(cx)),
                ToolKind::Skill => inline::row(cx, inline::skill),
                _ => Box::new(generic::Generic::new(cx)),
            };
            self.body.add(body.root());
            *view = Some((display, body));
        }
        view.as_ref().expect("tool view").1.update(cx, &Props::new(cx, message, part));
        drop(view);
        self.update_images(cx, message, part);
    }

    /// `ToolImages`: the call's images, or with rich media its images and videos as tiles.
    fn update_images(&self, cx: &Context<'_>, message: &SessionMessageAssistant, part: &SessionMessageAssistantTool) {
        if cx.rich_media {
            self.images.update_media(cx, crate::media::model::tool_media(&message.id.0, part));
        } else {
            self.images.update(cx, tool_images(part));
        }
    }

    /// Shows the call with the plugin that claims its tool, while the claim accepts it; false when the view must.
    fn claimed(&self, cx: &Context<'_>, message: &SessionMessageAssistant, part: &SessionMessageAssistantTool) -> bool {
        let mut claim = self.claim.borrow_mut();
        if claim.is_none() {
            let Some(found) = cx.claims.find(&part.name) else { return false };
            let mount = found.mount(cx.app, &part.id, cx.content);
            if let Some(key) = cx.lookup.key(message.id.as_str()) {
                let events = cx.events.clone();
                mount.on_switch(move || events.send(RowEvent::Switched(key)));
            }
            *claim = Some((mount, false));
        }
        let Some((mount, shown)) = claim.as_mut() else { return false };
        mount.width(cx.content);
        let state = match &part.state {
            SessionMessageAssistantToolState::Streaming(_) => Some(claim::State::Pending),
            SessionMessageAssistantToolState::Running(_) => Some(claim::State::Running),
            SessionMessageAssistantToolState::Completed(_) => Some(claim::State::Completed),
            SessionMessageAssistantToolState::Error(_) => Some(claim::State::Error),
            // A state this client does not know is the host's to show.
            SessionMessageAssistantToolState::Unknown(_) => None,
        };
        let shows = state.is_some_and(|state| {
            mount.show(claim::Part::Tool(Box::new(claim::ToolPart {
                session: cx.session.0.clone(),
                message: message.id.0.clone(),
                state,
                permission: permission::tool_pending(cx.tui, cx.state, cx.session, &part.id),
                tool: part.clone(),
            })))
        });
        if shows != *shown {
            self.body.clear();
            self.view.take();
            if shows {
                self.body.add(mount.root());
            }
            *shown = shows;
        }
        shows
    }
}

/// `ToolProps`: what every view reads from the call, borrowed from the store: a message's every change updates each
/// of its rows, and most of them show none of the output.
pub struct Props<'a> {
    /// The ID of the call's message.
    pub message: &'a str,
    pub part: &'a SessionMessageAssistantTool,
    /// The input, or empty while it streams as text.
    pub input: ToolInput<'a>,
    pub metadata: Cow<'a, IndexMap<String, Value>>,
    /// The content items, `None` while the input streams. Joined only when asked: most updates change none of them.
    content: Option<Cow<'a, [ToolContent]>>,
    /// The session's first permission request waits on this call (`useToolPermission`).
    pub permission: bool,
}

impl<'a> Props<'a> {
    fn new(cx: &Context<'_>, message: &'a SessionMessageAssistant, part: &'a SessionMessageAssistantTool) -> Self {
        let streaming = matches!(part.state, SessionMessageAssistantToolState::Streaming(_));
        Self {
            message: message.id.as_str(),
            part,
            input: ToolInput::of(&part.state),
            metadata: tool_metadata(&part.state),
            content: (!streaming).then(|| tool_display_content(&part.state)),
            permission: permission::tool_pending(cx.tui, cx.state, cx.session, &part.id),
        }
    }

    /// The text of the content items, one per line: a file by its name, else its URI. A single item is borrowed.
    pub fn output(&self) -> Option<Cow<'_, str>> {
        let texts: Vec<&str> = texts(self.content.as_deref()?).collect();
        Some(match texts.as_slice() {
            [text] => Cow::Borrowed(text),
            texts => Cow::Owned(texts.join("\n")),
        })
    }

    /// Whether [`Self::output`] is `shown`, compared item by item without joining them.
    pub fn output_is(&self, shown: Option<&str>) -> bool {
        let (Some(content), Some(mut rest)) = (self.content.as_deref(), shown) else {
            return self.content.is_none() && shown.is_none();
        };
        texts(content).enumerate().all(|(index, text)| {
            let next = if index == 0 { Some(rest) } else { rest.strip_prefix('\n') };
            next.and_then(|next| next.strip_prefix(text)).inspect(|next| rest = next).is_some()
        }) && rest.is_empty()
    }

    pub fn status(&self) -> Status {
        match &self.part.state {
            SessionMessageAssistantToolState::Streaming(_) => Status::Streaming,
            SessionMessageAssistantToolState::Running(_) => Status::Running,
            SessionMessageAssistantToolState::Completed(_) => Status::Completed,
            SessionMessageAssistantToolState::Error(_) => Status::Error,
            SessionMessageAssistantToolState::Unknown(_) => Status::Unknown,
        }
    }

    /// The error message of a failed call.
    pub fn error(&self) -> Option<&str> {
        match &self.part.state {
            SessionMessageAssistantToolState::Error(state) => Some(state.error.message.as_str()),
            _ => None,
        }
    }
}

fn texts(content: &[ToolContent]) -> impl Iterator<Item = &str> {
    content.iter().filter_map(|content| match content {
        ToolContent::Text(text) => Some(text.text.as_str()),
        ToolContent::File(file) => Some(file.name.as_ref().and_then(Option::as_deref).unwrap_or(&file.uri)),
        ToolContent::Unknown(_) => None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Streaming,
    Running,
    Completed,
    Error,
    Unknown,
}

/// `usePathFormatter().format`: relative to the session's directory, with `~` for the home directory.
pub fn format_path(cx: &Context<'_>, input: Option<&str>) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    let home = std::env::home_dir();
    opencode_tui_ui::path::format(input.unwrap_or_default(), cx.directory, &cwd, home.as_deref())
}

/// The width tool rows lay out in (`ctx.width`).
pub fn content_width(cx: &Context<'_>) -> i64 {
    cx.content_width() as i64
}

/// A fingerprint of what a block shows. A block keeps it to skip an update that changes nothing, instead of a second
/// copy of text the store already holds.
pub fn fingerprint(shown: &impl std::hash::Hash) -> u64 {
    use std::hash::{DefaultHasher, Hasher};
    let mut hasher = DefaultHasher::new();
    shown.hash(&mut hasher);
    hasher.finish()
}

/// A number as JavaScript prints it.
pub fn number(value: f64) -> String {
    opencode_api::query::js_string(&Value::from(value))
}

/// `finiteNumber(value)`, when it is not 0 (`finiteNumber(x) || …`).
pub fn finite(value: Option<&Value>) -> Option<f64> {
    value.and_then(opencode_tui_ui::tool_info::finite_number).filter(|number| *number != 0.0)
}

/// What an [`InlineTool`] shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Inline {
    /// The call's ID, which keeps the error open or closed when the row is built again.
    pub id: String,
    pub icon: &'static str,
    /// The `color` prop: overrides every other color.
    pub color: Option<Color>,
    pub complete: bool,
    pub pending: String,
    pub spinner: bool,
    pub text: String,
    pub permission: bool,
    /// The call's error, unless it is still running.
    pub error: Option<String>,
    /// A click does something besides expanding the error.
    pub clickable: bool,
    /// The `status` prop: a [`status_badge`] after the text.
    pub badge: Option<String>,
    /// `onErrorClick`: a click on a failed call runs the click handler instead of expanding the error.
    pub error_click: bool,
}

impl Inline {
    pub fn new(props: &Props<'_>, icon: &'static str, pending: &str, complete: bool) -> Self {
        Self {
            id: props.part.id.clone(),
            icon,
            color: None,
            complete,
            pending: pending.to_owned(),
            spinner: false,
            text: String::new(),
            permission: props.permission,
            error: props.error().map(strip_ansi_sequences),
            clickable: false,
            badge: None,
            error_click: false,
        }
    }

    /// A denied call: rejected, ruled out, or dismissed by the user, drawn struck through.
    fn denied(&self) -> bool {
        self.error.as_deref().is_some_and(|error| {
            ["QuestionRejectedError", "rejected permission", "specified a rule", "user dismissed"]
                .iter()
                .any(|needle| error.contains(needle))
        })
    }

    fn failed(&self) -> bool {
        self.error.as_deref().is_some_and(|error| !error.is_empty()) && !self.denied()
    }
}

/// `InlineTool`: one line, `icon text` once complete, else a spinner with the pending label; a click
/// on a failed call shows its error.
pub struct InlineTool(Rc<InlineInner>);

struct InlineInner {
    app: App,
    theme: Live,
    root: View,
    error: View,
    state: RefCell<Option<Inline>>,
    /// The status badge beside a running call's spinner.
    badge: RefCell<Option<Text>>,
    hover: Cell<bool>,
    expanded: Switch,
    painted: RefCell<Painted>,
    click: RefCell<Option<Rc<dyn Fn()>>>,
    groups: Rc<grouping::Settings>,
    /// Painted in Quiet, where the live line alone spins.
    still: Cell<bool>,
}

enum Painted {
    None,
    Spinner(Spinner),
    /// A bare spinner before the text and a badge.
    Labeled(Spinner, Text),
    /// The icon and the text.
    Row(Text, Text),
}

impl InlineTool {
    pub fn new(cx: &Context<'_>) -> Self {
        let error = View::new(cx.app).padding_edge(Edge::Left, ICON_WIDTH).visible(false);
        let root = View::new(cx.app).column().padding_edge(Edge::Left, 3).shrink(0.0);
        let inner = Rc::new(InlineInner {
            app: cx.app.clone(),
            theme: cx.tui.live_theme(),
            root,
            error,
            state: RefCell::default(),
            badge: RefCell::default(),
            hover: Cell::new(false),
            expanded: cx.toggles.switch(),
            painted: RefCell::new(Painted::None),
            click: RefCell::default(),
            groups: cx.groups.clone(),
            still: Cell::new(false),
        });
        inner.root.on_hover(bind!(inner, |inner, _, hovered| {
            let clickable = inner.state.borrow().as_ref().is_some_and(|state| state.clickable || state.failed());
            inner.root.mouse_pointer(opencode_tui_ui::click_pointer(clickable));
            inner.hover.set(hovered && clickable);
            inner.recolor();
        }));
        inner.root.on_click(bind!(inner, |inner, cx, _| {
            if cx.app().selected_text().is_some_and(|text| !text.is_empty()) {
                return;
            }
            let (failed, error_click) =
                inner.state.borrow().as_ref().map_or((false, false), |state| (state.failed(), state.error_click));
            if failed && !error_click {
                inner.expanded.flip();
                inner.paint_error();
                return;
            }
            let click = inner.click.borrow().clone();
            if let Some(click) = click {
                click();
            }
        }));
        Self(inner)
    }

    pub fn root(&self) -> &View {
        &self.0.root
    }

    /// What a click on a call that did not fail does.
    pub fn on_click(&self, click: impl Fn() + 'static) {
        *self.0.click.borrow_mut() = Some(Rc::new(click));
    }

    /// Paints in the live theme again. A running call keeps its spinner, so the spinner keeps its frame.
    pub fn restyle(&self) {
        let inner = &self.0;
        let Some(state) = inner.state.borrow().clone() else { return };
        if matches!(*inner.painted.borrow(), Painted::Row(..)) {
            inner.state.take();
            self.set(state);
            return;
        }
        inner.recolor();
        if let Some(badge) = &*inner.badge.borrow() {
            paint_badge(badge, &inner.theme.get(), false);
        }
        inner.paint_error();
    }

    pub fn set(&self, inline: Inline) {
        let inner = &self.0;
        let still = inner.groups.quiet();
        if inner.still.replace(still) == still && inner.state.borrow().as_ref() == Some(&inline) {
            return;
        }
        inner.expanded.key(format!("error {}", inline.id));
        inner.root.clear();
        inner.badge.take();
        let theme = &inner.theme.get();
        let fg = inner.fg(&inline);
        let error_color = theme.text.feedback.error.base;
        let badge = |app: &App| {
            let badge = inline.badge.as_deref().map(|label| status_badge(app, theme, label, false));
            inner.badge.replace(badge.clone());
            badge
        };
        // `InlineToolLabel`: the text, then the badge, wrapping under it when the row is full.
        let label = |text: &Text, badge: Text| {
            View::new(&inner.app)
                .row()
                .flex_wrap(Wrap::Wrap)
                .column_gap(1)
                .grow(1.0)
                .child(&text.shrink(0.0).grow(0.0).max_width(Length::Percent(100.0)))
                .child(&badge)
        };
        let done = inline.complete || inline.failed();
        let painted = if !still && (inline.spinner || !done) {
            let text = if inline.spinner { inline.text.clone() } else { inline.pending.clone() };
            let spinner = Spinner::new(&inner.app).color(fg);
            match badge(&inner.app).filter(|_| inline.spinner) {
                Some(badge) => {
                    let text = Text::new(&inner.app, text).fg(fg);
                    inner.root.add(&View::new(&inner.app).row().gap(1).child(&spinner).child(&label(&text, badge)));
                    Painted::Labeled(spinner, text)
                }
                None => {
                    spinner.set_label(Some(text));
                    inner.root.add(&spinner);
                    Painted::Spinner(spinner)
                }
            }
        } else {
            let failed = inline.failed();
            let icon = Text::new(&inner.app, inline.icon).width(ICON_WIDTH).shrink(0.0).fg(if failed {
                error_color
            } else {
                fg
            });
            let shown = if inline.spinner || done { &inline.text } else { &inline.pending };
            let text = Text::new(&inner.app, shown.clone()).grow(1.0).fg(if failed { error_color } else { fg });
            if inline.denied() {
                icon.strikethrough();
                text.strikethrough();
            }
            let row = View::new(&inner.app).row().child(&icon);
            match badge(&inner.app) {
                Some(badge) => row.add(&label(&text, badge)),
                None => row.add(&text),
            };
            inner.root.add(&row);
            Painted::Row(icon, text)
        };
        inner.root.add(&inner.error);
        *inner.painted.borrow_mut() = painted;
        *inner.state.borrow_mut() = Some(inline);
        inner.paint_error();
    }
}

impl InlineInner {
    fn fg(&self, state: &Inline) -> Color {
        if let Some(color) = state.color {
            return color;
        }
        if state.permission {
            return self.theme.get().text.feedback.warning.base;
        }
        if state.failed() {
            return self.theme.get().text.feedback.error.base;
        }
        if self.hover.get() && state.clickable {
            return self.theme.get().text.base;
        }
        self.theme.get().text.muted
    }

    /// Hover only recolors: rebuilding would drop the widget a click is pressing.
    fn recolor(&self) {
        let state = self.state.borrow();
        let Some(state) = state.as_ref() else { return };
        let fg = self.fg(state);
        match &*self.painted.borrow() {
            Painted::Spinner(spinner) => spinner.set_color(fg),
            Painted::Labeled(spinner, text) => {
                spinner.set_color(fg);
                text.fg(fg);
            }
            Painted::Row(icon, text) if !state.failed() => {
                icon.fg(fg);
                text.fg(fg);
            }
            _ => {}
        }
    }

    fn paint_error(&self) {
        let state = self.state.borrow();
        let error =
            state.as_ref().filter(|state| state.failed() && self.expanded.get()).and_then(|state| state.error.clone());
        self.error.clear();
        self.error.visible(error.is_some());
        if let Some(error) = error {
            self.error.add(&Text::new(&self.app, error).fg(self.theme.get().text.feedback.error.base));
        }
    }
}

/// `BlockTool`'s header: a title, or a label and a path.
#[derive(Clone, Debug, PartialEq)]
pub enum Header {
    None,
    Title(String),
    Path { label: String, value: String },
}

/// What a [`BlockTool`] shows besides its children.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub header: Header,
    pub spinner: bool,
    pub permission: bool,
    pub error: Option<String>,
    pub clickable: bool,
    /// [`content_width`], which bounds the path.
    pub width: i64,
}

/// `BlockTool`'s `headerColor` and `errorColor`: overrides of the muted header and the error color.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BlockColors {
    pub header: Option<Color>,
    pub error: Option<Color>,
}

/// `BlockTool`: a raised panel with a left rule, a header, the view's children, and the error.
pub struct BlockTool(Rc<BlockInner>);

struct BlockInner {
    app: App,
    theme: Live,
    root: View,
    header: View,
    /// The header's spinner and texts, recolored on a restyle.
    header_widgets: RefCell<(Option<Spinner>, Vec<Text>)>,
    /// The view's children, with the panel's gap between them.
    children: View,
    error: Text,
    state: RefCell<Option<Block>>,
    colors: Cell<BlockColors>,
    hover: Cell<bool>,
    click: RefCell<Option<Rc<dyn Fn()>>>,
    groups: Rc<grouping::Settings>,
    /// Painted in Quiet, where the live line alone spins.
    still: Cell<bool>,
}

impl BlockTool {
    pub fn new(cx: &Context<'_>) -> Self {
        let theme = cx.theme;
        let header = View::new(cx.app).row().gap(1).min_width(0).visible(false);
        let children = View::new(cx.app).column().gap(1).visible(false);
        let error = Text::new(cx.app, "").fg(theme.text.feedback.error.base).visible(false);
        let root = View::new(cx.app)
            .column()
            .shrink(0.0)
            .gap(1)
            .border(BorderStyle::Heavy)
            .border_sides(Sides::LEFT)
            .border_color(theme.background.base)
            .padding_edge(Edge::Top, 1)
            .padding_edge(Edge::Bottom, 1)
            .padding_edge(Edge::Left, 2)
            .padding_edge(Edge::Right, 2)
            .bg(theme.background.raised.base)
            .child(&header)
            .child(&children)
            .child(&error);
        let inner = Rc::new(BlockInner {
            app: cx.app.clone(),
            theme: cx.tui.live_theme(),
            root,
            header,
            header_widgets: RefCell::default(),
            children,
            error,
            state: RefCell::default(),
            colors: Cell::default(),
            hover: Cell::new(false),
            click: RefCell::default(),
            groups: cx.groups.clone(),
            still: Cell::new(false),
        });
        inner.root.on_hover(bind!(inner, |inner, _, hovered| {
            let clickable = inner.state.borrow().as_ref().is_some_and(|state| state.clickable);
            inner.root.mouse_pointer(opencode_tui_ui::click_pointer(clickable));
            inner.hover.set(hovered && clickable);
            inner.paint_background();
        }));
        inner.root.on_click(bind!(inner, |inner, cx, _| {
            if cx.app().selected_text().is_some_and(|text| !text.is_empty()) {
                return;
            }
            let clickable = inner.state.borrow().as_ref().is_some_and(|state| state.clickable);
            let click = inner.click.borrow().clone();
            if let (true, Some(click)) = (clickable, click) {
                click();
            }
        }));
        Self(inner)
    }

    pub fn root(&self) -> &View {
        &self.0.root
    }

    /// The column the view adds its children to.
    pub fn children(&self) -> &View {
        &self.0.children
    }

    pub fn on_click(&self, click: impl Fn() + 'static) {
        *self.0.click.borrow_mut() = Some(Rc::new(click));
    }

    /// Sets the header and error colors the next [`BlockTool::set`] paints with.
    pub fn colors(&self, colors: BlockColors) {
        if self.0.colors.replace(colors) != colors {
            self.0.state.take();
        }
    }

    /// Sets the header and error colors, keeping what the block shows, for [`Self::restyle`] to paint.
    pub fn recolor(&self, colors: BlockColors) {
        self.0.colors.set(colors);
    }

    /// The block paints in Quiet, where only the live line spins: its view's own spinners stay still too.
    pub fn still(&self) -> bool {
        self.0.groups.quiet()
    }

    /// Shows the children column when it has a visible child (an empty one would add a gap).
    pub fn show_children(&self, visible: bool) {
        self.0.children.visible(visible);
    }

    /// Paints in the live theme again; a spinner in the header keeps its frame.
    pub fn restyle(&self) {
        let inner = &self.0;
        let theme = inner.theme.get();
        inner.root.border_color(theme.background.base);
        inner.paint_background();
        let Some(block) = inner.state.borrow().clone() else { return };
        let (spinner_fg, fg) = inner.header_colors(&block);
        let widgets = inner.header_widgets.borrow();
        if let Some(spinner) = &widgets.0 {
            spinner.set_color(spinner_fg);
        }
        widgets.1.iter().for_each(|text| {
            text.fg(fg);
        });
        inner.error.fg(inner.colors.get().error.unwrap_or(theme.text.feedback.error.base));
    }

    pub fn set(&self, block: Block) {
        let inner = &self.0;
        let still = self.still();
        if inner.still.replace(still) == still && inner.state.borrow().as_ref() == Some(&block) {
            return;
        }
        let spins = block.spinner && !still;
        let theme = &inner.theme.get();
        if !block.clickable {
            inner.hover.set(false);
        }
        inner.paint_background();
        let colors = inner.colors.get();
        let (spinner_fg, fg) = inner.header_colors(&block);
        let spinner =
            |label: &str| Spinner::new(&inner.app).color(spinner_fg).label(label.strip_prefix("# ").unwrap_or(label));
        inner.header.clear();
        inner.header.visible(block.header != Header::None);
        let mut widgets = (None, Vec::new());
        match &block.header {
            Header::None => {}
            Header::Title(title) if spins => {
                let spinner = spinner(title);
                inner.header.add(&spinner);
                widgets.0 = Some(spinner);
            }
            Header::Title(title) => {
                let text = Text::new(&inner.app, title.clone()).fg(fg);
                inner.header.add(&text);
                widgets.1.push(text);
            }
            Header::Path { label, value } => {
                if spins {
                    let spinner = spinner(label).shrink(0.0);
                    inner.header.add(&spinner);
                    widgets.0 = Some(spinner);
                } else {
                    let text = Text::new(&inner.app, label.clone()).shrink(0.0).fg(fg);
                    inner.header.add(&text);
                    widgets.1.push(text);
                }
                let max = (block.width - 6 - label.width() as i64 - if spins { 2 } else { 0 }).max(2);
                let text =
                    Text::new(&inner.app, truncate_file_path(value, max)).fg(fg).wrap(WrapMode::None).truncate(true);
                inner.header.add(&text);
                widgets.1.push(text);
            }
        }
        *inner.header_widgets.borrow_mut() = widgets;
        let error = block.error.as_deref().map(strip_ansi_sequences).unwrap_or_default();
        inner.error.visible(!error.is_empty());
        inner.error.fg(colors.error.unwrap_or(theme.text.feedback.error.base));
        inner.error.set_text(error);
        *inner.state.borrow_mut() = Some(block);
    }
}

impl BlockInner {
    /// The raised surface, darker under the pointer of a clickable block.
    fn paint_background(&self) {
        let theme = self.theme.get();
        // `decrease` finds the token by reference, so it takes the theme's own field.
        let raised = &theme.background.raised.base;
        self.root.bg(if self.hover.get() { theme.decrease(raised, 1) } else { *raised });
    }

    /// The header's spinner and text colors.
    fn header_colors(&self, block: &Block) -> (Color, Color) {
        let theme = self.theme.get();
        let header = self.colors.get().header;
        let warning = theme.text.feedback.warning.base;
        if block.permission { (warning, warning) } else { (theme.text.muted, header.unwrap_or(theme.text.muted)) }
    }
}

/// `StatusBadge`: a padded label on a darker background.
pub fn status_badge(app: &App, theme: &Theme, label: &str, raised: bool) -> Text {
    let badge = Text::new(app, format!(" {label} ")).shrink(0.0);
    paint_badge(&badge, theme, raised);
    badge
}

pub fn paint_badge(badge: &Text, theme: &Theme, raised: bool) {
    // `decrease` finds the token by reference, so this borrows the theme's own field.
    let background = if raised { &theme.background.raised.base } else { &theme.background.base };
    badge.bg(theme.decrease(background, 1)).fg(theme.text.muted);
}
