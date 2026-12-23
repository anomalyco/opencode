//! A filterable select dialog with keyboard and mouse navigation.

use crate::bind;
use crate::dialog::{
    DIALOG_INSET, DIALOG_LIST_INSET, DialogCx, Dialogs, FocusId, FooterAction, FooterProps, HeaderProps, header,
    layout_view,
};
use crate::fuzzy;
use crate::keymap::{Bind, KeymapLayer, TuiCommand};
use crate::locale::{string_width, take_width, truncate_width};
use crate::theme::Surface;
use opencode_api_types::js;
use opentui::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// How a long title is cut (`truncateTitle`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Truncate {
    /// `Locale.truncate`: cut the end.
    #[default]
    Right,
    /// `Locale.truncateLeft`: cut the start.
    Left,
    /// Show the whole title.
    None,
}

/// A handler of one option.
pub type OnOption<T> = Rc<dyn Fn(&SelectOption<T>)>;
/// An option's own select handler, given the dialog stack.
pub type OnDialog = Rc<dyn Fn(&Dialogs)>;
/// A handler of text, such as the filter.
pub type OnText = Rc<dyn Fn(&str)>;
/// Whether an action is disabled for the selected option.
pub type ActionDisabled<T> = Rc<dyn Fn(Option<&SelectOption<T>>) -> bool>;

/// Draws a row's gutter in the row's text color (TS `gutter`).
pub type Gutter = Rc<dyn Fn(&App, Color) -> AnyWidget>;

/// What shows below the list while an option is selected (TS `detail`).
#[derive(Clone)]
pub enum Detail {
    /// Muted text that wraps by word.
    Text(String),
    /// Built each time the option becomes selected.
    View(Rc<dyn Fn(&DialogCx) -> AnyWidget>),
}

/// `DialogSelectChoice`: the trailing value of a row that can be changed. The selected row shows how: `‹ dark ›`
/// cycles with ←/→, `opencode ↵` opens a picker. Other rows pad the value to the same width so it does not shift
/// as the selection moves. The value extends two cells into the row's right padding, so it ends where plain
/// footers do.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub value: String,
    /// Enter opens a picker instead of cycling.
    pub open: bool,
}

#[derive(Clone)]
pub struct SelectOption<T> {
    pub title: String,
    pub value: T,
    pub description: Option<String>,
    /// Replaces the description with spans, each in its own color, or in the description's for `None`; a color of
    /// its own stays on the highlighted row.
    pub description_spans: Option<Vec<(String, Option<Color>)>>,
    pub search_text: Option<String>,
    /// Replaces the description while the list is flattened by a search (`searchDescription`).
    pub search_description: Option<String>,
    /// The footer while the list is flattened by a search.
    pub search_footer: Option<String>,
    /// Muted lines under the row, cut in the middle to fit.
    pub details: Vec<String>,
    pub footer: Option<String>,
    pub footer_color: Option<Color>,
    /// The footer's own color, kept on the highlighted row too (a styled span in TS, such as the favorite marker).
    pub footer_fg: Option<Color>,
    /// Cells the footer extends into the row's right padding, such as 2 for a `DialogSelectChoice` value.
    pub footer_overhang: u32,
    pub title_width: Option<usize>,
    pub truncate: Truncate,
    /// Replaces the title (TS `titleView`): spans with their own color, or the row's for `None`.
    pub title_spans: Option<Vec<(String, Option<Color>)>>,
    pub category: Option<String>,
    pub disabled: bool,
    /// Marks the row as current besides the dialog's `current`, for a list with more than one.
    pub current: bool,
    /// The row background while selected.
    pub bg: Option<Color>,
    /// The row text color while selected.
    pub fg: Option<Color>,
    pub gutter: Option<Gutter>,
    /// Shown below the list while this option is selected.
    pub detail: Option<Detail>,
    /// Replaces the footer with a value that can be changed.
    pub choice: Option<Choice>,
    pub on_select: Option<OnDialog>,
}

impl<T> SelectOption<T> {
    pub fn new(title: impl Into<String>, value: T) -> Self {
        Self {
            title: title.into(),
            value,
            description: None,
            description_spans: None,
            search_text: None,
            search_description: None,
            search_footer: None,
            details: Vec::new(),
            footer: None,
            footer_color: None,
            footer_fg: None,
            footer_overhang: 0,
            title_width: None,
            truncate: Truncate::Right,
            title_spans: None,
            category: None,
            disabled: false,
            current: false,
            bg: None,
            fg: None,
            gutter: None,
            detail: None,
            choice: None,
            on_select: None,
        }
    }

    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn category(mut self, category: impl Into<String>) -> Self {
        self.category = Some(category.into());
        self
    }

    pub fn footer(mut self, footer: impl Into<String>) -> Self {
        self.footer = Some(footer.into());
        self
    }

    pub fn search_text(mut self, text: impl Into<String>) -> Self {
        self.search_text = Some(text.into());
        self
    }

    pub fn on_select(mut self, run: impl Fn(&Dialogs) + 'static) -> Self {
        self.on_select = Some(Rc::new(run));
        self
    }
}

/// The footer group an action sits in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Primary,
    Secondary,
}

/// What an action runs on.
pub enum ActionRun<T> {
    /// The selected option; the action is disabled without one.
    Selected(OnOption<T>),
    /// The dialog (`selection: "none"`).
    Dialog(Rc<dyn Fn()>),
}

impl<T> Clone for ActionRun<T> {
    fn clone(&self) -> Self {
        match self {
            Self::Selected(run) => Self::Selected(run.clone()),
            Self::Dialog(run) => Self::Dialog(run.clone()),
        }
    }
}

/// A title that may follow the selected option, such as `favorite` and `unfavorite`.
pub type ActionTitle<T> = Rc<dyn Fn(Option<&SelectOption<T>>) -> String>;

/// `DialogSelectAction`: a command shown in the footer with its shortcut.
pub struct SelectAction<T> {
    pub command: String,
    pub title: ActionTitle<T>,
    /// The binding when the config has none.
    pub bind: Option<String>,
    pub group: Option<Group>,
    pub hidden: bool,
    /// Hides the action for some selections, such as a toggle that only applies to some rows. Its binding is off
    /// while it is hidden, so the key goes on to the select.
    pub hidden_when: Option<ActionDisabled<T>>,
    pub disabled: Option<ActionDisabled<T>>,
    pub run: ActionRun<T>,
}

impl<T> Clone for SelectAction<T> {
    fn clone(&self) -> Self {
        Self {
            command: self.command.clone(),
            title: self.title.clone(),
            bind: self.bind.clone(),
            group: self.group,
            hidden: self.hidden,
            hidden_when: self.hidden_when.clone(),
            disabled: self.disabled.clone(),
            run: self.run.clone(),
        }
    }
}

impl<T: 'static> SelectAction<T> {
    pub fn new(command: impl Into<String>, title: impl Into<String>, run: impl Fn(&SelectOption<T>) + 'static) -> Self {
        let title = title.into();
        Self {
            command: command.into(),
            title: Rc::new(move |_| title.clone()),
            bind: None,
            group: None,
            hidden: false,
            hidden_when: None,
            disabled: None,
            run: ActionRun::Selected(Rc::new(run)),
        }
    }
}

/// `footerHints`: a label shown in the footer with no command.
#[derive(Clone, Debug)]
pub struct FooterHint {
    pub title: String,
    pub label: String,
    pub group: Option<Group>,
}

/// Options for a filter, from the TS `search` prop: they replace filtering, and the list is flat.
pub type Search<T> = Rc<dyn Fn(&str) -> Vec<SelectOption<T>>>;
/// Options as a function of the filter, for lists that change with it, such as the command palette.
pub type Options<T> = Rc<dyn Fn(&str) -> Vec<SelectOption<T>>>;

