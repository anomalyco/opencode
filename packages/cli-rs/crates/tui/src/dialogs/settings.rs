//! Settings writes run on a worker because the config lock blocks. File changes refresh the live configuration.

use std::cell::Ref;
use std::collections::VecDeque;

use opencode_api::js::number_to_string;
use opencode_local::cli_config::{CliConfig, Info, Permissions, Resolved, merge};
use opencode_local::serial::Serial;
use opencode_local::watch::Watch;
use opencode_ui::palette::Row;
use opencode_ui::select::{Choice, Detail, select};
use opencode_ui::theme::ModeSetting;
use serde_json::Map;

use super::scroll_config;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lit {
    Bool(bool),
    Str(&'static str),
    Num(f64),
}

impl Lit {
    pub fn value(self) -> Value {
        match self {
            Self::Bool(flag) => Value::Bool(flag),
            Self::Str(text) => Value::String(text.to_owned()),
            Self::Num(number) => number_value(number),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub step: f64,
    pub min: f64,
    pub max: f64,
    pub format: fn(f64) -> String,
}

#[derive(Clone, Copy, Debug)]
pub struct Setting {
    pub title: &'static str,
    pub category: &'static str,
    pub path: &'static [&'static str],
    /// Shown below the list while the row is selected.
    pub description: &'static str,
    pub default: Lit,
    pub values: &'static [Lit],
    pub labels: &'static [&'static str],
    pub range: Option<Range>,
    pub keywords: &'static [&'static str],
    /// What other tools and people call it, each a word or phrase of this setting only: the palette finds it by them.
    pub words: &'static [&'static str],
    /// The default under the `rich_media` flag, when it differs.
    pub rich_media_default: Option<Lit>,
}

impl Setting {
    pub fn id(&self) -> String {
        self.path.join(".")
    }

    const fn words(self, words: &'static [&'static str]) -> Self {
        Self { words, ..self }
    }

    fn is_theme(&self) -> bool {
        self.path == ["theme", "name"]
    }
}

const OFF_ON: &[Lit] = &[Lit::Bool(false), Lit::Bool(true)];
const OFF_ON_LABELS: &[&str] = &["off", "on"];

#[allow(clippy::too_many_arguments)]
const fn choice(
    title: &'static str,
    category: &'static str,
    path: &'static [&'static str],
    description: &'static str,
    default: Lit,
    values: &'static [Lit],
    labels: &'static [&'static str],
    keywords: &'static [&'static str],
) -> Setting {
    Setting {
        title,
        category,
        path,
        description,
        default,
        values,
        labels,
        range: None,
        keywords,
        words: &[],
        rich_media_default: None,
    }
}

const fn rich_media_default(setting: Setting, default: Lit) -> Setting {
    Setting { rich_media_default: Some(default), ..setting }
}

const fn toggle(
    title: &'static str,
    category: &'static str,
    path: &'static [&'static str],
    description: &'static str,
    default: bool,
    keywords: &'static [&'static str],
) -> Setting {
    choice(title, category, path, description, Lit::Bool(default), OFF_ON, OFF_ON_LABELS, keywords)
}

const fn number(
    title: &'static str,
    category: &'static str,
    path: &'static [&'static str],
    description: &'static str,
    default: f64,
    range: Range,
    keywords: &'static [&'static str],
) -> Setting {
    Setting {
        title,
        category,
        path,
        description,
        default: Lit::Num(default),
        values: &[],
        labels: &[],
        range: Some(range),
        keywords,
        words: &[],
        rich_media_default: None,
    }
}

use Lit::Str as S;

use crate::prelude::*;