pub struct SelectProps<T> {
    pub title: String,
    /// Muted line below the title.
    pub description: Option<String>,
    /// Blank rows above the footer while it shows; 1 by default.
    pub footer_gap: u32,
    /// Fill the parent's height, keeping the footer at the bottom.
    pub grow: bool,
    pub placeholder: Option<String>,
    /// Puts the search input in the header row in place of the title.
    pub search_in_title: bool,
    /// The search input's placeholder while it replaces the title, such as `Search models`.
    pub title_placeholder: Option<String>,
    pub options: Options<T>,
    pub flat: bool,
    /// `fuzzysort`'s normalized threshold; 0 keeps every match.
    pub filter_threshold: f64,
    pub on_move: Option<OnOption<T>>,
    pub on_filter: Option<OnText>,
    pub on_select: Option<OnOption<T>>,
    pub on_cancel: Option<Rc<dyn Fn()>>,
    pub skip_filter: bool,
    pub search: Option<Search<T>>,
    pub render_filter: bool,
    pub locked: bool,
    pub preserve_selection: bool,
    pub actions: Vec<SelectAction<T>>,
    pub footer_hints: Vec<FooterHint>,
    /// Hints read again at each render, after `footer_hints`, for hints that follow the caller's state.
    pub dynamic_hints: Option<Rc<dyn Fn() -> Vec<FooterHint>>>,
    /// Replaces the title text (TS `titleView`).
    pub title_view: Option<AnyWidget>,
    /// Drawn instead of `No items available`, built at each render (TS `emptyView`).
    pub empty_view: Option<Rc<dyn Fn() -> AnyWidget>>,
    /// Drawn instead of `No results found` (TS `noMatchView`).
    pub no_match_view: Option<Rc<dyn Fn() -> AnyWidget>>,
    /// More commands for the dialog's layer (TS `bindings`).
    pub bindings: Vec<TuiCommand>,
    pub current: Option<T>,
    /// Selected when the dialog opens, like `current` but without its marker.
    pub focus_target: Option<T>,
    pub focus_current: bool,
    pub section_navigation: bool,
    /// Content before the footer's secondary actions.
    pub footer: Option<AnyWidget>,
    /// No footer while `footer` is hidden and no action shows, as for TS `footer={shown ? … : undefined}`. Call
    /// [`Select::refresh_footer`] after showing or hiding it.
    pub collapse_footer: bool,
    /// Shows a selected row's description in the detail area when it clips on the row (`clippedDescriptionDetail`).
    pub clipped_description_detail: bool,
}

impl<T: Clone + 'static> SelectProps<T> {
    pub fn new(title: impl Into<String>, options: Vec<SelectOption<T>>) -> Self {
        Self::dynamic(title, Rc::new(move |_| options.clone()))
    }

    pub fn dynamic(title: impl Into<String>, options: Options<T>) -> Self {
        Self {
            title: title.into(),
            description: None,
            footer_gap: 1,
            grow: false,
            placeholder: None,
            search_in_title: false,
            title_placeholder: None,
            options,
            flat: false,
            filter_threshold: 0.0,
            on_move: None,
            on_filter: None,
            on_select: None,
            on_cancel: None,
            skip_filter: false,
            search: None,
            render_filter: true,
            locked: false,
            preserve_selection: false,
            actions: Vec::new(),
            footer_hints: Vec::new(),
            dynamic_hints: None,
            title_view: None,
            empty_view: None,
            no_match_view: None,
            bindings: Vec::new(),
            current: None,
            focus_target: None,
            focus_current: true,
            section_navigation: false,
            footer: None,
            collapse_footer: false,
            clipped_description_detail: false,
        }
    }
}

pub fn content_width(dialog_width: u32) -> u32 {
    dialog_width.saturating_sub(DIALOG_LIST_INSET * 2 + 4)
}

struct State<T> {
    filter: String,
    selected: usize,
    selection: Option<(T, Option<String>)>,
    reset_selection: bool,
    grouped: Vec<(String, Vec<usize>)>,
    flat: Vec<usize>,
    filtered: Vec<SelectOption<T>>,
    /// Where each position's entry starts, its category header included, and last the list's height.
    starts: Vec<u32>,
    /// Where each position's row starts, below its header.
    tops: Vec<u32>,
    /// Whether any option has a detail.
    detailed: bool,
    /// The list's rows as TS counts them for its height: a line per option and detail, and the headers. Line breaks
    /// in titles do not count.
    rows: u32,
}

struct Inner<T> {
    cx: Rc<DialogCx>,
    props: SelectProps<T>,
    state: RefCell<State<T>>,
    input: Option<Input>,
    body: View,
    scroll: ScrollBox,
    footer_slot: View,
    /// The rows of the positions in `window`, kept across renders as TS `<For>` keeps them. Only the rows near the
    /// view are mounted; `above` and `below` stand in for the others at their height.
    rows: RefCell<Vec<Row<T>>>,
    /// The positions `rows` holds, or `None` while the list's children are not in order.
    window: Cell<Option<(usize, usize)>>,
    above: View,
    below: View,
    /// The mounted category rows: name, whether first, and the row.
    headers: RefCell<Vec<(String, bool, View)>>,
    /// Set when `filtered` changes, so the next render matches rows to it.
    rows_stale: Cell<bool>,
    /// The content width the rows' details were cut to.
    width: Cell<u32>,
    /// Whether any option's description clips at a row width (`hasDetail`), until the options change.
    clips: Cell<Option<(usize, bool)>>,
    /// The position of the row drawn as selected.
    active: Cell<Option<usize>>,
    /// Whether the body holds the list rather than the empty view.
    listed: Cell<bool>,
    /// What follows the list in the body: the detail area.
    tail: RefCell<Vec<AnyWidget>>,
    /// What the footer shows, to rebuild it only when that changes.
    footer_key: RefCell<Option<FooterKey>>,
    /// A selection scroll waiting for the list's new height (`scrollAfterLayout`).
    scroll_after_layout: Cell<bool>,
    /// The options' search strings, prepared once rather than on every keystroke.
    prepared: RefCell<fuzzy::Cache>,
    /// The last submit or action came from a key or a click, not from its command run by name.
    by_input: Cell<bool>,
}

struct Row<T> {
    option: SelectOption<T>,
    description: Option<String>,
    footer: Option<String>,
    active: bool,
    /// Set when the row kept its outer view across a look change (such as flat ↔ grouped), so `line` needs rebuilding.
    line_stale: bool,
    /// The option's line, built again when `active` or the row's look changes.
    line: View,
    /// The line and the detail lines, with the mouse handler.
    view: View,
}

/// Whether the footer is narrow, and each footer item's group, title, key, whether disabled, and whether it runs an
/// action.
type FooterKey = (bool, Vec<(Group, String, Option<String>, bool, bool)>);

/// An option as its row draws it: the option, its description, and its footer.
type Look<'a, T> = (&'a SelectOption<T>, Option<&'a str>, Option<&'a str>);

impl<T: PartialEq> Row<T> {
    // Whether this row's outer view (its details and mouse handler) can be kept for `option`.
    fn same_shell(&self, option: &SelectOption<T>) -> bool {
        self.option.value == option.value && self.option.details == option.details
    }

    // Whether this row draws `look` as a new row would. Gutters are compared by identity.
    fn draws(&self, (option, description, footer): Look<'_, T>) -> bool {
        let row = &self.option;
        self.same_shell(option)
            && self.description.as_deref() == description
            && self.footer.as_deref() == footer
            && row.title == option.title
            && row.title_spans == option.title_spans
            && row.description_spans == option.description_spans
            && row.title_width == option.title_width
            && row.truncate == option.truncate
            && row.fg == option.fg
            && row.bg == option.bg
            && row.footer_color == option.footer_color
            && row.footer_fg == option.footer_fg
            && row.footer_overhang == option.footer_overhang
            && row.choice == option.choice
            && match (&row.gutter, &option.gutter) {
                (None, None) => true,
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                _ => false,
            }
    }
}

/// The select's handle (TS `DialogSelectRef`). Cloning is cheap.
pub struct Select<T>(Rc<Inner<T>>);

impl<T> Clone for Select<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

/// Builds `DialogSelect` in `cx` and returns the dialog content and the handle.
pub fn select<T: Clone + PartialEq + 'static>(cx: &Rc<DialogCx>, props: SelectProps<T>) -> (View, Select<T>) {
    let app = &cx.app;
    let theme = &cx.theme;
    let search_in_title = props.search_in_title && props.render_filter;
    let placeholder = props
        .title_placeholder
        .as_deref()
        .filter(|_| search_in_title)
        .or(props.placeholder.as_deref())
        .unwrap_or("Search");
    let input = props.render_filter.then(|| {
        Input::new(app)
            .mouse_pointer(MousePointer::DEFAULT)
            .grow(1.0)
            .basis(Length::Auto)
            .placeholder(placeholder)
            .placeholder_color(theme.text.muted)
            .colors(theme.text.formfield.focused, Color::TRANSPARENT)
            .focused_colors(theme.text.formfield.base, theme.background.formfield.focused)
            .cursor_color(theme.text.base)
    });
    // Headers and option rows are a plain column, so a move lays out only the rows it restyles.
    let scroll = cx.scroll_box().scrollbars(false).layout_mode(LayoutMode::List);
    let body =
        View::new(app).margin_edge(Edge::Left, -(DIALOG_INSET as i32)).margin_edge(Edge::Right, -(DIALOG_INSET as i32));
    let footer_slot = View::new(app);
    let inner = Rc::new(Inner {
        cx: cx.clone(),
        props,
        state: RefCell::new(State {
            filter: String::new(),
            selected: 0,
            selection: None,
            reset_selection: false,
            grouped: Vec::new(),
            flat: Vec::new(),
            filtered: Vec::new(),
            starts: vec![0],
            tops: Vec::new(),
            detailed: false,
            rows: 0,
        }),
        input: input.clone(),
        body,
        scroll,
        footer_slot,
        rows: RefCell::new(Vec::new()),
        window: Cell::new(None),
        above: View::new(app),
        below: View::new(app),
        headers: RefCell::new(Vec::new()),
        rows_stale: Cell::new(true),
        width: Cell::new(0),
        clips: Cell::new(None),
        active: Cell::new(None),
        listed: Cell::new(false),
        tail: RefCell::new(Vec::new()),
        footer_key: RefCell::new(None),
        by_input: Cell::new(false),
        scroll_after_layout: Cell::new(false),
        prepared: RefCell::default(),
    });
    // The dialog owns the select; handlers hold weak references.
    let owner = inner.clone();
    cx.on_close(opentui::keymap::Disposer::new(move || drop(owner)));
    let handle = Select(inner);
    handle.recompute((handle.0.props.options)(""));
    handle.focus_initial();
    handle.register_layer();
    let weak = Rc::downgrade(&handle.0);
    // A scroll in the middle of layout mounts the rows it reaches, as the frame paints before `on_scroll` would.
    handle.0.scroll.content_view().on_resize(bind!(weak, |inner, _, _| {
        if inner.scroll_after_layout.replace(false) {
            let select = Select(inner);
            select.scroll_to_selection(false);
            let covered = {
                let state = select.0.state.borrow();
                state.flat.is_empty() || select.covers(&state)
            };
            if !covered {
                select.render();
            }
        }
    }));
    // A scroll past the mounted rows, by the wheel or a layout that clamped or applied a scroll, mounts the rows it
    // reaches before the frame paints.
    handle.0.scroll.on_scroll(bind!(weak, |inner, _, _| {
        let select = Select(inner);
        let covered = {
            let state = select.0.state.borrow();
            state.flat.is_empty() || select.covers(&state)
        };
        if !covered {
            select.render();
        }
    }));
    // The list's height changed: its box takes the new limits later in this layout, so scroll after it.
    handle.0.scroll.wrapper_view().on_resize(bind!(weak, |inner, cx, _| {
        if inner.scroll_after_layout.replace(false) {
            cx.app().defer(bind!(inner, |inner, _| Select(inner).scroll_to_selection(false)));
        }
    }));
    // TS reads the terminal size reactively: the list height, the details' width and the footer follow a resize.
    let resized = app.on_resize(bind!(weak, |inner, _cx, _, _| {
        let select = Select(inner);
        select.render();
        // Before layout the box clamps a scroll to its last limits, where a move past the end is the end.
        let (rows, height) = (select.list_rows().0, select.list_height());
        let scroll = &select.0.scroll;
        if scroll.content_view().rect().height == rows as f32 && scroll.wrapper_view().rect().height == height as f32 {
            select.scroll_to_selection(false);
        } else {
            select.0.scroll_after_layout.set(true);
        }
    }));
    let resizes = app.clone();
    cx.on_close(opentui::keymap::Disposer::new(move || {
        resizes.remove_handler(resized);
    }));

    let props = &handle.0.props;
    let on_close: Option<Rc<dyn Fn()>> = props.on_cancel.clone();
    // Rows reserve a gutter, so the header and footer line up with the list's inset rather than the layout's.
    let head = View::new(app).padding_x(DIALOG_LIST_INSET - DIALOG_INSET);
    match input.as_ref().filter(|_| search_in_title) {
        Some(input) => {
            head.add(&header(
                cx,
                HeaderProps { title_view: Some(input.as_any()), gap: Some(2), on_close, ..HeaderProps::default() },
            ));
        }
        None => {
            head.add(&header(
                cx,
                HeaderProps {
                    title: props.title.clone(),
                    title_view: props.title_view.clone(),
                    description: props.description.clone(),
                    on_close,
                    ..HeaderProps::default()
                },
            ));
            if let Some(input) = &input {
                head.add(&View::new(app).padding_edge(Edge::Top, 1).child(input));
            }
        }
    }
    if let Some(input) = &input {
        input.on_change(bind!(handle.0, |inner, _cx, value| {
            let select = Select(inner);
            if select.0.props.locked {
                return;
            }
            select.filter_changed(value.to_owned());
        }));
        cx.editor(bind!(handle.0, |inner| {
            let select = Select(inner);
            let focused = select.0.input.as_ref().is_some_and(|input| input.is_focused());
            if !focused || select.filter().is_empty() {
                return false;
            }
            select.set_filter("");
            true
        }));
        cx.focus(input);
    }
    handle.render();
    let kept = cx.keep(bind!(handle.0, |inner| Some(Kept::of(&Select(inner)))));
    if let Some(kept) = kept.flatten() {
        handle.reapply(kept);
    }
    let root =
        layout_view(cx, &head, &handle.0.body, Some(&handle.0.footer_slot), DIALOG_INSET, handle.0.props.footer_gap);
    if handle.0.props.grow {
        // The layout and the body's wrapper grow, so the footer sits at the bottom of the parent.
        root.grow(1.0);
        if let Some(wrapper) = root.children().get(1) {
            wrapper.grow(1.0);
        }
    }
    (root, handle)
}

/// What a select built again in a new theme takes over: the filter with the input's cursor, the selection, and
/// the scroll offset.
struct Kept<T> {
    filter: String,
    cursor: u32,
    selected: Option<T>,
    top: f64,
}

impl<T: Clone + PartialEq + 'static> Kept<T> {
    fn of(select: &Select<T>) -> Self {
        Self {
            filter: select.filter(),
            cursor: select.0.input.as_ref().map_or(0, |input| input.cursor_offset()),
            selected: select.selected().map(|option| option.value),
            top: select.scroll_top(),
        }
    }
}