/// Settings in display order.
pub const SETTINGS: &[Setting] = &[
    choice(
        "Theme",
        "Appearance",
        &["theme", "name"],
        "Color theme used across the interface",
        S("opencode"),
        &[],
        &[],
        &["color scheme", "colors"],
    )
    .words(&["colour"]),
    choice(
        "Color mode",
        "Appearance",
        &["theme", "mode"],
        "Dark or light variant, or follow the system",
        S("system"),
        &[S("system"), S("dark"), S("light")],
        &[],
        &["dark mode", "light mode", "system theme"],
    ),
    toggle(
        "Animations",
        "Appearance",
        &["animations"],
        "Whether spinners and transitions animate",
        false,
        &["motion", "effects"],
    )
    .words(&["reduce motion"]),
    choice(
        "Sidebar",
        "Session",
        &["session", "sidebar"],
        "Whether the sidebar shows when there is room",
        S("auto"),
        &[S("hide"), S("auto")],
        &[],
        &["side panel"],
    ),
    toggle(
        "Scrollbar",
        "Session",
        &["session", "scrollbar"],
        "Whether a scrollbar is shown next to the chat",
        false,
        &["scroll bar"],
    ),
    choice(
        "Scroll on send",
        "Session",
        &["session", "submit_scroll"],
        "Whether sending a prompt jumps to the latest message",
        S("bottom"),
        &[S("bottom"), S("keep")],
        &["jump to latest", "keep position"],
        &["submit", "scroll position", "jump to latest", "follow"],
    ),
    choice(
        "Thinking",
        "Session",
        &["session", "thinking"],
        "Whether model thinking is shown in the chat",
        S("hide"),
        &[S("hide"), S("show")],
        &[],
        &["reasoning", "chain of thought"],
    ),
    choice(
        "Markdown",
        "Session",
        &["session", "markdown"],
        "Whether chat markdown is rendered or shown as source",
        S("rendered"),
        &[S("source"), S("rendered")],
        &[],
        &["syntax", "concealment", "rendering"],
    )
    .words(&["raw"]),
    choice(
        "Tool grouping",
        "Session",
        &["session", "grouping"],
        "Whether consecutive reads and searches are grouped",
        S("auto"),
        &[S("none"), S("auto")],
        &[],
        &["transcript", "messages", "reads", "searches"],
    ),
    choice(
        "Verbosity",
        "Session",
        &["session", "verbosity"],
        "How much tool activity is shown in the chat",
        S("low"),
        &[S("low"), S("medium"), S("high")],
        &[],
        &["detail", "activity", "summary", "transcript"],
    )
    .words(&["density", "verbose"]),
    rich_media_default(
        toggle(
            "Transcript images",
            "Session",
            &["session", "image_preview"],
            "Whether images are shown in the chat",
            false,
            &["attachments", "images", "tool output"],
        ),
        Lit::Bool(true),
    ),
    toggle(
        "TPS",
        "Session",
        &["session", "tps"],
        "Whether tokens per second are shown for responses",
        true,
        &["tokens per second", "throughput"],
    )
    .words(&["generation speed", "tok/s"]),
    toggle(
        "Session cost",
        "Session",
        &["session", "footer_cost"],
        "Whether the session's cost is shown in the footer",
        false,
        &["spend", "cost", "price", "footer", "money"],
    ),
    choice(
        "New session location",
        "Session",
        &["session", "new_location"],
        "Directory new sessions start in",
        S("launch"),
        &[S("launch"), S("inherit")],
        &["launch directory", "active session"],
        &["directory", "cwd", "inherit"],
    ),
    choice(
        "Permissions",
        "Session",
        &["session", "permissions"],
        "Whether permission requests ask you or auto accept",
        S("prompt"),
        &[S("prompt"), S("autoaccept")],
        &["prompt", "auto accept"],
        &["approve", "accept", "permission requests"],
    )
    .words(&["approval mode", "bypass permissions", "yolo"]),
    choice(
        "Mode",
        "Tabs",
        &["tabs", "mode"],
        "Whether sessions open in tabs",
        S("auto"),
        &[S("off"), S("on"), S("auto")],
        &[],
        &[],
    ),
    choice(
        "Scope",
        "Tabs",
        &["tabs", "scope"],
        "Whether tabs are per directory or shared everywhere",
        S("cwd"),
        &[S("cwd"), S("global")],
        &["current directory", "global"],
        &[],
    ),
    choice(
        "Layout",
        "Tabs",
        &["tabs", "layout"],
        "Whether tabs run along the top or down the side",
        S("horizontal"),
        &[S("horizontal"), S("vertical")],
        &[],
        &["sidebar", "orientation", "left"],
    ),
    choice(
        "Indicators",
        "Tabs",
        &["tabs", "indicators"],
        "Whether tabs show status icons or always numbers",
        S("status"),
        &[S("status"), S("numbers")],
        &["status icons", "always show numbers"],
        &["tab numbers", "number mode", "status icons"],
    )
    .words(&["tab index"]),
    choice(
        "Layout",
        "Diffs",
        &["diffs", "view"],
        "Whether diffs are side by side or in one column",
        S("auto"),
        &[S("auto"), S("split"), S("unified")],
        &[],
        &["diff layout", "split diff", "unified diff"],
    )
    .words(&["inline view"]),
    choice(
        "Wrapping",
        "Diffs",
        &["diffs", "wrap"],
        "Whether long lines in diffs wrap",
        S("word"),
        &[S("none"), S("word")],
        &[],
        &["diff wrap", "word wrap", "line wrap"],
    )
    .words(&["soft wrap"]),
    toggle(
        "File tree",
        "Diffs",
        &["diffs", "tree"],
        "Whether a file tree is shown next to diffs",
        true,
        &["diff files"],
    ),
    toggle(
        "Single patch",
        "Diffs",
        &["diffs", "single"],
        "Whether diffs show one file at a time",
        false,
        &["one file", "selected file"],
    ),
    number(
        "Scroll speed",
        "Input",
        &["scroll", "speed"],
        "How far each scroll step moves",
        3.0,
        Range { step: 0.25, min: 0.25, max: 10.0, format: |value| format!("{value:.2}") },
        &["scrolling"],
    )
    .words(&["scroll sensitivity"]),
    toggle(
        "Acceleration",
        "Input",
        &["scroll", "acceleration"],
        "Whether scrolling speeds up the faster you scroll",
        false,
        &["scroll acceleration"],
    ),
    toggle("Mouse", "Input", &["mouse"], "Whether the interface responds to the mouse", true, &["mouse capture"])
        .words(&["mouse mode", "mouse reporting"]),
    toggle(
        "Editor context",
        "Input",
        &["prompt", "editor"],
        "Whether your editor's selection is added to prompts",
        true,
        &["file context", "prompt context", "editor selection"],
    )
    .words(&["ide context", "ide integration"]),
    choice(
        "Large pastes",
        "Input",
        &["prompt", "paste"],
        "Whether large pastes are summarized or shown in full",
        S("compact"),
        &[S("compact"), S("full")],
        &[],
        &["paste summary", "clipboard", "pasted content"],
    )
    .words(&["pasted text"]),
    rich_media_default(
        toggle(
            "Image previews",
            "Input",
            &["prompt", "image_preview"],
            "Whether attached images are previewed in the prompt",
            false,
            &["attachments", "clipboard", "images", "prompt"],
        ),
        Lit::Bool(true),
    ),
    toggle(
        "Shortcut hints",
        "Input",
        &["prompt", "hints"],
        "Whether agent and command shortcuts are shown under the prompt",
        true,
        &["footer hints", "keybind hints", "tab agents", "ctrl+p commands", "prompt"],
    ),
    number(
        "Leader timeout",
        "Input",
        &["leader", "timeout"],
        "How long the leader key waits for the next key",
        2000.0,
        Range { step: 250.0, min: 250.0, max: 10000.0, format: |value| format!("{} ms", number_to_string(value)) },
        &["leader key", "shortcut timeout"],
    )
    .words(&["prefix timeout", "timeoutlen"]),
    toggle(
        "Notifications",
        "Alerts",
        &["attention", "notifications"],
        "Whether to notify when a session needs attention",
        false,
        &["system notifications", "desktop notifications", "alerts"],
    ),
    toggle(
        "Sounds",
        "Alerts",
        &["attention", "sound"],
        "Whether a sound plays when a session needs attention",
        false,
        &["audio", "sound effects", "alerts"],
    )
    .words(&["bell", "mute"]),
    number(
        "Volume",
        "Alerts",
        &["attention", "volume"],
        "Volume of alert sounds",
        0.4,
        Range {
            step: 0.1,
            min: 0.0,
            max: 1.0,
            // `Math.round` rounds halves up.
            format: |value| format!("{}%", (value * 100.0 + 0.5).floor()),
        },
        &["sound volume", "audio volume"],
    ),
    toggle(
        "Release highlights",
        "Alerts",
        &["highlights"],
        "Whether release highlights are shown after an update",
        true,
        &["what's new", "changelog", "release notes"],
    ),
    toggle(
        "Window title",
        "Terminal",
        &["terminal", "title"],
        "Whether the window title shows the current session",
        true,
        &["terminal title", "tab title"],
    ),
    choice(
        "Copy behavior",
        "Terminal",
        &["terminal", "copy"],
        "Whether selecting text copies it",
        if cfg!(windows) { S("manual") } else { S("select") },
        &[S("manual"), S("select")],
        &[],
        &["selection", "clipboard"],
    ),
    toggle(
        "Developer tools",
        "Debug",
        &["debug", "devtools"],
        "Whether the developer tools bar is shown",
        false,
        &["debug bar", "developer tools"],
    ),
];