impl<T: Clone + PartialEq + 'static> Select<T> {
    pub fn filter(&self) -> String {
        self.0.state.borrow().filter.clone()
    }

    /// The options after filtering, in list order.
    pub fn filtered(&self) -> Vec<SelectOption<T>> {
        self.0.state.borrow().filtered.clone()
    }

    pub fn selected(&self) -> Option<SelectOption<T>> {
        let state = self.0.state.borrow();
        state.flat.get(state.selected).map(|&index| state.filtered[index].clone())
    }

    /// Sets the filter, through the input when there is one.
    pub fn set_filter(&self, value: &str) {
        if let Some(input) = &self.0.input {
            input.set_value(value);
            self.filter_changed(value.to_owned());
            return;
        }
        if value == self.0.state.borrow().filter {
            return;
        }
        self.filter_changed(value.to_owned());
    }

    /// Whether the option picked last, or the action run last, came with a key or a click, not by running its command
    /// by name.
    pub fn by_input(&self) -> bool {
        self.0.by_input.get()
    }

    /// Draws the footer again, after the `footer` content was shown or hidden.
    pub fn refresh_footer(&self) {
        self.0.footer_key.replace(None);
        self.render_footer();
    }

    /// Replaces the search input's placeholder, as a changed `titlePlaceholder` does.
    pub fn set_placeholder(&self, text: &str) {
        if let Some(input) = &self.0.input {
            input.placeholder(text);
        }
    }

    /// Selects the option with `value`, centering it.
    pub fn move_to(&self, value: &T) {
        let index = self.index_of(value);
        if let Some(index) = index {
            self.move_index(index, true, true);
        }
    }

    /// The list's scroll offset in rows.
    pub fn scroll_top(&self) -> f64 {
        self.0.scroll.scroll_position().1
    }

    /// How many options have their rows mounted: those near the view.
    pub fn mounted(&self) -> usize {
        self.0.rows.borrow().len()
    }

    /// Takes over the filter, selection and scroll of the select this one replaces, without running `on_filter` or
    /// `on_move`, so a dialog built again shows the rows the old one showed.
    fn reapply(&self, kept: Kept<T>) {
        if !kept.filter.is_empty() {
            if let Some(input) = &self.0.input {
                input.set_value(&kept.filter);
                input.set_cursor_offset(kept.cursor);
            }
            let options = (self.props().options)(&kept.filter);
            self.0.state.borrow_mut().filter = kept.filter;
            self.recompute(options);
        }
        if let Some(index) = kept.selected.and_then(|value| self.index_of(&value)) {
            self.0.state.borrow_mut().selected = index;
            self.remember_selection();
        }
        self.0.scroll.scroll_to(0.0, kept.top);
        self.render();
    }

    /// Replaces the options, keeping the selection on the same value where it can (the TS options effect).
    pub fn set_options(&self, options: Vec<SelectOption<T>>) {
        self.recompute(options);
        self.options_changed();
        self.render();
    }

    /// Asks `options` again for the current filter.
    pub fn reload(&self) {
        self.set_options((self.props().options)(&self.filter()));
    }

    fn props(&self) -> &SelectProps<T> {
        &self.0.props
    }

    fn index_of(&self, value: &T) -> Option<usize> {
        let state = self.0.state.borrow();
        state.flat.iter().position(|&index| state.filtered[index].value == *value)
    }

    /// [`Self::index_of`] for a list that shows a value in several categories, such as a model under Recent and
    /// under its provider: the copy in `category` where there is one.
    fn index_in(&self, value: &T, category: Option<&str>) -> Option<usize> {
        let state = self.0.state.borrow();
        let option = |at: usize| &state.filtered[state.flat[at]];
        let copies: Vec<usize> = (0..state.flat.len()).filter(|&at| option(at).value == *value).collect();
        copies.iter().copied().find(|&at| option(at).category.as_deref() == category).or(copies.first().copied())
    }

    fn count(&self) -> usize {
        self.0.state.borrow().flat.len()
    }

    // `filtered`, `grouped`, and `flat` from the options for the current filter.
    fn recompute(&self, options: Vec<SelectOption<T>>) {
        let props = self.props();
        let mut state = self.0.state.borrow_mut();
        let filter = state.filter.clone();
        let filtered: Vec<SelectOption<T>> = match &props.search {
            Some(search) => {
                let mut found = search(&filter);
                found.retain(|x| !x.disabled);
                found
            }
            None => {
                let needle = filter.to_lowercase();
                if props.skip_filter || !props.render_filter || needle.is_empty() {
                    let mut kept = options;
                    kept.retain(|x| !x.disabled);
                    kept
                } else {
                    let options: Vec<&SelectOption<T>> = options.iter().filter(|x| !x.disabled).collect();
                    fuzzy::go_cached(
                        &mut self.0.prepared.borrow_mut(),
                        &needle,
                        &options,
                        |option| {
                            [Some(option.title.as_str()), option.category.as_deref(), option.search_text.as_deref()]
                        },
                        // Title matches weigh twice as much as category and search text.
                        |scores| scores[0] * 2.0 + scores[1] + scores[2],
                        props.filter_threshold,
                    )
                    .into_iter()
                    .map(|index| options[index].clone())
                    .collect()
                }
            }
        };
        let flatten = props.search.is_some() || (props.flat && !filter.is_empty());
        let grouped: Vec<(String, Vec<usize>)> = if flatten {
            if filtered.is_empty() { Vec::new() } else { vec![(String::new(), (0..filtered.len()).collect())] }
        } else {
            let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
            for (index, option) in filtered.iter().enumerate() {
                let category = option.category.clone().unwrap_or_default();
                match groups.iter_mut().find(|(name, _)| *name == category) {
                    Some((_, members)) => members.push(index),
                    None => groups.push((category, vec![index])),
                }
            }
            groups
        };
        let mut flat = Vec::with_capacity(filtered.len());
        let (mut starts, mut tops) = (Vec::with_capacity(filtered.len() + 1), Vec::with_capacity(filtered.len()));
        let (mut y, mut rows) = (0, 0);
        for (i, (category, members)) in grouped.iter().enumerate() {
            for (k, &index) in members.iter().enumerate() {
                starts.push(y);
                if k == 0 && !category.is_empty() {
                    let header = if i > 0 { 2 } else { 1 };
                    (y, rows) = (y + header + breaks(category), rows + header);
                }
                tops.push(y);
                // TS scrolls by the laid-out row: a title's line breaks add rows, as the queued prompts' do.
                y += option_rows(look(&filtered[index], flatten));
                rows += 1 + filtered[index].details.len() as u32;
                flat.push(index);
            }
        }
        starts.push(y);
        state.rows = rows;
        state.detailed = filtered.iter().any(|option| option.detail.is_some());
        state.starts = starts;
        state.tops = tops;
        state.flat = flat;
        state.grouped = grouped;
        state.filtered = filtered;
        self.0.rows_stale.set(true);
        self.0.clips.set(None);
    }

    // `focusTarget ?? current` with `focusCurrent`, used at mount and when the filter clears.
    fn current(&self) -> Option<T> {
        let props = self.props();
        props.focus_target.clone().or_else(|| props.current.clone()).filter(|_| props.focus_current)
    }

    fn focus_initial(&self) {
        if self.props().search.is_some() {
            self.search_changed(false, true);
            return;
        }
        let Some(current) = self.current() else {
            self.remember_selection();
            return;
        };
        match self.index_of(&current) {
            Some(index) => {
                self.0.state.borrow_mut().selected = index;
                self.remember_selection();
                self.scroll_to_selection(true);
            }
            None => self.remember_selection(),
        }
    }

    fn remember_selection(&self) {
        let option = self.selected();
        self.0.state.borrow_mut().selection = option.map(|option| (option.value, option.category));
    }

    fn filter_changed(&self, value: String) {
        let options = (self.props().options)(&value);
        self.0.state.borrow_mut().filter = value.clone();
        if let Some(on_filter) = &self.props().on_filter {
            on_filter(&value);
        }
        self.recompute(options);
        if self.props().search.is_some() {
            self.search_changed(true, false);
            self.render();
            return;
        }
        if !value.is_empty() {
            self.0.state.borrow_mut().reset_selection = true;
            if self.count() > 0 {
                self.move_index(0, true, false);
            }
            self.render();
            return;
        }
        // The options effect runs as well, since the options may depend on the filter.
        self.options_changed();
        if let Some(index) = self.current().and_then(|current| self.index_of(&current)) {
            self.move_index(index, true, true);
        }
        self.render();
    }

    fn options_changed(&self) {
        if self.props().search.is_some() {
            return;
        }
        let count = self.count();
        let props = self.props();
        if !props.preserve_selection && self.current().is_none() {
            if count > 0 {
                let mut state = self.0.state.borrow_mut();
                state.selected = reconcile(state.selected, count);
            }
            return;
        }
        let (reset, filtering) = {
            let state = self.0.state.borrow();
            (state.reset_selection, !state.filter.is_empty())
        };
        if reset && filtering {
            if count == 0 {
                return;
            }
            self.0.state.borrow_mut().selected = 0;
            self.remember_selection();
            return;
        }
        let previous = self.0.state.borrow().selection.clone();
        let Some((value, category)) = previous else {
            if let Some(index) = self.current().and_then(|current| self.index_of(&current)) {
                self.0.state.borrow_mut().selected = index;
            }
            self.remember_selection();
            return;
        };
        match self.index_in(&value, category.as_deref()) {
            Some(index) => {
                let moved = {
                    let state = self.0.state.borrow();
                    index != state.selected || state.filtered[state.flat[index]].category != category
                };
                self.0.state.borrow_mut().selected = index;
                self.remember_selection();
                if moved && (props.preserve_selection || (self.current().is_some() && !filtering)) {
                    // Before layout the scroll box still has the old rows' limits, and a move past them goes to
                    // the end, so a list whose rows changed scrolls once its content has the new height.
                    let laid_out = self.0.scroll.content_view().rect().height;
                    if laid_out == self.list_rows().0 as f32 {
                        self.scroll_to_selection(false);
                    } else {
                        self.0.scroll_after_layout.set(true);
                    }
                }
            }
            None => {
                if count == 0 {
                    return;
                }
                let mut state = self.0.state.borrow_mut();
                state.selected = reconcile(state.selected, count);
                drop(state);
                self.remember_selection();
            }
        }
    }

    fn search_changed(&self, query_changed: bool, current_changed: bool) {
        let (query, count) = (self.filter(), self.count());
        let current = self.current();
        let intended: Option<T> = if query_changed && !query.is_empty() {
            self.0.state.borrow().flat.first().map(|&index| self.0.state.borrow().filtered[index].value.clone())
        } else if (query_changed || current_changed) && current.is_some() {
            current
        } else if query_changed {
            let state = self.0.state.borrow();
            state.flat.get(reconcile(state.selected, count)).map(|&index| state.filtered[index].value.clone())
        } else {
            self.0.state.borrow().selection.as_ref().map(|(value, _)| value.clone())
        };
        let next = intended
            .and_then(|value| self.index_of(&value))
            .unwrap_or_else(|| reconcile(self.0.state.borrow().selected, count));
        if next >= count {
            return;
        }
        self.0.state.borrow_mut().selected = next;
        self.remember_selection();
        self.scroll_to_selection(query_changed || current_changed);
    }

    fn step(&self, delta: i64) {
        if self.props().locked || self.count() == 0 {
            return;
        }
        let next = move_wrap(self.0.state.borrow().selected, self.count(), delta);
        self.move_index(next, true, true);
    }

    fn move_section(&self, direction: i64) {
        if self.props().locked {
            return;
        }
        let target = {
            let state = self.0.state.borrow();
            let sections: Vec<&(String, Vec<usize>)> =
                state.grouped.iter().filter(|(_, members)| !members.is_empty()).collect();
            if sections.is_empty() {
                return;
            }
            let category =
                state.flat.get(state.selected).map(|&index| state.filtered[index].category.clone().unwrap_or_default());
            let current =
                sections.iter().position(|(name, _)| Some(name) == category.as_ref()).map_or(-1, |index| index as i64);
            let len = sections.len() as i64;
            let section = sections[((current + direction + len) % len) as usize];
            state.flat.iter().position(|&index| index == section.1[0])
        };
        if let Some(index) = target {
            self.move_index(index, true, true);
        }
    }

    // `moveTo`.
    fn move_index(&self, next: usize, center: bool, preserve: bool) {
        self.0.state.borrow_mut().selected = next;
        let option = self.selected();
        if let Some(option) = &option {
            let mut state = self.0.state.borrow_mut();
            state.selection = Some((option.value.clone(), option.category.clone()));
            state.reset_selection = !preserve;
        }
        if let (Some(option), Some(on_move)) = (&option, &self.props().on_move) {
            on_move(option);
        }
        self.scroll_to_selection(center);
        self.render();
    }

    fn submit(&self, by_input: bool) {
        if self.props().locked {
            return;
        }
        self.0.by_input.set(by_input);
        let Some(option) = self.selected() else { return };
        if let Some(run) = &option.on_select {
            run(&self.0.cx.dialogs);
        }
        if let Some(on_select) = &self.props().on_select {
            on_select(&option);
        }
    }

    fn trigger(&self, action: &SelectAction<T>) {
        if self.props().locked || self.action_disabled(action) {
            return;
        }
        match &action.run {
            ActionRun::Dialog(run) => run(),
            ActionRun::Selected(run) => {
                if let Some(option) = self.selected() {
                    run(&option);
                }
            }
        }
    }

    fn action_hidden(&self, action: &SelectAction<T>) -> bool {
        action.hidden_when.as_ref().is_some_and(|hidden| hidden(self.selected().as_ref()))
    }

    fn action_disabled(&self, action: &SelectAction<T>) -> bool {
        let option = self.selected();
        if matches!(action.run, ActionRun::Selected(_)) && option.is_none() {
            return true;
        }
        action.disabled.as_ref().is_some_and(|disabled| disabled(option.as_ref()))
    }

    fn register_layer(&self) {
        let weak = Rc::downgrade(&self.0);
        let command = |id: &str, title: &str, run: fn(&Select<T>)| {
            TuiCommand::new(id, bind!(weak, |inner, _, _| run(&Select(inner)))).title(title).group("Dialog")
        };
        let mut commands = vec![
            command("dialog.select.prev", "Previous item", |s| s.step(-1)),
            command("dialog.select.next", "Next item", |s| s.step(1)),
            command("dialog.select.page_up", "Page up", |s| s.step(-10)),
            command("dialog.select.page_down", "Page down", |s| s.step(10)),
            command("dialog.select.home", "First item", |s| {
                if !s.props().locked {
                    s.move_index(0, false, true);
                }
            }),
            command("dialog.select.end", "Last item", |s| {
                if !s.props().locked && s.count() > 0 {
                    s.move_index(s.count() - 1, false, true);
                }
            }),
            // A key that runs it brings its event; a run by name, as a plugin's, does not.
            TuiCommand::new(
                "dialog.select.submit",
                bind!(weak, |inner, _, event| Select(inner).submit(event.is_some())),
            )
            .title("Select item")
            .group("Dialog"),
        ];
        for action in self.props().actions.iter().filter(|action| !action.hidden) {
            let run = action.clone();
            // As the submit: a key brings its event, a run by name does not.
            let mut item = TuiCommand::new(
                action.command.clone(),
                bind!(weak, |inner, _, event| {
                    inner.by_input.set(event.is_some());
                    Select(inner).trigger(&run);
                }),
            )
            // Resolved without a selection so moving through the list does not rebuild the layer.
            .title((action.title)(None))
            .group("Dialog");
            if let Some(bind) = &action.bind {
                item = item.bind(Bind::Key(bind.clone()));
            }
            if action.hidden_when.is_some() {
                let action = action.clone();
                item = item.enabled(opentui::keymap::Condition::when(bind!(weak, |inner| {
                    !Select(inner).action_hidden(&action)
                })));
            }
            commands.push(item);
        }
        commands.extend(self.props().bindings.iter().cloned());
        if self.props().on_cancel.is_some() {
            commands.push(
                TuiCommand::inline(
                    "escape",
                    bind!(weak, |inner, _, _| {
                        if inner.cx.app.selected_text().is_some() {
                            inner.cx.app.clear_selection();
                            return;
                        }
                        if let Some(cancel) = &inner.props.on_cancel {
                            cancel();
                        }
                    }),
                )
                .title("Back")
                .group("Dialog"),
            );
        }
        if self.props().section_navigation {
            let (up, down) = (weak.clone(), weak.clone());
            commands.push(
                TuiCommand::inline("alt+up", bind!(up, |inner, _, _| Select(inner).move_section(-1)))
                    .title("Previous section")
                    .group("Dialog"),
            );
            commands.push(
                TuiCommand::inline("alt+down", bind!(down, |inner, _, _| Select(inner).move_section(1)))
                    .title("Next section")
                    .group("Dialog"),
            );
        }
        self.0.cx.layer(KeymapLayer::<FocusId> { commands, ..KeymapLayer::default() });
    }

    // The list height: `min(rows, floor(height / 2) - 6)`; an overflowing list cuts off.
    fn list_height(&self) -> u32 {
        let (rows, limit) = self.list_rows();
        rows.min(limit)
    }

    // The rows of the whole list and the most it shows.
    fn list_rows(&self) -> (u32, u32) {
        let rows = self.0.state.borrow().rows;
        let limit = (i64::from(self.0.cx.app.size().1) / 2 - 6).max(0) as u32;
        (rows, limit)
    }

    // The y offset of the selected row inside the list.
    fn selected_y(&self) -> Option<u32> {
        let state = self.0.state.borrow();
        state.tops.get(state.selected).copied()
    }

    // The positions whose entries meet rows `from..to` of the list.
    fn span(state: &State<T>, from: u32, to: u32) -> (usize, usize) {
        let count = state.flat.len();
        let first = state.starts[1..].partition_point(|&end| end <= from);
        (first, state.starts[..count].partition_point(|&start| start < to).max(first))
    }

    // The rows in view: from the scroll offset, as the box clamps it once it lays out the list's height.
    fn in_view(&self, state: &State<T>) -> (u32, u32) {
        let (total, height) = (state.starts.last().copied().unwrap_or(0), self.list_height());
        let top = self.0.scroll.scroll_position().1.clamp(0.0, f64::from(total.saturating_sub(height))) as u32;
        (top, top + height)
    }

    // Whether the mounted rows hold every row in view.
    fn covers(&self, state: &State<T>) -> bool {
        let Some((lo, hi)) = self.0.window.get() else { return false };
        let (top, bottom) = self.in_view(state);
        let (first, end) = Self::span(state, top, bottom);
        lo <= first && end <= hi
    }

    // `scrollToSelection`. Each `scroll_by` stops at the start at once, while Core's sums the moves made before a
    // frame and clamps them once (parity/deviations/OT2278-scroll-by-floor.md).
    fn scroll_to_selection(&self, center: bool) {
        let Some(y) = self.selected_y() else { return };
        let height = f64::from(self.list_height());
        // A list with no rows shows nothing, and a scroll past its end would stay at the end once it grows.
        if height == 0.0 {
            return;
        }
        let scroll = &self.0.scroll;
        let y = f64::from(y) - scroll.scroll_position().1;
        if center {
            scroll.scroll_by(0.0, y - (height / 2.0).floor());
            return;
        }
        if y >= height {
            scroll.scroll_by(0.0, y - height + 1.0);
        }
        if y < 0.0 {
            scroll.scroll_by(0.0, y);
            if self.0.state.borrow().selected == 0 {
                scroll.scroll_to(0.0, 0.0);
            }
        }
    }

    fn render(&self) {
        let cx = &self.0.cx;
        let app = &cx.app;
        let theme = &cx.theme;
        let body = &self.0.body;
        let scroll = &self.0.scroll;
        let state = self.0.state.borrow();
        if state.grouped.is_empty() {
            body.clear();
            scroll.clear();
            // TS unmounts the scroll box with the list, so options that land later show from the top.
            scroll.scroll_to(0.0, 0.0);
            self.0.window.set(None);
            self.0.rows.borrow_mut().clear();
            self.0.headers.borrow_mut().clear();
            self.0.tail.borrow_mut().clear();
            self.0.active.set(None);
            self.0.listed.set(false);
            let no_match = self.props().render_filter && !state.filter.is_empty();
            let (view, text) = if no_match {
                (&self.props().no_match_view, "No results found")
            } else {
                (&self.props().empty_view, "No items available")
            };
            match view {
                Some(view) => body.add(&view()),
                None => body.add(
                    &View::new(app).padding_x(DIALOG_LIST_INSET).child(&Text::new(app, text).fg(theme.text.muted)),
                ),
            };
            drop(state);
            self.render_footer();
            return;
        }
        let width = content_width(cx.dialogs.size().width().min(u32::from(app.size().0)));
        if self.0.width.replace(width) != width {
            // Details are cut to the width, so no row is kept.
            self.0.rows.borrow_mut().clear();
            self.0.window.set(None);
            self.0.rows_stale.set(true);
        }
        let synced = self.0.rows_stale.replace(false) | !self.covers(&state);
        if synced {
            self.sync_rows(&state);
        }
        // A move restyles the row it leaves and the row it reaches; matching the rows may have moved or updated any.
        let active = (!self.props().locked && state.selected < state.flat.len()).then_some(state.selected);
        let previous = self.0.active.replace(active);
        let lo = self.0.window.get().map_or(0, |(lo, _)| lo);
        for (offset, row) in self.0.rows.borrow_mut().iter_mut().enumerate() {
            let position = lo + offset;
            let want = Some(position) == active;
            if row.line_stale
                || (row.active != want && (synced || Some(position) == previous || Some(position) == active))
            {
                let line = self.option_line(&row.option, row.description.as_deref(), row.footer.as_deref(), want);
                row.line.detach();
                row.view.insert(0, &line);
                row.line = line;
                row.active = want;
                row.line_stale = false;
            }
        }
        drop(state);
        // The detail area's room depends on whether the footer shows.
        self.render_footer();
        let state = self.0.state.borrow();
        let selected = state.flat.get(state.selected).copied();
        let flattened = self.props().search.is_some() || (self.props().flat && !state.filter.is_empty());
        let clipped = self.clipped_detail_room();
        let clips = |width: usize| match self.0.clips.get() {
            Some((cached, any)) if cached == width => any,
            _ => {
                let any = state.filtered.iter().any(|option| clipped_description(option, flattened, width).is_some());
                self.0.clips.set(Some((width, any)));
                any
            }
        };
        // Reserved whenever any option has a detail, so the dialog does not resize as the selection moves.
        let detailed = state.detailed || clipped.is_some_and(|(width, _)| clips(width));
        let detail = detailed.then(|| {
            let option = &state.filtered[selected?];
            option.detail.clone().or_else(|| {
                let (width, rows) = clipped?;
                Some(Detail::Text(clamp_detail(clipped_description(option, flattened, width)?, width, rows)))
            })
        });
        drop(state);
        scroll.height(self.list_height());
        let mut tail = self.0.tail.borrow_mut();
        if self.0.listed.replace(true) {
            tail.drain(..).for_each(|widget| widget.detach());
        } else {
            body.clear();
            body.add(scroll);
        }
        if let Some(detail) = detail {
            let area = View::new(app).padding_edge(Edge::Top, 1).padding_x(DIALOG_LIST_INSET).shrink(0.0);
            match detail {
                Some(Detail::View(build)) => area.add(&build(cx)),
                text => area.add(
                    &Text::new(
                        app,
                        match text {
                            Some(Detail::Text(text)) if !text.is_empty() => text,
                            _ => " ".to_owned(),
                        },
                    )
                    .fg(theme.surface(Surface::DialogFooter).text.muted)
                    .wrap(WrapMode::Word),
                ),
            };
            body.add(&area);
            tail.push(area.as_any());
        }
    }

    // The row text's width and the detail's most lines when a clipped description may show (`canShowClippedDetail`).
    fn clipped_detail_room(&self) -> Option<(usize, usize)> {
        let props = self.props();
        let cx = &self.0.cx;
        let (width, height) = cx.app.size();
        let panel = i64::from(cx.dialogs.size().width()).min((i64::from(width) - 2).max(0));
        let row = panel - i64::from(DIALOG_LIST_INSET) * 2;
        let limit = i64::from(height) / 2 - 6;
        let (tight, centered) = (cx.dialogs.tight(), cx.dialogs.centered());
        let top = if centered { 0 } else { (f64::from(height) / 4.0).ceil() as i64 };
        let header = if props.search_in_title && props.render_filter {
            1
        } else {
            1 + i64::from(props.description.as_ref().is_some_and(|text| !text.is_empty()))
                + 2 * i64::from(props.render_filter)
        };
        let footer = self.0.footer_key.borrow().as_ref().is_some_and(|(_, items)| !items.is_empty())
            || props.footer.as_ref().is_some_and(|footer| !props.collapse_footer || footer.is_visible());
        let footer = if !footer {
            0
        } else if tight {
            2
        } else {
            i64::from(props.footer_gap) + 2
        };
        let chrome = if tight { 0 } else { 3 } + header + footer + 1;
        let rows = i64::from(height) - top - chrome - i64::from(self.list_height());
        (props.clipped_description_detail && row >= 10 && limit > 0 && rows > 0)
            .then_some((row as usize, rows as usize))
    }

    // Matches the rows to the options near the view: a row whose option draws the same stays untouched; one whose outer
    // view matches (same value and details, as when a filter flips a list between grouped and flat) stays mounted and
    // only rebuilds its line. The list's children are put in order again only when the rows or categories changed.
    fn sync_rows(&self, state: &State<T>) {
        let cx = &self.0.cx;
        let (top, bottom) = self.in_view(state);
        // A page of rows on each side, so a move or a wheel step mounts rows only every page or so.
        let margin = (bottom - top).max(10);
        let (lo, hi) = Self::span(state, top.saturating_sub(margin), bottom + margin);
        let flattened = self.props().search.is_some() || (self.props().flat && !state.filter.is_empty());
        let wanted: Vec<Look<'_, T>> =
            state.flat[lo..hi].iter().map(|&index| look(&state.filtered[index], flattened)).collect();
        // The positions of each title; options that share a title chain through `next`.
        let mut first: HashMap<&str, usize> = HashMap::with_capacity(wanted.len());
        let mut next = vec![usize::MAX; wanted.len()];
        for (position, (option, ..)) in wanted.iter().enumerate().rev() {
            if let Some(after) = first.insert(option.title.as_str(), position) {
                next[position] = after;
            }
        }
        let old = std::mem::take(&mut *self.0.rows.borrow_mut());
        let mut in_place = self.0.window.replace(Some((lo, hi))) == Some((lo, hi));
        let mut slots: Vec<Option<Row<T>>> = std::iter::repeat_with(|| None).take(wanted.len()).collect();
        for (old_position, mut row) in old.into_iter().enumerate() {
            let mut position = first.get(row.option.title.as_str()).copied().unwrap_or(usize::MAX);
            let mut fallback = usize::MAX;
            while position != usize::MAX {
                if slots[position].is_none() {
                    if row.draws(wanted[position]) {
                        break;
                    }
                    if fallback == usize::MAX && row.same_shell(wanted[position].0) {
                        fallback = position;
                    }
                }
                position = next[position];
            }
            if position != usize::MAX {
                in_place &= position == old_position;
                slots[position] = Some(row);
                continue;
            }
            // A row left out stays in the list until the children are put in order below.
            if fallback == usize::MAX {
                in_place = false;
                continue;
            }
            let (option, description, footer) = wanted[fallback];
            row.option = option.clone();
            row.description = description.map(str::to_owned);
            row.footer = footer.map(str::to_owned);
            row.line_stale = true;
            in_place &= fallback == old_position;
            slots[fallback] = Some(row);
        }
        let rows: Vec<Row<T>> =
            slots.into_iter().zip(&wanted).map(|(slot, &look)| slot.unwrap_or_else(|| self.new_row(look))).collect();
        // The mounted headers, each with the position of its group's first row.
        let mut named = Vec::new();
        let mut position = 0;
        for (i, (category, members)) in state.grouped.iter().enumerate() {
            if !category.is_empty() && (lo..hi).contains(&position) {
                named.push((category.as_str(), i == 0, position));
            }
            position += members.len();
        }
        let same_headers = self
            .0
            .headers
            .borrow()
            .iter()
            .map(|(name, first, _)| (name.as_str(), *first))
            .eq(named.iter().map(|&(name, first, _)| (name, first)));
        // The rows left out keep their place: those above the window's first entry, its header included, and those
        // below its last.
        self.0.above.height(state.starts[lo]);
        self.0.below.height(state.starts[state.flat.len()] - state.starts[hi]);
        if !in_place || !same_headers {
            let scroll = &self.0.scroll;
            scroll.clear();
            scroll.add(&self.0.above);
            let old_headers = std::mem::take(&mut *self.0.headers.borrow_mut());
            let mut headers = Vec::new();
            let mut named = named.into_iter().peekable();
            for (offset, row) in rows.iter().enumerate() {
                if let Some((category, first, _)) = named.next_if(|&(_, _, at)| at == lo + offset) {
                    let header = old_headers
                        .iter()
                        .find(|(name, of, _)| name == category && *of == first)
                        .map(|(_, _, header)| header.clone())
                        .unwrap_or_else(|| category_row(cx, category, first));
                    scroll.add(&header);
                    headers.push((category.to_owned(), first, header));
                }
                scroll.add(&row.view);
            }
            scroll.add(&self.0.below);
            *self.0.headers.borrow_mut() = headers;
        }
        *self.0.rows.borrow_mut() = rows;
    }

    fn new_row(&self, (option, description, footer): Look<'_, T>) -> Row<T> {
        let cx = &self.0.cx;
        let app = &cx.app;
        let width = self.0.width.get();
        let line = self.option_line(option, description, footer, false);
        let view = View::new(app).column().child(&line);
        for detail in &option.details {
            view.add(
                &View::new(app).padding_x(DIALOG_LIST_INSET).child(
                    &Text::new(app, truncate_middle(detail, width.max(1) as usize))
                        .fg(cx.theme.text.muted)
                        .wrap(WrapMode::None),
                ),
            );
        }
        self.row_mouse(&view, option.value.clone(), option.category.clone());
        Row {
            option: option.clone(),
            description: description.map(str::to_owned),
            footer: footer.map(str::to_owned),
            active: false,
            line_stale: false,
            line,
            view,
        }
    }

    fn option_line(
        &self,
        option: &SelectOption<T>,
        description: Option<&str>,
        footer: Option<&str>,
        active: bool,
    ) -> View {
        // A value shown twice is marked current once, on its first copy.
        let current = option.current
            || self.props().current.as_ref() == Some(&option.value)
                && self.index_of(&option.value) == self.index_in(&option.value, option.category.as_deref());
        option_row(&self.0.cx, option, description, footer, active, current)
    }

    fn row_mouse(&self, row: &View, value: T, category: Option<String>) {
        row.mouse_pointer(MousePointer::POINTER).on_mouse(bind!(self.0, |inner, _cx, event| {
            let select = Select(inner);
            if select.props().locked {
                return;
            }
            let index = select.index_in(&value, category.as_deref());
            match event.kind {
                // TS also selects the row on press. Here the press leaves the rows alone: rebuilding them would
                // detach the widget the release goes to, and the release selects the row anyway.
                MouseEventKind::Moved => {
                    let Some(index) = index else { return };
                    if index == select.0.state.borrow().selected {
                        return;
                    }
                    let app = select.0.cx.app.clone();
                    app.defer(move |_cx| select.move_index(index, false, true));
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    let Some(index) = index else { return };
                    let option = {
                        let state = select.0.state.borrow();
                        state.filtered[state.flat[index]].clone()
                    };
                    let app = select.0.cx.app.clone();
                    app.defer(move |_cx| {
                        select.move_index(index, false, true);
                        select.0.by_input.set(true);
                        if let Some(run) = &option.on_select {
                            run(&select.0.cx.dialogs);
                        }
                        if let Some(on_select) = &select.props().on_select {
                            on_select(&option);
                        }
                    });
                }
                _ => {}
            }
        }));
    }

    fn render_footer(&self) {
        let cx = &self.0.cx;
        let slot = &self.0.footer_slot;
        let props = self.props();
        let selected = self.selected();
        let mut items: Vec<(Group, FooterAction)> = Vec::new();
        for action in props.actions.iter().filter(|action| !action.hidden && !self.action_hidden(action)) {
            let Some(label) = cx.keymap.shortcut_all(&action.command).filter(|label| !label.is_empty()) else {
                continue;
            };
            let group = action.group.unwrap_or(match action.run {
                ActionRun::Dialog(_) => Group::Secondary,
                ActionRun::Selected(_) => Group::Primary,
            });
            let run = action.clone();
            items.push((
                group,
                FooterAction::new((action.title)(selected.as_ref()))
                    .key(label)
                    .disabled(self.action_disabled(action))
                    .on_trigger(bind!(self.0, |inner| {
                        inner.by_input.set(true);
                        Select(inner).trigger(&run);
                    })),
            ));
        }
        let dynamic = props.dynamic_hints.as_ref().map(|hints| hints());
        for hint in props.footer_hints.iter().chain(dynamic.iter().flatten()) {
            items.push((
                hint.group.unwrap_or(Group::Secondary),
                FooterAction::new(hint.title.clone()).key(hint.label.clone()),
            ));
        }
        let key = (
            cx.width() < 60,
            items
                .iter()
                .map(|(group, item)| {
                    (*group, item.title.clone(), item.key.clone(), item.disabled, item.on_trigger.is_some())
                })
                .collect(),
        );
        if self.0.footer_key.borrow().as_ref() == Some(&key) {
            return;
        }
        self.0.footer_key.replace(Some(key));
        slot.clear();
        // Without actions or content there is no footer, so the list ends one blank row above the dialog edge.
        let shown = !items.is_empty()
            || props.footer.as_ref().is_some_and(|footer| !props.collapse_footer || footer.is_visible());
        slot.visible(shown);
        if !shown {
            return;
        }
        let pick = |group: Group| -> Vec<FooterAction> {
            items.iter().filter(|(of, _)| *of == group).map(|(_, action)| action.clone()).collect()
        };
        let (secondary, primary) = (pick(Group::Secondary), pick(Group::Primary));
        slot.add(&crate::dialog::footer(
            cx,
            FooterProps {
                secondary,
                primary,
                inset: Some(DIALOG_LIST_INSET - DIALOG_INSET),
                children: props.footer.iter().cloned().collect(),
            },
        ));
    }
}