type Listener = Rc<dyn Fn(&Tui)>;

/// Completion callbacks in write order.
type Done = Box<dyn FnOnce(&Tui)>;

pub struct Live {
    resolved: RefCell<Resolved>,
    auto: bool,
    config: Option<CliConfig>,
    /// Runs writes and reloads one at a time, in order, off the UI thread.
    serial: Option<Serial>,
    done: RefCell<VecDeque<Done>>,
    watch: RefCell<Option<Watch>>,
    listeners: Rc<RefCell<Vec<(u64, Listener)>>>,
    next_listener: Cell<u64>,
    layers: RefCell<Vec<Disposer>>,
}

/// A write or reload that finished on the serial worker.
#[derive(Clone)]
enum Loaded {
    Written(Result<Info, String>),
    Reloaded(Info),
}

impl Live {
    /// `config` is `None` without real roots: changes then stay in memory.
    pub fn new(mut resolved: Resolved, auto: bool, config: Option<CliConfig>) -> Self {
        if auto {
            resolved.permissions = Permissions::Autoaccept;
        }
        Self {
            resolved: RefCell::new(resolved),
            auto,
            serial: config.as_ref().map(|_| Serial::new("cli-config")),
            config,
            done: RefCell::default(),
            watch: RefCell::default(),
            listeners: Rc::default(),
            next_listener: Cell::new(0),
            layers: RefCell::default(),
        }
    }

    /// Borrow the current configuration briefly; a change replaces it.
    pub fn config(&self) -> Ref<'_, Resolved> {
        self.resolved.borrow()
    }

    pub fn info(&self) -> Info {
        self.resolved.borrow().info.clone()
    }

    pub fn experiment(&self, name: &str) -> bool {
        self.resolved.borrow().info.experiment(name)
    }

    /// Calls `listener` after each config change, for the life of the TUI.
    pub fn on_change(&self, listener: impl Fn(&Tui) + 'static) {
        self.subscribe(listener).forget();
    }

    /// Calls `listener` after each config change, until the disposer is dropped.
    pub fn subscribe(&self, listener: impl Fn(&Tui) + 'static) -> Disposer {
        let id = self.next_listener.get();
        self.next_listener.set(id + 1);
        self.listeners.borrow_mut().push((id, Rc::new(listener)));
        let listeners = Rc::downgrade(&self.listeners);
        Disposer::new(bind!(listeners, |listeners| listeners.borrow_mut().retain(|(other, _)| *other != id)))
    }

    #[doc(hidden)]
    pub fn listener_count(&self) -> usize {
        self.listeners.borrow().len()
    }

    #[doc(hidden)]
    pub fn pending_writes(&self) -> usize {
        self.done.borrow().len()
    }

    fn resolve(&self, info: Info) -> Resolved {
        let mut resolved = self.resolved.borrow().with_info(info);
        if self.auto {
            resolved.permissions = Permissions::Autoaccept;
        }
        resolved
    }
}

/// `config.update(draft => ...)` by JSON path, then [`apply`]. Writes queue behind each other off the UI thread,
/// so none is dropped. A failed write shows an error toast.
pub fn update(tui: &Tui, change: impl FnOnce(&mut Value) + Send + 'static) {
    write(tui, change, |_| {});
}

/// [`update`], then `done` once the write landed or failed.
pub(super) fn write(tui: &Tui, change: impl FnOnce(&mut Value) + Send + 'static, done: impl FnOnce(&Tui) + 'static) {
    let live = &tui.settings;
    let (Some(config), Some(serial)) = (live.config.clone(), live.serial.as_ref()) else {
        let mut value = live.info().to_value();
        change(&mut value);
        apply(tui, merge(&[Some(value)]));
        done(tui);
        return;
    };
    live.done.borrow_mut().push_back(Box::new(done));
    let proxy = tui.app.proxy();
    serial.run(move || {
        let result = config.update_value(change).map_err(|error| error.to_string());
        deliver(&proxy, Loaded::Written(result));
    });
}