// The title as its row draws it, cut to its width.
fn shown_title<T>(option: &SelectOption<T>) -> String {
    match option.truncate {
        Truncate::None => option.title.clone(),
        Truncate::Left => truncate_left(&option.title, option.title_width.unwrap_or(61)),
        Truncate::Right => truncate(&option.title, option.title_width.unwrap_or(61)),
    }
}

// An option as its row draws it, in a list flattened by a search or grouped.
fn look<T>(option: &SelectOption<T>, flattened: bool) -> Look<'_, T> {
    let description = if flattened {
        option
            .search_description
            .as_deref()
            .filter(|description| !description.is_empty())
            .or_else(|| option.description.as_deref().filter(|description| !description.is_empty()))
    } else {
        // Grouped, the option's category is its group's name.
        let category = option.category.as_deref().unwrap_or("");
        option.description.as_deref().filter(|&description| description != category)
    };
    let footer = if flattened {
        option.search_footer.as_deref().or(option.category.as_deref()).or(option.footer.as_deref())
    } else {
        option.footer.as_deref()
    }
    .filter(|footer| !footer.is_empty());
    (option, description, footer)
}

// The description a row clips at `width` (`optionClippedDetail`).
fn clipped_description<T>(option: &SelectOption<T>, flattened: bool, width: usize) -> Option<&str> {
    if option.detail.is_some() || option.title_spans.is_some() {
        return None;
    }
    let (_, description, footer) = look(option, flattened);
    let description = description.filter(|text| !text.is_empty())?;
    let trailing = footer.map_or(0, |footer| string_width(footer).saturating_sub(option.footer_overhang as usize) + 1);
    let needed = string_width(&shown_title(option)) + 1 + string_width(description);
    (needed + trailing > width).then_some(description)
}