/// Sends `loaded` to the UI from the serial worker, waiting while its queue is full (a suspended terminal), so each
/// write's `done` runs, in order. Gives up once the app has ended.
fn deliver(proxy: &opentui::app::AppProxy, loaded: Loaded) {
    let mut wait = std::time::Duration::from_millis(1);
    while let Err(opentui::app::ProxyError::Full) = proxy.send(loaded.clone()) {
        std::thread::sleep(wait);
        wait = (wait * 2).min(std::time::Duration::from_millis(50));
    }
}

pub fn set_path(root: &mut Value, path: &[&str], value: Value) {
    let Some((last, parents)) = path.split_last() else { return };
    let parent = parents.iter().fold(root, |node, key| {
        if !node.is_object() {
            *node = Value::Object(Map::new());
        }
        let map = node.as_object_mut().expect("an object");
        let child = map.entry((*key).to_owned()).or_insert_with(|| Value::Object(Map::new()));
        if !child.is_object() {
            *child = Value::Object(Map::new());
        }
        child
    });
    if let Some(map) = parent.as_object_mut() {
        map.insert((*last).to_owned(), value);
    }
}

fn apply(tui: &Tui, info: Info) {
    let next = tui.settings.resolve(info);
    if *tui.settings.config() == next {
        return;
    }
    let before = tui.settings.resolved.replace(next);
    let info = tui.settings.info();
    let theme = |info: &Info| info.theme.clone().unwrap_or_default();
    let (old, new) = (theme(&before.info), theme(&info));
    let mut changed = false;
    {
        let mut state = tui.theme.borrow_mut();
        if new.name != old.name {
            state.config_name(new.name.as_deref().unwrap_or("opencode"));
            changed = true;
        }
        if new.mode != old.mode
            && let Some(setting) = ModeSetting::parse(new.mode.map_or("system", |mode| mode.as_str()))
        {
            state.config_mode(setting);
            changed = true;
        }
    }
    if changed {
        tui.theme_changed();
    }
    opencode_ui::motion::set_running(&tui.app, opencode_ui::motion::enabled(info.animations));
    tui.dialogs.set_scroll(scroll_config(&info));
    let leader = tui.settings.config().leader_timeout;
    tui.keymap.set_leader_timeout(leader);
    let keybinds = tui.settings.config().keybinds();
    if keybinds != before.keybinds() {
        tui.keymap.set_keybinds(opencode_ui::keymap::Keybinds::resolve(&keybinds, !cfg!(windows)).unwrap_or_else(
            |error| {
                log::warn!("invalid keybinds config: {error}");
                opencode_ui::keymap::Keybinds::defaults()
            },
        ));
    }
    crate::tabs::route_changed(tui);
    crate::frame::refresh(tui);
    let listeners: Vec<Listener> =
        tui.settings.listeners.borrow().iter().map(|(_, listener)| listener.clone()).collect();
    for listener in listeners {
        listener(tui);
    }
    tui.app.request_redraw();
}

pub fn value(tui: &Tui, setting: &Setting) -> Value {
    // The theme state resolves aliases and missing themes, so it names what is actually shown.
    if setting.is_theme() {
        return Value::from(tui.theme.borrow().selected());
    }
    let config = tui.settings.info().to_value();
    let current =
        setting.path.iter().try_fold(&config, |node, key| node.get(*key)).filter(|value| !value.is_null()).cloned();
    match current {
        Some(value) => value,
        None => setting.rich_media_default.filter(|_| tui.rich_media()).unwrap_or(setting.default).value(),
    }
}

/// The values Left and Right cycle through: the theme names in `localeCompare` base order for the theme.
fn values(tui: &Tui, setting: &Setting) -> Option<Vec<Value>> {
    if setting.is_theme() {
        let mut names = tui.theme.borrow().names();
        names.sort_by_key(|name| name.to_lowercase());
        return Some(names.into_iter().map(Value::from).collect());
    }
    (!setting.values.is_empty()).then(|| setting.values.iter().map(|lit| lit.value()).collect())
}