// `clampDetail`: `text` wrapped at spaces to `width`, its last line cut with `…` past `lines` lines.
fn clamp_detail(text: &str, width: usize, lines: usize) -> String {
    let mut done: Vec<&str> = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        if string_width(rest) <= width {
            done.push(rest);
            return done.join("\n");
        }
        if done.len() + 1 == lines {
            return done
                .into_iter()
                .map(str::to_owned)
                .chain([truncate_width(rest, width)])
                .collect::<Vec<_>>()
                .join("\n");
        }
        let fit = take_width(rest, width);
        let space = if rest[fit.len()..].starts_with(' ') { Some(fit.len()) } else { fit.rfind(' ') };
        let first = rest.chars().next().map_or(1, char::len_utf8);
        let split = space.filter(|&space| space > 0).unwrap_or(if fit.is_empty() { first } else { fit.len() });
        done.push(rest[..split].trim_end_matches(js::is_whitespace));
        rest = rest[split..].trim_start_matches(js::is_whitespace);
    }
    text.to_owned()
}

fn breaks(text: &str) -> u32 {
    text.matches('\n').count() as u32
}

// The rows an option draws: the lines of its title and description, or of its footer beside them if more, then its
// details.
fn option_rows<T>((option, description, footer): Look<'_, T>) -> u32 {
    let title = match &option.title_spans {
        Some(spans) => spans.iter().map(|(part, _)| breaks(part)).sum(),
        // The title as `shown_title` cuts it, counted in place.
        None => {
            let (count, width) = (option.title.chars().count(), option.title_width.unwrap_or(61));
            let kept = width.saturating_sub(1);
            let chars = option.title.chars();
            let is_break = |c: &char| *c == '\n';
            (match option.truncate {
                _ if count <= width => chars.filter(is_break).count(),
                Truncate::None => chars.filter(is_break).count(),
                Truncate::Left => chars.skip(count - kept).filter(is_break).count(),
                Truncate::Right => chars.take(kept).filter(is_break).count(),
            }) as u32
        }
    };
    let description = match &option.description_spans {
        Some(parts) => parts.iter().map(|(part, _)| breaks(part)).sum(),
        None => description.map_or(0, breaks),
    };
    let footer = if option.choice.is_some() { 0 } else { footer.map_or(0, breaks) };
    1 + (title + description).max(footer) + option.details.len() as u32
}