pub fn display(tui: &Tui, setting: &Setting) -> String {
    let current = value(tui, setting);
    if let Some(range) = setting.range {
        return (range.format)(current.as_f64().unwrap_or(f64::NAN));
    }
    setting
        .values
        .iter()
        .position(|lit| lit.value() == current)
        .and_then(|index| setting.labels.get(index))
        .map_or_else(|| js_string(&current), |label| (*label).to_owned())
}

/// Step the selected value and save it. Ignore additional steps until the write completes.
fn change(tui: &Tui, saving: &Rc<Cell<bool>>, index: usize, direction: i32) {
    if saving.get() {
        return;
    }
    let Some(setting) = SETTINGS.get(index) else { return };
    let current = value(tui, setting);
    let next = match (values(tui, setting), setting.range) {
        (Some(choices), _) if !choices.is_empty() => {
            let len = choices.len() as i64;
            let at = choices.iter().position(|choice| *choice == current).map_or(-1, |at| at as i64);
            choices[(at + i64::from(direction) + len).rem_euclid(len) as usize].clone()
        }
        (_, Some(range)) => {
            let number = current.as_f64().unwrap_or(f64::NAN) + f64::from(direction) * range.step;
            number_value(range.min.max(number).min(range.max))
        }
        _ => return,
    };
    if next == current || matches!((next.as_f64(), current.as_f64()), (Some(a), Some(b)) if a == b) {
        return;
    }
    let path = setting.path;
    saving.set(true);
    let saving = saving.clone();
    write(tui, move |draft| set_path(draft, path, next), move |_| saving.set(false));
}

fn options(tui: &Tui) -> Vec<SelectOption<usize>> {
    SETTINGS
        .iter()
        .enumerate()
        .map(|(index, setting)| {
            let mut option = SelectOption::new(setting.title, index).category(setting.category);
            option.choice = Some(Choice { value: display(tui, setting), open: setting.is_theme() });
            option.detail = Some(Detail::Text(setting.description.to_owned()));
            if !setting.keywords.is_empty() {
                option.search_text = Some(setting.keywords.join(" "));
            }
            option
        })
        .collect()
}

/// Settings commands shown while filtering the palette.
pub fn palette_rows(tui: &Tui) -> Vec<Row> {
    SETTINGS
        .iter()
        .map(|setting| {
            let id = setting.id();
            let open = id.clone();
            let mut option = SelectOption::new(setting.title, format!("setting:{id}"))
                .category(setting.category)
                .on_select(bind!(tui, |tui, _| show(&tui, Some(&open))));
            option.search_footer = Some(format!("Settings · {}", setting.category));
            let values = setting.values.iter().filter_map(|value| match value {
                S(text) => Some(*text),
                _ => None,
            });
            let switch: &[&str] = if setting.values == OFF_ON { &["turn", "enable", "disable"] } else { &[] };
            let text = [setting.keywords, setting.labels, switch, &[&id, setting.description]].concat();
            let text = text.into_iter().chain(values).collect::<Vec<_>>().join(" ");
            let names = setting.words.iter().map(|&word| word.to_owned()).collect();
            Row { option, suggested: false, names, text, careful: false }
        })
        .collect()
}