// A header takes a row per line of its category, which does not wrap, as `recompute` counts them.
fn category_row(cx: &DialogCx, title: &str, first: bool) -> View {
    View::new(&cx.app)
        .padding_edge(Edge::Top, if first { 0 } else { 1 })
        .padding_edge(Edge::Left, DIALOG_LIST_INSET)
        .child(&Text::new(&cx.app, title).fg(cx.theme.text.muted).bold().wrap(WrapMode::None))
}

// `DialogSelectRow`: rows run edge to edge, and a 1-cell gutter holds the selection bar on the left.
fn option_row<T>(
    cx: &DialogCx,
    option: &SelectOption<T>,
    description: Option<&str>,
    footer: Option<&str>,
    active: bool,
    current: bool,
) -> View {
    let app = &cx.app;
    let theme = &cx.theme;
    let text = if active { option.fg.unwrap_or(theme.text.action.primary.focused) } else { theme.text.base };
    // Secondary text: the description and the footer.
    let secondary = if active { theme.text.action.secondary.focused } else { theme.text.muted };
    // A marker or gutter takes its cell plus the row gap out of the left padding, so titles line up with unmarked
    // rows.
    let marked = current || option.gutter.is_some();
    let row = View::new(app)
        .row()
        .grow(1.0)
        .basis(Length::Auto)
        .padding_edge(Edge::Left, if marked { DIALOG_LIST_INSET - 3 } else { DIALOG_LIST_INSET - 1 })
        .padding_edge(Edge::Right, DIALOG_LIST_INSET)
        .gap(1)
        .bg(if active { option.bg.unwrap_or(theme.background.action.primary.focused) } else { Color::TRANSPARENT });
    if current && option.gutter.is_none() {
        row.add(&Text::new(app, "▪").shrink(0.0).fg(theme.text.formfield.selected));
    }
    // The gutter takes the current marker's cell, so it takes the marker's color too.
    if let Some(gutter) = &option.gutter {
        let color = if current && !active { theme.text.formfield.selected } else { text };
        row.add(&View::new(app).shrink(0.0).child(&gutter(app, color)));
    }
    let mut spans = match &option.title_spans {
        Some(spans) => spans.iter().map(|(part, color)| part.clone().fg(color.unwrap_or(text))).collect(),
        None => vec![shown_title(option).fg(text)],
    };
    match &option.description_spans {
        Some(parts) => {
            spans.push(" ".to_owned().fg(secondary));
            spans.extend(parts.iter().map(|(part, color)| part.clone().fg(color.unwrap_or(secondary))));
        }
        None => {
            if let Some(description) = description {
                spans.push(format!(" {description}").fg(secondary));
            }
        }
    }
    // TS gives the title `paddingLeft={3}`, which Core 0.8.4 lays out but does not paint (anomalyco/opentui#2054). The
    // row grows into the same width without it, so leaving it out draws the title where TS does.
    row.add(
        &Text::new(app, spans).grow(1.0).basis(Length::Auto).fg(text).overflow(Overflow::Hidden).wrap(WrapMode::None),
    );
    let footer = match &option.choice {
        Some(choice) => {
            let text = match (active, choice.open) {
                (false, _) => format!("  {}  ", choice.value),
                (true, true) => format!("  {} ↵", choice.value),
                (true, false) => format!("‹ {} ›", choice.value),
            };
            let color = if active { theme.text.action.primary.focused } else { theme.text.muted };
            Some((text, color, 2))
        }
        None => footer.filter(|footer| !footer.is_empty()).map(|footer| {
            let color = match (option.footer_fg, option.footer_color) {
                (Some(color), _) => color,
                (None, Some(color)) if !active => color,
                _ => secondary,
            };
            (footer.to_owned(), color, option.footer_overhang)
        }),
    };
    if let Some((footer, color, overhang)) = footer {
        let cell = View::new(app).shrink(0.0).child(&Text::new(app, footer).fg(color));
        if overhang > 0 {
            cell.margin_edge(Edge::Right, -(overhang as i32));
        }
        row.add(&cell);
    }
    // A row with its own background, like a destructive confirmation, draws its bar in that color.
    let bar = option.bg.unwrap_or(theme.text.formfield.focused);
    View::new(app).row().child(&Text::new(app, if active { "┃" } else { " " }).width(1).shrink(0.0).fg(bar)).child(&row)
}

pub fn reconcile(selected: usize, count: usize) -> usize {
    selected.min(count.saturating_sub(1))
}

/// `moveSelection` with the `wrap` policy.
pub fn move_wrap(selected: usize, count: usize, delta: i64) -> usize {
    if count == 0 {
        return 0;
    }
    let next = selected as i64 + delta;
    if next < 0 {
        return count - 1;
    }
    if next >= count as i64 {
        return 0;
    }
    next as usize
}

/// `Locale.truncate`, counting characters.
pub fn truncate(text: &str, len: usize) -> String {
    if text.chars().count() <= len {
        return text.to_owned();
    }
    let kept: String = text.chars().take(len.saturating_sub(1)).collect();
    kept + "…"
}

/// `Locale.truncateLeft`, counting characters.
pub fn truncate_left(text: &str, len: usize) -> String {
    let count = text.chars().count();
    if count <= len {
        return text.to_owned();
    }
    let kept: String = text.chars().skip(count - len.saturating_sub(1)).collect();
    format!("…{kept}")
}

/// `Locale.truncateMiddle`, counting characters.
pub fn truncate_middle(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_owned();
    }
    let keep_start = (max - 1).div_ceil(2);
    let keep_end = (max - 1) / 2;
    let head: String = chars[..keep_start].iter().collect();
    if keep_end == 0 {
        return head + "…";
    }
    let tail: String = chars[chars.len() - keep_end..].iter().collect();
    format!("{head}…{tail}")
}