/// `DialogConfig`, opened on the setting with id `current` (the first one otherwise), in place of any open
/// dialog.
pub fn show(tui: &Tui, current: Option<&str>) {
    let current = current.and_then(|id| SETTINGS.iter().position(|setting| setting.id() == id)).unwrap_or(0);
    let weak = tui.weak();
    // Outside the build: a build in a new theme, as a theme step makes, keeps ignoring steps until the write ends.
    let saving = Rc::new(Cell::new(false));
    tui.dialogs.replace(
        bind!(weak, |tui, cx| {
            let selected = Rc::new(Cell::new(current));
            let step = |direction: i32| {
                let (weak, selected, saving) = (weak.clone(), selected.clone(), saving.clone());
                bind!(weak, |tui, _: Option<&str>, _: Option<&opentui::prelude::KeyEvent>| change(&tui, &saving, selected.get(), direction))
            };
            let mut props = SelectProps::new("Settings", options(&tui));
            props.search_in_title = true;
            props.title_placeholder = Some("Search settings".to_owned());
            // The opening setting is focused without the current-item marker; changing a value keeps the
            // selection where it is.
            props.focus_target = Some(current);
            props.preserve_selection = true;
            props.filter_threshold = 0.7;
            props.on_move = Some(Rc::new({
                let selected = selected.clone();
                move |option| selected.set(option.value)
            }));
            props.on_select = Some(Rc::new({
                let (weak, saving) = (weak.clone(), saving.clone());
                bind!(weak, |tui, option| {
                    if SETTINGS[option.value].is_theme() {
                        let back: Rc<dyn Fn()> = Rc::new(bind!(weak, |tui| show(&tui, Some("theme.name"))));
                        super::theme_list::show(&tui, Some(back));
                        return;
                    }
                    change(&tui, &saving, option.value, 1);
                })
            }));
            props.bindings = vec![
                TuiCommand::inline("left", step(-1)).title("Previous value").group("Settings"),
                TuiCommand::inline("right", step(1)).title("Next value").group("Settings"),
            ];
            let (view, handle) = select(cx, props);
            selected.set(handle.selected().map_or(current, |option| option.value));
            refresh_on_change(&tui, Rc::downgrade(cx), move |tui| handle.set_options(options(tui)));
            view
        }, else opentui::prelude::View::new(&cx.app)),
        None,
        DialogOptions::default(),
    );
}

/// Calls `refresh` after each config change while the dialog of `cx` is open.
pub(crate) fn refresh_on_change(tui: &Tui, cx: Weak<opencode_ui::dialog::DialogCx>, refresh: impl Fn(&Tui) + 'static) {
    if let Some(cx) = cx.upgrade() {
        cx.on_close(tui.settings.subscribe(refresh));
    }
}

pub fn install(tui: &Rc<Tui>) {
    let command = |id: &str, title: &str, slash: &str, run: fn(&Tui)| {
        TuiCommand::new(id, bind!(tui, |tui, _, _| run(&tui)))
            .bind(Bind::Off)
            .title(title)
            .group("System")
            .palette()
            .slash(slash)
    };
    let layer = KeymapLayer::global(vec![
        command("opencode.settings", "Open settings", "settings", |tui| show(tui, None))
            .suggested(opentui::keymap::Condition::Always)
            .words(&["config", "preferences"]),
        command("opencode.debug", "View debug info", "debug", super::debug::show),
    ]);
    match tui.keymap.layer(layer) {
        Ok(disposer) => tui.settings.layers.borrow_mut().push(disposer),
        Err(error) => log::error!("settings keymap layer: {error}"),
    }
    install_reload(tui);
}

/// Applies what the serial worker finished, and reloads `cli.json` after its directory changed, as
/// `ConfigProvider`'s watch does. A reload runs on the same worker as the writes, so it never lands out of order.
fn install_reload(tui: &Rc<Tui>) {
    tui.app.on_message(bind!(tui, |tui, _, loaded: &Loaded| {
        match loaded {
            Loaded::Written(result) => {
                match result {
                    Ok(info) => apply(&tui, info.clone()),
                    Err(error) => tui.toasts.error(error.clone()),
                }
                let done = tui.settings.done.borrow_mut().pop_front();
                if let Some(done) = done {
                    done(&tui);
                }
            }
            Loaded::Reloaded(info) => apply(&tui, info.clone()),
        }
    }));
    let live = &tui.settings;
    let (Some(config), Some(serial)) = (live.config.clone(), live.serial.clone()) else { return };
    let proxy = tui.app.proxy();
    let watch = config.clone().watch(move || {
        let (config, proxy) = (config.clone(), proxy.clone());
        serial.run(move || {
            if let Ok(info) = config.get() {
                deliver(&proxy, Loaded::Reloaded(info));
            }
        });
    });
    *live.watch.borrow_mut() = watch;
}

/// A JSON number as JS writes it: whole numbers without a fraction.
fn number_value(number: f64) -> Value {
    if number.fract() == 0.0 && number.abs() < 9.0e15 {
        return Value::from(number as i64);
    }
    serde_json::Number::from_f64(number).map_or(Value::Null, Value::Number)
}

/// `String(value)` for the values settings hold.
fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "undefined".to_owned(),
        Value::Number(number) => number.as_f64().map_or_else(|| number.to_string(), number_to_string),
        other => other.to_string(),
    }
}
